//! IDA transport. The two swaps of the QPSK symbol bits (RAW convention
//! and lane deinterleaving) cancel, so pairs are taken in original order.
use crate::{demod::Burst, packet};

#[derive(Default)]
pub(super) struct Link {
    pub headers: u64,
    pub sbd_lost: u64,
    pub class: (&'static str, &'static str),
    pub(super) fragment: Option<(u8, bool, usize)>,
    pub(super) rr_type: Option<u8>,
    seen: Vec<(f64, u64)>,
    chains: Vec<Chain>,
}
// Only the protocol and message type of a first fragment. No device,
// destination, transaction identifier or payload is kept in this label.
fn category(data: &[u8]) -> (&'static str, &'static str) {
    match data {
        [0x76, 5, ..] => ("SBD-ACCESS", "7605 · Управление доступом SBD"),
        [0x76, 8..=10, ..] => ("SBD-HEADER", "Заголовок SBD"),
        [0x06, 5, ..] => ("RR", "0605 · Системная информация RR"),
        [0x06, 7, ..] => ("RR", "0607 · Системная информация RR"),
        [0x06, 0x3a, ..] => ("RR", "063A · Отказ в назначении канала (RR)"),
        [0x06, 0x3b, ..] => ("RR", "063B · Дополнительное назначение канала (RR)"),
        [0x06, 0x35, ..] => ("RR", "0635 · Освобождение канала (RR)"),
        [0x06, 0x3f, ..] => ("RR", "063F · Назначение канала (RR)"),
        [0x06, 0x21 | 0x22 | 0x24, ..] => ("RR", "Вызов терминала (RR)"),
        [0x05, 2 | 4 | 8 | 0x12 | 0x14 | 0x18..=0x1b | 0x21 | 0x22 | 0x24, ..] => {
            ("MM", "Регистрация и обслуживание сети")
        }
        [v, 1, ..] if v & 15 == 9 => ("CP-DATA", "Сигнализация SMS · CP-DATA"),
        [v, 4 | 0x10, ..] if v & 15 == 9 => ("CP", "Служебный кадр SMS"),
        [v, 1 | 2 | 3 | 5 | 7 | 8 | 15 | 0x25 | 0x2a | 0x2d, ..] if v & 15 == 3 => {
            ("CC", "Управление вызовом")
        }
        _ => ("", "Кадр данных"),
    }
}

pub(crate) fn rr_caption(code: u8) -> Option<&'static str> {
    let (service, title) = category(&[6, code]);
    (service == "RR").then_some(title)
}

struct Chain {
    last: f64,
    hz: u64,
    next: u8,
    data: Vec<u8>,
}

pub(super) struct Frame {
    more: bool,
    seq: u8,
    data: Vec<u8>,
}

impl Link {
    pub fn expire(&mut self, now: f64) {
        self.chains.retain(|c| {
            let keep = (0.0..=0.28).contains(&(now - c.last));
            if !keep && c.data.first() == Some(&0x76) {
                self.sbd_lost += 1;
            }
            keep
        });
    }

    pub(super) fn read(&mut self, b: &Burst) -> Option<Frame> {
        self.fragment = None;
        self.rr_type = None;
        self.class = ("", "Кадр данных");
        let bits = packet::raw_payload(b, 2)?;
        self.headers += 1;
        let frame = decode(bits)?;
        self.seen
            .retain(|(t, _)| (0.0..0.00028).contains(&(b.time - t)));
        if self.seen.iter().any(|(_, f)| f.abs_diff(b.hz) < 1800) {
            return None;
        }
        self.seen.push((b.time, b.hz));
        self.fragment = Some((frame.seq, frame.more, frame.data.len()));
        Some(frame)
    }

