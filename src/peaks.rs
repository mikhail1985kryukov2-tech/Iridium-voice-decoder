//! Transient markers for the max-hold spectrum. No IQ or decoder state is used.
use crate::spectrum::{Row, N};
use std::ops::Range;

const MID: usize = N / 2;
const HISTORY: usize = 15;
const MAX_MARKS: usize = 8;

#[derive(Default)]
pub struct Peaks {
    tuning: (u64, u32, u32),
    history: Vec<[f32; HISTORY]>,
    stored: usize,
    cursor: usize,
    previous: Vec<bool>,
}

// Keep two bins clear of either filter edge and of the zero-IF spur.
fn bands(rate: u32, bandwidth: u32) -> Option<[Range<usize>; 2]> {
    if rate == 0 {
        return None;
    }
    let width = if bandwidth == 0 {
        rate
    } else {
        bandwidth.min(rate)
    };
    let half = (u64::from(width) * MID as u64 / u64::from(rate)) as usize;
    if half < 12 {
        return None;
    }
    Some([MID - half + 2..MID - 2, MID + 3..MID + half - 1])
}

fn median(values: &mut [f32]) -> f32 {
    let mid = values.len() / 2;
    *values.select_nth_unstable_by(mid, f32::total_cmp).1
}

fn frequency(center_hz: u64, rate: u32, bin: f32) -> u64 {
    let offset = (f64::from(bin) - MID as f64) * f64::from(rate) / N as f64;
    center_hz.saturating_add_signed(offset.round() as i64)
}

impl Peaks {
    /// Return the strongest transient groups in Hz. Relearn the background on retune.
    pub fn update(&mut self, row: &Row, center_hz: u64, rate: u32, bandwidth: u32) -> Vec<u64> {
        let Some(spans) = bands(rate, bandwidth) else {
            *self = Self::default();
            return Vec::new();
        };
        let tuning = (center_hz, rate, bandwidth);
        if self.tuning != tuning {
            *self = Self {
                tuning,
                history: vec![[0.0; HISTORY]; N],
                previous: vec![false; N],
                ..Self::default()
            };
        }
        let bins = || spans.iter().cloned().flatten();
        if bins().any(|i| !row[i].is_finite()) || bins().all(|i| row[i] <= -120.0) {
            self.previous.fill(false);
            return Vec::new();
        }

        // A per-bin running median retains the filter shape and stationary carriers.
        // Measure the incoming row against past rows only.
        let warm = self.stored >= 3;
        let mut delta = [0.0; N];
        for i in bins() {
            if warm {
                let mut past = self.history[i];
                delta[i] = row[i] - median(&mut past[..self.stored]);
            }
            self.history[i][self.cursor] = row[i];
        }
        self.cursor = (self.cursor + 1) % HISTORY;
        self.stored = (self.stored + 1).min(HISTORY);
        if !warm {
            return Vec::new();
        }

        // Reject common gain changes. Median absolute deviation is insensitive
        // to a few large bursts and tracks changes in the display noise level.
        let mut sample: Vec<_> = bins().map(|i| delta[i]).collect();
        let shift = median(&mut sample);
        for d in &mut sample {
            *d = (*d - shift).abs();
        }
        let sigma = (1.4826 * median(&mut sample)).max(1.0);
        for i in bins() {
            delta[i] -= shift;
        }

        let bin_hz = rate as f32 / N as f32;
        let gap = (6_000.0 / bin_hz).round().clamp(1.0, 6.0) as usize;
        let flank = (48_000.0 / bin_hz).ceil().clamp(6.0, 48.0) as usize;
        let max_width = (120_000.0 / bin_hz).ceil().max(8.0) as usize;
        let low = (2.1 * sigma).max(2.6);
        let support = (3.0 * sigma).max(4.0);
        let mut marks = Vec::new();
        for span in &spans {
            let mut first = span.start;
            while first < span.end {
                if delta[first] < low {
                    first += 1;
                    continue;
                }
                // Hysteresis with a small gap allowance keeps a modulated
                // channel together even if individual bins fade.
                let mut last = first;
                let mut peak = first;
                let mut count = 0;
                let mut i = first;
                while i < span.end && i <= last + gap + 1 {
                    if delta[i] >= low {
                        last = i;
                        if delta[i] > delta[peak] {
                            peak = i;
                        }
                        count += usize::from(delta[i] >= support);
                    }
                    i += 1;
                }
                let repeated = self.previous[first.saturating_sub(1)..=last + 1].contains(&true);
                let threshold = if repeated || count >= 2 {
                    (3.5 * sigma).max(4.8)
                } else {
                    (5.0 * sigma).max(7.0)
                };
                if last - first < max_width && delta[peak] >= threshold {
                    let left = first.saturating_sub(1).max(span.start);
                    let right = (last + 2).min(span.end);
                    let a = left.saturating_sub(flank).max(span.start);
                    let b = (right + flank).min(span.end);
                    // Interpolate between sideband medians on a sloping filter.
                    // Near an edge only the interior side may be usable.
                    let mut side = |range: Range<usize>| {
                        sample.clear();
                        sample.extend_from_slice(&row[range]);
                        (sample.len() >= 3).then(|| median(&mut sample))
                    };
                    let floor = match (side(a..left), side(right..b)) {
                        (Some(l), Some(r)) => {
                            let t =
                                (2 * peak + 1 - a - left) as f32 / (right + b - a - left) as f32;
                            Some(l + t * (r - l))
                        }
                        (l, r) => l.or(r),
                    };
                    if let Some(level) = floor {
                        let score = delta[peak].min(row[peak] - level);
                        if score >= threshold {
                            let bin = position(row, &delta, first, last, peak, low);
                            marks.push((score, frequency(center_hz, rate, bin)));
                        }
                    }
                }
                first = last + 1;
            }
        }
        for i in bins() {
            self.previous[i] = delta[i] >= support;
        }
        marks.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        marks
            .into_iter()
            .take(MAX_MARKS)
            .map(|(_, hz)| hz)
            .collect()
    }
}

fn position(row: &Row, delta: &Row, first: usize, last: usize, peak: usize, low: f32) -> f32 {
    if last - first <= 2 {
        // Parabolic interpolation in dB for a resolved Hann main lobe.
        let l = row[peak - 1];
        let p = row[peak];
        let r = row[peak + 1];
        if p > l && p > r {
            return peak as f32 + 0.5 * (r - l) / (2.0 * p - l - r);
        }
        return peak as f32;
    }
    // Weight in dB so one hot subcarrier does not dominate a wider group.
    let mut moment = 0.0;
    let mut total = 0.0;
    for (offset, &value) in delta[first..=last].iter().enumerate() {
        let weight = (value - low).max(0.0);
        moment += offset as f32 * weight;
        total += weight;
    }
    first as f32 + moment / total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_exclude_edges_and_dc() {
        assert!(bands(0, 0).is_none());
        assert!(bands(4_000_000, 1_000).is_none());
        assert_eq!(bands(4_000_000, 0), bands(4_000_000, 6_000_000));
        let [left, right] = bands(4_000_000, 2_000_000).unwrap();
        assert_eq!(left, 258..510);
        assert_eq!(right, 515..767);
    }

    #[test]
    fn frequency_uses_sample_rate_and_shifted_bins() {
        assert_eq!(frequency(1_625_500_000, 4_000_000, 672.0), 1_626_125_000);
        assert_eq!(frequency(1_625_500_000, 2_048_000, 511.5), 1_625_499_000);
        assert_eq!(frequency(0, 4_000_000, 0.0), 0);
    }
}
