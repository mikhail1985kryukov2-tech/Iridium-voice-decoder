//! Receive-only SDR backends. All samples delivered to the writer are CS8 I/Q.
//! Native library handles outlive the controller, open receiver and callbacks.
//! Vendor ABI references:
//! https://github.com/greatscottgadgets/hackrf/blob/main/host/libhackrf/src/hackrf.h
//! https://github.com/osmocom/rtl-sdr/blob/master/include/rtl-sdr.h
//! https://github.com/airspy/airspyone_host/blob/master/libairspy/src/airspy.h

use libloading::Library;
use std::{
    ffi::{c_char, c_int, c_void, CStr},
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    ptr, slice,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering},
        mpsc::{SyncSender, TrySendError},
        Arc, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct Config {
    pub driver: String,
    /// Full path of a trusted installed vendor library.
    pub dll: PathBuf,
    pub index: u32,
    pub freq: u64,
    pub rate: u32,
    pub bandwidth: u32,
    pub lna: u32,
    pub vga: u32,
    pub bias: bool,
}

type Dev = *mut c_void;
type Status = unsafe extern "C" fn(Dev) -> c_int;
type SetByte = unsafe extern "C" fn(Dev, u8) -> c_int;
type SetWord = unsafe extern "C" fn(Dev, u32) -> c_int;
type Init = unsafe extern "C" fn() -> c_int;

// Each module keeps all resolved function pointers inside the borrow of the
// library. Resolve before opening a device, so missing symbols cannot leave
// hardware active. The signatures use cdecl as in the Windows vendor headers.
macro_rules! api {
    ($lib:expr, $name:literal, $ty:ty) => {{
        *$lib.get::<$ty>(concat!($name, "\0").as_bytes()).map_err(|e| {
            format!("Библиотека SDR не содержит функции {}: {e}", $name)
        })?
    }};
}

mod airspy;
mod hackrf;
mod rtlsdr;

// libhackrf has process-global init/exit state. Don't let a rescan tear down
// the library while the capture thread owns it.
static USB: Mutex<()> = Mutex::new(());
fn lock_usb() -> Result<MutexGuard<'static, ()>, String> {
    USB.try_lock()
        .map_err(|_| "Приёмник занят. Сначала остановите запись.".to_owned())
}

#[cfg(windows)]
fn load(dll: &Path) -> Result<Library, String> {
    if !dll.is_absolute() || !dll.is_file() {
        return Err(format!(
            "Укажите полный путь к установленной DLL приёмника: {}",
            dll.display()
        ));
    }
    let path = dll
        .canonicalize()
        .map_err(|e| format!("{}: {e}", dll.display()))?;
    // Restrict dependent DLLs (including libusb) to the supplied directory
    // and System32. Do not modify the process search path or consult CWD.
    const SEARCH_DLL_LOAD_DIR: u32 = 0x100;
    const SEARCH_SYSTEM32: u32 = 0x800;
    unsafe {
        libloading::os::windows::Library::load_with_flags(
            &path,
            SEARCH_DLL_LOAD_DIR | SEARCH_SYSTEM32,
        )
    }
    .map(Into::into)
    .map_err(|e| format!(
        "Не удалось загрузить {}. Проверьте разрядность DLL и наличие libusb-1.0.dll рядом с ней. {e}",
        dll.display()
    ))
}

#[cfg(not(windows))]
fn load(_: &Path) -> Result<Library, String> {
    Err("Для работы с SDR требуется Windows.".to_owned())
}

pub fn devices(driver: &str, dll: &Path) -> Result<Vec<String>, String> {
    let _exclusive = lock_usb()?;
    match driver {
        "hackrf" => hackrf::devices(&load(dll)?),
        "rtlsdr" => rtlsdr::devices(&load(dll)?),
        "airspy" => airspy::devices(&load(dll)?),
        _ => Err(format!("Неизвестный драйвер SDR: {driver}")),
    }
}

pub fn stream(
    config: &Config,
    stop: Arc<AtomicBool>,
    tx: SyncSender<Vec<u8>>,
) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    if config.bias && config.driver != "hackrf" {
        return Err("Питание антенны предусмотрено только для HackRF. Отключите Bias-T.".into());
    }
    if config.freq == 0 || config.rate == 0 {
        return Err("Частота и скорость приёма должны быть ненулевыми.".into());
    }
    let receive = match config.driver.as_str() {
        "hackrf" => hackrf::stream,
        "rtlsdr" => rtlsdr::stream,
        "airspy" => airspy::stream,
        other => return Err(format!("Неизвестный драйвер SDR: {other}")),
    };
    let _exclusive = lock_usb()?;
    let lib = load(&config.dll)?;
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    // The address passed to C stays fixed until RX has stopped and the device
    // is closed. Drivers only receive a shared pointer to this Sync type.
    let pipe = Box::new(Pipe::new(stop, tx));
    receive(&lib, config, &pipe)
}