    pub(super) fn append(&mut self, b: &Burst, f: Frame) -> Option<Vec<u8>> {
        self.class = ("", "Кадр данных");
        // IDA continuation slots are 90 ms apart. A stale partial packet
        // must never claim a later, unrelated continuation on this channel.
        self.expire(b.time);
        if f.seq == 0 && f.more {
            if let Some(c) = self
                .chains
                .iter_mut()
                .find(|c| c.next == 1 && c.hz.abs_diff(b.hz) <= 900 && c.data == f.data)
            {
                c.last = b.time;
                c.hz = b.hz;
                self.class = category(&f.data);
                if self.class.0 == "RR" {
                    self.rr_type = f.data.get(1).copied();
                }
                return None;
            }
        }
        let mut candidates = self
            .chains
            .iter()
            .enumerate()
            .filter(|(_, c)| c.hz.abs_diff(b.hz) <= 900 && c.next == f.seq)
            .map(|(i, _)| i);
        let first = candidates.next();
        if candidates.next().is_some() {
            self.chains.retain(|c| {
                let keep = c.hz.abs_diff(b.hz) > 900 || c.next != f.seq;
                if !keep && c.data.first() == Some(&0x76) {
                    self.sbd_lost += 1;
                }
                keep
            });
            return None;
        }
        let mut data = if let Some(i) = first {
            self.class = ("CONT", "Продолжение");
            self.chains.swap_remove(i).data
        } else if f.seq == 0 {
            self.class = category(&f.data);
            Vec::new()
        } else {
            return None;
        };
        data.extend_from_slice(&f.data);
        // Classify continuations only from the matched chain's prefix, never
        // from arbitrary bytes at the start of the current fragment.
        if first.is_some() && matches!(data.as_slice(), [v, 1, ..] if v & 15 == 9) {
            self.class = ("CP-CONT", "Продолжение SMS · CP-DATA");
        }
        if first.is_some() && matches!(data.as_slice(), [6, 5, ..] | [0x76, 5, ..]) {
            self.class = category(&data);
        }
        if self.class.0 == "RR" {
            self.rr_type = data.get(1).copied();
        }
        // 0605 positions span three normal slots, including the final
        // two bytes. Never extract from a partial chain or zero-fill a gap.
        let length = match data[0] {
            6 if data.get(1).is_none_or(|&b| b == 5) && data.len() <= 60 => None,
            0x76 if data.get(1).is_none_or(|x| matches!(x, 5 | 8..=10)) && data.len() <= 267 => {
                None
            }
            x if x & 15 == 9
                && data.get(1).is_none_or(|&b| b == 1)
                && data.get(3).is_none_or(|&b| b == 1) =>
            {
                data.get(2).map(|&len| usize::from(len) + 3)
            }
            _ => return None,
        };
        if !f.more {
            if data[0] & 15 == 9 {
                let expected = length?;
                let pad = data.get(expected..)?;
                // A fixed-width final IDA block can contain zero padding
                // beyond the length declared by CP. Never trim TP user data.
                if !pad.is_empty()
                    && (f.data.len() != 20 || pad.len() >= 20 || pad.iter().any(|&v| v != 0))
                {
                    return None;
                }
                data.truncate(expected);
            }
            return Some(data);
        }
        if length.is_some_and(|n| data.len() >= n) {
            return None;
        }
        if self.chains.len() >= 64 {
            self.sbd_lost += u64::from(self.chains.remove(0).data.first() == Some(&0x76));
        }
        self.chains.push(Chain {
            last: b.time,
            hz: b.hz,
            next: (f.seq + 1) & 7,
            data,
        });
        None
    }
}

const fn residue(mut x: u32) -> usize {
    while x >= 2048 {
        x ^= 3545 << (20 - x.leading_zeros());
    }
    x as usize
}

// BCH(31,20). A non-zero syndrome can locate at most two bit errors.
static FIX: [u32; 2048] = {
    let mut table = [u32::MAX; 2048];
    table[0] = 0;
    let mut i = 0;
    while i < 31 {
        let mut j = 0;
        while j <= i {
            let mask = (1 << i) | (1 << j);
            table[residue(mask)] = mask;
            j += 1;
        }
        i += 1;
    }
    table
};

fn repair(lane: u64) -> Option<u32> {
    let word = lane as u32 & 0x7fff_ffff;
    let mask = FIX[residue(word)];
    (mask != u32::MAX).then_some((word ^ mask) >> 11)
}

fn lanes(bits: &[u8]) -> [u64; 2] {
    let mut cols = [0; 2];
    for group in bits.rchunks_exact(4) {
        for (col, pair) in cols.iter_mut().zip(group.as_chunks::<2>().0.iter()) {
            let symbol = (pair[0] - b'0') * 2 + (pair[1] - b'0');
            *col = (*col << 2) | u64::from(symbol);
        }
    }
    cols
}

fn crc(data: &[u8]) -> u16 {
    crate::checksum::ccitt(data, 0xffff)
}

