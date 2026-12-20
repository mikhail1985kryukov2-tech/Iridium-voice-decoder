//! Iridium simplex paging. Accept only complete clear 7-bit text (MSG format 5).
//! Wire format references: US5596315 and the IMS/MSG field descriptions in
//! https://github.com/muccc/iridium-toolkit/blob/master/FORMAT.md
use crate::demod::Burst;
use std::{collections::VecDeque, sync::OnceLock};

const DOWNLINK: &[u8] = b"001100000011000011110011";
const IMS: &[u8] = b"00110011111100110011001111110011";
const MAX_PENDING: usize = 256;
const MAX_AGE: f64 = 600.;

// Extended BCH(31,21): the low bit carries parity over the codeword.
// The ten-bit division remainder and parity identify errors of weight <= 2.
fn syndrome(word: u32) -> usize {
    let mut r = word >> 1;
    while r >= 1024 {
        r ^= 0x769 << (21 - r.leading_zeros());
    }
    ((r << 1) | (word.count_ones() & 1)) as usize
}

fn bch(word: u32) -> Option<u32> {
    static REPAIRS: OnceLock<[u32; 2048]> = OnceLock::new();
    let table = REPAIRS.get_or_init(|| {
        let mut table = [u32::MAX; 2048];
        table[0] = 0;
        for i in 0..32 {
            let one = 1u32 << i;
            table[syndrome(one)] = one;
            for j in 0..i {
                let both = one | (1 << j);
                table[syndrome(both)] = both;
            }
        }
        table
    });
    let changes = table[syndrome(word)];
    (changes != u32::MAX).then_some((word ^ changes) >> 11)
}

fn pair(raw: &[u8]) -> Option<[u32; 2]> {
    let mut lanes = [0u32; 2];
    // In RAW order each quartet carries two bits of lane 1, then two of
    // lane 0. The earliest quartet holds the least significant bits.
    for (i, &v) in raw.iter().enumerate() {
        let bit = match v {
            b'0' => 0,
            b'1' => 1,
            _ => return None,
        };
        lanes[1 - (i / 2 % 2)] |= bit << ((i / 4) * 2 + 1 - i % 2);
    }
    Some([bch(lanes[0])?, bch(lanes[1])?])
}

fn ims(raw: &[u8]) -> Option<Vec<u32>> {
    let data = raw.strip_prefix(DOWNLINK)?;
    let (sync, data) = data.split_at_checked(IMS.len())?;
    if !sync.iter().all(|v| matches!(v, b'0' | b'1'))
        || sync.iter().zip(IMS).filter(|(a, b)| a != b).count() > 1
    {
        return None;
    }
    let mut groups = data.as_chunks::<64>().0.iter();
    let [header, second] = pair(groups.next()?)?;
    let count = ((header >> 2) & 15) as usize;
    if header & 0x0f0000 != 0 || count < 2 || groups.len() < count - 1 {
        return None;
    }
    // Never interpret fill or noise beyond the advertised length.
    let mut words = Vec::with_capacity(2 * count);
    words.extend([header, second]);
    for block in groups.take(count - 1) {
        words.extend(pair(block)?);
    }
    Some(words)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    // Opaque on-air routing bits for matching fragments in RAM only.
    route: u32,
    sequence: u8,
    check: u8,
    last: u8,
}

struct Part {
    key: Key,
    index: u8,
    bytes: Vec<u8>,
}

// The first 21-bit word of the body is outside the packet check. In
// the following words, sum the 8/8/5-bit fields, skipping the fields
// occupied by the split check value. The sum includes the leading flags.
fn packet_sum(words: &[u32]) -> u32 {
    words.iter().skip(1).enumerate().fold(0, |sum, (i, w)| {
        let high = if i == 1 { 0 } else { w >> 13 };
        let low = if i == 0 { 0 } else { w & 31 };
        sum + high + ((w >> 5) & 255) + low
    })
}

