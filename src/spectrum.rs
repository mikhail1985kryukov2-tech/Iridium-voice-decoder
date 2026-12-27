//! Hann-windowed FFT. A row is a maximum over many short windows so a short
//! burst remains visible even when the display is slower than the channel.
use rustfft::{num_complex::Complex32, Fft, FftPlanner};
use std::sync::Arc;
pub const N: usize = 1024;
pub type Row = [f32; N];
const ROWS_PER_SECOND: u64 = 25;
fn display_bin(index: usize) -> usize {
    (index + N / 2) % N
}

/// Keep the fractional remainder for SDR rates that are not a multiple of 1 kHz.
fn next_stride(rate: u32, fraction: &mut usize) -> usize {
    *fraction += (rate % 1000) as usize;
    let samples = (rate / 1000) as usize + *fraction / 1000;
    *fraction %= 1000;
    samples.max(N)
}

pub struct Spectrum {
    fft: Arc<dyn Fft<f32>>,
    window: Row,
    buf: Vec<Complex32>,
    peak: Row,
    scratch: Vec<Complex32>,
    rate: u32,
    elapsed: u64,
    fraction: usize,
    skip: usize,
    partial: Vec<u8>,
}
impl Spectrum {
    pub fn new() -> Self {
        let fft = FftPlanner::<f32>::new().plan_fft_forward(N);
        let scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
        Self {
            fft,
            scratch,
            buf: vec![Complex32::default(); N],
            peak: [0.; N],
            rate: 0,
            elapsed: 0,
            fraction: 0,
            skip: 0,
            partial: Vec::with_capacity(N * 2),
            window: std::array::from_fn(|i| {
                (1.0 - (std::f32::consts::TAU * i as f32 / N as f32).cos()) / (128.0 * N as f32)
            }),
        }
    }
    pub fn update(&mut self, mut iq: &[u8], rate: u32, mut emit: impl FnMut(Row)) {
        if self.rate != rate {
            self.rate = rate;
            self.elapsed = 0;
            self.fraction = 0;
            self.skip = 0;
            self.partial.clear();
            self.peak.fill(0.);
        }
        if rate == 0 {
            return;
        }
        while !iq.is_empty() {
            // A USB transfer may end in the middle of either an FFT window
            // or the space between two windows. Preserve both across calls.
            let skip = self.skip.min(iq.len());
            iq = &iq[skip..];
            self.skip -= skip;
            let take = (2 * N - self.partial.len()).min(iq.len());
            self.partial.extend_from_slice(&iq[..take]);
            iq = &iq[take..];
            if self.partial.len() < 2 * N {
                break;
            }
            let stride = next_stride(rate, &mut self.fraction);
            self.skip = 2 * (stride - N);
            // Exact integer sums (1024 signed bytes) can be vectorized without
            // changing the DC estimate. Fuse conversion and windowing.
            let iq_pairs = self.partial.as_chunks::<2>().0;
            let (mut re, mut im) = (0i32, 0i32);
            for &[i, q] in iq_pairs {
                re += i as i8 as i32;
                im += q as i8 as i32;
            }
            let dc = Complex32::new(re as f32, im as f32) / N as f32;
            for ((p, &[i, q]), w) in self.buf.iter_mut().zip(iq_pairs).zip(&self.window) {
                *p = (Complex32::new(i as i8 as f32, q as i8 as f32) - dc) * *w;
            }
            self.partial.clear();
            self.fft
                .process_with_scratch(&mut self.buf, &mut self.scratch);
            let (lo, hi) = self.buf.split_at(display_bin(0));
            let (left, right) = self.peak.split_at_mut(N / 2);
            for (dst, src) in [(left, hi), (right, lo)] {
                for (p, c) in dst.iter_mut().zip(src) {
                    *p = p.max(c.norm_sqr());
                }
            }
            self.elapsed += stride as u64 * ROWS_PER_SECOND;
            if self.elapsed >= rate as u64 {
                emit(self.peak.map(|p| 10.0 * p.max(1.0e-12_f32).log10()));
                self.peak.fill(0.);
                self.elapsed %= rate as u64;
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bins_follow_frequency_order() {
        assert_eq!(display_bin(0), N / 2);
        assert_eq!(display_bin(N / 4), N * 3 / 4);
        assert_eq!(display_bin(N / 2), 0);
        assert_eq!(display_bin(N - 1), N / 2 - 1);
    }

    #[test]
    fn stride_covers_one_second() {
        for rate in [
            2_048_000, 2_400_000, 2_500_000, 4_000_000, 10_000_000, 4_000_123,
        ] {
            let mut fraction = 0;
            let count: usize = (0..1000).map(|_| next_stride(rate, &mut fraction)).sum();
            assert_eq!(count, rate as usize);
            assert_eq!(fraction, 0);
        }
        let mut fraction = 0;
        assert_eq!(next_stride(1_000_000, &mut fraction), N);
    }

    #[test]
    fn uneven_usb_chunks_match_contiguous_spectrum() {
        let data: Vec<u8> = (0..400_123).map(|i| (i * 13 + i / 179) as u8).collect();
        let mut a = Vec::new();
        Spectrum::new().update(&data, 2_048_000, |row| a.push(row));
        let mut b = Vec::new();
        let mut s = Spectrum::new();
        for part in data.chunks(1377) {
            s.update(part, 2_048_000, |row| b.push(row));
        }
        assert_eq!(a.len(), 2);
        assert_eq!(a, b);
    }

    #[test]
    fn empty_input_does_not_emit() {
        let mut fft = Spectrum::new();
        for rate in [0, 4_000_000, 2_048_000] {
            fft.update(&[], rate, |_| panic!("Unexpected spectrum row"));
        }
    }
}
