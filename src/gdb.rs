//! Verified format-5 pages can carry one fragment of a Global Data Burst.
//! Outer pager checks happen first. Reject conflicting or incomplete bodies.
use std::collections::VecDeque;
fn decode64(src: &[u8]) -> Option<Vec<u8>> {
    if src.is_empty() || src.len() > 60 || src.len() % 4 == 1 {
        return None;
    }
    let mut bytes = Vec::new();
    let mut rem = 0u16;
    let mut bits = 0;
    let mut pad = 0;
    for &c in src {
        if c == b'-' {
            pad += 1;
            continue;
        }
        if pad > 0 {
            return None;
        }
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'*' => 63,
            _ => return None,
        };
        rem = (rem << 6) | v as u16;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((rem >> bits) as u8);
            rem &= (1 << bits) - 1;
        }
    }
    (rem == 0 && bits <= 4 && (pad == 0 || (src.len().is_multiple_of(4) && pad == bits / 2)))
        .then_some(bytes)
}
fn xmodem(bytes: &[u8]) -> u16 {
    let mut v = 0u16;
    for b in bytes {
        v ^= (*b as u16) << 8;
        for _ in 0..8 {
            v = (v << 1) ^ if v & 0x8000 != 0 { 0x1021 } else { 0 };
        }
    }
    v
}
fn checked_body(bytes: &[u8]) -> Option<&[u8]> {
    let mut n = 0usize;
    let mut r = bytes.get(1..)?.strip_suffix(&[0, 0])?;
    for _ in 0..3 {
        let (&b, tail) = r.split_first()?;
        n = (n << 7) | ((b & 127) as usize);
        r = tail;
        if b & 128 == 0 {
            return (r.len() == n).then_some(r);
        }
    }
    None
}
struct Group {
    since: f64,
    route: u32,
    id: u16,
    count: u8,
    parts: Option<Vec<Option<Vec<u8>>>>,
}
#[derive(Default)]
pub struct Groups(VecDeque<Group>);
pub enum Event {
    Part {
        index: u8,
        total: u8,
        received: usize,
        bytes: usize,
    },
    Complete(Vec<u8>),
    Repeat,
    Invalid,
}
impl Groups {
    pub fn accept(&mut self, time: f64, route: u32, ascii: &[u8]) -> Option<Event> {
        let decoded = decode64(ascii)?;
        if !(8..=45).contains(&decoded.len()) || xmodem(&decoded) != 0 {
            return None;
        }
        let id = u16::from_le_bytes([decoded[0], decoded[1]]);
        let count = decoded[2];
        let seq = decoded[3];
        let body = &decoded[5..decoded.len() - 2];
        if seq >= count
            || body.len() != decoded[4] as usize
            || (seq + 1 < count && body.len() != 38)
        {
            return Some(Event::Invalid);
        }
        self.0.retain(|g| (time - g.since).abs() <= 600.);
        let at = if let Some(i) = self
            .0
            .iter()
            .position(|g| g.route == route && g.id == id && g.count == count)
        {
            i
        } else {
            if self.0.len() >= 64 {
                self.0.pop_front();
            }
            self.0.push_back(Group {
                since: time,
                route,
                id,
                count,
                parts: Some(vec![None; count as usize]),
            });
            self.0.len() - 1
        };
        Some(self.0[at].put(seq, body))
    }
}
impl Group {
    fn put(&mut self, seq: u8, body: &[u8]) -> Event {
        let Some(parts) = self.parts.as_mut() else {
            return Event::Repeat;
        };
        let slot = &mut parts[seq as usize];
        if let Some(old) = slot {
            if old == body {
                return Event::Repeat;
            }
            self.parts = None;
            return Event::Invalid;
        }
        *slot = Some(body.to_vec());
        if parts.iter().any(Option::is_none) {
            return Event::Part {
                index: seq + 1,
                total: self.count,
                received: parts.iter().flatten().count(),
                bytes: body.len(),
            };
        }
        let bytes: Vec<_> = parts.iter().flatten().flatten().copied().collect();
        self.parts = None;
        match checked_body(&bytes) {
            Some(data) => Event::Complete(data.to_vec()),
            None => Event::Invalid,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn outer_envelope_and_repeats() {
        // Binary format test. These are page bodies, not radio samples.
        let mut groups = Groups::default();
        let good = b"Eh4BAAYBAkFCAAB4LA--";
        assert!(matches!(groups.accept(0.,1,good),Some(Event::Complete(v)) if v==b"AB"));
        assert!(matches!(groups.accept(1., 1, good), Some(Event::Repeat)));
        assert!(matches!(
            groups.accept(1., 2, good),
            Some(Event::Complete(_))
        ));
        assert!(matches!(
            groups.accept(604., 1, good),
            Some(Event::Complete(_))
        ));
        assert!(groups.accept(1., 2, b"Eh4BAAYBAkFCAAB4LB--").is_none());
        assert!(matches!(
            groups.accept(1., 3, b"Eh4BAAUBAkFCAACgrg--"),
            Some(Event::Invalid)
        ));
    }
    #[test]
    fn checksum_and_encoding() {
        assert_eq!(xmodem(b"123456789"), 0x31c3);
        assert_eq!(decode64(b"*w--"), Some(vec![255]));
        for a in [b"QQ-!".as_slice(), b"QQ-", b"Q===", b"*x--", b"---A"] {
            assert!(decode64(a).is_none())
        }
        assert_eq!(checked_body(&[2, 1, 7, 0, 0]), Some(&[7][..]));
        assert!(checked_body(&[2, 2, 7, 0, 0]).is_none());
    }
    #[test]
    fn order_conflict_and_repeats() {
        let mut g = Group {
            since: 0.,
            route: 2,
            id: 3,
            count: 2,
            parts: Some(vec![None; 2]),
        };
        assert!(matches!(
            g.put(1, &[7, 0, 0]),
            Event::Part {
                index: 2,
                total: 2,
                received: 1,
                bytes: 3
            }
        ));
        assert!(matches!(g.put(1, &[7, 0, 0]), Event::Repeat));
        assert!(matches!(g.put(0,&[2,1]),Event::Complete(b) if b==[7]));
        assert!(matches!(g.put(0, &[2, 1]), Event::Repeat));
        g.parts = Some(vec![None; 2]);
        g.put(0, &[2, 1]);
        assert!(matches!(g.put(0, &[2, 2]), Event::Invalid));
    }
}
