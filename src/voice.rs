//! Decode authorized, clear Iridium VOC packets to per-series WAV files.
mod codec;
mod fec;
pub mod live;

use codec::Codec;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::BufWriter;
use std::path::Path;

const RATE: u32 = 8_000;
const SLOT: f64 = 0.090;
const SAMPLES: usize = 720;

#[derive(Clone, Debug)]
pub struct Frame {
    pub time: f64,
    pub hz: u64,
    pub data: [u8; 39],
    pub confidence: u8,
}

#[derive(Clone, Debug, Serialize)]
pub struct Clip {
    pub file: String,
    /// First accepted frame in seconds from the start of capture.
    pub start: f64,
    /// Playback time including gaps, in seconds.
    pub duration: f64,
    pub freq: u64,
    /// Accepted frames, including transmitted silence.
    pub frames: usize,
    /// Number of consecutive 90 ms frames in the longest intact run.
    pub longest: usize,
}

/// Return the channel-code error score. A low score is not proof of speech.
pub fn validate(data: &[u8; 39]) -> Option<u32> {
    fec::inspect(data).map(|(score, _)| score)
}

pub fn check_codec(dll: &Path) -> Result<(), String> {
    let codec = Codec::load(dll)?;
    let _decoder = codec.open()?;
    Ok(())
}

// The input size alone does not bound WAV output. Even a small collection of
// valid packets could otherwise expand to hours of missing 90 ms slots.
const MAX_DENSE_FRAMES: usize = 256; // any 1 ms, across all frequencies
const MAX_BIN_TRACKS: usize = 64; // tracks in a 3.2 kHz bin, over 5 s
const MAX_TRACKS: usize = 65_536; // includes isolated, unconfirmed packets
const MAX_CLIPS: usize = 4_096;
const MAX_TRACK_SLOTS: usize = 10_000; // split at 15 min to bound PCM memory
const MAX_TOTAL_SLOTS: usize = 1_000_000; // 25 h across all concurrent tracks
const BIN_HZ: u64 = 3_200;

#[derive(Debug)]
struct Packet {
    frame: Frame,
    score: u32,
    audible: [bool; 2],
    slot: usize,
}

fn slot_delta(dt: f64) -> Option<usize> {
    let n = (dt / SLOT).round();
    (dt < 5.0 && n >= 1.0 && (dt - n * SLOT).abs() < 0.001).then_some(n as usize)
}

// Before opening any output files, check the lengths including missing slots.
// The combined 16-bit mono RIFF with a 0.5 s separator also fits in u32.
fn preflight(lengths: impl IntoIterator<Item = usize>) -> Result<(), String> {
    let mut total = 0;
    for (i, slots) in lengths.into_iter().enumerate() {
        if i >= MAX_CLIPS {
            return Err(format!(
                "Слишком много записей WAV. Лимит — {MAX_CLIPS} файлов."
            ));
        }
        if slots > MAX_TRACK_SLOTS || slots > MAX_TOTAL_SLOTS - total {
            return Err("Суммарная длительность WAV с пропусками превышает допустимую.".into());
        }
        total += slots;
    }
    Ok(())
}

fn unique_packets(mut frames: Vec<Frame>) -> Result<Vec<Packet>, String> {
    if frames.len() > crate::packet::MAX_RECORDS {
        return Err("Превышено допустимое количество пакетов.".into());
    }
    frames.sort_unstable_by(|a, b| a.time.total_cmp(&b.time));
    if frames
        .windows(MAX_DENSE_FRAMES + 1)
        .any(|w| w[MAX_DENSE_FRAMES].time - w[0].time < 0.001)
    {
        return Err("Недопустимая плотность пакетов в потоке RDV.".into());
    }
    let mut unique: Vec<Packet> = Vec::new();
    for frame in frames {
        if !crate::packet::valid_metadata(frame.time, frame.hz, frame.confidence) {
            return Err("Ошибка времени, частоты или качества пакета.".into());
        }
        let Some((score, audible)) = fec::inspect(&frame.data) else {
            continue;
        };
        let p = Packet {
            frame,
            score,
            audible,
            slot: 0,
        };
        let f = &p.frame;
        if let Some(old) = unique
            .iter_mut()
            .rev()
            .take_while(|v| f.time - v.frame.time < 0.00028)
            .find(|v| v.frame.hz.abs_diff(f.hz) < 1800)
        {
            if p.score < old.score || (p.score == old.score && f.confidence > old.frame.confidence)
            {
                *old = p;
            }
        } else {
            unique.push(p);
        }
    }
    // A replacement may have moved a packet ahead of a neighbouring channel.
    unique.sort_unstable_by(|a, b| a.frame.time.total_cmp(&b.frame.time));
    Ok(unique)
}

