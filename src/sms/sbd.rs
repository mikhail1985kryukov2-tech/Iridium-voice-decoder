//! Downlink SBD transport after IDA CRC and fragment assembly.
//! Only the first segment gives a total. A continuation has no reliable
//! cross-channel identity, so ambiguous chains are never joined.
use serde::Serialize;
use std::collections::VecDeque;

const IDLE: f64 = 5.;
const DRIFT: u64 = 2_000;
const LIMIT: usize = 32;

#[derive(Default, Debug, Copy, Clone, Serialize)]
pub struct Stats {
    pub sbd_headers: u64,
    pub sbd_access: u64,
    pub sbd_segments: u64,
    pub sbd_bytes: u64,
    pub sbd_single: u64,
    pub sbd_multi: u64,
    pub sbd_complete: u64,
    pub sbd_delivered_bytes: u64,
    pub sbd_pending: u64,
    pub sbd_incomplete: u64,
    pub sbd_orphans: u64,
    pub sbd_duplicates: u64,
    pub sbd_conflicts: u64,
    pub sbd_invalid: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Access,
    Header,
    Invalid,
    Orphan,
    Duplicate,
    Conflict,
    Pending,
    Complete,
}

#[derive(Debug, Serialize)]
pub struct Event {
    pub state: State,
    pub index: Option<u8>,
    pub total: Option<u8>,
    pub segment_bytes: usize,
    pub complete_bytes: usize,
    #[serde(skip)]
    pub body: Option<Vec<u8>>,
}
impl Event {
    fn new(state: State) -> Self {
        Self {
            state,
            index: None,
            total: None,
            segment_bytes: 0,
            complete_bytes: 0,
            body: None,
        }
    }
    pub fn label(&self) -> &'static str {
        match self.state {
            State::Access => "Доступ SBD",
            State::Header => "Заг. SBD",
            State::Invalid => "Ошибка SBD",
            State::Orphan => "SBD без начала",
            State::Conflict => "Конфликт SBD",
            State::Duplicate => "Повтор SBD",
            State::Pending => "Часть SBD",
            State::Complete => "SBD",
        }
    }
}

struct Piece<'a> {
    index: u8,
    total: Option<u8>,
    body: &'a [u8],
}

fn parse(p: &[u8]) -> Result<Piece<'_>, State> {
    use State::*;
    // Two bytes contain only a discriminator and a message type. Access
    // decisions never carry the user data of a downlink transfer.
    let (offsets, total): (&[usize], Option<u8>) = match p {
        [0x76, 5, ..] => return Err(Access),
        [0x76, 8..=10] => return Err(Header),
        [0x76, 8, 0x20, _, _, n, ..] => (&[7, 9], Some(*n)),
        [0x76, 8, 0x26, _, _, n, ..] => (&[9], Some(*n)),
        [0x76, 9..=10, ..] => (&[2], None),
        _ => return Err(Invalid),
    };
    let mut empty = false;
    for &offset in offsets {
        let Some(rest) = p.get(offset..) else {
            continue;
        };
        if rest.is_empty() {
            empty = true;
            continue;
        }
        let [0x10, len, index, body @ ..] = rest else {
            continue;
        };
        if !matches!((p[1], *index), (8, 1) | (9, 2) | (10, 3..=255)) {
            continue;
        }
        if *len == 0 && body.is_empty() {
            return Err(Header);
        }
        // Never silently truncate a segment or guess what trailing bytes mean.
        if body.len() != usize::from(*len) || total == Some(0) {
            return Err(Invalid);
        }
        return Ok(Piece {
            index: *index,
            total,
            body,
        });
    }
    Err(if empty { Header } else { Invalid })
}

struct Chain {
    last: f64,
    hz: u64,
    first: Vec<u8>,
    parts: Vec<Option<Vec<u8>>>,
}

#[derive(Default)]
pub struct Receiver {
    pub stats: Stats,
    chains: Vec<Chain>,
    // Store only the few recent envelopes needed to recognise a retransmission.
    recent: VecDeque<(f64, u64, Vec<u8>)>,
    blocked: VecDeque<(f64, u64)>,
}

impl Receiver {
    pub fn expire(&mut self, now: f64) {
        let before = self.chains.len();
        self.chains
            .retain(|c| (0.0..=IDLE).contains(&(now - c.last)));
        self.stats.sbd_incomplete += (before - self.chains.len()) as u64;
        self.stats.sbd_pending = self.chains.len() as u64;
        // A complete first PDU includes the transfer header. In recorded
        // traffic identical retries can span several seconds. A tail has
        // no such identity and must not suppress a new transfer's tail.
        self.recent
            .retain(|(t, _, _)| (0.0..=IDLE).contains(&(now - t)));
        self.blocked
            .retain(|(t, _)| (0.0..=IDLE).contains(&(now - t)));
    }

