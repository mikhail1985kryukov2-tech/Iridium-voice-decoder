use super::*;

type Count = unsafe extern "C" fn() -> u32;
type SetInt = unsafe extern "C" fn(Dev, c_int) -> c_int;
type Read =
    unsafe extern "C" fn(Dev, unsafe extern "C" fn(*mut u8, u32, Dev), Dev, u32, u32) -> c_int;

pub(super) fn devices(lib: &Library) -> Result<Vec<String>, String> {
    unsafe {
        let count = api!(lib, "rtlsdr_get_device_count", Count);
        let model = api!(
            lib,
            "rtlsdr_get_device_name",
            unsafe extern "C" fn(u32) -> *const c_char
        );
        Ok((0..count().min(1024))
            .map(|i| format!("RTL-SDR #{i} · {}", name(model(i))))
            .collect())
    }
}

unsafe extern "C" fn rx(data: *mut u8, len: u32, ctx: Dev) {
    callback(ctx, |pipe| {
        if len == 0 {
            return;
        }
        if data.is_null() || len as usize > MAX_BYTES || !len.is_multiple_of(2) {
            pipe.fail(BAD_BUFFER);
            return;
        }
        // Offset binary I/Q to signed interleaved two's complement.
        let samples = slice::from_raw_parts(data, len as usize);
        pipe.send(samples.iter().map(|b| b ^ 0x80).collect());
    });
}

// librtlsdr explicitly permits rtlsdr_cancel_async from a second thread.
// Only this operation is exposed to the watcher thread. The scoped join
// precedes device close and unloading of the DLL.
struct Canceller(Dev, Status);
unsafe impl Sync for Canceller {}
impl Canceller {
    fn cancel(&self) {
        unsafe {
            (self.1)(self.0);
        }
    }
}

unsafe fn read_until_stopped(
    dev: Dev,
    pipe: &Pipe,
    read: Read,
    cancel: Status,
) -> Result<(), String> {
    let done = AtomicBool::new(false);
    let watcher = Canceller(dev, cancel);
    let rc = thread::scope(|scope| -> Result<i32, String> {
        let _watchdog = thread::Builder::new()
            .name("RTL-SDR stop".into())
            .spawn_scoped(scope, || {
                pipe.monitor(|| !done.load(Ordering::Acquire));
                // Retry if stop was requested just before the device entered
                // ASYNC_RUNNING. Once read returns, the driver has no callbacks.
                while !done.load(Ordering::Acquire) {
                    watcher.cancel();
                    thread::sleep(POLL);
                }
            })
            .map_err(|e| format!("Не удалось запустить контроль RTL-SDR: {e}"))?;
        let rc = read(dev, rx, pipe.context(), 0, 262144);
        done.store(true, Ordering::Release);
        Ok(rc)
    })?;
    if pipe.stopping() {
        return pipe.result();
    }
    Err(format!(
        "Поток RTL-SDR прерван (код {rc}). Проверьте USB и обновите список SDR."
    ))
}

