//! Timing and bandwidth evidence only. A periodic burst is not an
//! identification of a protocol or a decoded radio frame.
use super::{fft_width, C};
mod training;
use std::collections::VecDeque;
pub use training::Match;

const PERIOD_US: u64 = 4615;
const TOLERANCE_US: u64 = 180;
const WIDTH: usize = 12;
const STEP: usize = 4;

pub struct Detector {
    tick: u64,
    first_hz: f64,
    bin_hz: f64,
    power: Vec<f32>,
    gates: Vec<Gate>,
    trains: Vec<Train>,
    pub events: VecDeque<(f64, u64, Option<Match>)>,
}

impl Detector {
    pub fn new(rate: u32, center: u64, low: u64, high: u64) -> Self {
        let n = fft_width(rate as usize);
        let bin_hz = rate as f64 / n as f64;
        // Require an entire analysis window inside both the selected band
        // and the sampled spectrum. Do not wrap across Nyquist.
        let limit = center.saturating_sub(low).min(high.saturating_sub(center));
        let half = ((limit as f64 / bin_hz) as usize).min(n / 2);
        let bins = 2 * half;
        let gates = (WIDTH..=bins)
            .step_by(STEP)
            .map(|_| Gate::default())
            .collect();
        Self {
            tick: 0,
            first_hz: center as f64 - half as f64 * bin_hz,
            bin_hz,
            power: vec![0.; bins],
            gates,
            trains: Vec::new(),
            events: VecDeque::new(),
        }
    }

    pub(super) fn observe(&mut self, fft: &[C]) {
        let half = self.power.len() / 2;
        let (left, right) = self.power.split_at_mut(half);
        for (dst, x) in left.iter_mut().zip(&fft[fft.len() - half..]) {
            *dst = x.norm_sqr();
        }
        for (dst, x) in right.iter_mut().zip(fft) {
            *dst = x.norm_sqr();
        }
        // 0.1 ms per observation. Store only this spectrum and the sums
        // of active flashes, never a full block of fine-resolution spectra.
        for (i, (gate, bins)) in self
            .gates
            .iter_mut()
            .zip(self.power.windows(WIDTH).step_by(STEP))
            .enumerate()
        {
            let Some((duration, center, weight)) = gate.update(bins) else {
                continue;
            };
            let hz = self.first_hz + (i * STEP) as f64 * self.bin_hz + center * self.bin_hz;
            let us = self.tick * 100 - duration * 50;
            if let Some(carrier) = track(&mut self.trains, us, hz, weight) {
                if self.events.len() >= 4096 {
                    self.events.pop_front();
                }
                self.events.push_back((us as f64 / 1e6, carrier, None));
            }
        }
        self.tick += 1;
    }

    /// Analyse only timing-qualified trains. The block is borrowed from
    /// the demodulator and no samples survive beyond the current job.
    pub fn refine(&mut self, iq: &[u8], rate: u32, center: u64, origin: f64) {
        if self.events.is_empty() {
            return;
        }
        let mut matcher = training::Matcher::new();
        for (t, hz, result) in &mut self.events {
            *result = matcher.check(iq, rate, *hz as f64 - center as f64, *t - origin);
        }
    }
}

// Each 12-bin (~250 kHz) window overlaps the next by eight bins. Hysteresis
// prevents one weaker spectrum from splitting a single flash into two.
#[derive(Default)]
struct Gate {
    floor: f32,
    duration: u64,
    energy: [f32; WIDTH],
}

impl Gate {
    fn update(&mut self, bins: &[f32]) -> Option<(u64, f64, f64)> {
        let sum = bins.iter().sum::<f32>();
        if self.floor == 0. {
            self.floor = sum.max(1e-8);
            return None;
        }
        let threshold = if self.duration == 0 { 3.2 } else { 2.2 };
        // Limit the influence of brief high-power excursions on the floor.
        self.floor += (sum.min(1.5 * self.floor) - self.floor) * 0.025;
        if sum > self.floor * threshold {
            self.duration += 1;
            if self.duration <= 9 {
                for (e, x) in self.energy.iter_mut().zip(bins) {
                    *e += x;
                }
            }
            return None;
        }
        if self.duration == 0 {
            return None;
        }
        let duration = std::mem::take(&mut self.duration);
        let mut energy = std::mem::take(&mut self.energy);
        if !(3..=9).contains(&duration) {
            return None;
        }
        let baseline = self.floor * duration as f32 / WIDTH as f32;
        for x in &mut energy {
            *x = (*x - baseline).max(0.);
        }
        let (center, weight) = footprint(energy)?;
        Some((duration, center, weight))
    }
}

