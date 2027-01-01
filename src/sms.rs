//! Receive-only, plain SMS-DELIVER. Validated text segments keep their
//! original CP, RP and TP headers in the local PCAP. References: Iridium Toolkit FORMAT.md,
//! IDA-GSM.txt, 3GPP TS 24.011, TS 23.040 and TS 23.038.
use crate::demod::Burst;
use std::{collections::hash_map::RandomState, hash::BuildHasher};

mod ida;
pub(crate) use ida::rr_caption;
pub(crate) mod sbd;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub struct Sms {
    pub frames: u64,
    pub parts: u64,
    pub sbd_packet: Option<Vec<u8>>,
    pub position: Option<crate::terminal::Position>,
    link: ida::Link,
    hashes: RandomState,
    pending: Vec<Pending>,
    recent: Vec<(f64, u64)>,
    delivery: Option<Vec<u8>>,
}

struct Pending {
    key: u64,
    start: f64,
    pieces: Vec<Option<String>>,
}

struct Part {
    text: String,
    key: u64,
    total: usize,
    index: usize,
    cp_pdu: Vec<u8>,
}

impl Sms {
    pub fn headers(&self) -> u64 {
        self.link.headers
    }
    pub fn lost_sbd_fragments(&mut self, elapsed: f64) -> u64 {
        // The last part of each input buffer is held for overlap resolution.
        // Only flush the remaining IDA chains at the actual end of a capture.
        if elapsed.is_infinite() {
            self.link.expire(elapsed);
        }
        self.link.sbd_lost
    }
    pub fn rr_type(&self) -> Option<u8> {
        self.link.rr_type
    }
    pub fn class(&self) -> (&'static str, &'static str) {
        self.link.class
    }
    /// Sequence number, continuation flag and byte count of the last
    /// verified IDA fragment, if this ingest accepted one.
    pub fn fragment(&self) -> Option<(u8, bool, usize)> {
        self.link.fragment
    }
    /// Consume the current accepted SMS segment once. Both address fields
    /// are preserved byte for byte. Multipart messages export one segment at a time.
    pub fn take_delivery(&mut self) -> Option<Vec<u8>> {
        self.delivery.take()
    }
    pub fn ingest(&mut self, burst: &Burst) -> Option<String> {
        self.delivery = None;
        self.sbd_packet = None;
        self.position = None;
        let frame = self.link.read(burst)?;
        self.frames += 1;
        let packet = self.link.append(burst, frame)?;
        self.position = crate::terminal::Raw::downlink(&packet).and_then(|p| p.position());
        if packet.first() == Some(&6) {
            return None;
        }
        if packet.first() == Some(&0x76) {
            self.sbd_packet = Some(packet);
            return None;
        }
        let part = parse(&packet, &self.hashes)?;
        self.accept(burst.time, part)
    }

    fn accept(&mut self, now: f64, part: Part) -> Option<String> {
        self.delivery = None;
        self.pending
            .retain(|p| (0.0..300.0).contains(&(now - p.start)));
        self.recent
            .retain(|(t, _)| (0.0..30.0).contains(&(now - t)));
        let token = self.hashes.hash_one((part.key, part.index, &part.text));
        if self.recent.iter().any(|(_, id)| *id == token) {
            return None;
        }
        if part.total == 1 {
            let text = visible(part.text)?;
            self.accepted(now, token, part.cp_pdu);
            return Some(text);
        }
        let pos = self
            .pending
            .iter()
            .position(|p| p.key == part.key)
            .unwrap_or_else(|| {
                if self.pending.len() >= 32 {
                    self.pending.remove(0);
                }
                self.pending.push(Pending {
                    key: part.key,
                    start: now,
                    pieces: vec![None; part.total],
                });
                self.pending.len() - 1
            });
        let pieces = &mut self.pending[pos].pieces;
        if let Some(old) = pieces.get(part.index)?.as_ref() {
            if old != &part.text {
                self.pending.swap_remove(pos);
            }
            return None;
        }
        pieces[part.index] = Some(part.text);
        let complete = pieces.iter().all(Option::is_some);
        // A space or a line break can be a whole segment of a valid text.
        // Keep its PDU for Wireshark even if it is not readable on its own.
        self.accepted(now, token, part.cp_pdu);
        if !complete {
            return None;
        }
        visible(
            self.pending
                .swap_remove(pos)
                .pieces
                .into_iter()
                .flatten()
                .collect(),
        )
    }

    fn accepted(&mut self, now: f64, token: u64, cp_pdu: Vec<u8>) {
        if self.recent.len() >= 256 {
            self.recent.remove(0);
        }
        self.recent.push((now, token));
        self.parts += 1;
        self.delivery = Some(cp_pdu);
    }
}

fn visible(s: String) -> Option<String> {
    (!s.trim().is_empty()).then_some(s)
}

