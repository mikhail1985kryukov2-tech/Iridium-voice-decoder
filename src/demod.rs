//! Passive Iridium downlink demodulator. Input samples are interleaved I,Q
//! signed bytes, with no bias. Output bits use iridium-toolkit's RAW convention.
//! Field naming reference: https://github.com/muccc/iridium-toolkit/blob/master/FORMAT.md
use rustfft::{num_complex::Complex32 as C, Fft, FftPlanner};
use std::f32::consts::{FRAC_PI_2, PI, TAU};

pub mod doppler;
pub mod itl;
pub mod pulse;
pub mod ring;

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

/// Keep at least 24 ms on both sides of the UW assignment boundary.
pub const MESSAGE_OVERLAP_MS: usize = 48;
const MSG_LOW: u64 = 1_626_000_000;
const MSG_HIGH: u64 = 1_626_500_000;
const MSG_SYNC: &str = "00110011111100110011001111110011";
const MSG_HEADER: usize = PREAMBLE.len() + 16;
const MSG_MAX: usize = MSG_HEADER + 15 * 32;

#[derive(Debug, Clone)]
pub struct Burst {
    /// Time of the unique word in seconds from the first input sample.
    pub time: f64,
    pub hz: u64,
    pub confidence: u8,
    pub bits: String,
}

/// A short IRA can also qualify for the duplex energy gate. Its tail in
/// the fixed-length buffer is not part of the 96-bit system header.
pub fn ring_header(b: &Burst) -> bool {
    (MSG_LOW..=MSG_HIGH).contains(&b.hz)
        && b.bits.as_bytes().get(..120).is_some_and(ring::valid_header)
}

#[inline]
fn sample(bytes: &[u8]) -> C {
    C::new(bytes[0] as i8 as f32, bytes[1] as i8 as f32)
}

fn median(x: &mut [f32]) -> f32 {
    let mid = x.len() / 2;
    *x.select_nth_unstable_by(mid, f32::total_cmp).1
}

/// One instance per capture. No signal history is carried across blocks.
pub struct Workspace {
    planner: FftPlanner<f32>,
    wide: Vec<C>,
    narrow: Vec<C>,
    scratch: Vec<C>,
    pulse: Vec<f32>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            planner: FftPlanner::new(),
            wide: Vec::new(),
            narrow: vec![C::default(); 2800],
            scratch: Vec::new(),
            pulse: rrc(SPS),
        }
    }
}