fn decode(bits: &[u8]) -> Option<Frame> {
    let mut words = [0; 10];
    for (out, block) in words[..8]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(bits[..248].as_chunks::<124>().0.iter())
    {
        let [a, b] = lanes(block);
        out.copy_from_slice(&[repair(a)?, repair(b)?, repair(a >> 31)?, repair(b >> 31)?]);
    }
    // The final two lanes are 32 bits each. repair discards their MSB.
    let [a, b] = lanes(&bits[248..]);
    words[8] = repair(a)?;
    words[9] = repair(b)?;
    let head = words[0];
    let size = ((head >> 4) & 31) as usize;
    if !(1..=20).contains(&size) || head & 7 != 0 || words[9] & 15 != 0 {
        return None;
    }
    let mut bytes = [0; 24];
    bytes[..4].copy_from_slice(&(head << 12).to_be_bytes());
    for (dst, pair) in bytes[4..]
        .as_chunks_mut::<5>()
        .0
        .iter_mut()
        .zip(words[1..9].as_chunks::<2>().0.iter())
    {
        let group = (u64::from(pair[0]) << 20) | u64::from(pair[1]);
        dst.copy_from_slice(&group.to_be_bytes()[3..]);
    }
    if u32::from(crc(&bytes)) != words[9] >> 4 {
        return None;
    }
    Some(Frame {
        more: head & (1 << 16) != 0,
        seq: ((head >> 12) & 7) as u8,
        data: bytes[4..4 + size].to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sbd_continuation_must_have_a_recent_first_slot() {
        let b = |time| Burst {
            time,
            hz: 1_622_000_000,
            confidence: 100,
            bits: String::new(),
        };
        let first = || Frame {
            seq: 0,
            more: true,
            data: vec![0x76, 8, 0x26, 0, 1, 1, 0, 0, 0, 0x10, 1, 1],
        };
        let last = || Frame {
            seq: 1,
            more: false,
            data: vec![20],
        };
        let mut link = Link::default();
        link.append(&b(0.), first());
        assert!(link.append(&b(0.45), last()).is_none());
        assert_eq!(link.sbd_lost, 1);
        link.append(&b(1.), first());
        link.append(&b(1.18), first());
        let data = link.append(&b(1.36), last()).unwrap();
        assert_eq!(data.len(), 13);
        link.append(&b(2.), first());
        link.expire(f64::INFINITY);
        assert_eq!(link.sbd_lost, 2);
    }

    #[test]
    fn crc_ccitt_false_check_value() {
        assert_eq!(crc(b"123456789"), 0x29b1);
    }

    #[test]
    fn correct_every_single_and_double_bit_error() {
        let data = 0xabcde;
        let code = (data << 11) | residue(data << 11) as u32;
        for i in 0..31 {
            for j in 0..=i {
                let damaged = code ^ ((1 << i) | (1 << j));
                assert_eq!(repair(damaged.into()), Some(data));
            }
        }
        assert_eq!(FIX.iter().filter(|&&m| m != u32::MAX).count(), 497);
    }

    #[test]
    fn long_cp_data_wraps_the_three_bit_counter() {
        let mut link = Link::default();
        let mut data = vec![0; 174];
        data[..4].copy_from_slice(&[0x89, 1, 171, 1]);
        for (i, chunk) in data.chunks(20).enumerate() {
            let b = Burst {
                time: i as f64 * 0.09,
                hz: 1_620_000_000 + i as u64 * 50,
                confidence: 99,
                bits: String::new(),
            };
            let result = link.append(
                &b,
                Frame {
                    more: i < 8,
                    seq: (i % 8) as u8,
                    data: chunk.to_vec(),
                },
            );
            assert_eq!(result.as_deref(), (i == 8).then_some(data.as_slice()));
            if i > 0 {
                assert_eq!(link.class.0, "CP-CONT");
            }
        }
    }

    #[test]
    fn segment_repetition_and_expiry() {
        // Only reassembly metadata and a protocol header. No radio bits.
        let b = |time| Burst {
            time,
            hz: 1_620_000_000,
            confidence: 0,
            bits: String::new(),
        };
        let first = || Frame {
            seq: 0,
            more: true,
            data: vec![9, 1, 2, 1],
        };
        let last = || Frame {
            seq: 1,
            more: false,
            data: vec![0],
        };
        let mut link = Link::default();
        assert!(link.append(&b(0.), first()).is_none());
        assert_eq!(link.class.0, "CP-DATA");
        assert!(link.append(&b(0.1), first()).is_none());
        assert_eq!(link.chains.len(), 1);
        assert_eq!(link.append(&b(0.2), last()), Some(vec![9, 1, 2, 1, 0]));
        assert_eq!(link.class.0, "CP-CONT");
        assert!(link.append(&b(0.3), last()).is_none());
        assert_eq!(link.class.0, "");
        assert!(link.append(&b(1.), first()).is_none());
        assert!(link.append(&b(5.), last()).is_none());
        assert!(link.chains.is_empty());
    }

    #[test]
    fn cp_final_block_padding() {
        let b = Burst {
            time: 0.,
            hz: 1_620_000_000,
            confidence: 0,
            bits: String::new(),
        };
        let mut link = Link::default();
        let mut data = vec![9, 1, 2, 1, 0];
        let mut finish = |data: Vec<u8>| {
            link.append(
                &b,
                Frame {
                    more: false,
                    seq: 0,
                    data,
                },
            )
        };
        let original = data.clone();
        data.resize(19, 0);
        assert!(finish(data.clone()).is_none());
        data.push(0);
        assert_eq!(finish(data.clone()), Some(original));
        data[19] = 1;
        assert!(finish(data.clone()).is_none());
        data[2] = 18;
        assert!(finish(data).is_none());
    }

    #[test]
    fn classify_service_only() {
        assert_eq!(category(&[0x89, 1]).0, "CP-DATA");
        assert_eq!(category(&[0x76, 5]).0, "SBD-ACCESS");
        assert_eq!(category(&[0x76, 8]).0, "SBD-HEADER");
        assert_eq!(category(&[9]).0, "");
    }
}