pub(super) fn stream(lib: &Library, cfg: &Config, pipe: &Pipe) -> Result<(), String> {
    if !matches!(cfg.rate, 225_001..=300_000 | 900_001..=3_200_000) {
        return Err("RTL-SDR: неподдерживаемая скорость. Попробуйте 2,048 или 2,4 Мвыб/с.".into());
    }
    let hz = u32::try_from(cfg.freq).map_err(|_| "Частота вне диапазона RTL-SDR.")?;
    unsafe {
        let count = api!(lib, "rtlsdr_get_device_count", Count);
        let open = api!(
            lib,
            "rtlsdr_open",
            unsafe extern "C" fn(*mut Dev, u32) -> c_int
        );
        let close = api!(lib, "rtlsdr_close", Status);
        let reset = api!(lib, "rtlsdr_reset_buffer", Status);
        let rate = api!(lib, "rtlsdr_set_sample_rate", SetWord);
        let freq = api!(lib, "rtlsdr_set_center_freq", SetWord);
        let mode = api!(lib, "rtlsdr_set_tuner_gain_mode", SetInt);
        let gains = api!(
            lib,
            "rtlsdr_get_tuner_gains",
            unsafe extern "C" fn(Dev, *mut c_int) -> c_int
        );
        let gain = api!(lib, "rtlsdr_set_tuner_gain", SetInt);
        let read = api!(lib, "rtlsdr_read_async", Read);
        let cancel = api!(lib, "rtlsdr_cancel_async", Status);
        if cfg.index >= count() {
            return Err(missing("RTL-SDR", cfg.index));
        }
        let mut dev = ptr::null_mut();
        let rc = open(&mut dev, cfg.index);
        opened("RTL-SDR", rc, dev)?;
        let hardware = Device::new(dev, close);
        let res = (|| {
            check(rate(dev, cfg.rate), "скорость RTL-SDR")?;
            check(freq(dev, hz), "частота RTL-SDR")?;
            let n = gains(dev, ptr::null_mut());
            if !(1..=1024).contains(&n) {
                return Err("Драйвер RTL-SDR не вернул доступные значения усиления.".into());
            }
            // Legacy rtl-sdr does not accept a length on the second call.
            // Keep the full validated capacity and use only the reported entries.
            let mut values = [0; 1024];
            if gains(dev, values.as_mut_ptr()) != n {
                return Err("Ошибка считывания усиления RTL-SDR.".into());
            }
            let requested = i64::from(cfg.lna) * 10; // vendor API uses tenths of a dB
            let nearest = values[..n as usize]
                .iter()
                .min_by_key(|&&value| (i64::from(value) - requested).abs());
            let selected = nearest.ok_or("Нет допустимого усиления RTL-SDR.")?;
            check(mode(dev, 1), "ручное усиление RTL-SDR")?;
            check(gain(dev, *selected), "усиление RTL-SDR")?;
            check(reset(dev), "сброс буфера RTL-SDR")?;
            if pipe.stopping() {
                return pipe.result();
            }
            read_until_stopped(dev, pipe, read, cancel)
        })();
        hardware.finish(res)
    }
}

#[cfg(test)]
#[test]
fn converts_unsigned_rtl_samples_without_swapping_i_and_q() {
    let (tx, out) = std::sync::mpsc::sync_channel(1);
    let pipe = Pipe::new(Arc::new(AtomicBool::new(false)), tx);
    let mut bytes = [0_u8, 255, 128, 127];
    unsafe {
        rx(bytes.as_mut_ptr(), 4, pipe.context());
    }
    assert_eq!(out.try_recv().unwrap(), [128, 127, 0, 255]);
}

#[cfg(test)]
#[test]
fn cancellation_works_even_when_no_rtl_samples_arrive() {
    unsafe extern "C" fn cancel(dev: Dev) -> i32 {
        (*dev.cast::<AtomicBool>()).store(true, Ordering::Release);
        0
    }
    unsafe extern "C" fn blocked(
        dev: Dev,
        _: unsafe extern "C" fn(*mut u8, u32, Dev),
        _: Dev,
        _: u32,
        _: u32,
    ) -> i32 {
        for _ in 0..250 {
            if (*dev.cast::<AtomicBool>()).load(Ordering::Acquire) {
                return 0;
            }
            thread::sleep(Duration::from_millis(4));
        }
        -1
    }
    let (tx, _out) = std::sync::mpsc::sync_channel(1);
    let pipe = Pipe::new(Arc::new(AtomicBool::new(true)), tx);
    let mut cancelled = AtomicBool::new(false);
    let dev = (&mut cancelled as *mut AtomicBool).cast();
    assert!(unsafe { read_until_stopped(dev, &pipe, blocked, cancel) }.is_ok());
    assert!(cancelled.load(Ordering::Acquire));
}
