//! Session-local ACARS reassembly after SBD, BCS, framing and character parity.
//! Times are relative to the recording. A change of RF carrier is not a new conversation.
use super::Block;
use serde::Serialize;
use std::collections::VecDeque;

const LIMIT: usize = 64;
const MAX_PARTS: usize = 26;
const RETRY_SECS: f64 = 30.;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Single,
    Pending,
    Joined,
    Duplicate,
    Gap,
    Conflict,
    Unlinked,
    Incomplete,
}

#[derive(Clone, Debug)]
pub struct Result {
    pub id: u64,
    pub state: State,
    pub ids: String,
    pub text: String,
}

#[derive(PartialEq, Eq, Clone)]
struct Key {
    address: String,
    mode: char,
    label: String,
    // Digit block identifiers use the message number and flight from
    // the repeated 10-character air-to-ground text header.
    flight_message: Option<String>,
}

struct Part<'a> {
    key: Key,
    seq: u8,
    payload: &'a str,
    more: bool,
}

fn part(b: &Block) -> Option<Part<'_>> {
    let address = b.address.trim_matches(['.', ' ']);
    if b.parity_errors != 0
        || b.ping
        || b.text.is_empty()
        || b.text_bytes > 220
        || !b.text.is_ascii()
        || address.is_empty()
        || !address
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        || !address.bytes().any(|c| c.is_ascii_alphanumeric())
    {
        return None;
    }
    let (seq, payload, flight_message) = if b.block_id.is_ascii_digit() {
        let (header, rest) = b.text.split_at_checked(10)?;
        let seq = header.as_bytes()[3];
        if !seq.is_ascii_uppercase()
            || !header[..3].bytes().all(|c| c.is_ascii_alphanumeric())
            || !header[4..]
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b' ' | b'-'))
            || rest.is_empty()
        {
            return None;
        }
        (seq, rest, Some(format!("{}{}", &header[..3], &header[4..])))
    } else if b.block_id.is_ascii_alphabetic() {
        (b.block_id, b.text.as_str(), None)
    } else {
        return None;
    };
    Some(Part {
        key: Key {
            address: b.address.clone(),
            mode: b.mode,
            label: b.label.clone(),
            flight_message,
        },
        seq,
        payload,
        more: b.continued,
    })
}

fn next(prev: u8) -> u8 {
    match prev {
        b'Z' => b'A',
        b'z' => b'a',
        _ => prev + 1,
    }
}

pub(super) fn h1_header(s: &str) -> Option<&str> {
    let n = match s.as_bytes() {
        [b'-', b' ', b'#', a, b, ..] if a.is_ascii_alphanumeric() && b.is_ascii_alphanumeric() => 5,
        [b'#', a, b, b'B', ..] if a.is_ascii_alphanumeric() && b.is_ascii_alphanumeric() => 4,
        _ => return None,
    };
    let mfi = matches!(&s.as_bytes()[n..],[b'/', a,b,b' ',..] if a.is_ascii_alphanumeric() && b.is_ascii_alphanumeric());
    s.get(..n + if mfi { 4 } else { 0 })
}

// A repeated SITA application address marks a new bulletin. In particular,
// a missed ETX must not glue two airport reports together.
fn bulletin(s: &str) -> bool {
    s.trim_start()
        .strip_prefix('/')
        .and_then(|v| v.split_once('/'))
        .and_then(|(v, _)| v.split_once('.'))
        .is_some_and(|(address, app)| {
            address.len() == 7
                && app.len() == 3
                && address
                    .bytes()
                    .chain(app.bytes())
                    .all(|b| b.is_ascii_alphanumeric())
        })
}

pub fn single_payload(b: &Block) -> &str {
    if b.block_id.is_ascii_digit() {
        if let Some(p) = part(b).filter(|p| p.seq == b'A') {
            return p.payload;
        }
    }
    &b.text
}

struct Chain {
    id: u64,
    key: Key,
    since: f64,
    chunks: Vec<(u8, String)>,
    blocked: bool,
}
impl Chain {
    fn lifetime(&self) -> f64 {
        if self.key.flight_message.is_some() {
            1260.
        } else {
            280.
        }
    }
    fn ids(&self) -> String {
        self.chunks
            .iter()
            .map(|(seq, _)| char::from(*seq))
            .collect()
    }
    fn joined(&self) -> String {
        let mut s = self.chunks[0].1.clone();
        let prefix = (self.key.label == "H1")
            .then(|| h1_header(&self.chunks[0].1))
            .flatten();
        for (_, v) in self.chunks.iter().skip(1) {
            s.push_str(prefix.and_then(|p| v.strip_prefix(p)).unwrap_or(v));
        }
        s
    }
}

