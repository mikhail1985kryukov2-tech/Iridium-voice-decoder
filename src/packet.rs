//! Decode the link-control word of a candidate downlink slot. The two
//! bits in each raw symbol are exchanged relative to the LCW wire notation.
use crate::{
    demod::Burst,
    voice::{self, Frame},
};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};
const UW: &[u8] = b"001100000011000011110011";
pub const MAGIC: &[u8; 8] = b"RDVOC1\r\n";
const RECORD: usize = 8 + 8 + 1 + 39;
// Version 1 layout stays byte for byte compatible. One recording can hold
// up to 56 MB of payloads, including timestamps and receiver metadata.
pub const MAX_RECORDS: usize = 1_000_000;
pub(super) fn valid_metadata(time: f64, hz: u64, confidence: u8) -> bool {
    (0.0..=86_400.0).contains(&time)
        && (1_615_000_000..=1_627_500_000).contains(&hz)
        && confidence <= 100
}
fn remainder(mut x: u32, polynomial: u32) -> u32 {
    while x >= 1 && x.leading_zeros() <= polynomial.leading_zeros() {
        x ^= polynomial << (polynomial.leading_zeros() - x.leading_zeros());
    }
    x
}
fn plausible(x: u32, n: u32, g: u32, two: bool) -> bool {
    let r = remainder(x, g);
    if r == 0 {
        return true;
    }
    for i in 0..n {
        let v = r ^ remainder(1 << i, g);
        if v == 0 {
            return true;
        }
        if two && (0..i).any(|j| remainder(1 << j, g) == v) {
            return true;
        }
    }
    false
}
fn slot(b: &Burst) -> Option<([u32; 3], &[u8])> {
    if !valid_metadata(b.time, b.hz, b.confidence) {
        return None;
    }
    let p = b.bits.as_bytes();
    if p.len() != 382 || !p.starts_with(UW) || !p.iter().all(|c| matches!(c, b'0' | b'1')) {
        return None;
    }
    let head = &p[24..70];
    // LCW has three codewords (7, 13 and 26 bits on air). Walk the
    // pair-interleaved columns in reverse order, then the end column.
    let mut cols = [0u32; 3];
    for n in 0..46usize {
        let k = match n {
            0..=19 => 39 - 4 * (n / 2) - n % 2,
            20..=39 => 40 - 4 * ((n - 20) / 2) - 3 * (n % 2),
            40 => 0,
            _ => 86 - n,
        };
        let idx = usize::from(n >= 7) + usize::from(n >= 20);
        cols[idx] = (cols[idx] << 1) | u32::from(head[k ^ 1] - b'0');
    }
    Some((cols, &p[70..]))
}

/// Require zero syndromes on all transmitted LCW bits. The omitted parity
/// bit in the middle word can take either value, with no received bit changed.
pub(super) fn strict_lcw(b: &Burst) -> Option<(u8, &[u8])> {
    let ([a, b, c], payload) = slot(b)?;
    if remainder(a, 29) != 0
        || remainder(c, 41) != 0
        || !(0..=1).any(|end| remainder((b << 1) | end, 465) == 0)
    {
        return None;
    }
    Some(((a >> 4) as u8, payload))
}

pub(super) fn raw_payload(b: &Burst, ft: u8) -> Option<&[u8]> {
    if !matches!(ft, 0 | 2) {
        return None;
    }
    let (cols, payload) = slot(b)?;
    // Only the requested traffic type is eligible. All three codewords must pass.
    let shifted = u32::from(ft) << 4;
    let expected = shifted | remainder(shifted, 29);
    if (cols[0] ^ expected).count_ones() > 1
        || !plausible(cols[2], 26, 41, false)
        || !(0..=1).any(|end| plausible(2 * cols[1] + end, 14, 465, true))
    {
        return None;
    }
    Some(payload)
}

pub(super) fn payload_octets(payload: &[u8]) -> [u8; 39] {
    let mut data = [0u8; 39];
    for (out, wire) in data.iter_mut().zip(payload.as_chunks::<8>().0.iter()) {
        for (i, pair) in wire.as_chunks::<2>().0.iter().enumerate() {
            *out |= (((pair[0] - b'0') << 1) | (pair[1] - b'0')) << (2 * i);
        }
    }
    data
}