fn check(code: c_int, operation: &str) -> Result<(), String> {
    if code == 0 {
        Ok(())
    } else {
        Err(format!("SDR: {operation}, код {code}."))
    }
}

fn missing(model: &str, index: u32) -> String {
    format!("{model} с индексом {index} не найден. Проверьте USB и обновите список устройств.")
}

fn opened(model: &str, code: c_int, dev: Dev) -> Result<(), String> {
    if code != 0 || dev.is_null() {
        return Err(format!(
            "Не удалось открыть {model} (код {code}). Закройте другие программы SDR и проверьте драйвер USB."
        ));
    }
    Ok(())
}

unsafe fn name(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    CStr::from_ptr(ptr).to_string_lossy().trim().to_owned()
}

struct Runtime(Init);
impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe {
            (self.0)();
        }
    }
}

/// Every exit path, including a failed configuration and unwinding, closes
/// the device. Successful start additionally requires stop before de-bias.
struct Device {
    dev: Dev,
    close: Status,
    stop_rx: Option<Status>,
    bias: Option<SetByte>,
}

impl Device {
    fn new(dev: Dev, close: Status) -> Self {
        Self {
            dev,
            close,
            stop_rx: None,
            bias: None,
        }
    }

    fn shutdown(&mut self) -> Result<(), String> {
        if self.dev.is_null() {
            return Ok(());
        }
        let dev = std::mem::replace(&mut self.dev, ptr::null_mut());
        let mut errors = Vec::new();
        unsafe {
            if let Some(stop) = self.stop_rx {
                if let Err(e) = check(stop(dev), "остановка приёма") {
                    errors.push(e);
                }
            }
            if let Some(bias) = self.bias {
                if let Err(e) = check(bias(dev, 0), "отключение питания антенны")
                {
                    errors.push(e);
                }
            }
            if let Err(e) = check((self.close)(dev), "закрытие устройства") {
                errors.push(e);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join(" "))
        }
    }

