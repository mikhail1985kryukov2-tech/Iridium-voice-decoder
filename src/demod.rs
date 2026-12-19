//! Passive Iridium downlink demodulator. Input samples are interleaved I,Q
//! signed bytes, with no bias. Output bits use iridium-toolkit's RAW convention.
//! Field naming reference: https://github.com/muccc/iridium-toolkit/blob/master/FORMAT.md
use rustfft::{num_complex::Complex32 as C, Fft, FftPlanner};
use std::f32::consts::{FRAC_PI_2, PI, TAU};

const BAUD: f32 = 25_000.;
const CHANNEL_RATE: f32 = 200_000.;
const SPS: usize = 8;
const NSYM: usize = 28 + 179;
const RAW_UW: &str = "001100000011000011110011";
const PREAMBLE: [f32; 28] = [
    1., 1., 1., 1., 1., 1., 1., 1., 1., 1., 1., 1., 1., 1., 1., 1., 1., -1., -1., -1., -1., 1., 1.,
    1., -1., 1., 1., -1.,
];
const PHASE_BITS: [&str; 4] = ["00", "10", "11", "01"];

#[derive(Debug, Clone)]
pub struct Burst {
    /// Time of the unique word in seconds from the first input sample.
    pub time: f64,
    pub hz: u64,
    pub confidence: u8,
    pub bits: String,
}

#[inline]
fn sample(bytes: &[u8]) -> C {
    C::new(bytes[0] as i8 as f32, bytes[1] as i8 as f32)
}

fn median(x: &mut [f32]) -> f32 {
    let mid = x.len() / 2;
    *x.select_nth_unstable_by(mid, f32::total_cmp).1
}

/// 40 ms windows or longer work best. Caller normally provides one second
/// with overlap and deduplicates bursts crossing block boundaries by time.
pub fn demod(iq: &[u8], rate: u32, center: u64) -> Vec<Burst> {
    if !(1_000_000..=20_000_000).contains(&rate) || iq.len() / 2 < rate as usize / 50 {
        return Vec::new();
    }
    let mut planner = FftPlanner::new();
    let events = detect(iq, rate as usize, &mut planner);
    if events.is_empty() {
        return Vec::new();
    }

    // A frequency-domain channel cut gives the same 200 ksps processing
    // bandwidth for the SDRs' different input rates. A 14 ms FFT has 71.4 Hz
    // bins and its 2,800 central bins give exactly eight samples per symbol.
    let n = (rate as usize * 14 + 500) / 1000;
    let fft = planner.plan_fft_forward(n);
    let ifft = planner.plan_fft_inverse(2800);
    let centroid_fft = planner.plan_fft_forward(800);
    let sync_fft = planner.plan_fft_forward(64);
    let scratch_len = [&fft, &ifft, &centroid_fft, &sync_fft]
        .iter()
        .map(|plan| plan.get_inplace_scratch_len())
        .max()
        .unwrap_or(0);
    let mut scratch = vec![C::default(); scratch_len];
    let mut wide = vec![C::default(); n];
    let mut narrow = vec![C::default(); 2800];
    let pulse = rrc(SPS);
    let mut result = Vec::new();
    let mut previous = None;
    for (ms, offset) in events {
        let start = (((ms as i64 - 3) * rate as i64) / 1000) as isize;
        if previous != Some(start) {
            // Pad at the edges. Only return frames fully present in the input.
            let first = start.max(0) as usize;
            let skip = (-start).max(0) as usize;
            let count = (n - skip).min(iq.len() / 2 - first);
            wide.fill(C::default());
            for (dst, src) in wide[skip..skip + count]
                .iter_mut()
                .zip(iq[2 * first..2 * (first + count)].as_chunks::<2>().0.iter())
            {
                *dst = sample(src);
            }
            fft.process_with_scratch(&mut wide, &mut scratch);
            previous = Some(start);
        }
        let bin = (offset * n as f64 / rate as f64).round() as isize;
        for (i, dst) in narrow.iter_mut().enumerate() {
            let k = if i < 1400 {
                i as isize
            } else {
                i as isize - 2800
            };
            *dst = wide[(bin + k).rem_euclid(n as isize) as usize] / n as f32;
        }
        ifft.process_with_scratch(&mut narrow, &mut scratch);
        if let Some((pos, delta, bits, confidence)) = decode(
            &narrow,
            &pulse,
            centroid_fft.as_ref(),
            sync_fft.as_ref(),
            &mut scratch,
        ) {
            let base_time = start as f64 / rate as f64;
            let first_sym = base_time + pos as f64 / CHANNEL_RATE as f64;
            let last_sym = first_sym + (NSYM - 1) as f64 / BAUD as f64;
            if first_sym < 0. || last_sym >= (iq.len() / 2) as f64 / rate as f64 {
                continue;
            }
            let carrier = center as f64 + bin as f64 * rate as f64 / n as f64;
            result.push(Burst {
                time: first_sym + 16. / BAUD as f64,
                hz: (carrier + delta as f64).round() as u64,
                confidence,
                bits,
            });
        }
    }
    result.sort_unstable_by(|a, b| a.time.total_cmp(&b.time));
    result
}

