use super::*;

// Airspy R2/Mini libairspy, not the incompatible HF+ library.
const INT16_IQ: c_int = 2;
#[repr(C)]
struct Transfer {
    dev: Dev,
    ctx: Dev,
    data: *mut i16,
    samples: c_int,
    dropped: u64,
    sample_type: c_int,
}

type Start = unsafe extern "C" fn(Dev, unsafe extern "C" fn(*mut Transfer) -> c_int, Dev) -> c_int;

unsafe fn enumerate(lib: &Library) -> Result<(Runtime, Vec<u64>), String> {
    let init = api!(lib, "airspy_init", Init);
    let exit = api!(lib, "airspy_exit", Init);
    let list = api!(
        lib,
        "airspy_list_devices",
        unsafe extern "C" fn(*mut u64, c_int) -> c_int
    );
    check(init(), "инициализация Airspy")?;
    let runtime = Runtime(exit);
    let mut ids = vec![0; 128];
    let count = list(ids.as_mut_ptr(), ids.len() as c_int);
    if count < 0 {
        return Err(format!("Не удалось получить список Airspy (код {count})."));
    }
    ids.truncate(count as usize);
    Ok((runtime, ids))
}

pub(super) fn devices(lib: &Library) -> Result<Vec<String>, String> {
    let (_runtime, ids) = unsafe { enumerate(lib)? };
    Ok(ids
        .iter()
        .enumerate()
        .map(|(i, sn)| format!("Airspy #{i} · {sn:016X}"))
        .collect())
}

unsafe extern "C" fn rx(p: *mut Transfer) -> c_int {
    let Some(t) = p.as_ref() else { return -1 };
    callback(t.ctx, |pipe| {
        if t.dropped != 0 {
            pipe.fail(LOST);
            return;
        }
        if t.samples == 0 {
            return;
        }
        if t.sample_type != INT16_IQ
            || t.samples as usize > MAX_BYTES / 4
            || t.data.is_null()
            || !t.data.is_aligned()
        {
            pipe.fail(BAD_BUFFER);
            return;
        }
        // Each complex sample contains two signed 16-bit components.
        let iq = slice::from_raw_parts(t.data, t.samples as usize * 2);
        pipe.send(iq.iter().map(|v| (v >> 8) as u8).collect());
    });
    0
}

pub(super) fn stream(lib: &Library, cfg: &Config, pipe: &Pipe) -> Result<(), String> {
    let hz = u32::try_from(cfg.freq).map_err(|_| "Частота вне диапазона Airspy.")?;
    unsafe {
        let open = api!(
            lib,
            "airspy_open_sn",
            unsafe extern "C" fn(*mut Dev, u64) -> c_int
        );
        let close = api!(lib, "airspy_close", Status);
        let rates = api!(
            lib,
            "airspy_get_samplerates",
            unsafe extern "C" fn(Dev, *mut u32, u32) -> c_int
        );
        let rate = api!(lib, "airspy_set_samplerate", SetWord);
        let freq = api!(lib, "airspy_set_freq", SetWord);
        let set_format = api!(
            lib,
            "airspy_set_sample_type",
            unsafe extern "C" fn(Dev, c_int) -> c_int
        );
        let sensitivity = api!(lib, "airspy_set_sensitivity_gain", SetByte);
        let start = api!(lib, "airspy_start_rx", Start);
        let stop = api!(lib, "airspy_stop_rx", Status);
        let active = api!(lib, "airspy_is_streaming", Status);
        let (_runtime, ids) = enumerate(lib)?;
        let sn = ids
            .get(cfg.index as usize)
            .ok_or_else(|| missing("Airspy", cfg.index))?;
        let mut dev = ptr::null_mut();
        let rc = open(&mut dev, *sn);
        opened("Airspy", rc, dev)?;
        let mut hardware = Device::new(dev, close);
        let res = (|| {
            check(set_format(dev, INT16_IQ), "формат Airspy INT16 IQ")?;
            let mut n = 0;
            check(rates(dev, &mut n, 0), "число скоростей Airspy")?;
            if !(1..=512).contains(&n) {
                return Err("Драйвер Airspy не вернул доступные скорости.".into());
            }
            let mut available = vec![0; n as usize];
            check(
                rates(dev, available.as_mut_ptr(), n),
                "доступные скорости Airspy",
            )?;
            let idx = available
                .iter()
                .position(|v| *v == cfg.rate)
                .ok_or_else(|| format!("Допустимые скорости Airspy в выб/с: {available:?}."))?;
            check(rate(dev, idx as u32), "скорость Airspy")?;
            check(freq(dev, hz), "частота Airspy")?;
            let level = ((cfg.lna.min(40) * 21 + 20) / 40) as u8;
            check(sensitivity(dev, level), "чувствительность Airspy")?;
            if pipe.stopping() {
                return pipe.result();
            }
            check(start(dev, rx, pipe.context()), "запуск приёма Airspy")?;
            hardware.stop_rx = Some(stop);
            pipe.wait(dev, active)
        })();
        hardware.finish(res)
    }
}

#[cfg(test)]
#[test]
fn converts_signed_iq_and_stops_on_device_drop() {
    let (tx, out) = std::sync::mpsc::sync_channel(2);
    let pipe = Pipe::new(Arc::new(AtomicBool::new(false)), tx);
    let mut words = [i16::MIN, i16::MAX, 256, -256];
    let mut t = Transfer {
        dev: ptr::null_mut(),
        ctx: pipe.context(),
        data: words.as_mut_ptr(),
        samples: 2,
        dropped: 0,
        sample_type: INT16_IQ,
    };
    unsafe {
        rx(&mut t);
    }
    assert_eq!(out.try_recv().unwrap(), [128, 127, 1, 255]);
    t.dropped = 1;
    unsafe {
        rx(&mut t);
    }
    assert!(pipe.result().is_err() && out.try_recv().is_err());
}