#[derive(Default)]
pub struct Assembler {
    active: VecDeque<Chain>,
    completed: VecDeque<(f64, Chain)>,
    retired: Vec<u64>,
}
impl Assembler {
    pub fn pending(&self) -> usize {
        self.active.iter().filter(|c| !c.blocked).count()
    }
    pub fn retired(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.retired)
    }
    pub fn expire(&mut self, now: f64) {
        self.active.retain(|c| {
            let keep = (0.0..=c.lifetime()).contains(&(now - c.since));
            if !keep && !c.blocked {
                self.retired.push(c.id);
            }
            keep
        });
        self.completed
            .retain(|(t, _)| (0.0..=RETRY_SECS).contains(&(now - *t)));
    }
    /// Do not issue speculative completions across a hole. Discard the
    /// remaining suffix for that key until ETX or the original timeout.
    pub fn accept(&mut self, now: f64, id: u64, b: &Block) -> Result {
        self.expire(now);
        let raw = |state| Result {
            id,
            state,
            ids: if b.block_id.is_ascii_graphic() {
                char::from(b.block_id).into()
            } else {
                String::new()
            },
            text: b.text.clone(),
        };
        let Some(p) = part(b) else {
            return raw(if b.continued {
                State::Unlinked
            } else {
                State::Single
            });
        };
        if let Some((_, c)) = self.completed.iter().find(|(_, c)| {
            c.key == p.key
                && c.chunks.iter().enumerate().any(|(i, (seq, data))| {
                    *seq == p.seq && data == p.payload && p.more == (i + 1 < c.chunks.len())
                })
        }) {
            return Result {
                id: c.id,
                state: State::Duplicate,
                ids: c.ids(),
                text: String::new(),
            };
        }
        let Some(index) = self.active.iter().position(|c| c.key == p.key) else {
            if p.key.flight_message.is_some() && p.seq != b'A' {
                return raw(State::Gap);
            }
            if !p.more {
                return raw(State::Single);
            }
            if self.active.len() >= LIMIT {
                if let Some(old) = self.active.pop_front().filter(|c| !c.blocked) {
                    self.retired.push(old.id);
                }
            }
            let ids = char::from(p.seq).to_string();
            self.active.push_back(Chain {
                id,
                key: p.key,
                since: now,
                chunks: vec![(p.seq, p.payload.into())],
                blocked: false,
            });
            return Result {
                id,
                state: State::Pending,
                ids,
                text: p.payload.into(),
            };
        };
        let c = &mut self.active[index];
        if c.blocked {
            if !p.more {
                self.active.remove(index);
            }
            return raw(State::Gap);
        }
        let same = c.chunks.iter().find(|(seq, _)| *seq == p.seq);
        if p.more && same.is_some_and(|(_, data)| data == p.payload) {
            return Result {
                id: c.id,
                state: State::Duplicate,
                ids: c.ids(),
                text: String::new(),
            };
        }
        let prefix_conflict = (bulletin(&c.chunks[0].1) && bulletin(p.payload))
            || c.key.label == "H1"
                && h1_header(p.payload).is_some()
                && h1_header(&c.chunks[0].1) != h1_header(p.payload);
        let out_of_order = next(c.chunks.last().unwrap().0) != p.seq;
        if same.is_some() || prefix_conflict || out_of_order || c.chunks.len() >= MAX_PARTS {
            let state = if prefix_conflict || same.is_some() {
                State::Conflict
            } else {
                State::Gap
            };
            self.retired.push(c.id);
            if p.more {
                c.blocked = true;
                c.chunks.clear();
            } else {
                self.active.remove(index);
            }
            return raw(state);
        }
        c.chunks.push((p.seq, p.payload.into()));
        let answer = Result {
            id: c.id,
            state: if p.more {
                State::Pending
            } else {
                State::Joined
            },
            ids: c.ids(),
            text: c.joined(),
        };
        if !p.more {
            if self.completed.len() >= LIMIT {
                self.completed.pop_front();
            }
            self.completed
                .push_back((now, self.active.remove(index).unwrap()));
        }
        answer
    }
}

#[cfg(test)]
mod tests;
