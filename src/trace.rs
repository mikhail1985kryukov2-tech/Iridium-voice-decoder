//! Classic microsecond PCAP with LINKTYPE_WIRESHARK_UPPER_PDU (252).
//! The default record contains selected observation metadata. The separate
//! SMS path accepts only verified, intact CP-DATA from the caller.
use serde::Serialize;
mod replay;
mod xng;
#[cfg(test)]
pub use replay::read_sbd;
pub use replay::{read_pcap, Record};
use serde_json::Value;
use std::{
    fs::File,
    io::{self, BufWriter, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
pub use xng::is_xng;

const LIMIT: usize = 64 * 1024 * 1024;
const SNAPLEN: usize = 65_535;
const HEADER: [u8; 24] = [
    0xd4, 0xc3, 0xb2, 0xa1, 2, 0, 4, 0, // little endian, PCAP 2.4
    0, 0, 0, 0, 0, 0, 0, 0, // reserved
    0xff, 0xff, 0, 0, 252, 0, 0, 0, // snaplen, link type
];

pub struct Trace {
    output: BufWriter<File>,
    epoch_us: u64,
    used: usize,
    record: Vec<u8>,
}

impl Trace {
    pub fn new(dir: &Path) -> io::Result<Self> {
        let start = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let epoch_us = u64::try_from(start.as_micros()).map_err(io::Error::other)?;
        let mut file = File::create_new(dir.join("bursts.pcap"))?;
        file.write_all(&HEADER)?;
        Ok(Self {
            output: BufWriter::with_capacity(32 * 1024, file),
            epoch_us,
            used: HEADER.len(),
            record: Vec::with_capacity(512),
        })
    }

    pub fn record(&mut self, time: f64, hz: u64, class: &str, detail: Value) -> io::Result<()> {
        encode(&mut self.record, self.epoch_us, time, hz, class, detail)?;
        self.write_record()
    }

    /// The SMS parser must verify plain SMS-DELIVER and preserve both addresses
    /// before calling this method. Do not include an IDA or radio header.
    pub fn sms(&mut self, time: f64, hz: u64, cp: &[u8]) -> io::Result<()> {
        // Guard against accidental submission of non-CP or truncated data.
        if cp.len() < 21
            || cp[0] & 15 != 9
            || cp[1] != 1
            || usize::from(cp[2]) + 3 != cp.len()
            || cp[3] != 1
        {
            return Err(invalid("Некорректный блок SMS CP-DATA"));
        }
        begin(
            &mut self.record,
            self.epoch_us,
            time,
            hz,
            "SMS-DELIVER",
            "gsm_a_dtap",
        )?;
        self.record.extend_from_slice(cp);
        finish(&mut self.record)?;
        self.write_record()
    }

    fn write_record(&mut self) -> io::Result<()> {
        // Never start a record that cannot fit. Leave the existing PCAP readable.
        if self.record.len() > LIMIT - self.used {
            self.flush()?;
            return Err(io::Error::other("Достигнут лимит bursts.pcap в 64 МиБ"));
        }
        self.output.write_all(&self.record)?;
        self.used += self.record.len();
        Ok(())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

#[derive(Serialize)]
struct Metadata<'a> {
    #[serde(rename = "type")]
    class: &'a str,
    frequency_hz: u64,
    offset_us: u64,
    details: Value,
}

// Upper PDU tags use network byte order, independently of PCAP endianness.
// String lengths include zero padding to a multiple of four bytes.
fn tag(buf: &mut Vec<u8>, id: u16, text: &str) {
    let aligned = text.len().next_multiple_of(4);
    buf.extend_from_slice(&id.to_be_bytes());
    buf.extend_from_slice(&(aligned as u16).to_be_bytes());
    buf.extend_from_slice(text.as_bytes());
    buf.resize(buf.len() + aligned - text.len(), 0);
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}

fn begin(
    buf: &mut Vec<u8>,
    epoch_us: u64,
    time: f64,
    hz: u64,
    class: &str,
    protocol: &str,
) -> io::Result<u64> {
    if !(0.0..=u32::MAX as f64).contains(&time) {
        return Err(invalid("Некорректное смещение времени PCAP"));
    }
    if class.trim().is_empty() || class.len() > 128 || class.chars().any(char::is_control) {
        return Err(invalid("Некорректные метаданные PCAP"));
    }
    let offset_us = (time * 1_000_000.).round() as u64;
    let stamp = epoch_us
        .checked_add(offset_us)
        .ok_or_else(|| invalid("Переполнение времени PCAP"))?;
    let sec = u32::try_from(stamp / 1_000_000).map_err(|_| invalid("Время вне диапазона PCAP"))?;
    let usec = (stamp % 1_000_000) as u32;

    buf.clear();
    buf.extend_from_slice(&sec.to_le_bytes());
    buf.extend_from_slice(&usec.to_le_bytes());
    buf.resize(16, 0);
    tag(buf, 12, protocol);
    tag(buf, 33, "IVD");
    tag(
        buf,
        36,
        &format!("{class}  {}.{:06} MHz", hz / 1_000_000, hz % 1_000_000),
    );
    buf.extend_from_slice(&[0; 4]);
    Ok(offset_us)
}

fn encode(
    buf: &mut Vec<u8>,
    epoch_us: u64,
    time: f64,
    hz: u64,
    class: &str,
    detail: Value,
) -> io::Result<()> {
    if !detail.is_object() {
        return Err(invalid("Ожидался объект метаданных PCAP"));
    }
    let offset_us = begin(buf, epoch_us, time, hz, class, "json")?;
    serde_json::to_writer(
        &mut *buf,
        &Metadata {
            class,
            frequency_hz: hz,
            offset_us,
            details: detail,
        },
    )
    .map_err(io::Error::other)?;
    finish(buf)
}

fn finish(buf: &mut [u8]) -> io::Result<()> {
    let len = buf.len() - 16;
    if len > SNAPLEN {
        return Err(invalid("Слишком большая запись PCAP"));
    }
    let len = (len as u32).to_le_bytes();
    buf[8..12].copy_from_slice(&len);
    buf[12..16].copy_from_slice(&len);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pcap_and_upper_pdu_layout() {
        assert_eq!(&HEADER[16..], &[255, 255, 0, 0, 252, 0, 0, 0]);
        let mut v = Vec::new();
        encode(&mut v, 999_999, 0.000002, 1_624_100_000, "Метка", json!({})).unwrap();
        let size = (v.len() - 16) as u32;
        for (at, expected) in [(0, 1), (4, 1), (8, size), (12, size)] {
            assert_eq!(v[at..at + 4], expected.to_le_bytes());
        }
        assert_eq!(&v[16..32], b"\0\x0c\0\x04json\0\x21\0\x04IVD\0");
        assert_eq!(&v[32..34], &[0, 36]);
        let n = u16::from_be_bytes([v[34], v[35]]) as usize;
        assert_eq!(n % 4, 0);
        let info = std::str::from_utf8(&v[36..36 + n]).unwrap();
        assert_eq!(info.trim_end_matches('\0'), "Метка  1624.100000 MHz");
        assert_eq!(&v[36 + n..40 + n], &[0; 4]);
        let metadata: Value = serde_json::from_slice(&v[40 + n..]).unwrap();
        assert_eq!(
            metadata,
            json!({
                "type": "Метка", "frequency_hz": 1_624_100_000_u64, "offset_us": 2, "details": {}
            })
        );
    }

    #[test]
    fn dtap_name_is_padded_in_bytes() {
        let mut v = Vec::new();
        tag(&mut v, 12, "gsm_a_dtap");
        assert_eq!(v.as_slice(), b"\0\x0c\0\x0cgsm_a_dtap\0\0");
    }

    #[test]
    fn rejects_invalid_timestamps_and_records() {
        let mut v = Vec::new();
        for t in [f64::NAN, -1.0, f64::INFINITY, u32::MAX as f64] {
            assert!(encode(&mut v, 1_000_000, t, 1, "IBC", json!({})).is_err());
        }
        assert!(encode(&mut v, 0, 0., 1, "IBC", Value::Null).is_err());
        assert!(encode(&mut v, 0, 0., 1, "IBC\0", json!({})).is_err());
        assert!(encode(&mut v, 0, 0., 1, "IBC", json!({"x": "x".repeat(SNAPLEN)})).is_err());
    }
}