fn footprint(energy: [f32; WIDTH]) -> Option<(f64, f64)> {
    // At ~20.8 kHz/bin, require distributed energy across at least six
    // bins, including adjacent bins. Reject single tones and flat spikes.
    let peak = energy.iter().copied().fold(0., f32::max);
    let occupied = |x: &f32| *x > peak * 0.1;
    if energy.iter().filter(|x| occupied(x)).count() < 6
        || !energy.windows(4).any(|w| w.iter().all(occupied))
    {
        return None;
    }
    let mut total = 0.;
    let mut moment = 0.;
    let mut square = 0.;
    for (i, &weight) in energy.iter().enumerate() {
        let k = i as f64;
        total += f64::from(weight);
        moment += k * f64::from(weight);
        square += k * k * f64::from(weight);
    }
    let center = moment / total;
    let variance = square / total - center * center;
    // Allow some drift around the central four bins. A neighboring gate
    // may see the same flash, so merge close measurements before counting.
    ((center - 5.5).abs() <= 2.5 && (2.25..=9.0).contains(&variance)).then_some((center, total))
}

struct Train {
    first: u64,
    last: u64,
    count: u64,
    hz: f64,
    weight: f64,
}

fn track(trains: &mut Vec<Train>, us: u64, hz: f64, power: f64) -> Option<u64> {
    // The end of a wider flash can be observed several ticks later.
    trains.retain(|t| us.saturating_sub(t.last) <= PERIOD_US + 600);
    if let Some(t) = trains.iter_mut().find(|t| (t.hz - hz).abs() < 50_000.) {
        if us <= t.last + 500 {
            return None;
        }
        let gap = us - t.last;
        // Check the individual intervals AND elapsed time over the full
        // five-flash sequence. This rejects a steady train at e.g. 4.5 ms.
        if gap.abs_diff(PERIOD_US) <= TOLERANCE_US
            && (t.count >= 5 || (us - t.first).abs_diff(t.count * PERIOD_US) <= TOLERANCE_US)
        {
            t.last = us;
            t.count += 1;
            t.weight += power;
            t.hz += (hz - t.hz) * power / t.weight;
            return (t.count == 5).then_some(t.hz.round() as u64);
        }
        *t = Train {
            first: us,
            last: us,
            count: 1,
            hz,
            weight: power,
        };
    } else {
        trains.push(Train {
            first: us,
            last: us,
            count: 1,
            hz,
            weight: power,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifth_flash_only_even_across_a_second_boundary() {
        let mut trains = Vec::new();
        let hz = 1_622_800_000.;
        let times = [987_000, 991_600, 996_200, 1_000_850, 1_005_450, 1_010_100];
        for (i, us) in times.into_iter().enumerate() {
            let result = track(&mut trains, us, hz, 1.);
            assert_eq!(result, (i == 4).then_some(hz as u64));
            assert_eq!(track(&mut trains, us + 100, hz + 1200., 1.), None);
        }
    }

    #[test]
    fn rejects_wrong_spacing_missing_flashes_and_frequency_changes() {
        for delta in [4400, 4500, 4700, 4800, 9230] {
            let mut trains = Vec::new();
            for i in 0..15 {
                assert_eq!(track(&mut trains, i * delta, 1_622_800_000., 1.), None);
            }
        }
        let mut trains = Vec::new();
        for i in 0..8 {
            let hz = 1_622_800_000. + (i % 2) as f64 * 190_000.;
            assert_eq!(track(&mut trains, i * PERIOD_US, hz, 1.), None);
        }
    }

    #[test]
    fn width_and_duration_use_power_metadata_only() {
        let spread = [0., 0., 1., 2., 3., 4., 4., 3., 2., 1., 0., 0.];
        assert_eq!(footprint(spread), Some((5.5, 20.)));
        assert_eq!(footprint([1.; WIDTH]), None);
        assert_eq!(
            footprint([0., 0., 0., 0., 1., 3., 2., 1., 0., 0., 0., 0.]),
            None
        );
        for d in [2, 3, 6, 9, 10] {
            let mut gate = Gate {
                floor: 0.01,
                duration: d,
                energy: spread,
            };
            assert_eq!(gate.update(&[0.; WIDTH]).is_some(), (3..=9).contains(&d));
        }
    }

    #[test]
    fn windows_are_inside_requested_band() {
        let center = 1_622_800_000;
        let narrow = Detector::new(4_000_000, center, center - 100_000, center + 100_000);
        assert!(narrow.gates.is_empty());
        let p = Detector::new(4_000_000, center, center - 700_000, center + 700_000);
        assert!(p.first_hz >= (center - 700_000) as f64);
        let end = (p.gates.len() - 1) * STEP + WIDTH;
        assert!(p.first_hz + end as f64 * p.bin_hz <= (center + 700_000) as f64);
    }
}
