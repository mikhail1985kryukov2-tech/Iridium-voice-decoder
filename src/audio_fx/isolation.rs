//! Conservative speech-only listening. Input and output use 8 kHz mono.
//! Unlike studio "Noise", no dry signal is ever mixed into this path.
use super::{lowpass, BLOCK, CEILING, FACTOR, FRAME, RADIUS, TAPS};
use nnnoiseless::DenoiseState;
use std::collections::VecDeque;

const PRE_ROLL: usize = 4; // 40 ms to keep initial consonants
const START: f32 = 0.48;
const KEEP: f32 = 0.24;
const CONFIRM: u8 = 3;
const RELEASE: usize = PRE_ROLL + 9;

// An upsampled 8 kHz noise burst can fool a model trained at 48 kHz.
// Require evidence of pitch in the *unprocessed* 30 ms window as well.
// A single stationary sine has an almost exact second-order recurrence.
fn voiced(input: &[f32; BLOCK * 3]) -> bool {
    let mean = input.iter().sum::<f32>() / input.len() as f32;
    let x = input.map(|v| v - mean);
    let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
    let energy = dot(&x, &x);
    if energy < 40.0 * 40.0 * x.len() as f32 {
        return false;
    }
    let middle = &x[1..x.len() - 1];
    let c = dot(middle, middle);
    if c < 1.0 {
        return false;
    }
    let k = (dot(&x[2..], middle) + dot(&x, middle)) / c;
    let residue = x
        .windows(3)
        .map(|v| (v[0] + v[2] - k * v[1]).powi(2))
        .sum::<f32>();
    if residue < 0.0001 * energy {
        return false;
    }
    (20..=114).any(|lag| {
        let a = &x[..x.len() - lag];
        let b = &x[lag..];
        let r = dot(a, b);
        r > 0.0 && r * r > 0.38 * 0.38 * dot(a, a) * dot(b, b)
    })
}

#[derive(Default)]
struct Gate {
    before: VecDeque<[f32; BLOCK]>,
    hits: u8,
    hold: usize,
    gain: f32,
}

impl Gate {
    fn push(&mut self, audio: [f32; BLOCK], probability: f32) -> Option<[i16; BLOCK]> {
        let energetic = audio.iter().map(|x| x * x).sum::<f32>() > 18.0 * 18.0 * BLOCK as f32;
        let speech = probability.is_finite() && energetic;
        if speech && probability >= START {
            self.hits = self.hits.saturating_add(1);
        } else {
            self.hits = 0;
        }
        if self.hits >= CONFIRM || (self.hold > 0 && speech && probability >= KEEP) {
            self.hold = RELEASE;
        } else {
            self.hold = self.hold.saturating_sub(1);
        }
        self.before.push_back(audio);
        if self.before.len() <= PRE_ROLL {
            return None;
        }
        let block = self.before.pop_front()?;
        let delta = if self.hold > 0 {
            1.0 / 40.0
        } else {
            -1.0 / 40.0
        };
        Some(block.map(|x| {
            self.gain = (self.gain + delta).clamp(0.0, 1.0);
            if !x.is_finite() || self.gain == 0.0 {
                return 0;
            }
            (x * self.gain * 1.3).round().clamp(-CEILING, CEILING) as i16
        }))
    }
}

/// One model per continuous series, never one per radio packet. Both FIRs
/// are centred. One block of look-ahead for interpolation, one block of
/// network delay and one for decimation, then the short speech pre-roll.
pub(crate) struct Isolator {
    model: Box<DenoiseState<'static>>,
    taps: [f32; TAPS],
    history: [f32; BLOCK * 3],
    wet: [f32; FRAME * 3],
    prob: f32,
    pending: Vec<i16>,
    ticks: usize,
    owed: usize,
    gate: Gate,
}

impl Default for Isolator {
    fn default() -> Self {
        Self {
            model: DenoiseState::new(),
            taps: lowpass(),
            history: [0.; BLOCK * 3],
            wet: [0.; FRAME * 3],
            prob: 0.,
            pending: Vec::with_capacity(BLOCK),
            ticks: 0,
            owed: 0,
            gate: Gate::default(),
        }
    }
}