/// Each column holds one approximately 41.67 kHz channel. Sum ten tapered
/// spectra per millisecond and normalize each channel by its own noise floor.
fn detect(iq: &[u8], rate: usize, planner: &mut FftPlanner<f32>) -> Vec<(usize, f64)> {
    let rows = ((iq.len() / 2) as u64 * 1000 / rate as u64) as usize;
    let n = ((rate as f64 * 0.000012).round() as usize) * 4;
    let cols = n / 2;
    let plan = planner.plan_fft_forward(n);
    let mut scratch = vec![C::default(); plan.get_inplace_scratch_len()];
    let mut v = vec![C::default(); n];
    let mut energy = vec![0f32; n];
    let mut levels = vec![vec![0f32; rows]; cols];
    let win: Vec<f32> = (0..n)
        .map(|k| 0.5 - 0.5 * (TAU * k as f32 / (n - 1) as f32).cos())
        .collect();
    for m in 0..rows {
        energy.fill(0.);
        for j in 0..10 {
            let start = 2 * (((10 * m + j) as u64 * rate as u64) / 10_000) as usize;
            let samples = iq[start..start + 2 * n].as_chunks::<2>().0.iter();
            for ((x, y), w) in v.iter_mut().zip(samples).zip(&win) {
                *x = sample(y) * *w;
            }
            plan.process_with_scratch(&mut v, &mut scratch);
            for (e, x) in energy.iter_mut().zip(&v) {
                *e += x.norm_sqr();
            }
        }
        for (j, column) in levels.iter_mut().enumerate() {
            let k = (n / 2 + 2 * j + 1) % n;
            column[m] = energy[k] + 0.5 * (energy[k - 1] + energy[(k + 1) % n]);
        }
    }
    let mut work = vec![0.; rows];
    for column in &mut levels {
        work.copy_from_slice(column);
        let floor = median(&mut work).max(1e-8);
        for x in column {
            *x = 10. * (*x / floor).max(1e-8).log10();
        }
    }
    let mut out = Vec::new();
    for j in 1..cols - 1 {
        let mut i = 0;
        while i < rows {
            if levels[j][i] <= 3.7 {
                i += 1;
                continue;
            }
            let begin = i;
            while i < rows && levels[j][i] > 3.7 {
                i += 1;
            }
            if !(5..=11).contains(&(i - begin)) {
                continue;
            }
            let sum = |col: usize| levels[col][begin..i].iter().sum::<f32>();
            let strength = sum(j);
            if strength < 5. * (i - begin) as f32 || strength <= sum(j - 1) || strength < sum(j + 1)
            {
                continue;
            }
            let offset = (2. * j as f64 + 1. - cols as f64) * rate as f64 / n as f64;
            out.push((begin, offset));
        }
    }
    out.sort_unstable_by_key(|e| e.0);
    out
}