fn body(frame: &[u32]) -> Option<&[u32]> {
    // Acquisition frames have an additional two or four scheduling words.
    let start = if frame.first()? & (1 << 20) == 0 {
        1
    } else if frame.len() < 5 {
        3
    } else {
        5
    };
    let mut words = frame.get(start..)?;
    for _ in 0..2 {
        let Some((&tail, rest)) = words.split_last() else {
            break;
        };
        if tail != 0x1fffff {
            break;
        }
        words = rest;
    }
    Some(words)
}
fn part(frame: &[u32]) -> Option<Part> {
    let words = body(frame)?;
    if words.len() < 3 || words.last()? & (1 << 20) != 0 {
        return None;
    }

    // Only the low twenty bits of each word are in the MSG bit stream.
    let mut bits = words
        .iter()
        .flat_map(|&w| (0..20).rev().map(move |i| (w >> i) & 1));
    let mut take = |n: u32| (0..n).try_fold(0u32, |v, _| Some((v << 1) | bits.next()?));
    let route = take(22)?;
    if take(5)? != 5 {
        return None;
    }
    let sequence = take(6)? as u8;
    if take(4)? != 0 {
        return None;
    }
    let check10 = take(10)?.reverse_bits() >> 22;
    if (packet_sum(words) + check10) & 1023 != 1023 {
        return None;
    }
    let (index, last) = if take(1)? != 0 {
        let width = take(4)?;
        if !(1..=2).contains(&width) {
            return None;
        }
        (take(width)? as u8, take(width)? as u8)
    } else {
        (0, 0)
    };
    if index > last || take(1)? != 0 {
        return None;
    }
    let check = take(7)? as u8;
    let mut bytes = Vec::new();
    while let Some(c) = take(7) {
        bytes.push(c as u8);
    }
    if bytes.is_empty() {
        return None;
    }
    Some(Part {
        key: Key {
            route,
            sequence,
            check,
            last,
        },
        index,
        bytes,
    })
}

// Conservative display policy for ambiguous 7-bit payloads. Do not try
// to interpret opaque records. Reject phone-like sequences even when the
// digits are grouped with spaces, hyphens, dots or parentheses.
fn plain_text(bytes: &[u8]) -> bool {
    let mut digits = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let prev = i.checked_sub(1).and_then(|j| bytes.get(j));
        let next = bytes.get(i + 1);
        match b {
            b'0'..=b'9' => {
                digits += 1;
                if digits >= 7 {
                    return false;
                }
            }
            b'+' if !prev.is_some_and(u8::is_ascii_alphanumeric)
                && next.is_some_and(u8::is_ascii_digit) =>
            {
                digits = 0
            }
            b'/' if prev.is_some_and(u8::is_ascii_digit)
                && next.is_some_and(u8::is_ascii_digit) =>
            {
                digits = 0
            }
            b' ' | b'\t' | b'\r' | b'\n' | b'(' | b')' | b'.' | b'-' => {}
            b'A'..=b'Z' | b'a'..=b'z' | b',' | b':' | b';' | b'!' | b'?' | b'\'' | b'"' | b'%' => {
                digits = 0
            }
            _ => return false,
        }
    }

    let mut fields = bytes
        .split(u8::is_ascii_whitespace)
        .filter(|s| !s.is_empty())
        .peekable();
    let Some(&first) = fields.peek() else {
        return false;
    };
    let mut n = 0;
    let mut has_word = false;
    let mut all_quartets = true;
    for field in fields {
        n += 1;
        if field.len() > 28 {
            return false;
        }
        all_quartets &= field.len() % 4 == 0 && field.iter().all(u8::is_ascii_alphanumeric);
        for token in field.split(|b| !b.is_ascii_alphanumeric()) {
            let letters = token.iter().filter(|v| v.is_ascii_alphabetic()).count();
            if token.len() > 20 || (token.len() >= 7 && letters != 0 && letters != token.len()) {
                return false;
            }
            if letters >= 3
                && token.iter().any(u8::is_ascii_lowercase)
                && token.iter().skip(1).any(u8::is_ascii_uppercase)
            {
                return false;
            }
            if letters >= 2 && letters == token.len() {
                has_word |= token.iter().any(|b| b"AEIOUYaeiouy".contains(b));
            }
        }
    }
    if n == 1 {
        // With no word boundaries it is hard to distinguish even short
        // encoded records from text. Allow only common stand-alone words.
        let word = first
            .strip_suffix(b"!")
            .or_else(|| first.strip_suffix(b"."))
            .unwrap_or(first);
        return [
            "HELLO", "HI", "OK", "TEST", "SOS", "HELP", "YES", "NO", "STOP", "READY", "THANKS",
        ]
        .iter()
        .any(|w| word.eq_ignore_ascii_case(w.as_bytes()));
    }
    has_word && !all_quartets
}

struct Assembly {
    key: Key,
    since: f64,
    // None marks completed or conflicting transmissions. Keep the key
    // briefly to suppress repeated broadcasts without retaining their text.
    chunks: Option<[Option<Vec<u8>>; 4]>,
}