fn take<'a>(input: &mut &'a [u8], count: usize) -> Option<&'a [u8]> {
    let (value, rest) = input.split_at_checked(count)?;
    *input = rest;
    Some(value)
}

fn field<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = take(input, 1)?[0];
    take(input, usize::from(len))
}

fn parse(packet: &[u8], hashes: &RandomState) -> Option<Part> {
    let mut cp = packet;
    // SMS CP-DATA, RP-DATA from the network. Every length must match.
    let head = take(&mut cp, 2)?;
    if head[0] & 15 != 9 || head[1] != 1 {
        return None;
    }
    let mut rp = field(&mut cp)?;
    if !cp.is_empty() || take(&mut rp, 2)?[0] != 1 {
        return None;
    }
    let service = field(&mut rp)?;
    if service.len() > 11 || !field(&mut rp)?.is_empty() {
        return None;
    }
    let mut tp = field(&mut rp)?;
    let flags = take(&mut tp, 1)?[0];
    if !rp.is_empty() || flags & 3 != 0 {
        return None;
    }
    let digits = take(&mut tp, 1)?[0];
    if digits > 20 {
        return None;
    }
    let sender = take(&mut tp, 1 + usize::from(digits).div_ceil(2))?;
    let fields = take(&mut tp, 10)?; // PID, DCS, 7-byte SCTS and UDL

    // The Iridium 9555 delivery published at 32C3 uses TP-PID 0x20.
    // TP-DCS still independently determines the text alphabet.
    if !matches!(fields[0], 0x00 | 0x20) {
        return None;
    }
    let gsm = match fields[1] {
        0 | 0x10..=0x13 | 0xf0..=0xf3 => true,
        8 | 0x18..=0x1b => false,
        _ => return None, // binary, compressed or unsupported coding
    };
    let len = usize::from(fields[9]);
    let bytes = if gsm { (len * 7).div_ceil(8) } else { len };
    if bytes != tp.len() || bytes > 140 {
        return None;
    }
    let mut content = tp;
    let mut total = 1;
    let mut index = 0;
    let mut ref_id = None;
    if flags & 0x40 != 0 {
        // Only a single concatenation IE. Ports, national shift tables,
        // security headers and unrecognised IE combinations are skipped.
        let (reference, count, number) = match field(&mut content)? {
            [0, 3, n, c, i] => (u32::from(*n), *c, *i),
            [8, 4, h, l, c, i] => (0x10000 | u32::from(u16::from_be_bytes([*h, *l])), *c, *i),
            _ => return None,
        };
        if number == 0 || number > count {
            return None;
        }
        ref_id = Some(reference);
        total = count as usize;
        index = (number - 1) as usize;
    }
    let text = if gsm {
        let skip = ((tp.len() - content.len()) * 8).div_ceil(7);
        gsm7(tp, skip, len)?
    } else {
        if !content.len().is_multiple_of(2) {
            return None;
        }
        let words = content
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| u16::from_be_bytes([p[0], p[1]]));
        char::decode_utf16(words)
            .collect::<Result<String, _>>()
            .ok()?
    };
    if text.is_empty()
        || text.chars().any(|c| {
            (c.is_control() && !matches!(c, '\r' | '\n' | '\u{c}'))
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{fffd}')
        })
    {
        return None;
    }
    // Keep an ephemeral, per-session tag only. Different segments of
    // one SMS may have different service centre timestamps.
    let stamp = (total == 1).then_some(&fields[2..9]);
    let key = hashes.hash_one((service, digits, sender, &fields[..2], ref_id, total, stamp));
    Some(Part {
        text,
        key,
        total,
        index,
        cp_pdu: packet.to_vec(),
    })
}

fn gsm7(bytes: &[u8], skip: usize, len: usize) -> Option<String> {
    let mut result = String::new();
    let mut escape = false;
    for i in skip..len {
        let offset = i * 7;
        let pos = offset / 8;
        let word = u16::from_le_bytes([*bytes.get(pos)?, bytes.get(pos + 1).copied().unwrap_or(0)]);
        let code = ((word >> (offset % 8)) & 127) as u8;
        let ch = if escape {
            escape = false;
            match code {
                10 => '\u{c}',
                20 => '^',
                40 => '{',
                41 => '}',
                47 => '\\',
                60 => '[',
                61 => '~',
                62 => ']',
                64 => '|',
                101 => '€',
                _ => return None,
            }
        } else {
            match code {
                0..=31 => {
                    if code == 27 {
                        escape = true;
                        continue;
                    }
                    "@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞ\u{1b}ÆæßÉ"
                        .chars()
                        .nth(code as usize)?
                }
                36 => '¤',
                64 => '¡',
                91..=96 => "ÄÖÑÜ§¿".chars().nth((code - 91) as usize)?,
                123..=127 => "äöñüà".chars().nth((code - 123) as usize)?,
                _ => char::from(code),
            }
        };
        result.push(ch);
    }
    (!escape).then_some(result)
}
