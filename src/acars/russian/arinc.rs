//! ARINC 622 envelopes. The ADS-C tag namespace depends on direction.
//! Only interpret a ground request after validating its inner CRC.

pub(super) fn explain(s: &str, uplink: bool) -> Option<String> {
    let raw = s.trim().trim_start_matches('/');
    let raw = crate::acars::assembly::h1_header(raw)
        .and_then(|p| raw.strip_prefix(p))
        .unwrap_or(raw)
        .trim_start()
        .trim_start_matches('/');
    let (station, data) = raw.split_once('.')?;
    if !matches!(station.len(), 4 | 7) || !station.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let (imi, rest) = data.split_at_checked(3)?;
    let kind = match imi {
        "ADS" => "ADS-C · автоматическое зависимое наблюдение по контракту",
        "AT1" => "CPDLC · обмен данными между диспетчером и экипажем",
        _ => return None,
    };
    let payload = rest.get(7..)?;
    if payload.len() < 4
        || !payload.len().is_multiple_of(2)
        || !payload.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let mut line = format!("{kind}.\nНаземный адрес {station} · ARINC 622 · {imi}.");
    // CRC covers the IMI and the seven address bytes as transmitted,
    // followed by the binary bytes including the two trailing check octets.
    let header = data.get(..10)?;
    if !header.is_ascii() {
        return None;
    }
    let mut bytes = Vec::with_capacity(payload.len() / 2);
    for chunk in payload.as_bytes().as_chunks::<2>().0 {
        bytes.push(u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?);
    }
    let initial = crate::checksum::ccitt(header.as_bytes(), 0xffff);
    if crate::checksum::ccitt(&bytes, initial) != 0x1d0f {
        line.push_str("\nВнутренняя CRC не подтверждена. Двоичные поля не разобраны.");
        return Some(line);
    }
    line.push_str(" Внутренняя CRC верна.\n");
    bytes.truncate(bytes.len() - 2);
    if let Some(decoded) = (uplink && imi == "ADS").then(|| request(&bytes)).flatten() {
        line.push_str(&decoded);
    } else {
        line.push_str("Распознан заголовок. Внутренние двоичные поля не разобраны.");
    }
    Some(line)
}

// The decoder accepts only understood, complete group sequences. Unknown
// lengths or invalid values must not turn a suffix into a second request.
fn request(bytes: &[u8]) -> Option<String> {
    let (&tag, rest) = bytes.split_first()?;
    match (tag, rest) {
        (1, []) => return Some("Запрос на отмену всех контрактов и завершение соединения.".into()),
        (2, [id]) => return Some(format!("Запрос на отмену контракта № {id}.")),
        (6, []) => return Some("Запрос на отмену аварийного режима.".into()),
        _ => {}
    }
    let kind = match tag {
        7 => "периодические отчёты",
        8 => "отчёты по событиям",
        9 => "периодические отчёты в аварийном режиме",
        _ => return None,
    };
    let (&id, mut data) = rest.split_first()?;
    let mut lines = vec![format!(
        "Наземная станция запрашивает {kind} · контракт № {id}."
    )];
    let mut seen = [false; 22];
    while let Some((&group, rest)) = data.split_first() {
        let used = seen.get_mut(usize::from(group))?;
        if *used {
            return None;
        }
        *used = true;
        data = rest;
        if group == 20 {
            lines.push("Событие — смена путевой точки.".into());
            continue;
        }
        let (&value, tail) = data.split_first()?;
        data = tail;
        if group == 11 {
            let scale = match value >> 6 {
                1 => 1,
                2 => 8,
                3 => 64,
                _ => return None,
            };
            let seconds = scale * (u16::from(value & 63) + 1);
            lines.push(format!("Запрошенный интервал — {seconds} с."));
            continue;
        }
        let name = match group {
            12 => "Идентификатор рейса",
            13 => "Прогнозируемый маршрут",
            14 => "Данные о движении относительно земли",
            15 => "Данные о движении относительно воздуха",
            16 => "Метеоданные",
            17 => "Идентификатор воздушного судна",
            21 => "Планируемое движение",
            _ => return None,
        };
        let mut line = match value {
            0 => format!("{name} · параметр периодичности 0"),
            1 => format!("{name} · в каждом отчёте"),
            _ => format!("{name} · в каждом {value}-м отчёте"),
        };
        if group == 21 {
            let (&minutes, tail) = data.split_first()?;
            data = tail;
            line.push_str(&format!(" · прогноз на {minutes} мин"));
        }
        lines.push(line);
    }
    if lines.len() == 1 {
        return None;
    }
    Some(lines.join("\n"))
}
