//! IIP type 4 -> synchronous packet stream with asynchronous PPP escaping.
//! Never join different sequences across a gap, ambiguous carriers or timeout.
use crate::acars::reflected;
use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::Path;
const MAX: usize = 8192;
pub const PCAP_HEADER: [u8; 24] = [
    212, 195, 178, 161, 2, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 0, 0, 9, 0, 0, 0,
];

#[derive(Default)]
struct Stream {
    time: f64,
    hz: u64,
    previous: Option<(u8, Vec<u8>)>,
    partial: Option<Vec<u8>>,
    escape: bool,
}
#[derive(Default)]
pub struct Streams(VecDeque<Stream>);
#[derive(Debug)]
pub struct Frame {
    pub protocol: u16,
    pub kind: &'static str,
    pub size: usize,
    pub transport: Option<&'static str>,
    pub packet: Option<Vec<u8>>,
}
fn be(data: &[u8]) -> usize {
    u16::from_be_bytes([data[0], data[1]]) as usize
}
fn ipv4(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 20 || bytes[0] >> 4 != 4 || be(&bytes[2..]) != bytes.len() {
        return None;
    }
    let h = usize::from(bytes[0] & 15) * 4;
    if !(20..=bytes.len()).contains(&h) {
        return None;
    }
    let mut sum: u32 = bytes[..h]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|w| be(w) as u32)
        .sum();
    while sum > 65535 {
        sum = (sum & 65535) + (sum >> 16);
    }
    if sum != 65535 {
        return None;
    }
    if be(&bytes[6..]) & 0x3fff != 0 {
        return Some("фрагмент");
    }
    let rest = &bytes[h..];
    match bytes[9] {
        6 if rest.len() >= 20 && (20..=rest.len()).contains(&(usize::from(rest[12] >> 4) * 4)) => {
            Some("TCP")
        }
        17 if rest.len() >= 8 && be(&rest[4..]) == rest.len() => Some("UDP"),
        1 if rest.len() >= 4 => Some("ICMP"),
        _ => Some("IPv4"),
    }
}
fn parse(bytes: &[u8]) -> Option<Frame> {
    if bytes.len() < 4 || reflected(bytes, 0xffff) != 0xf0b8 {
        return None;
    }
    parse_body(&bytes[..bytes.len() - 2])
}

/// IVD stores normalized PPP frames without FCS or radio metadata.
pub fn from_capture(raw: &[u8]) -> Option<Frame> {
    if raw.len() > MAX + 1 || !raw.starts_with(&[255, 3]) {
        return None;
    }
    let f = parse_body(raw)?;
    (f.packet.as_deref() == Some(raw)).then_some(f)
}

fn parse_body(raw: &[u8]) -> Option<Frame> {
    let p = raw.strip_prefix(&[255, 3]).unwrap_or(raw);
    let (proto, body) = if p.first()? & 1 != 0 {
        (p[0] as usize, &p[1..])
    } else {
        (be(p.get(..2)?), &p[2..])
    };
    if proto & 1 == 0 {
        return None;
    }
    let control = body.len() >= 4 && be(&body[2..]) == body.len();
    let transport = if proto == 33 { ipv4(body) } else { None };
    let kind = match proto {
        0xc021 if control => "LCP",
        0x8021 if control => "IPCP",
        33 if transport.is_some() => "IPv4",
        _ => "PPP",
    };
    // Only validated control/IP frames can be exported. Exclude authentication.
    let packet = (kind != "PPP").then(|| {
        let mut frame = vec![255, 3, (proto >> 8) as u8, proto as u8];
        frame.extend(body);
        frame
    });
    Some(Frame {
        protocol: proto as u16,
        kind,
        size: body.len(),
        transport,
        packet,
    })
}
impl Streams {
    pub fn accept(&mut self, time: f64, hz: u64, frame: &[u8; 39]) -> Vec<Frame> {
        let mut found = Vec::new();
        if frame[0] != 4 || !crate::traffic::valid_iip(frame) {
            return found;
        }
        self.0.retain(|s| (0.0..2.0).contains(&(time - s.time)));
        let mut matches = self
            .0
            .iter()
            .enumerate()
            .filter(|(_, s)| s.hz.abs_diff(hz) <= 1400);
        let index = match matches.next() {
            Some((_, _)) if matches.next().is_some() => {
                self.0.retain(|s| s.hz.abs_diff(hz) > 1400);
                return found;
            }
            Some((n, _)) => n,
            None => {
                if self.0.len() >= 64 {
                    self.0.pop_front();
                }
                self.0.push_back(Stream::default());
                self.0.len() - 1
            }
        };
        let s = &mut self.0[index];
        let count = frame[4] as usize;
        if count == 0 || count > 31 || frame[5 + count..36].iter().any(|b| *b != 0) {
            self.0.remove(index);
            return found;
        }
        let seq = frame[1];
        let chunk = &frame[5..5 + count];
        if let Some((id, last)) = &s.previous {
            if *id == seq && chunk == last {
                return found;
            }
            if seq != id.wrapping_add(1) {
                s.partial = None;
                s.escape = false;
            }
        }
        s.previous = Some((seq, chunk.to_vec()));
        s.time = time;
        s.hz = hz;
        s.feed(chunk, &mut found);
        found
    }
}
impl Stream {
    fn feed(&mut self, chunk: &[u8], out: &mut Vec<Frame>) {
        for &b in chunk {
            if b == 0x7e {
                if !self.escape {
                    if let Some(f) = self.partial.as_deref().and_then(parse) {
                        out.push(f);
                    }
                }
                self.partial = Some(Vec::new());
                self.escape = false;
            } else if let Some(buf) = self.partial.as_mut() {
                if buf.len() >= MAX {
                    self.partial = None;
                    self.escape = false;
                    continue;
                }
                if self.escape {
                    buf.push(b ^ 0x20);
                    self.escape = false;
                } else if b == 0x7d {
                    self.escape = true;
                } else {
                    buf.push(b);
                }
            }
        }
    }
}

/// LINKTYPE_PPP. Timestamp of the closing flag, without the PPP FCS.
pub fn export(dir: &Path, us: u64, bytes: &[u8]) -> io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("network.pcap"))?;
    let len = file.metadata()?.len();
    if len == 0 {
        file.write_all(&PCAP_HEADER)?;
    }
    if len + bytes.len() as u64 + 16 > 64 * 1024 * 1024 {
        return Err(io::Error::other("Достигнут предел 64 МиБ"));
    }
    for v in [
        (us / 1_000_000) as u32,
        (us % 1_000_000) as u32,
        bytes.len() as u32,
        bytes.len() as u32,
    ] {
        file.write_all(&v.to_le_bytes())?;
    }
    file.write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_bad_ipv4() {
        assert_eq!(ipv4(&[0x45; 20]), None);
        assert!(parse(&[0; 15]).is_none());
    }
    #[test]
    fn crossing_escapes_and_invalid_fcs() {
        let mut body = vec![255, 3, 192, 33, 1, 126, 0, 4];
        body.extend((!reflected(&body, 65535)).to_le_bytes());
        let mut stream = Stream::default();
        let mut out = Vec::new();
        stream.feed(&[126, 255, 3, 192, 33, 1, 125], &mut out);
        stream.feed(&[94, 0, 4, body[8], body[9], 126], &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, "LCP");
        body[5] ^= 1;
        assert!(parse(&body).is_none());
        stream.feed(&[1, 2, 125, 126], &mut out);
        assert_eq!(out.len(), 1);
    }
}