pub fn unique_frames(frames: Vec<Frame>) -> Result<Vec<Frame>, String> {
    Ok(unique_packets(frames)?
        .into_iter()
        .map(|p| p.frame)
        .collect())
}

fn group(frames: Vec<Frame>) -> Result<Vec<Vec<Packet>>, String> {
    // Match nearby carriers and slot timing. This does not identify a caller.
    let mut tracks: Vec<Vec<Packet>> = Vec::new();
    let mut active: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    for mut p in unique_packets(frames)? {
        let f = &p.frame;
        let bin = f.hz / BIN_HZ;
        let mut matching = None;
        for (&key, indices) in active.range_mut(bin - 1..=bin + 1) {
            indices.retain(|&i| f.time - tracks[i].last().unwrap().frame.time < 5.0);
            for &i in indices.iter() {
                let prev = tracks[i].last().unwrap();
                let dt = f.time - prev.frame.time;
                let df = f.hz.abs_diff(prev.frame.hz);
                if let Some(n) = slot_delta(dt).filter(|_| df < BIN_HZ) {
                    let candidate = (df, n, i, key);
                    if matching.is_none_or(|v| candidate < v) {
                        matching = Some(candidate);
                    }
                }
            }
        }
        let mut index = tracks.len();
        if let Some((_, n, i, key)) = matching {
            active.get_mut(&key).unwrap().retain(|&idx| idx != i);
            let slot = tracks[i].last().unwrap().slot + n;
            if slot < MAX_TRACK_SLOTS {
                p.slot = slot;
                index = i;
            }
        }
        if index == tracks.len() {
            if tracks.len() >= MAX_TRACKS {
                return Err("Слишком много несвязанных серий пакетов.".into());
            }
            tracks.push(vec![]);
        }
        let near = active.entry(bin).or_default();
        if near.len() >= MAX_BIN_TRACKS {
            return Err("Слишком много одновременных серий на одной частоте.".into());
        }
        tracks[index].push(p);
        near.push(index);
    }
    tracks.retain(|g| g.len() >= 2);
    preflight(tracks.iter().map(|g| g.last().unwrap().slot + 1))?;
    Ok(tracks)
}

// Third-order Butterworth high-pass, 110 Hz at 8 kHz, transposed direct form II.
#[derive(Default)]
struct HighPass {
    x: f64,
    y: f64,
    z: f64,
}

impl HighPass {
    fn sample(&mut self, value: i16) -> f32 {
        let a = value as f64 * 0.9172082684590732;
        let b = a + self.x;
        self.x = -a + 0.9171341994715533 * b;
        let c = b + self.y;
        self.y = -2.0 * b + 1.9101315961711836 * c + self.z;
        self.z = b - 0.9172823374465928 * c;
        c as f32
    }
}