impl Assembly {
    fn insert(&mut self, part: Part) -> Option<Vec<u8>> {
        let chunks = self.chunks.as_mut()?;
        let slot = &mut chunks[part.index as usize];
        if let Some(old) = slot {
            if *old != part.bytes {
                self.chunks = None;
            }
            return None;
        }
        *slot = Some(part.bytes);
        let all = &chunks[..=self.key.last as usize];
        if all.iter().any(Option::is_none) {
            return None;
        }
        let mut bytes: Vec<u8> = all.iter().flatten().flatten().copied().collect();
        self.chunks = None;
        while bytes.last() == Some(&3) {
            bytes.pop();
        }
        let total = bytes.iter().fold(self.key.check, |a, b| a.wrapping_add(*b));
        (total & 127 == 127).then_some(bytes)
    }
}

#[derive(Default)]
pub struct Pager {
    pub last_header: Option<Header>,
    pub empty: u64,
    /// Complete IMS frames with valid headers and corrected BCH words.
    pub frames: u64,
    /// Format-5 parts passing the packet check, before text filtering.
    pub parts: u64,
    /// Distinct completed messages with a valid end-to-end check.
    pub checksum_ok: u64,
    /// Completed messages withheld by the display policy.
    pub opaque: u64,
    pending: VecDeque<Assembly>,
    gdb: crate::gdb::Groups,
    pub last_gdb: Option<crate::gdb::Event>,
}
pub struct Header {
    pub block: u32,
    pub group: char,
    pub frame: u32,
    pub pairs: usize,
    pub body_words: usize,
}

impl Pager {
    pub fn ingest(&mut self, burst: &Burst) -> Option<String> {
        self.last_header = None;
        self.last_gdb = None;
        let time = burst.time;
        if !time.is_finite() || time < 0. || !(1_625_900_000..=1_626_700_000).contains(&burst.hz) {
            return None;
        }
        self.pending.retain(|a| (time - a.since).abs() <= MAX_AGE);
        let words = ims(burst.bits.as_bytes())?;
        self.frames = self.frames.saturating_add(1);
        let h = words[0];
        let body_words = body(&words)?.len();
        self.empty += u64::from(body_words == 0);
        self.last_header = Some(Header {
            block: (h >> 12) & 15,
            group: if h & (1 << 20) != 0 {
                'A'
            } else {
                char::from(b'0' + (h & 3) as u8)
            },
            frame: (h >> 6) & 63,
            pairs: words.len() / 2,
            body_words,
        });
        let piece = part(&words)?;
        self.parts = self.parts.saturating_add(1);
        let group = if let Some(i) = self.pending.iter().position(|a| a.key == piece.key) {
            self.pending.get_mut(i)?
        } else {
            if self.pending.len() >= MAX_PENDING {
                self.pending.pop_front();
            }
            self.pending.push_back(Assembly {
                key: piece.key,
                since: time,
                chunks: Some(Default::default()),
            });
            self.pending.back_mut()?
        };
        let route = piece.key.route;
        let bytes = group.insert(piece)?;
        self.checksum_ok = self.checksum_ok.saturating_add(1);
        self.last_gdb = self.gdb.accept(time, route, &bytes);
        if self.last_gdb.is_some() {
            return None;
        }
        if !plain_text(&bytes) {
            self.opaque = self.opaque.saturating_add(1);
            return None;
        }
        String::from_utf8(bytes).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_policy() {
        for s in [
            "HELLO",
            "OK",
            "TEST",
            "SOS",
            "hello world!",
            "Temperature +4 C at 12:45",
            "Date 07/03/2026",
        ] {
            assert!(plain_text(s.as_bytes()));
        }
        assert!(!plain_text(b"Call 555-0100"));
        assert!(!plain_text(b"Call +1 (555) 555-0100"));
        assert!(!plain_text(b"QUJD REVG"));
        assert!(!plain_text(b"123 456"));
        assert!(!plain_text(b"binary\x01data"));
        assert!(!plain_text(b"SGVsbG8gV29ybGQ="));
        assert!(!plain_text(b"SGVsbG8g V29ybGQ-"));
        assert!(!plain_text(b"R29vZGJ5ZSB3b3JsZA"));
    }

    #[test]
    fn incomplete_input_is_not_a_message() {
        assert!(ims(b"").is_none());
        assert!(ims(DOWNLINK).is_none());
        assert!(part(&[]).is_none());
        // The entire post-header area can consist of a single trailer.
        assert_eq!(
            body(&[1 << 20, 0, 0, 0, 0, 0x1fffff]).map(<[_]>::len),
            Some(0)
        );
        assert!(part(&[1 << 20, 0, 0, 0, 0, 0x1fffff]).is_none());
    }
}