impl Workspace {
    /// 40 ms windows or longer work best. Caller normally provides one second
    /// with overlap and deduplicates bursts crossing block boundaries by time.
    pub fn demod(
        &mut self,
        iq: &[u8],
        rate: u32,
        center: u64,
        data: bool,
        pulses: Option<&mut pulse::Detector>,
    ) -> Vec<Burst> {
        if !(1_000_000..=20_000_000).contains(&rate) || iq.len() / 2 < rate as usize / 50 {
            return Vec::new();
        }
        let planner = &mut self.planner;
        let events = detect(iq, rate as usize, planner, data, pulses);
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
        self.scratch.resize(scratch_len, C::default());
        self.wide.resize(n, C::default());
        let (wide, narrow, scratch) = (&mut self.wide, &mut self.narrow, &mut self.scratch);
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
                fft.process_with_scratch(wide, scratch);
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
            ifft.process_with_scratch(narrow, scratch);
            if let Some((pos, delta, bits, confidence)) = decode(
                narrow,
                &self.pulse,
                Some(centroid_fft.as_ref()),
                sync_fft.as_ref(),
                scratch,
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
}
fn fft_width(rate: usize) -> usize {
    ((rate as f64 * 0.000012).round() as usize) * 4
}

/// Each column holds one approximately 41.67 kHz channel. Sum ten tapered
/// spectra per millisecond and normalize each channel by its own noise floor.
fn detect(
    iq: &[u8],
    rate: usize,
    planner: &mut FftPlanner<f32>,
    data: bool,
    mut pulses: Option<&mut pulse::Detector>,
) -> Vec<(usize, f64)> {
    let rows = ((iq.len() / 2) as u64 * 1000 / rate as u64) as usize;
    let n = fft_width(rate);
    let cols = n / 2;
    let plan = planner.plan_fft_forward(n);
    let mut scratch = vec![C::default(); plan.get_inplace_scratch_len()];
    let mut v = vec![C::default(); n * 10];
    let mut energy = vec![0f32; n];
    let mut levels = vec![vec![0f32; rows]; cols];
    let win: Vec<f32> = (0..n)
        .map(|k| 0.5 - 0.5 * (TAU * k as f32 / (n - 1) as f32).cos())
        .collect();
    for m in 0..rows {
        energy.fill(0.);
        for (j, window) in v.chunks_exact_mut(n).enumerate() {
            let start = 2 * (((10 * m + j) as u64 * rate as u64) / 10_000) as usize;
            let samples = iq[start..start + 2 * n].as_chunks::<2>().0.iter();
            for ((x, y), w) in window.iter_mut().zip(samples).zip(&win) {
                *x = sample(y) * *w;
            }
        }
        // RustFFT accepts a batch of independent, equal-length transforms.
        plan.process_with_scratch(&mut v, &mut scratch);
        for spectrum in v.chunks_exact(n) {
            // The overlap is analysed as the beginning of the next second.
            if let Some(p) = pulses.as_deref_mut().filter(|_| m < 1000) {
                p.observe(spectrum);
            }
            for (e, x) in energy.iter_mut().zip(spectrum) {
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
        // A second pass on existing energy bins can recover a weak IDA
        // fragment. Retain the original timing for stronger detections.
        let start = out.len();
        let passes = if data { 2 } else { 1 };
        for &(edge, avg) in &[(3.7, 5.), (2.5, 3.7)][..passes] {
            let strong_end = out.len();
            let mut i = 0;
            while i < rows {
                if levels[j][i] <= edge {
                    i += 1;
                    continue;
                }
                let begin = i;
                while i < rows && levels[j][i] > edge {
                    i += 1;
                }
                if !(5..=11).contains(&(i - begin)) {
                    continue;
                }
                let sum = |col: usize| levels[col][begin..i].iter().sum::<f32>();
                let strength = sum(j);
                if strength < avg * (i - begin) as f32
                    || strength <= sum(j - 1)
                    || strength < sum(j + 1)
                {
                    continue;
                }
                let offset = (2. * j as f64 + 1. - cols as f64) * rate as f64 / n as f64;
                if out[start..strong_end]
                    .iter()
                    .any(|&(ms, _)| begin.abs_diff(ms) <= 3)
                {
                    continue;
                }
                out.push((begin, offset));
            }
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
    centroid_fft: Option<&dyn Fft<f32>>,
    sync_fft: &dyn Fft<f32>,
    scratch: &mut [C],
) -> Option<(usize, f32, String, u8)> {
    let estimate = if let Some(centroid_fft) = centroid_fft {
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
        moment / total * 250.
    } else {
        0.
    };
    let mixed = downmix(x, estimate);
    // The coasted trial is already centered in time and frequency by
    // the channel predictor. Search only the residual timing and CFO.
    let (begin, end, radius) = if centroid_fft.is_some() {
        (260, 1330, 21i32)
    } else {
        (566, 636 + (PREAMBLE.len() - 1) * SPS, 2i32)
    };
    let y: Vec<C> = (begin..end)
        .step_by(2)
        .map(|i| matched(&mixed, pulse, i))
        .collect();
    let mut spectrum = [C::default(); 64];
    let (mut peak, mut pos, mut bin) = (0f32, 0usize, 0i32);
    for i in 0..y.len().checked_sub((PREAMBLE.len() - 1) * (SPS / 2))? {
        spectrum[28..].fill(C::default());
        for j in 0..28 {
            spectrum[j] = y[i + 4 * j] * PREAMBLE[j];
        }
        sync_fft.process_with_scratch(&mut spectrum, scratch);
        for k in -radius..=radius {
            let score = spectrum[k.rem_euclid(64) as usize].norm_sqr();
            if score > peak {
                peak = score;
                pos = begin + i * 2;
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
    let (correction, bits, confidence) = decisions(&sym, median(&mut power))?;
    Some((
        start,
        offset + (residual + correction) * BAUD / TAU,
        bits,
        confidence,
    ))
}

fn decisions(sym: &[C], cap: f32) -> Option<(f32, String, u8)> {
    // Fourth-power carrier tracking removes QPSK data; suppress outliers
    // before averaging to reduce the effect of neighboring-channel pulses.
    if cap < 1e-12 {
        return None;
    }
    let mut track = [C::default(); MSG_MAX + 1];
    for (i, v) in sym.iter().enumerate() {
        let p = v.norm_sqr().max(1e-14);
        let v2 = *v * *v;
        track[i + 1] = track[i] + v2 * v2 * (cap.min(p) / (p * p));
    }
    let mut angles = [0.; MSG_MAX];
    let phase = &mut angles[..sym.len()];
    for (i, x) in phase.iter_mut().enumerate() {
        *x = (track[(i + 13).min(sym.len())] - track[i.saturating_sub(12)]).arg();
    }
    unwrap(phase);
    for a in phase.iter_mut() {
        *a *= 0.25;
    }
    let mut bits = String::with_capacity(2 * (sym.len() - 16));
    bits.push_str(RAW_UW);
    let mut prev = 0;
    let mut near = 0;
    for i in 16..sym.len() {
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
    let confidence = (100. * near as f32 / (sym.len() - 16) as f32).round() as u8;
    Some((slope(phase), bits, confidence))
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

/// Simplex bursts share a long unmodulated carrier before the UW. IRA
/// returns only its checked 96-bit system header after the 24-bit UW.
/// IMS has 16 BPSK symbols of message sync and a variable number of blocks.
/// Return received RAW bits including the UW, with the same timestamp and
/// dibit convention as demod(). The message parser checks the declared length.
pub fn demod_messages(iq: &[u8], rate: u32, center: u64) -> Vec<Burst> {
    if !(1_000_000..=20_000_000).contains(&rate)
        || center.saturating_add(u64::from(rate) / 2) < MSG_LOW
        || center.saturating_sub(u64::from(rate) / 2) > MSG_HIGH
        || iq.len() / 2 < rate as usize / 100
    {
        return Vec::new();
    }
    let mut planner = FftPlanner::new();
    let peaks = message_carriers(iq, rate as usize, center, &mut planner);
    if peaks.is_empty() {
        return Vec::new();
    }
    let sync_fft = planner.plan_fft_forward(128);
    let mut scratch = vec![C::default(); sync_fft.get_inplace_scratch_len()];
    let pulse = rrc(SPS);
    let mut out: Vec<Burst> = Vec::new();
    for (ms, offset) in peaks {
        let start = ((ms.saturating_sub(3) as u64 * u64::from(rate)) / 1000) as usize;
        let stop = (start + rate as usize * 27 / 1000).min(iq.len() / 2);
        let x = message_channel(&iq[2 * start..2 * stop], rate as usize, offset);
        let Some((pos, delta, bits, confidence)) =
            ring::decode(&x, &pulse, sync_fft.as_ref(), &mut scratch)
                .or_else(|| message_symbols(&x, &pulse, sync_fft.as_ref(), &mut scratch))
        else {
            continue;
        };
        let hz = (center as f64 + offset + delta as f64).round() as u64;
        if !(MSG_LOW..=MSG_HIGH).contains(&hz) {
            continue;
        }
        let time = start as f64 / rate as f64
            + (pos as f64 + 16. * SPS as f64 + 0.5) / CHANNEL_RATE as f64;
        let burst = Burst {
            time,
            hz,
            confidence,
            bits,
        };
        if let Some(other) = out
            .iter_mut()
            .rev()
            .take_while(|p| time - p.time < 0.010)
            .find(|p| (time - p.time).abs() < 0.00028 && hz.abs_diff(p.hz) < 1800)
        {
            if confidence > other.confidence {
                *other = burst;
            }
        } else {
            out.push(burst);
        }
    }
    out.sort_unstable_by(|a, b| a.time.total_cmp(&b.time));
    out
}

/// One millisecond Hann spectra resolve the long carrier to about 1 kHz.
/// Compare each peak to its own frequency's floor and require support in
/// a neighboring time slice to reject isolated impulses.
fn message_carriers(
    iq: &[u8],
    rate: usize,
    center: u64,
    planner: &mut FftPlanner<f32>,
) -> Vec<(usize, f64)> {
    let n = rate / 1000;
    let bin_hz = rate as f64 / n as f64;
    let half = (n as i32) / 2;
    let low = (((MSG_LOW as f64 - center as f64) / bin_hz).floor() as i32 - 2).max(-half);
    let high = (((MSG_HIGH as f64 - center as f64) / bin_hz).ceil() as i32 + 2).min(half - 1);
    if high - low < 2 {
        return Vec::new();
    }
    let width = (high - low + 1) as usize;
    let rows = (iq.len() / 2) as u64 * 1000 / rate as u64;
    let rows = rows as usize;
    let plan = planner.plan_fft_forward(n);
    let mut scratch = vec![C::default(); plan.get_inplace_scratch_len()];
    let mut buf = vec![C::default(); n];
    let window: Vec<f32> = (0..n)
        .map(|k| 0.5 - 0.5 * (TAU * k as f32 / (n - 1) as f32).cos())
        .collect();
    let mut pwr = vec![0f32; rows * width];
    for (ms, row) in pwr.chunks_exact_mut(width).enumerate() {
        let first = 2 * ((ms as u64 * rate as u64) / 1000) as usize;
        for ((v, s), w) in buf
            .iter_mut()
            .zip(iq[first..first + 2 * n].as_chunks::<2>().0)
            .zip(&window)
        {
            *v = sample(s) * *w;
        }
        plan.process_with_scratch(&mut buf, &mut scratch);
        for (v, k) in row.iter_mut().zip(low..=high) {
            *v = buf[k.rem_euclid(n as i32) as usize].norm_sqr();
        }
    }
    let mut floor = vec![0f32; width];
    let mut work = vec![0f32; rows];
    for (j, m) in floor.iter_mut().enumerate() {
        for (slot, row) in work.iter_mut().zip(pwr.chunks_exact(width)) {
            *slot = row[j];
        }
        *m = median(&mut work).max(1e-8);
    }
    let mut peaks = Vec::new();
    for ms in 0..rows.saturating_sub(4) {
        let base = ms * width;
        for (j, &baseline) in floor.iter().enumerate().take(width - 1).skip(1) {
            let i = base + j;
            let p = pwr[i];
            if p < 16. * baseline || p <= pwr[i - 1] || p < pwr[i + 1] {
                continue;
            }
            let before = if ms == 0 { 0. } else { pwr[i - width] };
            let after = pwr[i + width];
            if before >= p || after > p || before.max(after) < 4. * baseline {
                continue;
            }
            // Suppress persistent narrow interference and repeated tones in payload.
            if ms >= 4 && pwr[i - 4 * width] > p * 0.25 {
                continue;
            }
            let (left, right) = (pwr[i - 1].sqrt(), pwr[i + 1].sqrt());
            let fractional = 2. * (right - left) / (left + 2. * p.sqrt() + right);
            peaks.push((ms, (low as f64 + j as f64 + fractional as f64) * bin_hz));
        }
    }
    peaks
}

/// Translate only a candidate window and integrate into 200 ksps bins.
/// Fractional boundaries keep the timing correct at rates such as 2.048 MS/s.
fn message_channel(iq: &[u8], rate: usize, offset: f64) -> Vec<C> {
    let pairs = iq.as_chunks::<2>().0;
    let count = (pairs.len() as u64 * CHANNEL_RATE as u64 / rate as u64) as usize;
    let mut out = Vec::with_capacity(count);
    let step = C::from_polar(1., (-std::f64::consts::TAU * offset / rate as f64) as f32);
    let mut rotor = C::new(1., 0.);
    let mut prev = 0;
    for j in 1..=count {
        let next = (j as u64 * rate as u64 / CHANNEL_RATE as u64) as usize;
        let mut acc = C::default();
        for pair in &pairs[prev..next] {
            acc += sample(pair) * rotor;
            rotor *= step;
        }
        if j % 128 == 0 {
            rotor /= rotor.norm();
        }
        out.push(acc / (next - prev) as f32);
        prev = next;
    }
    out
}

struct SimplexLock {
    start: usize,
    offset: f32,
    residual: f32,
    mixed: Vec<C>,
    coherence: f32,
    uw_coherence: f32,
}

/// Align the last 16 carrier symbols and the downlink UW. IMS also has
/// a known synchronization field, whereas IRA starts its header immediately.
fn simplex_lock<const N: usize>(
    x: &[C],
    pulse: &[f32],
    sync_fft: &dyn Fft<f32>,
    scratch: &mut [C],
    pat: &[f32; N],
    min_symbols: usize,
) -> Option<SimplexLock> {
    let margin = pulse.len() / 2;
    let end = (x.len().checked_sub(margin + (min_symbols - 1) * SPS)?).min(1240);
    if end <= margin {
        return None;
    }
    let ys: Vec<C> = (margin..end + (N - 1) * SPS)
        .step_by(2)
        .map(|j| matched(x, pulse, j))
        .collect();
    let mut freq = [C::default(); 128];
    let (mut strongest, mut pos, mut bin) = (0f32, 0usize, 0i32);
    for i in 0..ys.len() - (N - 1) * (SPS / 2) {
        freq[N..].fill(C::default());
        for j in 0..N {
            freq[j] = ys[i + j * SPS / 2] * pat[j];
        }
        sync_fft.process_with_scratch(&mut freq, scratch);
        for k in -6i32..=6 {
            let score = freq[k.rem_euclid(128) as usize].norm_sqr();
            if score > strongest {
                strongest = score;
                pos = margin + 2 * i;
                bin = k;
            }
        }
    }
    if strongest <= 0. {
        return None;
    }
    let offset = bin as f32 * BAUD / 128.;
    let mixed = downmix(x, offset);
    let mut pilot = [C::default(); N];
    let (mut start, mut best) = (pos, 0.);
    for k in pos.saturating_sub(4).max(margin)..=(pos + 4).min(end - 1) {
        let mut p = [C::default(); N];
        for j in 0..N {
            p[j] = matched(&mixed, pulse, k + j * SPS) * pat[j];
        }
        let score = coherent_power(&p);
        if score > best {
            best = score;
            start = k;
            pilot = p;
        }
    }
    let uw_coherence = coherent_power(&pilot[16..28]);
    if best < 0.60 * 0.60 || uw_coherence < 0.57 * 0.57 {
        return None;
    }
    let lag: C = pilot[10..]
        .iter()
        .zip(&pilot)
        .map(|(a, b)| *a * b.conj())
        .sum();
    let residual = lag.arg() / 10.;
    Some(SimplexLock {
        start,
        offset,
        residual,
        mixed,
        coherence: best,
        uw_coherence,
    })
}

fn message_symbols(
    x: &[C],
    pulse: &[f32],
    sync_fft: &dyn Fft<f32>,
    scratch: &mut [C],
) -> Option<(usize, f32, String, u8)> {
    let mut pat = [1f32; MSG_HEADER];
    pat[..28].copy_from_slice(&PREAMBLE);
    for (j, pair) in MSG_SYNC.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        pat[28 + j] = pat[27 + j] * if pair[0] == b'1' { -1. } else { 1. };
    }
    let SimplexLock {
        start,
        offset,
        residual,
        mixed,
        ..
    } = simplex_lock(x, pulse, sync_fft, scratch, &pat, MSG_HEADER + 2 * 32)?;
    let margin = pulse.len() / 2;
    let available = 1 + (x.len() - 1 - start - margin) / SPS;
    let blocks = ((available - MSG_HEADER) / 32).min(15);
    let mut sym = Vec::with_capacity(MSG_MAX);
    for j in 0..MSG_HEADER + blocks * 32 {
        let value =
            matched(&mixed, pulse, start + j * SPS) * C::from_polar(1., -residual * j as f32);
        sym.push(value);
    }
    // A shorter message can leave a low-energy tail before the next slot.
    // Keep at least two blocks and let the parser verify the declared length.
    let mut power: Vec<f32> = sym[..MSG_HEADER].iter().map(|z| z.norm_sqr()).collect();
    let cap = median(&mut power);
    for k in 2..blocks {
        let i = MSG_HEADER + k * 32;
        if sym[i..i + 32].iter().map(|v| v.norm_sqr()).sum::<f32>() < 32. * cap * 0.18 {
            sym.truncate(i);
            break;
        }
    }
    let (correction, bits, confidence) = decisions(&sym, cap)?;
    if bits[24..56]
        .bytes()
        .zip(MSG_SYNC.bytes())
        .filter(|(a, b)| a != b)
        .count()
        > 1
    {
        return None;
    }
    Some((
        start,
        offset + (residual + correction) * BAUD / TAU,
        bits,
        confidence,
    ))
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
    fn message_block_lengths_and_overlap() {
        assert_eq!(RAW_UW.len() + MSG_SYNC.len() + 2 * 64, 184);
        assert_eq!(2 * (MSG_MAX - 16), 1016);
        let half_overlap_symbols = MESSAGE_OVERLAP_MS / 2 * BAUD as usize / 1000;
        assert!(half_overlap_symbols >= MSG_MAX - 16 + 6);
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
            for enabled in [true, false] {
                assert!(Workspace::default()
                    .demod(&[], rate, 1_624_000_000, enabled, None)
                    .is_empty());
            }
            assert!(demod_messages(&[], rate, 1_625_500_000).is_empty());
        }
    }
}