/// Unit-energy square-root raised cosine pulse, roll-off 0.4, ±6 symbols.
fn rrc(sps: usize) -> Vec<f32> {
    let mut v = Vec::with_capacity(12 * sps + 1);
    let a: f64 = 0.4;
    let pi = std::f64::consts::PI;
    for i in 0..=sps * 12 {
        let t = (i as f64 / sps as f64 - 6.).abs();
        let x = if t < 1e-10 {
            1. + a * (4. / pi - 1.)
        } else if (t - 0.25 / a).abs() < 1e-10 {
            a / (2f64.sqrt())
                * ((1. + 2. / pi) * (pi / (4. * a)).sin() + (1. - 2. / pi) * (pi / (4. * a)).cos())
        } else {
            ((pi * t * (1. - a)).sin() + 4. * a * t * (pi * t * (1. + a)).cos())
                / (pi * t * (1. - (4. * a * t).powi(2)))
        };
        v.push(x as f32);
    }
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.iter_mut().for_each(|x| *x /= norm);
    v
}

fn downmix(x: &[C], hz: f32) -> Vec<C> {
    let step = C::from_polar(1., -TAU * hz / CHANNEL_RATE);
    let mut osc = C::new(1., 0.);
    x.iter()
        .map(|v| {
            let a = *v * osc;
            osc *= step;
            a
        })
        .collect()
}

#[inline]
fn matched(x: &[C], pulse: &[f32], k: usize) -> C {
    let first = k - pulse.len() / 2;
    let mut acc = C::default();
    for (v, w) in x[first..first + pulse.len()].iter().zip(pulse) {
        acc += *v * *w;
    }
    acc
}

/// Estimate initial offset from the energy-weighted channel center, then use
/// the carrier preamble and DL unique word to refine symbol timing and phase.
fn decode(
    x: &[C],
    pulse: &[f32],
    centroid_fft: &dyn Fft<f32>,
    sync_fft: &dyn Fft<f32>,
    scratch: &mut [C],
) -> Option<(usize, f32, String, u8)> {
    let mut ps = x[1000..1800].to_vec();
    centroid_fft.process_with_scratch(&mut ps, scratch);
    let (mut moment, mut total) = (0f32, 0f32);
    for k in -135i32..=135 {
        let power = ps[k.rem_euclid(800) as usize].norm_sqr();
        let w = power * power.sqrt().sqrt();
        moment += k as f32 * w;
        total += w;
    }
    if total < 1e-12 {
        return None;
    }
    let estimate = moment / total * 250.;
    let mixed = downmix(x, estimate);
    let y: Vec<C> = (260..1330)
        .step_by(2)
        .map(|i| matched(&mixed, pulse, i))
        .collect();
    let mut spectrum = [C::default(); 64];
    let (mut peak, mut pos, mut bin) = (0f32, 0usize, 0i32);
    for i in 0..y.len() - 108 {
        spectrum[28..].fill(C::default());
        for j in 0..28 {
            spectrum[j] = y[i + 4 * j] * PREAMBLE[j];
        }
        sync_fft.process_with_scratch(&mut spectrum, scratch);
        for k in -21i32..=21 {
            let score = spectrum[k.rem_euclid(64) as usize].norm_sqr();
            if score > peak {
                peak = score;
                pos = 260 + i * 2;
                bin = k;
            }
        }
    }
    if peak <= 0. {
        return None;
    }
    let offset = estimate + bin as f32 * BAUD / 64.;
    let mixed = downmix(x, offset);
    let mut start = pos;
    let mut coherence = 0.;
    let mut pilot = [C::default(); 28];
    for i in pos - 5..=pos + 5 {
        if i + (NSYM - 1) * SPS + pulse.len() / 2 >= mixed.len() {
            continue;
        }
        let mut pat = [C::default(); 28];
        for j in 0..28 {
            pat[j] = matched(&mixed, pulse, i + j * SPS) * PREAMBLE[j];
        }
        let score = coherent_power(&pat);
        if score > coherence {
            coherence = score;
            start = i;
            pilot = pat;
        }
    }
    if coherence < 0.72 * 0.72 || coherent_power(&pilot[16..]) < 0.69 * 0.69 {
        return None;
    }
    let mut angles: Vec<f32> = pilot.iter().map(|c| c.arg()).collect();
    unwrap(&mut angles);
    let residual = slope(&angles);
    let mut sym = [C::default(); NSYM];
    let mut power = [0.; NSYM];
    for i in 0..NSYM {
        let v = matched(&mixed, pulse, start + i * SPS) * C::from_polar(1., -residual * i as f32);
        sym[i] = v;
        power[i] = v.norm_sqr();
    }
    // Fourth-power carrier tracking removes QPSK data; suppress outliers
    // before averaging to reduce the effect of neighboring-channel pulses.
    let cap = median(&mut power);
    if cap < 1e-12 {
        return None;
    }
    let mut track = [C::default(); NSYM + 1];
    for (i, v) in sym.iter().enumerate() {
        let p = v.norm_sqr().max(1e-14);
        let v2 = *v * *v;
        track[i + 1] = track[i] + v2 * v2 * (cap.min(p) / (p * p));
    }
    let mut phase = [0.; NSYM];
    for (i, x) in phase.iter_mut().enumerate() {
        *x = (track[(i + 13).min(NSYM)] - track[i.saturating_sub(12)]).arg();
    }
    unwrap(&mut phase);
    for a in &mut phase {
        *a *= 0.25;
    }
    let mut bits = String::with_capacity(382);
    bits.push_str(RAW_UW);
    let mut prev = 0;
    let mut near = 0;
    for i in 16..NSYM {
        let a = (sym[i] * C::from_polar(1., -phase[i])).arg();
        let q = (a / FRAC_PI_2).round() as i32;
        if (a - q as f32 * FRAC_PI_2).abs() < 22f32.to_radians() {
            near += 1;
        }
        if i >= 28 {
            bits.push_str(PHASE_BITS[(q - prev).rem_euclid(4) as usize]);
        }
        prev = q;
    }
    let confidence = (100. * near as f32 / (NSYM - 16) as f32).round() as u8;
    Some((
        start,
        offset + (residual + slope(&phase)) * BAUD / TAU,
        bits,
        confidence,
    ))
}