impl Isolator {
    fn step(&mut self, out: &mut Vec<i16>) {
        // Zero padding at either end of a pure tone can resemble an onset.
        // Flush the filter normally but only detect speech on real windows.
        let full = self.ticks >= 2 && self.pending.len() == BLOCK;
        self.history.copy_within(BLOCK.., 0);
        self.history[2 * BLOCK..].fill(0.);
        for (x, v) in self.history[2 * BLOCK..]
            .iter_mut()
            .zip(self.pending.drain(..))
        {
            *x = f32::from(v);
        }
        self.ticks += 1;
        if self.ticks == 1 {
            return;
        }
        let mut up = [0.0; FRAME];
        for (i, y) in up.iter_mut().enumerate() {
            let center = BLOCK + i / FACTOR + RADIUS / FACTOR;
            for k in (i % FACTOR..TAPS).step_by(FACTOR) {
                *y += self.history[center - k / FACTOR] * self.taps[k];
            }
            *y *= FACTOR as f32;
        }
        self.wet.copy_within(FRAME.., 0);
        let probability = self.prob;
        let score = self.model.process_frame(&mut self.wet[2 * FRAME..], &up);
        self.prob = if full && score >= KEEP && voiced(&self.history) {
            score
        } else {
            0.0
        };
        if self.ticks <= 3 {
            return;
        }
        let block = std::array::from_fn(|i| {
            let start = FRAME + i * FACTOR - RADIUS;
            self.wet[start..start + TAPS]
                .iter()
                .zip(&self.taps)
                .map(|(x, w)| x * w)
                .sum()
        });
        if let Some(chunk) = self.gate.push(block, probability) {
            let len = self.owed.min(BLOCK);
            out.extend_from_slice(&chunk[..len]);
            self.owed -= len;
        }
    }

    pub(crate) fn push(&mut self, mut samples: &[i16], out: &mut Vec<i16>) {
        self.owed += samples.len();
        while !samples.is_empty() {
            let n = samples.len().min(BLOCK - self.pending.len());
            self.pending.extend_from_slice(&samples[..n]);
            samples = &samples[n..];
            if self.pending.len() == BLOCK {
                self.step(out);
            }
        }
    }

    pub(crate) fn finish(mut self, out: &mut Vec<i16>) {
        while self.owed != 0 {
            self.step(out);
        }
    }
}

pub(super) fn isolate(input: &[i16]) -> Vec<i16> {
    let mut out = Vec::with_capacity(input.len());
    let mut at = 0;
    while at < input.len() {
        let mut end = at;
        let mut zeros = 0;
        while end < input.len() {
            zeros = if input[end] == 0 { zeros + 1 } else { 0 };
            end += 1;
            if zeros == super::GAP {
                break;
            }
        }
        let speech_end = if zeros == super::GAP {
            end - zeros
        } else {
            end
        };
        if speech_end > at {
            let mut voice = Isolator::default();
            voice.push(&input[at..speech_end], &mut out);
            voice.finish(&mut out);
        }
        while end < input.len() && input[end] == 0 {
            end += 1;
        }
        out.resize(end, 0);
        at = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn confidence_gate_needs_multiple_frames_and_then_closes() {
        let mut gate = Gate::default();
        for n in 0..15 {
            let prob = if n == 7 { 0.98 } else { 0.1 };
            assert!(gate
                .push([1800.; BLOCK], prob)
                .is_none_or(|b| b == [0; BLOCK]));
        }
        for _ in 0..3 {
            gate.push([1800.; BLOCK], 0.9);
        }
        assert!(gate
            .push([1800.; BLOCK], 0.5)
            .unwrap()
            .iter()
            .any(|&s| s > 0));
        for _ in 0..RELEASE + 1 {
            gate.push([1800.; BLOCK], 0.0);
        }
        assert_eq!(gate.push([1800.; BLOCK], f32::NAN), Some([0; BLOCK]));
    }

    #[test]
    fn streaming_delay_is_bounded_and_tail_is_exact() {
        let mut f = Isolator::default();
        let mut out = vec![];
        f.push(&[0; 720], &mut out);
        assert_eq!(out.len(), 720 - (3 + PRE_ROLL) * BLOCK);
        f.push(&[0; 361], &mut out);
        f.finish(&mut out);
        assert_eq!(out, vec![0; 1081]);
    }

    #[test]
    fn input_chunk_boundaries_do_not_change_output() {
        let pcm: Vec<_> = (0..7891)
            .map(|i| ((i * 271) % 3011 - 1500) as i16)
            .collect();
        let mut chunks = Isolator::default();
        let mut out = vec![];
        for part in pcm.chunks(360) {
            chunks.push(part, &mut out);
        }
        chunks.finish(&mut out);
        assert_eq!(out, isolate(&pcm));
        assert_eq!(out.len(), pcm.len());
    }
}