fn rms(x: &[f32]) -> f64 {
    (x.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
}

/// Normalize once per intact run, with a 5 ms fade at either boundary.
fn finish_run(run: &mut Vec<f32>, output: &mut Vec<i16>) {
    if run.is_empty() {
        return;
    }
    let end = run.len() - 1;
    for i in 0..40 {
        let fade = (std::f32::consts::FRAC_PI_2 * i as f32 / 39.0)
            .sin()
            .powi(2);
        run[i] *= fade;
        run[end - i] *= fade;
    }
    let level = rms(run);
    let peak = run.iter().fold(0.0f32, |p, x| p.max(x.abs()));
    let gain = if level < 2.0 {
        1.0
    } else {
        48.0f32.min((2600.0 / level) as f32).min(24500.0 / peak)
    };
    output.extend(run.drain(..).map(|v| (v * gain).round() as i16));
}

struct Audio {
    pcm: Vec<i16>,
    start: f64,
    freq: u64,
    frames: usize,
    longest: usize,
}

fn decode_track(codec: &Codec, track: &[Packet]) -> Result<Option<Audio>, String> {
    let mut pcm = Vec::new();
    let mut run = Vec::new();
    let mut filter = HighPass::default();
    let mut decoder = None;
    let mut start = 0.0;
    let mut prev = None::<usize>;
    let mut freqs = Vec::new();
    let mut longest = 0;
    let mut sound = false;
    for packet in track {
        let f = &packet.frame;
        let steps = prev.map_or(1, |slot| packet.slot - slot);
        if steps > 1 || decoder.is_none() {
            decoder = Some(codec.open()?);
        }
        let Some(block) = decoder.as_mut().unwrap().decode(&f.data)? else {
            decoder = None;
            continue;
        };
        if steps > 1 {
            finish_run(&mut run, &mut pcm);
            // Do not infer missing speech or keep prediction across a dropout.
            pcm.resize(pcm.len() + (steps - 1) * SAMPLES, 0);
            filter = HighPass::default();
        }
        if prev.is_none() {
            start = f.time;
        }
        prev = Some(packet.slot);
        freqs.push(f.hz);
        for (samples, audible) in block
            .as_chunks::<{ SAMPLES / 2 }>()
            .0
            .iter()
            .zip(packet.audible)
        {
            if audible {
                run.extend(samples.iter().map(|&v| filter.sample(v)));
            } else {
                run.resize(run.len() + samples.len(), 0.0);
                filter = HighPass::default();
            }
        }
        sound |= rms(&run[run.len() - SAMPLES..]) > 5.0;
        longest = longest.max(run.len() / SAMPLES);
    }
    if freqs.len() < 2 || !sound {
        return Ok(None);
    }
    finish_run(&mut run, &mut pcm);
    freqs.sort_unstable();
    let lower = freqs[(freqs.len() - 1) / 2];
    let upper = freqs[freqs.len() / 2];
    let freq = lower + (upper - lower) / 2;
    Ok(Some(Audio {
        pcm,
        start,
        freq,
        frames: freqs.len(),
        longest,
    }))
}

fn write_wav(path: &Path, samples: &[i16]) -> Result<(), String> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("Не удалось создать {}: {e}", path.display()))?;
    let result = (|| {
        let mut writer = hound::WavWriter::new(BufWriter::new(file), spec)?;
        for &sample in samples {
            writer.write_sample(sample)?;
        }
        writer.finalize()
    })();
    result.map_err(|e| {
        let _ = fs::remove_file(path);
        format!("Ошибка записи WAV {}: {e}", path.display())
    })
}

pub fn render(
    dll: &Path,
    frames: Vec<Frame>,
    out: &Path,
    prefix: &str,
) -> Result<Vec<Clip>, String> {
    if prefix.is_empty() || prefix.contains(['/', '\\', ':']) {
        return Err("Некорректное имя файла WAV".into());
    }
    let tracks = group(frames)?;
    if tracks.is_empty() {
        return Ok(vec![]);
    }
    fs::create_dir_all(out).map_err(|e| format!("Не удалось создать {}: {e}", out.display()))?;
    let codec = Codec::load(dll)?;
    let mut clips = Vec::new();
    for track in tracks {
        if let Some(audio) = decode_track(&codec, &track)? {
            let file = format!("{prefix}-{:03}.wav", clips.len() + 1);
            write_wav(&out.join(&file), &audio.pcm)?;
            clips.push(Clip {
                file,
                start: audio.start,
                duration: audio.pcm.len() as f64 / f64::from(RATE),
                freq: audio.freq,
                frames: audio.frames,
                longest: audio.longest,
            });
        }
    }
    Ok(clips)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_timing_and_gaps() {
        assert_eq!(slot_delta(0.0), None);
        assert_eq!(slot_delta(0.0902), Some(1));
        assert_eq!(slot_delta(0.1799), Some(2));
        assert_eq!(slot_delta(0.177), None);
        assert_eq!(slot_delta(4.95), Some(55));
        assert_eq!(slot_delta(5.04), None);
        assert_eq!(slot_delta(f64::NAN), None);
    }

    #[test]
    fn bounds_wav_sizes_before_decoding() {
        assert!(preflight([MAX_TRACK_SLOTS]).is_ok());
        assert!(preflight([MAX_TRACK_SLOTS + 1]).is_err());
        assert!(preflight([usize::MAX]).is_err());
        assert!(preflight(std::iter::repeat_n(2, MAX_CLIPS + 1)).is_err());
        let max = MAX_TOTAL_SLOTS / MAX_TRACK_SLOTS;
        assert!(preflight(std::iter::repeat_n(MAX_TRACK_SLOTS, max)).is_ok());
        assert!(preflight(std::iter::repeat_n(MAX_TRACK_SLOTS, max + 1)).is_err());
        let samples = MAX_TOTAL_SLOTS * SAMPLES + (MAX_CLIPS - 1) * (RATE as usize / 2);
        assert!(samples * 2 + 44 < u32::MAX as usize);
    }

    #[test]
    fn rejects_invalid_file_names_before_loading_codec() {
        for prefix in ["", "../oops", "C:\\", "a:b"] {
            assert!(render(Path::new(""), vec![], Path::new(""), prefix).is_err());
        }
    }
}