pub fn parse(b: &Burst) -> Option<Frame> {
    let data = payload_octets(raw_payload(b, 0)?);
    if data.iter().all(|x| *x == data[0]) {
        return None;
    }
    voice::validate(&data)?;
    Some(Frame {
        time: b.time,
        hz: b.hz,
        confidence: b.confidence,
        data,
    })
}
pub fn write_frame(w: &mut impl Write, f: &Frame) -> std::io::Result<()> {
    if !valid_metadata(f.time, f.hz, f.confidence) || voice::validate(&f.data).is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Некорректный пакет RDV",
        ));
    }
    let mut row = [0u8; RECORD];
    row[0..8].copy_from_slice(&f.time.to_le_bytes());
    row[8..16].copy_from_slice(&f.hz.to_le_bytes());
    row[16] = f.confidence;
    row[17..].copy_from_slice(&f.data);
    w.write_all(&row)
}

pub fn stored_bytes(records: u64) -> u64 {
    MAGIC.len() as u64 + records * RECORD as u64
}
pub fn record_count(len: u64) -> Result<usize, String> {
    let n = len
        .checked_sub(MAGIC.len() as u64)
        .ok_or("Неполный заголовок RDV")?;
    if n % RECORD as u64 != 0 {
        return Err("Неполная запись в конце файла RDV".into());
    }
    if n / RECORD as u64 > MAX_RECORDS as u64 {
        return Err(format!(
            "Слишком большой файл RDV. Лимит — {MAX_RECORDS} пакетов."
        ));
    }
    Ok((n / RECORD as u64) as usize)
}

fn read_records(reader: &mut impl Read, len: u64) -> Result<Vec<Frame>, String> {
    let count = record_count(len)?;
    let mut magic = [0; 8];
    reader
        .read_exact(&mut magic)
        .map_err(|e| format!("Ошибка чтения заголовка RDV: {e}"))?;
    if &magic != MAGIC {
        return Err("Неизвестный формат файла RDV".into());
    }
    let mut frames = Vec::new();
    frames
        .try_reserve_exact(count)
        .map_err(|_| "Недостаточно памяти для пакетов RDV")?;
    for index in 0..count {
        let mut row = [0; RECORD];
        reader
            .read_exact(&mut row)
            .map_err(|e| format!("Ошибка чтения пакета {}: {e}", index + 1))?;
        let time = f64::from_le_bytes(row[0..8].try_into().unwrap());
        let hz = u64::from_le_bytes(row[8..16].try_into().unwrap());
        let data = row[17..].try_into().unwrap();
        if !valid_metadata(time, hz, row[16]) || voice::validate(&data).is_none() {
            return Err(format!("Повреждён пакет RDV № {}", index + 1));
        }
        frames.push(Frame {
            time,
            hz,
            confidence: row[16],
            data,
        });
    }
    if reader.read(&mut [0u8]).map_err(|e| e.to_string())? != 0 {
        return Err("Во время чтения файл RDV изменился. Завершите запись и повторите.".into());
    }
    Ok(frames)
}

pub fn read_frames(path: &Path) -> Result<Vec<Frame>, String> {
    let file = File::open(path).map_err(|e| format!("Не удалось открыть RDV: {e}"))?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("Выберите обычный файл RDV".into());
    }
    read_records(&mut std::io::BufReader::new(file), meta.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_header_and_record_size() {
        assert_eq!(MAGIC, b"RDVOC1\r\n");
        assert_eq!(record_count(8 + 56 * 30).unwrap(), 30);
        assert!(read_records(&mut &MAGIC[..], 8).unwrap().is_empty());
    }
    #[test]
    fn rejects_bad_headers_and_truncation() {
        assert!(record_count(7).is_err());
        assert!(record_count(8 + 55).is_err());
        assert!(read_records(&mut &b"wrong!!!"[..], 8).is_err());
        assert!(read_records(&mut &MAGIC[..], 64).is_err());
        assert!(read_records(&mut &b"RDVOC1\r\n!"[..], 8).is_err());
    }
    #[test]
    fn size_limit_precedes_allocations() {
        let max = 8 + RECORD as u64 * MAX_RECORDS as u64;
        assert_eq!(record_count(max).unwrap(), MAX_RECORDS);
        assert!(record_count(max + RECORD as u64).is_err());
        assert!(record_count(u64::MAX).is_err());
    }
    #[test]
    fn checks_metadata() {
        assert!(valid_metadata(0., 1_624_000_000, 100));
        assert!(!valid_metadata(f64::NAN, 1_624_000_000, 100));
        assert!(!valid_metadata(f64::INFINITY, 1_624_000_000, 100));
        assert!(!valid_metadata(-0.1, 1_624_000_000, 100));
        assert!(!valid_metadata(1.0, 0, 100));
        assert!(!valid_metadata(1.0, 1_624_000_000, 101));
    }
}
