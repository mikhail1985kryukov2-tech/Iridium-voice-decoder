//! Import decoded XNG events, never treating a stored flag as a fresh CRC check.
use super::{invalid, Record, LIMIT};
use crate::{
    demod::Burst,
    terminal::{Position, Raw},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub fn is_xng(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        ["json", "jsonl", "ndjson"]
            .iter()
            .any(|x| ext.eq_ignore_ascii_case(x))
    })
}

// UTC timestamp as emitted by XNG, with up to nine fractional digits.
// Only differences matter. Include the calendar date for midnight rollovers.
fn utc_us(s: &str) -> Option<u64> {
    let v = s.strip_suffix('Z')?;
    if !v.is_ascii() || !(19..=29).contains(&v.len()) {
        return None;
    }
    let n = |range: std::ops::Range<usize>| -> Option<u64> {
        let part = &v[range];
        if !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    if &v[4..5] != "-"
        || &v[7..8] != "-"
        || &v[10..11] != "T"
        || &v[13..14] != ":"
        || &v[16..17] != ":"
    {
        return None;
    }
    let (year, month, day, h, m, s) = (
        n(0..4)?,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
        n(17..19)?,
    );
    if year < 1 || !(1..=12).contains(&month) || h >= 24 || m >= 60 || s >= 60 {
        return None;
    }
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = [
        31,
        28 + u64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let i = month as usize - 1;
    if !(1..=days[i]).contains(&day) {
        return None;
    }
    let y = year - 1;
    let d = 365 * y + y / 4 - y / 100 + y / 400 + days[..i].iter().sum::<u64>() + day;
    let frac = if v.len() == 19 {
        0
    } else {
        if &v[19..20] != "." {
            return None;
        }
        n(20..v.len())? * 10u64.pow(29 - v.len() as u32) / 1000
    };
    Some((((d * 24 + h) * 60 + m) * 60 + s) * 1_000_000 + frac)
}

fn observation(v: &Value) -> Option<(u64, u64, Position)> {
    let body = &v["body"];
    let details = &body["details"];
    if v["mode"] != "iridium"
        || body["type"] != "iridium"
        || body["kind"] != "mt-position"
        || details["type"] != "mt-position"
        || v["decode"]["crc_ok"] != true
    {
        return None;
    }
    let hz = v["frequency_hz"].as_u64()?;
    if !crate::packet::valid_metadata(0., hz, 0) {
        return None;
    }
    let raw = Raw::deserialize(details).ok()?;
    Some((utc_us(v["timestamp"].as_str()?)?, hz, raw.position()?))
}

pub(super) fn read(
    path: &Path,
    stop: &AtomicBool,
    mut receive: impl FnMut(&Burst, Record),
) -> io::Result<(u64, u64)> {
    let mut buf = Vec::new();
    File::open(path)?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut buf)?;
    if buf.len() > LIMIT {
        return Err(invalid("Файл XNG больше 64 МиБ"));
    }
    let buf = buf.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&buf);
    let mut rows = Vec::new();
    let mut parse = |line: &[u8]| -> io::Result<()> {
        if stop.load(Ordering::Acquire) {
            return Err(io::Error::other("Импорт XNG остановлен"));
        }
        if line.len() > 1024 * 1024 {
            return Err(invalid("Запись XNG больше 1 МиБ. Используйте JSONL."));
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            return Ok(());
        }
        let v: Value = serde_json::from_slice(line).map_err(|_| {
            invalid("Ошибка JSON. Нужен объект XNG или JSONL с одной записью на строку.")
        })?;
        if let Some(obs) = observation(&v) {
            rows.push(obs);
        }
        Ok(())
    };
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        parse(buf)?;
    } else {
        for line in buf.split(|&v| v == b'\n') {
            parse(line)?;
        }
    }
    rows.sort_by_key(|r| r.0);
    let Some(&(start, _, _)) = rows.first() else {
        return Err(invalid(
            "В XNG нет подходящих mt-position с CRC OK, временем UTC и исходными XYZ.",
        ));
    };
    let ms = (rows.last().unwrap().0 - start) / 1000;
    let count = rows.len() as u64;
    for (us, hz, pos) in rows {
        let burst = Burst {
            time: (us - start) as f64 / 1e6,
            hz,
            confidence: 0,
            bits: String::new(),
        };
        receive(&burst, Record::Ida(pos, "XNG"));
    }
    Ok((count, ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timestamps_roll_over_utc_months() {
        let a = utc_us("2024-02-29T23:59:59.999111999Z").unwrap();
        assert_eq!(utc_us("2024-03-01T00:00:00.1Z"), Some(a + 100889));
        for v in [
            "2025-02-29T23:59:59Z",
            "2024-01-01T24:00:00Z",
            "2024-01-01T00:00:00.Z",
            "2019-08-03T00:00:00.0000000000Z",
        ] {
            assert_eq!(utc_us(v), None);
        }
    }

    #[test]
    fn only_validated_terminal_events_with_original_integers() {
        let v = serde_json::json!({"mode":"iridium","decode":{"crc_ok":true},"frequency_hz":1622000000,
            "timestamp":"2024-01-02T03:04:05Z","body":{"kind":"mt-position","type":"iridium",
            "details":{"type":"mt-position","msg_type":"0605","x":800,"y":-800,"z":1120,"lat":1,"lon":2}}});
        assert_eq!(observation(&v).unwrap().2.lon, -45.);
        for (path, bad) in [
            ("/body/kind", "ida"),
            ("/body/details/msg_type", "063a"),
            ("/mode", "other"),
        ] {
            let mut r = v.clone();
            *r.pointer_mut(path).unwrap() = Value::from(bad);
            assert!(observation(&r).is_none());
        }
        for path in [
            "/decode/crc_ok",
            "/frequency_hz",
            "/body/details/x",
            "/timestamp",
        ] {
            let mut r = v.clone();
            *r.pointer_mut(path).unwrap() = Value::Null;
            assert!(observation(&r).is_none());
        }
    }
}
