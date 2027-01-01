//! Replay only the downlink transport PDUs explicitly saved by IVD.
//! A previously stored CRC status is provenance, not a new radio CRC check.
use super::{invalid, HEADER, LIMIT, SNAPLEN};
use crate::demod::Burst;
use serde::Deserialize;
use std::{
    fs::File,
    io::{self, BufReader, Read},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Deserialize)]
struct Packet {
    frequency_hz: u64,
    offset_us: u64,
    details: Details,
}
#[derive(Deserialize)]
struct Details {
    status: String,
    ida: Option<Ida>,
    sbd_pdu: Option<String>,
    iip: Option<Legacy>,
    system_bits: Option<String>,
}
#[derive(Deserialize)]
struct Legacy {
    #[serde(rename = "type")]
    kind: u8,
    seq: u8,
    ack: u8,
    header_sum: u8,
    crc24: String,
    len: Option<u8>,
    padding_zero: Option<bool>,
    payload: Option<String>,
}
impl Legacy {
    fn restore(&self) -> Option<[u8; 39]> {
        let n = self.len? as usize;
        let payload = self.payload.as_deref()?;
        if self.kind != 4
            || n > 31
            || self.padding_zero != Some(true)
            || payload.len() != 2 * n
            || self.crc24.len() != 6
            || !payload.is_ascii()
            || !self.crc24.is_ascii()
        {
            return None;
        }
        let mut bytes = [0u8; 39];
        bytes[..5].copy_from_slice(&[4, self.seq, self.ack, self.header_sum, n as u8]);
        for (src, out) in [(payload, 5), (&self.crc24, 36)] {
            for k in 0..src.len() / 2 {
                let s = &src[2 * k..2 * k + 2];
                if !s.bytes().all(|c| c.is_ascii_hexdigit()) {
                    return None;
                }
                bytes[out + k] = u8::from_str_radix(s, 16).ok()?;
            }
        }
        crate::traffic::valid_iip(&bytes).then_some(bytes)
    }
}
pub enum Record {
    Sbd(Vec<u8>),
    Network([u8; 39], u64),
    Ppp(crate::ppp::Frame, u64),
    System(String),
    Ida(crate::terminal::Position, &'static str),
    Fragment(String),
}
#[derive(Deserialize)]
struct Ida {
    crc_ok: bool,
    more: bool,
    service: Option<String>,
    rr_type: Option<u8>,
    seq: Option<u8>,
    bytes: Option<u8>,
    position: Option<crate::terminal::Raw>,
}

impl Ida {
    fn record(self) -> io::Result<Option<Record>> {
        let (Some(seq @ 0..=7), Some(bytes @ 1..=20)) = (self.seq, self.bytes) else {
            return Ok(None);
        };
        if !self.crc_ok {
            return Ok(None);
        }
        let service = self.service.as_deref().unwrap_or_default();
        if let Some(raw) = self.position {
            use crate::terminal::Kind;
            if self.more
                || (raw.msg_type == Kind::Rr && self.rr_type.is_some_and(|t| t != 5))
                || !matches!(
                    (raw.msg_type, service),
                    (Kind::Rr, "RR") | (Kind::Sbd, "SBD-ACCESS")
                )
            {
                return Err(invalid("Некорректная запись координат IDA"));
            }
            let pos = raw
                .position()
                .ok_or_else(|| invalid("Недопустимый вектор XYZ в PCAP"))?;
            return Ok(Some(Record::Ida(pos, "PCAP")));
        }
        let name = match service {
            "RR" => self
                .rr_type
                .and_then(crate::sms::rr_caption)
                .unwrap_or("RR · Управление радиоканалом"),
            "SBD-ACCESS" => "7605 · Доступ SBD",
            "SBD-HEADER" => "Заголовок SBD",
            "CC" => "CC · Управление вызовом",
            "MM" => "MM · Регистрация в сети",
            "CP" | "CP-DATA" | "CP-CONT" => "Сигнализация SMS",
            "CONT" => "Продолжение",
            _ => "Кадр данных",
        };
        let tail = if self.more {
            " · ожидается продолжение"
        } else {
            ""
        };
        Ok(Some(Record::Fragment(format!(
            "PCAP · {name} · CRC OK по записи · seq {seq} · {bytes} Б{tail}"
        ))))
    }
}

fn json_body(mut buf: &[u8]) -> io::Result<Option<&[u8]>> {
    let mut json = false;
    let mut ivd = false;
    while let [h, l, a, b, rest @ ..] = buf {
        let kind = u16::from_be_bytes([*h, *l]);
        let len = usize::from(u16::from_be_bytes([*a, *b]));
        let (tag, tail) = rest
            .split_at_checked(len)
            .ok_or_else(|| invalid("Повреждён заголовок Upper PDU"))?;
        match kind {
            0 if len == 0 => return Ok((ivd && json).then_some(tail)),
            12 => json = tag == b"json",
            33 => ivd = tag == b"IVD\0",
            _ => {}
        }
        buf = tail;
    }
    Err(invalid("Неполный заголовок Upper PDU"))
}

fn pdu(text: &str) -> io::Result<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !(4..=534).contains(&text.len()) || !text.is_ascii() {
        return Err(invalid("Некорректная длина SBD PDU"));
    }
    let bytes = text
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| {
            let nib = |c: u8| {
                char::from(c)
                    .to_digit(16)
                    .map(|v| v as u8)
                    .ok_or_else(|| invalid("Ошибка HEX в SBD PDU"))
            };
            Ok(nib(p[0])? * 16 + nib(p[1])?)
        })
        .collect::<io::Result<Vec<_>>>()?;
    if !matches!(bytes.as_slice(), [0x76, 8..=10, ..]) {
        return Err(invalid("Неизвестный тип SBD PDU"));
    }
    Ok(bytes)
}

