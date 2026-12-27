//! Offline post-processing for the decoder's 8 kHz, mono, signed PCM.
//! Inputs are immutable; every profile preserves the exact sample timeline.
mod isolation;
pub(crate) use isolation::Isolator;
use nnnoiseless::DenoiseState;
use std::f32::consts::PI;

const RATE: f32 = 8_000.0;
const CEILING: f32 = 29_200.0;
const GAP: usize = 160; // 20 ms of digital zero, shorter than a muted half-frame.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Original,
    Speech,
    Noise,
    VoiceOnly,
}

impl Profile {
    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Оригинал",
            Self::Speech => "Речь",
            Self::VoiceOnly => "Только речь",
            Self::Noise => "Речь + RNNoise",
        }
    }
}

pub fn process(input: &[i16], profile: Profile) -> Vec<i16> {
    if profile == Profile::VoiceOnly {
        return isolation::isolate(input);
    }
    if profile == Profile::Original {
        return input.to_vec();
    }
    let mut output = vec![0; input.len()];
    let mut start = 0;
    let mut i = 0;
    while i < input.len() {
        if input[i] != 0 {
            i += 1;
            continue;
        }
        let gap = i;
        while i < input.len() && input[i] == 0 {
            i += 1;
        }
        if i - gap >= GAP {
            // Never fill lost packets, or carry filter/model state into a new run.
            render(&input[start..gap], &mut output[start..gap], profile);
            start = i;
        }
    }
    render(&input[start..], &mut output[start..], profile);
    output
}

fn render(input: &[i16], output: &mut [i16], profile: Profile) {
    if input.is_empty() {
        return;
    }
    let mut signal: Vec<f32> = input.iter().map(|&s| f32::from(s)).collect();
    declick(&mut signal);
    if profile == Profile::Noise && signal.len() >= BLOCK {
        signal = denoise(&signal);
    }

    // Butterworth 100 Hz high-pass, then a modest +2.5 dB presence peak.
    let (sin, cos) = (2.0 * PI * 100.0 / RATE).sin_cos();
    let a = sin / 2.0_f32.sqrt();
    let b = (1.0 + cos) / 2.0;
    biquad(
        &mut signal,
        [b, -2.0 * b, b],
        [1.0 + a, -2.0 * cos, 1.0 - a],
    );
    let (sin, cos) = (2.0 * PI * 2_100.0 / RATE).sin_cos();
    let alpha = sin / (2.0 * 0.85);
    let gain = 10.0_f32.powf(2.5 / 40.0);
    biquad(
        &mut signal,
        [1.0 + alpha * gain, -2.0 * cos, 1.0 - alpha * gain],
        [1.0 + alpha / gain, -2.0 * cos, 1.0 - alpha / gain],
    );
    compress(&mut signal);
    limit(&signal, output);
}

// Require a large excursion, a return to the local waveform, and quiet
// neighbours on both sides. Do not blanket median-filter voiced consonants.
fn declick(signal: &mut [f32]) {
    for i in 3..signal.len().saturating_sub(3) {
        let left = signal[i - 1];
        let right = signal[i + 1];
        let predicted = (left + right) * 0.5;
        let error = (signal[i] - predicted).abs();
        if error < 4_000.0 {
            continue;
        }
        let local = (left - right).abs()
            + (left - signal[i - 2]).abs()
            + (signal[i - 2] - signal[i - 3]).abs()
            + (right - signal[i + 2]).abs()
            + (signal[i + 2] - signal[i + 3]).abs();
        if error > 2.0 * local {
            signal[i] = predicted;
        }
    }
}

fn biquad(signal: &mut [f32], b: [f32; 3], a: [f32; 3]) {
    let b = b.map(|x| x / a[0]);
    let (a1, a2) = (a[1] / a[0], a[2] / a[0]);
    let (mut d1, mut d2) = (0.0, 0.0);
    for x in signal {
        let y = b[0] * *x + d1;
        d1 = b[1] * *x - a1 * y + d2;
        d2 = b[2] * *x - a2 * y;
        *x = y;
    }
}

fn compress(signal: &mut [f32]) {
    // 2:1 above 5,000 PCM units. Fixed, modest make-up gain avoids
    // normalizing the noise floor to full scale in quiet passages.
    let attack = 1.0 - (-1.0 / (0.005 * RATE)).exp();
    let release = 1.0 - (-1.0 / (0.120 * RATE)).exp();
    let mut envelope = 0.0;
    for x in signal {
        let delta = x.abs() - envelope;
        envelope += delta * if delta > 0.0 { attack } else { release };
        *x *= 1.25 * (5_000.0 / envelope.max(5_000.0)).sqrt();
    }
}

