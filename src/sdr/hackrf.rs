use super::*;

#[repr(C)]
struct List {
    serials: *mut *mut c_char,
    board_ids: *mut c_int,
    usb_indices: *mut c_int,
    count: c_int,
    usb_devices: *mut Dev,
    usb_count: c_int,
}

#[repr(C)]
struct Transfer {
    device: Dev,
    data: *mut u8,
    size: c_int,
    valid: c_int,
    rx: Dev,
    tx: Dev,
}

type Start = unsafe extern "C" fn(Dev, unsafe extern "C" fn(*mut Transfer) -> c_int, Dev) -> c_int;
type Free = unsafe extern "C" fn(*mut List);
struct Enumeration(*mut List, Free);
impl Drop for Enumeration {
    fn drop(&mut self) {
        unsafe {
            (self.1)(self.0);
        }
    }
}

unsafe fn enumerate(lib: &Library) -> Result<(Runtime, Enumeration), String> {
    let init = api!(lib, "hackrf_init", Init);
    let exit = api!(lib, "hackrf_exit", Init);
    let list = api!(
        lib,
        "hackrf_device_list",
        unsafe extern "C" fn() -> *mut List
    );
    let free = api!(lib, "hackrf_device_list_free", Free);
    check(init(), "инициализация HackRF")?;
    let runtime = Runtime(exit);
    let raw = list();
    if raw.is_null() {
        return Err("Не удалось получить список HackRF.".into());
    }
    let list = Enumeration(raw, free);
    if !(0..=1024).contains(&(*raw).count) {
        return Err("Библиотека HackRF вернула неверное число устройств.".into());
    }
    Ok((runtime, list))
}

pub(super) fn devices(lib: &Library) -> Result<Vec<String>, String> {
    unsafe {
        let (_runtime, list) = enumerate(lib)?;
        let raw = &*list.0;
        Ok((0..raw.count as usize)
            .map(|i| {
                let sn = if raw.serials.is_null() {
                    String::new()
                } else {
                    name(*raw.serials.add(i))
                };
                if sn.is_empty() {
                    format!("HackRF #{i}")
                } else {
                    format!("HackRF #{i} · {}", sn.trim_start_matches('0'))
                }
            })
            .collect())
    }
}

unsafe extern "C" fn rx(p: *mut Transfer) -> c_int {
    let Some(t) = p.as_ref() else { return -1 };
    callback(t.rx, |pipe| {
        if t.valid == 0 {
            return;
        }
        if t.data.is_null() || t.valid > t.size || t.valid as usize > MAX_BYTES || t.valid % 2 != 0
        {
            pipe.fail(BAD_BUFFER);
            return;
        }
        pipe.send(slice::from_raw_parts(t.data, t.valid as usize).to_vec());
    });
    // The controller calls stop_rx. Never call back into libhackrf here.
    0
}

pub(super) fn stream(lib: &Library, cfg: &Config, pipe: &Pipe) -> Result<(), String> {
    if !(2_000_000..=20_000_000).contains(&cfg.rate) {
        return Err("Для HackRF выберите скорость от 2 до 20 Мвыб/с.".into());
    }
    if cfg.lna > 40 || !cfg.lna.is_multiple_of(8) || cfg.vga > 62 || !cfg.vga.is_multiple_of(2) {
        return Err("HackRF: LNA 0–40 дБ с шагом 8, VGA 0–62 дБ с шагом 2.".into());
    }
    unsafe {
        let open = api!(
            lib,
            "hackrf_device_list_open",
            unsafe extern "C" fn(*mut List, c_int, *mut Dev) -> c_int
        );
        let close = api!(lib, "hackrf_close", Status);
        let rate = api!(
            lib,
            "hackrf_set_sample_rate",
            unsafe extern "C" fn(Dev, f64) -> c_int
        );
        let bw = api!(lib, "hackrf_set_baseband_filter_bandwidth", SetWord);

        let freq = api!(
            lib,
            "hackrf_set_freq",
            unsafe extern "C" fn(Dev, u64) -> c_int
        );
        let amp = api!(lib, "hackrf_set_amp_enable", SetByte);
        let lna = api!(lib, "hackrf_set_lna_gain", SetWord);
        let vga = api!(lib, "hackrf_set_vga_gain", SetWord);
        let antenna = api!(lib, "hackrf_set_antenna_enable", SetByte);
        let start = api!(lib, "hackrf_start_rx", Start);
        let stop = api!(lib, "hackrf_stop_rx", Status);
        let active = api!(lib, "hackrf_is_streaming", Status);
        let (_runtime, list) = enumerate(lib)?;
        if cfg.index >= (*list.0).count as u32 {
            return Err(missing("HackRF", cfg.index));
        }
        let mut dev = ptr::null_mut();
        let rc = open(list.0, cfg.index as c_int, &mut dev);
        opened("HackRF", rc, dev)?;
        let mut hardware = Device::new(dev, close);
        hardware.bias = Some(antenna);
        let res = (|| {
            // A previous process may have exited without switching the
            // antenna supply off. Establish a known, unpowered state first.
            check(
                antenna(dev, 0),
                "отключение питания антенны перед настройкой HackRF",
            )?;
            if pipe.stopping() {
                return pipe.result();
            }
            check(amp(dev, 0), "отключение усилителя RF")?;
            check(rate(dev, cfg.rate as f64), "скорость HackRF")?;
            check(bw(dev, cfg.bandwidth), "фильтр HackRF")?;
            check(lna(dev, cfg.lna), "усиление LNA")?;
            check(vga(dev, cfg.vga), "усиление VGA")?;
            check(freq(dev, cfg.freq), "частота HackRF")?;
            if pipe.stopping() {
                return pipe.result();
            }
            if cfg.bias {
                check(antenna(dev, 1), "включение питания антенны HackRF")?;
                if pipe.stopping() {
                    return pipe.result();
                }
            }
            check(start(dev, rx, pipe.context()), "запуск приёма HackRF")?;
            hardware.stop_rx = Some(stop);
            pipe.wait(dev, active)
        })();
        hardware.finish(res)
    }
}

#[cfg(test)]
#[test]
fn callback_respects_valid_length_and_rejects_partial_pairs() {
    let (tx, out) = std::sync::mpsc::sync_channel(2);
    let pipe = Pipe::new(Arc::new(AtomicBool::new(false)), tx);
    let mut bytes = [0x80_u8, 0x7f, 9, 10];
    let mut transfer = Transfer {
        device: ptr::null_mut(),
        data: bytes.as_mut_ptr(),
        size: 4,
        valid: 2,
        rx: pipe.context(),
        tx: ptr::null_mut(),
    };
    unsafe {
        rx(&mut transfer);
    }
    bytes.fill(0);
    assert_eq!(out.try_recv().unwrap(), [0x80, 0x7f]);
    transfer.valid = 3;
    unsafe {
        rx(&mut transfer);
    }
    assert!(pipe.result().is_err() && out.try_recv().is_err());
}