fn coherent_power(x: &[C]) -> f32 {
    let sum: C = x.iter().copied().sum();
    let energy: f32 = x.iter().map(|z| z.norm_sqr()).sum();
    sum.norm_sqr() / (energy * x.len() as f32).max(1e-16)
}

fn unwrap(x: &mut [f32]) {
    for i in 1..x.len() {
        let diff = x[i] - x[i - 1];
        if diff > PI || diff < -PI {
            x[i] -= (diff / TAU).round() * TAU;
        }
    }
}

fn slope(x: &[f32]) -> f32 {
    let center = (x.len() - 1) as f32 * 0.5;
    let (mut a, mut b) = (0., 0.);
    for (i, y) in x.iter().enumerate() {
        let d = i as f32 - center;
        a += d * y;
        b += d * d;
    }
    a / b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iridium_downlink_parameters() {
        assert_eq!(CHANNEL_RATE, BAUD * SPS as f32);
        assert_eq!(NSYM - PREAMBLE.len(), 179);
        assert_eq!(RAW_UW.len() + 2 * (NSYM - PREAMBLE.len()), 382);
        assert_eq!(RAW_UW.len(), 2 * (PREAMBLE.len() - 16));
    }

    #[test]
    fn matched_filter_coefficients_are_normalized() {
        let taps = rrc(SPS);
        assert_eq!(taps.len(), 12 * SPS + 1);
        assert!(taps.iter().eq(taps.iter().rev()));
        let energy: f32 = taps.iter().map(|t| t * t).sum();
        assert!((energy - 1.0).abs() < 1e-5);
    }

    #[test]
    fn rejects_empty_input_and_invalid_rates() {
        for rate in [0, 999_999, 4_000_000, 20_000_001] {
            assert!(demod(&[], rate, 1_624_000_000).is_empty());
        }
    }
}