fn limit(signal: &[f32], output: &mut [i16]) {
    // Smooth the gain ahead of peaks, then release slowly. Offline
    // look-ahead uses a reverse pass without delaying the waveform.
    let mut gain = 1.0_f32;
    let mut target = Vec::with_capacity(signal.len());
    for &x in signal.iter().rev() {
        gain = (gain + (1.0 - gain) * 0.05).min(CEILING / x.abs().max(CEILING));
        target.push(gain);
    }
    gain = 1.0;
    for ((y, &x), g) in output
        .iter_mut()
        .zip(signal.iter())
        .zip(target.into_iter().rev())
    {
        gain = (gain + (1.0 - gain) * 0.0025).min(g);
        *y = (x * gain).round().clamp(-CEILING, CEILING) as i16;
    }
}

const FACTOR: usize = 6;
const FRAME: usize = DenoiseState::FRAME_SIZE;
const BLOCK: usize = FRAME / FACTOR;
const RADIUS: usize = FACTOR * 8;
const TAPS: usize = 2 * RADIUS + 1;

// Centered windowed sinc for both image rejection on interpolation and
// anti-aliasing on decimation. Half-length is a multiple of the rate ratio.
fn lowpass() -> [f32; TAPS] {
    let mut h = [0.0; TAPS];
    let cutoff = 2.0 * 3_500.0 / 48_000.0;
    for (i, c) in h.iter_mut().enumerate() {
        let t = PI * (i as f32 - RADIUS as f32);
        let sinc = if t == 0.0 {
            cutoff
        } else {
            (t * cutoff).sin() / t
        };
        *c = sinc * (0.54 + 0.46 * (t / RADIUS as f32).cos());
    }
    let sum = h.iter().sum::<f32>();
    h.map(|x| x / sum)
}

fn denoise(signal: &[f32]) -> Vec<f32> {
    let mut state = DenoiseState::new();
    let h = lowpass();
    let mut output = Vec::with_capacity(signal.len());
    let mut up = [0.0; FRAME];
    let mut history = [0.0; 3 * FRAME];
    // RNNoise emits the previous 10 ms frame. Flush its last frame plus
    // one more for the right half of the centered decimation filter.
    for block in 0..signal.len().div_ceil(BLOCK) + 2 {
        for (i, y) in up.iter_mut().enumerate() {
            let center = block * BLOCK + i / FACTOR + RADIUS / FACTOR;
            let mut sum = 0.0;
            for tap in (i % FACTOR..TAPS).step_by(FACTOR) {
                let index = center.wrapping_sub(tap / FACTOR);
                if let Some(&x) = signal.get(index) {
                    sum += x * h[tap];
                }
            }
            *y = sum * FACTOR as f32;
        }
        history.copy_within(FRAME.., 0);
        state.process_frame(&mut history[2 * FRAME..], &up);
        if block < 2 {
            continue;
        }
        for i in 0..BLOCK.min(signal.len() - output.len()) {
            let start = FRAME + i * FACTOR - RADIUS;
            let samples = &history[start..start + TAPS];
            let wet: f32 = samples.iter().zip(&h).map(|(x, k)| x * k).sum();
            // Keep some dry speech: upsampling cannot restore the high
            // frequencies expected by a wideband model.
            let dry = signal[output.len()];
            output.push(if wet.is_finite() {
                0.72 * wet + 0.28 * dry
            } else {
                dry
            });
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_is_bit_exact() {
        let input = [i16::MIN, 0, 1, i16::MAX];
        assert_eq!(process(&input, Profile::Original), input);
    }

    #[test]
    fn isolated_click_preserves_neighbours() {
        let mut x = [100.0; 32];
        x[7] = -30_000.0;
        declick(&mut x);
        assert_eq!(x, [100.0; 32]);
    }

    #[test]
    fn limiter_bounds_both_polarities() {
        let signal = [0.0, 82_000.0, -60_000.0, 100.0];
        let mut output = [0; 4];
        limit(&signal, &mut output);
        assert!(output[1] > 0 && output[2] < 0);
        assert!(output.iter().all(|&x| f32::from(x).abs() <= CEILING));
    }

    #[test]
    fn compressor_reduces_loud_to_soft_ratio() {
        let mut x = vec![1000.0; 8000];
        x[4000..].fill(20000.0);
        compress(&mut x);
        assert!(x[7999] / x[3999] < 12.0);
    }

    #[test]
    fn silence_and_partial_blocks() {
        for p in [Profile::Speech, Profile::Noise] {
            assert!(process(&[], p).is_empty());
            assert_eq!(process(&[0; 720], p), [0; 720]);
            assert_eq!(process(&[1], p).len(), 1);
            let n = 3 * BLOCK + 17;
            let mut src = vec![0; n * 2 + 360];
            for i in 0..n {
                let s = (((i + 1) as f32 * 0.37).sin() * 6000.0) as i16;
                src[i] = s;
                src[n + 360 + i] = s;
            }
            let out = process(&src, p);
            assert_eq!(out.len(), src.len());
            assert_eq!(&out[n..n + 360], &[0; 360]);
            assert_eq!(out[..n], out[n + 360..]);
            assert!(out[n - 16..n].iter().any(|s| s.unsigned_abs() > 10));
        }
    }
}
