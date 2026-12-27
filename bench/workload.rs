//! Console entry point injected into temporary copies by compare.py.
//! Times shared production functions directly. No tuner, codec, GUI or files.
use crate::{demod, spectrum, voice};
use serde_json::{json, Value};
use std::{hint::black_box, time::Instant};

const RATE: u32 = 8_000_000;

fn noise(length: usize) -> Vec<u8> {
    let mut state = 0x7264_7601_u32;
    (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            ((state >> 28) as i8 - 8) as u8
        })
        .collect()
}

// Digest outside the timed interval. A description of a signal is not enough
// to verify equivalent results when one version changes FFT implementations.
fn digest(xs: impl IntoIterator<Item = u32>) -> String {
    let mut a = 0u64;
    for v in xs {
        a = a.wrapping_mul(65599).wrapping_add(v as u64);
    }
    format!("{a:016x}")
}

fn measure<T>(count: u32, mut job: impl FnMut() -> T, check: impl Fn(&T) -> String) -> Value {
    let expected = check(&black_box(job()));
    let mut elapsed = 0.0;
    for _ in 0..count {
        let start = Instant::now();
        let result = black_box(job());
        elapsed += start.elapsed().as_secs_f64();
        assert_eq!(expected, check(&result), "non-repeatable output");
    }
    json!({"ms":elapsed * 1000.0 / count as f64,"digest":expected,"iterations":count})
}

pub fn run() {
    // One second of signed I/Q with regular short unmodulated bursts.
    // Exercises spectral detection and channel processing without real calls.
    let mut iq = noise(RATE as usize * 2);
    for start_ms in (40..960).step_by(90) {
        let p = start_ms * RATE as usize / 1000;
        for (i, pair) in iq[2 * p..2 * (p + 8 * RATE as usize / 1000)]
            .chunks_exact_mut(2)
            .enumerate()
        {
            let (a, b) = [(64i8, 0i8), (0, 64), (-64, 0), (0, -64)][i % 4];
            pair[0] = pair[0].wrapping_add(a as u8);
            pair[1] = pair[1].wrapping_add(b as u8);
        }
    }
    let pcm: Vec<i16> = iq[..80_000]
        .iter()
        .enumerate()
        .map(|(i, &v)| if i % 4823 == 0 { 28_000 } else { (v as i8 as i16) * 317 })
        .collect();
    let samples: Vec<f32> = pcm.iter().map(|&v| v as f32).collect();
    #[cfg(bench_candidate)]
    let mut workspace = demod::Workspace::default();
    let iq_result = measure(
        4,
        || {
            #[cfg(bench_candidate)]
            let bursts = workspace.demod(black_box(&iq), RATE, 1_622_000_000, false, None);
            #[cfg(not(bench_candidate))]
            let bursts = demod::demod(black_box(&iq), RATE, 1_622_000_000, false, None);
            bursts
        },
        |bursts| format!("{bursts:?}"),
    );
    let mut spec = spectrum::Spectrum::new();
    let spectrum_result = measure(
        10,
        || {
            let mut rows = Vec::with_capacity(25);
            for block in black_box(&iq).chunks(262_144) {
                spec.update(block, RATE, |r| rows.push(r));
            }
            rows
        },
        |rows| {
            assert!(!rows.is_empty());
            digest(rows.iter().flatten().map(|x| x.to_bits()))
        },
    );
    let mut result = json!({
        "iq_1s": iq_result,
        "spectrum_1s": spectrum_result,
        "pcm_10s": measure(30, || voice::bench_finish(black_box(&samples)), |out| {
            assert_eq!(out.len(), samples.len());
            digest(out.iter().map(|&x| x as u32))
        }),
    });
    #[cfg(bench_candidate)]
    {
        use crate::audio_fx::{self, Profile};
        for (label, profile, repeats) in [
            ("speech_2s", Profile::Speech, 8),
            ("noise_2s", Profile::Noise, 1),
        ] {
            result[label] = measure(
                repeats,
                || audio_fx::process(black_box(&pcm[..16_000]), profile),
                |out| {
                    assert_eq!(out.len(), 16_000);
                    digest(out.iter().map(|&x| x as u32))
                },
            );
        }
    }
    println!("{result}");
}