    fn finish(mut self, res: Result<(), String>) -> Result<(), String> {
        match (res, self.shutdown()) {
            (Err(a), Err(b)) => Err(format!("{a} {b}")),
            (r, s) => r.and(s),
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

const RUNNING: u8 = 0;
const DISCONNECTED: u8 = 1;
const QUEUE_FULL: u8 = 2;
const BAD_BUFFER: u8 = 3;
const LOST: u8 = 4;
const STALLED: u8 = 5;
const MAX_BYTES: usize = 32 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(25);

struct Pipe {
    stop: Arc<AtomicBool>,
    tx: SyncSender<Vec<u8>>,
    reason: AtomicU8,
    blocks: AtomicU64,
}

impl Pipe {
    fn new(stop: Arc<AtomicBool>, tx: SyncSender<Vec<u8>>) -> Self {
        Self {
            stop,
            tx,
            reason: AtomicU8::new(RUNNING),
            blocks: AtomicU64::new(0),
        }
    }

    fn context(&self) -> Dev {
        (self as *const Self).cast_mut().cast()
    }

    fn stopping(&self) -> bool {
        self.reason.load(Ordering::Acquire) != RUNNING || self.stop.load(Ordering::Acquire)
    }

    fn fail(&self, reason: u8) {
        let _ = self
            .reason
            .compare_exchange(RUNNING, reason, Ordering::AcqRel, Ordering::Relaxed);
    }

    // Never block a USB callback waiting for a slow disk or decoder.
    fn send(&self, samples: Vec<u8>) {
        match self.tx.try_send(samples) {
            Ok(()) => {
                self.blocks.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Full(_)) => self.fail(QUEUE_FULL),
            Err(TrySendError::Disconnected(_)) => self.fail(DISCONNECTED),
        }
    }

    fn result(&self) -> Result<(), String> {
        match self.reason.load(Ordering::Acquire) {
            RUNNING | DISCONNECTED => Ok(()),
            QUEUE_FULL => Err("Переполнение очереди SDR. Запись остановлена, так как обработка не успевает за приёмом.".into()),
            LOST => Err("Airspy сообщил о потере отсчётов. Уменьшите скорость приёма.".into()),
            STALLED => Err("Нет данных SDR в течение 5 секунд. Проверьте USB и питание приёмника.".into()),
            _ => Err("Неверный формат или размер блока I/Q от приёмника.".into()),
        }
    }

    fn monitor(&self, mut active: impl FnMut() -> bool) {
        let mut last = Instant::now();
        let mut prev = 0;
        while !self.stopping() && active() {
            thread::sleep(POLL);
            let blocks = self.blocks.load(Ordering::Relaxed);
            if prev != blocks {
                prev = blocks;
                last = Instant::now();
            } else if !self.stopping() && last.elapsed() > Duration::from_secs(5) {
                self.fail(STALLED);
            }
        }
    }

    fn wait(&self, dev: Dev, is_streaming: Status) -> Result<(), String> {
        let mut status = 1;
        self.monitor(|| {
            status = unsafe { is_streaming(dev) };
            status == 1
        });
        if self.stopping() {
            self.result()
        } else {
            Err(format!(
                "Приём прерван (код {status}). Проверьте USB и обновите список SDR."
            ))
        }
    }
}

// Keep unwinding inside the Rust ABI. The driver owns the memory until the
// callback returns. It must not be queued by reference.
unsafe fn callback(ctx: Dev, copy: impl FnOnce(&Pipe)) {
    if let Some(pipe) = ctx.cast::<Pipe>().as_ref() {
        if !pipe.stopping() && catch_unwind(AssertUnwindSafe(|| copy(pipe))).is_err() {
            pipe.fail(BAD_BUFFER);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn disconnect_is_reported_without_waiting_for_more_samples() {
        unsafe extern "C" fn unplugged(_: Dev) -> i32 {
            -1000
        }
        let (tx, _rx) = sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let pipe = Pipe::new(stop.clone(), tx);
        let error = pipe.wait(ptr::null_mut(), unplugged).unwrap_err();
        assert!(error.contains("USB") && error.contains("-1000"));
        stop.store(true, Ordering::Release);
        assert!(pipe.wait(ptr::null_mut(), unplugged).is_ok());
    }

    #[test]
    fn bounded_pipeline_reports_first_failure_without_blocking() {
        let (tx, rx) = sync_channel(1);
        let pipe = Pipe::new(Arc::new(AtomicBool::new(false)), tx);
        pipe.send(vec![1, 2]);
        pipe.send(vec![3, 4]);
        assert!(pipe.stopping());
        pipe.fail(LOST);
        assert_eq!(pipe.reason.load(Ordering::Acquire), QUEUE_FULL);
        assert!(pipe.result().is_err());
        assert_eq!(rx.try_recv().unwrap(), vec![1, 2]);
    }

    #[test]
    fn consumer_disconnect_is_a_normal_finish() {
        let (tx, rx) = sync_channel(1);
        let pipe = Pipe::new(Arc::new(AtomicBool::new(false)), tx);
        drop(rx);
        pipe.send(vec![1, 2]);
        assert!(pipe.stopping());
        assert_eq!(pipe.result(), Ok(()));
    }

    #[test]
    fn stop_debias_close_in_order_even_if_stop_failed() {
        unsafe extern "C" fn stop(d: Dev) -> i32 {
            (*d.cast::<Vec<u8>>()).push(1);
            -1
        }
        unsafe extern "C" fn bias(d: Dev, enabled: u8) -> i32 {
            (*d.cast::<Vec<u8>>()).push(enabled);
            0
        }
        unsafe extern "C" fn close(d: Dev) -> i32 {
            (*d.cast::<Vec<u8>>()).push(2);
            0
        }
        let mut calls = Vec::<u8>::new();
        let mut hardware = Device::new((&mut calls as *mut Vec<u8>).cast(), close);
        hardware.stop_rx = Some(stop);
        hardware.bias = Some(bias);
        assert!(hardware.finish(Ok(())).is_err());
        assert_eq!(calls, [1, 0, 2]);
    }

    #[test]
    fn startup_failure_still_disables_power_and_closes_the_handle() {
        unsafe extern "C" fn off(d: Dev, value: u8) -> i32 {
            (*d.cast::<Vec<u8>>()).push(value);
            -1
        }
        unsafe extern "C" fn close(d: Dev) -> i32 {
            (*d.cast::<Vec<u8>>()).push(2);
            0
        }
        let mut calls = Vec::<u8>::new();
        let mut device = Device::new((&mut calls as *mut Vec<u8>).cast(), close);
        device.bias = Some(off);
        let error = device.finish(Err("start failed".into())).unwrap_err();
        assert_eq!(calls, [0, 2]);
        assert!(error.contains("start failed") && error.contains("питания"));
    }

    #[test]
    fn cancellation_and_non_hackrf_bias_guard_precede_dll_loading() {
        let (tx, _) = sync_channel(1);
        let stop = Arc::new(AtomicBool::new(true));
        let config = Config {
            driver: "rtlsdr".into(),
            dll: PathBuf::new(),
            index: 0,
            freq: 1_624_000_000,
            rate: 2_400_000,
            bandwidth: 2_400_000,
            lna: 32,
            vga: 0,
            bias: true,
        };
        assert_eq!(stream(&config, stop.clone(), tx.clone()), Ok(()));
        stop.store(false, Ordering::Release);
        assert!(stream(&config, stop, tx).unwrap_err().contains("Bias-T"));
    }
}
