//! Check the PUBLIC middle training field only (3GPP TS 45.002, table
//! 5.2.3a, GMSK set 1). No traffic bits are demodulated by this module.
//! A match identifies a waveform, not its true RF origin or service.
use super::super::{sample, C};
use rustfft::{Fft, FftPlanner};
use std::{f32::consts::TAU, sync::Arc};

const TSC: [&[u8; 26]; 8] = [
    b"00100101110000100010010111",
    b"00101101110111100010110111",
    b"01000011101110100100001110",
    b"01000111101101000100011110",
    b"00011010111001000001101011",
    b"01001110101100000100111010",
    b"10100111110110001010011111",
    b"11101111000100101110111100",
];
const SYMBOL: f64 = 6. / 1_625_000.;
const FRAME: f64 = 1250. * SYMBOL;
const HALF: i32 = 88;
const STEP: f64 = SYMBOL / 4.;

#[derive(Clone, Copy, Debug)]
pub struct Match {
    pub tsc: u8,
    pub count: u8,
    pub min_pct: u8,
}

#[derive(Default, Clone, Copy)]
struct Hit {
    tsc: usize,
    score: f32,
    shift: i32,
}

pub(super) struct Matcher {
    fft: Arc<dyn Fft<f32>>,
    scratch: Vec<C>,
    sums: Vec<C>,
}

impl Matcher {
    pub fn new() -> Self {
        let fft = FftPlanner::new().plan_fft_forward(64);
        Self {
            scratch: vec![C::default(); fft.get_inplace_scratch_len()],
            fft,
            sums: vec![],
        }
    }

    pub fn check(&mut self, iq: &[u8], rate: u32, hz: f64, last: f64) -> Option<Match> {
        if rate < 1_000_000 || hz.abs() + 150_000. >= rate as f64 / 2. {
            return None;
        }
        // The 100 us gate samples a 48 us window, so the recorded centre
        // is approximately 26 us late. Use one common grid, no independent
        // time re-alignment after measuring the five middle fields.
        let hits: [Hit; 5] =
            std::array::from_fn(|i| self.search(iq, rate, hz, last - 26e-6 - i as f64 * FRAME));
        confirm(&hits)
    }

    fn search(&mut self, iq: &[u8], rate: u32, hz: f64, middle: f64) -> Hit {
        let fs = rate as f64;
        let begin = ((middle - 0.00015) * fs).floor();
        let end = ((middle + 0.00015) * fs).ceil();
        if begin < 0. || end > (iq.len() / 2) as f64 {
            return Hit::default();
        }
        let samples = iq[2 * begin as usize..2 * end as usize].as_chunks::<2>().0;
        self.sums.clear();
        let mut acc = C::default();
        self.sums.push(acc);
        let mut osc = C::new(1., 0.);
        let step = C::from_polar(1., -TAU * (hz / fs) as f32);
        for pair in samples {
            acc += sample(pair) * osc;
            self.sums.push(acc);
            osc *= step;
        }
        let mut best = Hit::default();
        let mut v = [C::default(); 64];
        let mut row = [C::default(); 26];
        let center = middle * fs - begin;
        for shift in -HALF..=HALF {
            let mut energy = 0.;
            for (i, dst) in row.iter_mut().enumerate() {
                let t = center + (f64::from(shift) * STEP + (i as f64 - 13.) * SYMBOL) * fs;
                let radius = 0.43 * SYMBOL * fs;
                let z = self.sums[(t + radius).round() as usize]
                    - self.sums[(t - radius).round() as usize];
                energy += z.norm_sqr();
                // De-rotate the nominal quarter cycle per symbol.
                *dst = match i % 4 {
                    0 => z,
                    1 => C::new(z.im, -z.re),
                    2 => -z,
                    _ => C::new(-z.im, z.re),
                };
            }
            if energy < 1e-8 {
                continue;
            }
            for (tsc, pattern) in TSC.iter().enumerate() {
                for (j, sign) in pattern.iter().enumerate() {
                    v[j] = if *sign == b'0' { row[j] } else { -row[j] };
                }
                v[26..].fill(C::default());
                self.fft.process_with_scratch(&mut v, &mut self.scratch);
                // Compensate for error in the wide-band energy centroid.
                let peak = v[..11]
                    .iter()
                    .chain(&v[54..])
                    .map(|z| z.norm_sqr())
                    .fold(0., f32::max);
                let score = peak / (26. * energy);
                if score > best.score {
                    best = Hit { tsc, score, shift };
                }
            }
        }
        best.score = best.score.sqrt();
        best
    }
}

fn confirm(hits: &[Hit]) -> Option<Match> {
    // At least three independent maxima must agree on code AND timing
    // within 2 quarter-symbol ticks of the same reference.
    hits.iter()
        .filter(|h| h.score >= 0.80)
        .filter_map(|anchor| {
            let mut count = 0;
            let mut min = 1.0_f32;
            for h in hits {
                if h.tsc == anchor.tsc && h.shift.abs_diff(anchor.shift) <= 2 && h.score >= 0.75 {
                    count += 1;
                    min = min.min(h.score);
                }
            }
            (count >= 3).then_some(Match {
                tsc: anchor.tsc as u8,
                count,
                min_pct: (100. * min).round() as u8,
            })
        })
        .max_by_key(|m| (m.count, m.min_pct))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_repeated_code_and_position() {
        let h = Hit {
            tsc: 5,
            shift: 5,
            score: 0.83,
        };
        assert!(confirm(&[h, h]).is_none());
        assert!(confirm(&[h, h, Hit { tsc: 6, ..h }]).is_none());
        assert!(confirm(&[h, h, Hit { shift: 8, ..h }]).is_none());
        assert!(confirm(&[h, h, Hit { score: 0.70, ..h }]).is_none());
        assert_eq!(confirm(&[h, h, Hit { shift: 4, ..h }]).unwrap().count, 3);
    }
    #[test]
    fn truncated_window_does_not_wrap() {
        let mut matcher = Matcher::new();
        assert!(matcher.check(&[], 12_000_000, 1_550_000., 0.005).is_none());
    }
}