#[cfg(test)]
pub fn read_sbd(
    path: &Path,
    stop: &AtomicBool,
    mut receive: impl FnMut(&Burst, &[u8]),
) -> io::Result<(u64, u64)> {
    read_pcap(path, stop, true, |b, r| {
        if let Record::Sbd(data) = r {
            receive(b, &data)
        }
    })
}
pub fn read_pcap(
    path: &Path,
    stop: &AtomicBool,
    only_sbd: bool,
    mut receive: impl FnMut(&Burst, Record),
) -> io::Result<(u64, u64)> {
    if !only_sbd && super::is_xng(path) {
        return super::xng::read(path, stop, receive);
    }
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    if !(24..=LIMIT as u64).contains(&len) {
        return Err(invalid("Нужен файл IVD PCAP размером до 64 МиБ"));
    }
    let mut reader = BufReader::new(file);
    let mut header = [0u8; 24];
    reader.read_exact(&mut header)?;
    let network = header == crate::ppp::PCAP_HEADER && !only_sbd;
    if header != HEADER && !network {
        return Err(invalid(
            "Нужен bursts.pcap или network.pcap программы Iridium voice decoder",
        ));
    }
    let mut buf = vec![0; SNAPLEN];
    let mut left = len - 24;
    let mut last_us = 0;
    let mut origin = None;
    let mut count = 0;
    while left > 0 {
        if stop.load(Ordering::Acquire) {
            return Err(io::Error::other("Повтор PCAP остановлен"));
        }
        let mut h = [0; 16];
        reader.read_exact(&mut h)?;
        let size = u32::from_le_bytes(h[8..12].try_into().unwrap()) as usize;
        if !(4..=SNAPLEN).contains(&size) || h[8..12] != h[12..] || left < 16 + size as u64 {
            return Err(invalid("Запись PCAP повреждена или оборвана"));
        }
        reader.read_exact(&mut buf[..size])?;
        left -= 16 + size as u64;
        if network {
            let sec = u32::from_le_bytes(h[..4].try_into().unwrap());
            let us = u32::from_le_bytes(h[4..8].try_into().unwrap());
            let stamp = u64::from(sec) * 1_000_000 + u64::from(us);
            let start = *origin.get_or_insert(stamp);
            if us >= 1_000_000 || stamp < start + last_us || stamp - start > 86_400_000_000 {
                return Err(invalid("Проверьте время в network.pcap"));
            }
            let frame = crate::ppp::from_capture(&buf[..size]).ok_or_else(|| {
                invalid("Повреждён или не поддерживается кадр PPP в network.pcap")
            })?;
            last_us = stamp - start;
            receive(
                &Burst {
                    time: last_us as f64 / 1e6,
                    hz: 0,
                    confidence: 0,
                    bits: String::new(),
                },
                Record::Ppp(frame, stamp),
            );
            count += 1;
            continue;
        }
        let Some(json) = json_body(&buf[..size])? else {
            continue;
        };
        let row: Packet =
            serde_json::from_slice(json).map_err(|_| invalid("Повреждена запись IVD/JSON"))?;
        let data = if let Some(hex) = row.details.sbd_pdu {
            if row.details.status != "verified"
                || !row.details.ida.is_some_and(|a| a.crc_ok && !a.more)
            {
                return Err(invalid(
                    "SBD PDU без подтверждённого последнего фрагмента IDA",
                ));
            }
            Record::Sbd(pdu(&hex)?)
        } else if only_sbd || row.details.status != "verified" {
            continue;
        } else if let Some(raw) = row.details.system_bits {
            if !(1_626_000_000..=1_626_500_000).contains(&row.frequency_hz)
                || !match raw.len() {
                    120 => crate::demod::ring::position(raw.as_bytes()).is_some(),
                    888 => crate::demod::itl::decode(raw.as_bytes()).is_some(),
                    _ => false,
                }
            {
                return Err(invalid("Ошибка проверки системного кадра"));
            }
            Record::System(raw)
        } else if let Some(ip) = row.details.iip {
            let Some(frame) = ip.restore() else { continue };
            let sec = u32::from_le_bytes(h[..4].try_into().unwrap());
            let us = u32::from_le_bytes(h[4..8].try_into().unwrap());
            if us >= 1_000_000 {
                return Err(invalid("Неверное время PCAP"));
            }
            Record::Network(frame, sec as u64 * 1_000_000 + us as u64)
        } else if let Some(ida) = row.details.ida {
            let Some(r) = ida.record()? else { continue };
            r
        } else {
            continue;
        };
        let time = row.offset_us as f64 / 1e6;
        if !crate::packet::valid_metadata(time, row.frequency_hz, 0) || row.offset_us < last_us {
            return Err(invalid("Проверьте время и частоту в PCAP"));
        }
        last_us = row.offset_us;
        receive(
            &Burst {
                time,
                hz: row.frequency_hz,
                confidence: 0,
                bits: String::new(),
            },
            data,
        );
        count += 1;
    }
    if count == 0 && network {
        return Err(invalid("В network.pcap нет кадров PPP"));
    }
    if count == 0 && !only_sbd {
        return Err(invalid(
            "В PCAP нет сохранённых полей IDA, SBD, IIP или IRA/ITL. Меток частоты недостаточно.",
        ));
    }
    if count == 0 {
        return Err(invalid(
            "Нет байтов SBD в PCAP. Для новых записей включите сохранение содержимого SBD.",
        ));
    }
    Ok((count, last_us / 1000))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_truncated_tags_and_bad_hex() {
        assert!(json_body(&[0, 12, 0, 8, b'a']).is_err());
        assert!(
            json_body(&[0, 12, 0, 4, b'j', b's', b'o', b'n', 0, 0, 0, 0])
                .unwrap()
                .is_none()
        );
        for v in ["", "760", "7608z1", "7605", "760c", "00ff"] {
            assert!(pdu(v).is_err());
        }
        assert!(pdu(&"76".repeat(268)).is_err());
        assert_eq!(pdu("760a").unwrap(), [118, 10]);
    }
}