    fn conflict(&mut self, time: f64, hz: u64) {
        self.stats.sbd_conflicts += 1;
        let old = self.chains.len();
        self.chains.retain(|c| c.hz.abs_diff(hz) >= DRIFT);
        self.stats.sbd_incomplete += (old - self.chains.len()) as u64;
        if self.blocked.len() >= LIMIT {
            self.blocked.pop_front();
        }
        self.blocked.push_back((time, hz));
    }

    pub fn receive(&mut self, time: f64, hz: u64, packet: &[u8]) -> Event {
        self.expire(time);
        let piece = match parse(packet) {
            Ok(p) => p,
            Err(s) => {
                match s {
                    State::Access => self.stats.sbd_access += 1,
                    State::Header => self.stats.sbd_headers += 1,
                    _ => self.stats.sbd_invalid += 1,
                }
                return Event::new(s);
            }
        };
        let mut event = Event {
            index: Some(piece.index),
            total: piece.total,
            segment_bytes: piece.body.len(),
            ..Event::new(State::Pending)
        };
        self.place(time, hz, packet, piece, &mut event);
        self.stats.sbd_pending = self.chains.len() as u64;
        match event.state {
            State::Duplicate => self.stats.sbd_duplicates += 1,
            State::Orphan => self.stats.sbd_orphans += 1,
            State::Invalid => self.stats.sbd_invalid += 1,
            State::Pending | State::Complete => {
                self.stats.sbd_segments += 1;
                self.stats.sbd_bytes += event.segment_bytes as u64;
                if let Some(body) = &event.body {
                    event.complete_bytes = body.len();
                    self.stats.sbd_complete += 1;
                    self.stats.sbd_delivered_bytes += body.len() as u64;
                    if event.total == Some(1) {
                        self.stats.sbd_single += 1;
                    } else {
                        self.stats.sbd_multi += 1;
                    }
                }
            }
            _ => {}
        }
        event
    }

    fn remember(&mut self, time: f64, hz: u64, packet: &[u8]) {
        if self.recent.len() >= 128 {
            self.recent.pop_front();
        }
        self.recent.push_back((time, hz, packet.to_vec()));
    }

    fn place(&mut self, time: f64, hz: u64, packet: &[u8], piece: Piece<'_>, event: &mut Event) {
        let repeat = self
            .recent
            .iter()
            .any(|(_, f, p)| f.abs_diff(hz) < DRIFT && p == packet);
        if piece.total == Some(1) {
            if repeat {
                event.state = State::Duplicate;
                return;
            }
            self.remember(time, hz, packet);
            event.state = State::Complete;
            event.body = Some(piece.body.to_vec());
            return;
        }
        if self.blocked.iter().any(|(_, f)| f.abs_diff(hz) < DRIFT) {
            self.stats.sbd_conflicts += 1;
            event.state = State::Conflict;
            return;
        }
        let mut near = self
            .chains
            .iter()
            .enumerate()
            .filter(|(_, c)| c.hz.abs_diff(hz) < DRIFT)
            .map(|(i, _)| i);
        let pos = near.next();
        if near.next().is_some() {
            self.conflict(time, hz);
            event.state = State::Conflict;
            return;
        }
        if let Some(total) = piece.total {
            if let Some(i) = pos {
                if self.chains[i].first == packet {
                    event.state = State::Duplicate;
                } else {
                    self.conflict(time, hz);
                    event.state = State::Conflict;
                }
                return;
            }
            if repeat {
                event.state = State::Duplicate;
                return;
            }
            if self.chains.len() >= LIMIT {
                self.stats.sbd_incomplete += 1;
                event.state = State::Conflict;
                self.conflict(time, hz);
                return;
            }
            let mut parts = vec![None; total as usize];
            parts[0] = Some(piece.body.to_vec());
            self.chains.push(Chain {
                last: time,
                hz,
                first: packet.to_vec(),
                parts,
            });
            return;
        }
        let Some(i) = pos else {
            event.state = if repeat {
                State::Duplicate
            } else {
                State::Orphan
            };
            return;
        };
        let c = &mut self.chains[i];
        event.total = Some(c.parts.len() as u8);
        let Some(slot) = c.parts.get_mut(usize::from(piece.index) - 1) else {
            event.state = State::Invalid;
            return;
        };
        if let Some(previous) = slot {
            if previous == piece.body {
                event.state = State::Duplicate;
            } else {
                self.conflict(time, hz);
                event.state = State::Conflict;
            }
            return;
        }
        *slot = Some(piece.body.to_vec());
        c.last = time;
        c.hz = hz;
        if c.parts.iter().any(Option::is_none) {
            return;
        }
        let c = self.chains.swap_remove(i);
        self.remember(time, hz, &c.first);
        self.remember(time, hz, packet);
        event.state = State::Complete;
        event.body = Some(c.parts.into_iter().flatten().flatten().collect());
    }
}

#[cfg(test)]
mod tests;
