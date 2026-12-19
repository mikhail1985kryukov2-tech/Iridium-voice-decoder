use crate::{
    config::{session_path, Settings},
    demod, packet, sdr,
    spectrum::{Row, Spectrum},
    voice::{self, Clip, Frame},
};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{sync_channel, Receiver, SyncSender},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Instant,
};

#[derive(Default)]
pub struct Meter {
    pub stop: Arc<AtomicBool>,
    pub ms: AtomicU64,
    pub bursts: AtomicU64,
    pub packets: AtomicU64,
    pub finishing: AtomicBool,
    pub packets_only: AtomicBool,
}
#[derive(Clone)]
pub enum Source {
    Radio(u32),
    Replay(PathBuf),
}
pub struct Session {
    pub meter: Arc<Meter>,
    pub spectrum: Receiver<Row>,
    pub task: JoinHandle<Result<Output, String>>,
}
/// A contiguous, unmodified portion of one clip, chosen by audio activity.
/// This is a listening aid, not speech recognition or a quality guarantee.
#[derive(Debug, Serialize, Clone)]
pub struct Excerpt {
    pub clip: String,
    pub freq: u64,
    pub offset_seconds: f64,
    pub seconds: f64,
    pub active_slots: usize,
}
#[derive(Debug, Serialize, Clone)]
pub struct Output {
    #[serde(skip)]
    pub dir: PathBuf,
    pub capture_ms: u64,
    pub bursts: u64,
    pub packets: u64,
    pub clips: Vec<Clip>,
    pub wav_seconds: f64,
    pub excerpt: Option<Excerpt>,
    pub warning: Option<String>,
    pub source: String,
    pub center_hz: u64,
    pub rate: u32,
    pub bandwidth_hz: u32,
}
impl Output {
    pub fn file(&self) -> Option<PathBuf> {
        (!self.clips.is_empty()).then(|| self.dir.join("Iridium.wav"))
    }
}
pub fn start(cfg: Settings, source: Source) -> Session {
    let meter = Arc::new(Meter::default());
    let m = meter.clone();
    let (tx, spectrum) = sync_channel(32);
    let task = thread::spawn(move || run(cfg, source, m, tx));
    Session {
        meter,
        spectrum,
        task,
    }
}
fn io(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn run(
    cfg: Settings,
    source: Source,
    m: Arc<Meter>,
    spec: SyncSender<Row>,
) -> Result<Output, String> {
    let hw = cfg.hardware();
    let codec = Path::new(cfg.codec.trim());
    let codec_check = if codec.is_absolute() {
        voice::check_codec(codec)
    } else {
        Err("Укажите полный путь к кодеку OnAir.".into())
    };
    let codec_error = match codec_check {
        Ok(()) => None,
        Err(e) if matches!(source, Source::Radio(_)) && cfg.packets => {
            m.packets_only.store(true, Ordering::Release);
            Some(e)
        }
        Err(e) => return Err(e),
    };
    let root = Path::new(cfg.output.trim());
    let (dir, frames, mut warning, kind) = match source {
        Source::Replay(file) => {
            let v = packet::read_frames(&file)?;
            m.packets.store(v.len() as u64, Ordering::Relaxed);
            (session_path(root)?, v, None, String::from("rdv"))
        }
        Source::Radio(seconds) => {
            let dir = session_path(root)?;
            let (frames, warning) = capture(&hw, &dir, seconds, cfg.packets, m.clone(), spec)?;
            (dir, frames, warning, hw.driver.clone())
        }
    };
    m.finishing.store(true, Ordering::Release);
    let clips = if let Some(e) = codec_error {
        let message = format!("Только пакеты. {e}");
        warning = Some(warning.map_or_else(|| message.clone(), |w| format!("{w} {message}")));
        Vec::new()
    } else {
        voice::render(codec, frames, &dir.join("clips"), "clip")
            .map_err(|e| format!("{e} · {}", dir.display()))?
    };
    let (wav_seconds, excerpt) = combine(&dir, &clips)?;
    let output = Output {
        dir: dir.clone(),
        capture_ms: m.ms.load(Ordering::Acquire),
        packets: m.packets.load(Ordering::Acquire),
        bursts: m.bursts.load(Ordering::Acquire),
        clips,
        wav_seconds,
        excerpt,
        warning,
        center_hz: if kind == "rdv" { 0 } else { hw.freq },
        bandwidth_hz: if kind == "rdv" { 0 } else { hw.bandwidth },
        rate: if kind == "rdv" { 0 } else { hw.rate },
        source: kind,
    };
    fs::write(
        dir.join("session.json"),
        serde_json::to_vec_pretty(&output).map_err(io)?,
    )
    .map_err(io)?;
    Ok(output)
}

fn capture(
    hw: &sdr::Config,
    dir: &Path,
    seconds: u32,
    keep: bool,
    m: Arc<Meter>,
    spec: SyncSender<Row>,
) -> Result<(Vec<Frame>, Option<String>), String> {
    let mut file = if keep {
        let mut f = File::create(dir.join("packets.rdv")).map_err(io)?;
        f.write_all(packet::MAGIC).map_err(io)?;
        Some(f)
    } else {
        None
    };
    let (tx, rx) = sync_channel::<Vec<u8>>(128);
    let (jobs, worker) = sync_channel::<(u64, Vec<u8>)>(6);
    let rate = hw.rate;
    let freq = hw.freq;
    let half = hw.bandwidth as u64 / 2;
    let count = m.clone();
    let decode = thread::spawn(move || -> Result<Vec<Frame>, String> {
        let mut all: Vec<Frame> = Vec::new();
        for (start, buf) in worker {
            let mut list = demod::demod(&buf, rate, freq);
            list.sort_by(|a, b| a.time.total_cmp(&b.time));
            for mut burst in list {
                // Adjacent blocks share 20 ms. Give the first half to the earlier block.
                if (start > 0 && burst.time < 0.010)
                    || (buf.len() >= rate as usize * 2 + rate as usize / 25 && burst.time >= 1.010)
                {
                    continue;
                }
                if burst.hz.abs_diff(freq) > half {
                    continue;
                }
                burst.time += start as f64 / rate as f64;
                count.bursts.fetch_add(1, Ordering::Relaxed);
                let Some(f) = packet::parse(&burst) else {
                    continue;
                };
                if all
                    .iter()
                    .rev()
                    .take_while(|x| f.time - x.time < 0.05)
                    .any(|x| (x.time - f.time).abs() < 0.00028 && x.hz.abs_diff(f.hz) < 1800)
                {
                    continue;
                }
                if !(1_615_000_000..=1_627_500_000).contains(&f.hz) {
                    continue;
                }
                if all.len() >= packet::MAX_RECORDS {
                    return Err("Превышен лимит пакетов RDV, сократите сеанс".into());
                }
                if let Some(w) = file.as_mut() {
                    packet::write_frame(w, &f).map_err(io)?;
                }
                all.push(f);
                count.packets.fetch_add(1, Ordering::Release);
            }
        }
        if let Some(f) = file {
            f.sync_all().map_err(io)?;
        }
        Ok(all)
    });
    let config = hw.clone();
    let stop = m.stop.clone();
    let limit = seconds as u64 * rate as u64 * 2;
    let reader = thread::spawn(move || sdr::stream(&config, stop, tx));
    let mut fft = Spectrum::new();
    let block = rate as usize * 2;
    let overlap = block / 50;
    let mut buf = Vec::with_capacity(block + overlap);
    let mut actual = 0u64;
    let mut base = 0u64;
    let mut err = None;
    let mut pending = None;
    let tic = Instant::now();
    for mut bytes in rx.iter() {
        if m.stop.load(Ordering::Acquire) {
            break;
        }
        bytes.truncate((limit - actual).min(bytes.len() as u64) as usize);
        actual += bytes.len() as u64;
        m.ms.store(actual * 500 / rate as u64, Ordering::Release);
        fft.update(&bytes, rate, |r| {
            let _ = spec.try_send(r);
        });
        buf.extend_from_slice(&bytes);
        while buf.len() >= block + overlap {
            let next = buf[block..].to_vec();
            if let Err(
                std::sync::mpsc::TrySendError::Full(data)
                | std::sync::mpsc::TrySendError::Disconnected(data),
            ) = jobs.try_send((base, std::mem::replace(&mut buf, next)))
            {
                pending = Some(data);
                base += rate as u64;
                err = Some(String::from(
                    "Декодер не успевает. Снизьте частоту дискретизации.",
                ));
                break;
            }
            base += rate as u64;
        }
        if actual >= limit || err.is_some() {
            break;
        }
    }
    m.stop.store(true, Ordering::Release);
    m.finishing.store(true, Ordering::Release);
    drop(rx);
    if let Err(e) = reader
        .join()
        .unwrap_or_else(|_| Err("Сбой драйвера SDR".into()))
    {
        err = Some(e);
    }
    if let Some(block) = pending {
        let _ = jobs.send(block);
    }
    if buf.len() >= overlap {
        let _ = jobs.send((base, buf));
    }
    drop(jobs);
    let frames = decode
        .join()
        .map_err(|_| "Сбой обработки пакетов".to_string())??;
    if actual == 0 {
        if let Some(e) = err {
            return Err(e);
        }
    }
    if actual > 0
        && tic.elapsed().as_secs_f64() > actual as f64 / (rate as f64 * 2.) + 10.
        && err.is_none()
    {
        err = Some("Захват занял больше времени, чем ожидалось. Проверьте USB.".into());
    }
    Ok((frames, err))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Window {
    start: usize,
    slots: usize,
    active: usize,
}
impl Window {
    fn rank(&self) -> (usize, usize) {
        (
            self.active.saturating_sub((self.slots - self.active) * 2),
            self.active,
        )
    }
}

/// Prefer sustained runs, but allow pauses of up to 360 ms within phrases.
/// A clip is already limited to 10,000 slots. Only scan 12 seconds ahead.
fn choose_window(activity: &[bool]) -> Option<Window> {
    let mut best: Option<Window> = None;
    for start in 0..activity.len() {
        if !activity[start] {
            continue;
        }
        let (mut active, mut gap) = (0, 0);
        for (i, &on) in activity[start..].iter().take(133).enumerate() {
            if !on {
                gap += 1;
                if gap > 4 {
                    break;
                }
                continue;
            }
            gap = 0;
            active += 1;
            let slots = i + 1;
            if active < 10 || 10 * active < 7 * slots {
                continue;
            }
            let win = Window {
                start,
                slots,
                active,
            };
            if best.is_none_or(|b| win.rank() > b.rank()) {
                best = Some(win);
            }
        }
    }
    best
}

fn combine(dir: &Path, clips: &[Clip]) -> Result<(f64, Option<Excerpt>), String> {
    if clips.is_empty() {
        return Ok((0., None));
    }
    let mut best: Option<(usize, Window)> = None;
    let tmp = dir.join("Iridium.partial");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 8000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(&tmp, spec).map_err(io)?;
    for (i, c) in clips.iter().enumerate() {
        if i > 0 {
            for _ in 0..4000 {
                w.write_sample(0i16).map_err(io)?;
            }
        }
        let mut reader = hound::WavReader::open(dir.join("clips").join(&c.file)).map_err(io)?;
        if reader.spec() != spec {
            return Err("Неожиданный формат WAV".into());
        }
        let mut activity = Vec::new();
        let mut energy = 0u64;
        for (n, sample) in reader.samples::<i16>().enumerate() {
            let v = sample.map_err(io)?;
            w.write_sample(v).map_err(io)?;
            energy += i64::from(v).pow(2) as u64;
            if n % 720 == 719 {
                activity.push(energy > 720 * 40 * 40);
                energy = 0;
            }
        }
        if let Some(win) = choose_window(&activity) {
            if best.is_none_or(|(_, b)| win.rank() > b.rank()) {
                best = Some((i, win));
            }
        }
    }
    let duration = w.duration() as f64 / 8000.;
    w.finalize().map_err(io)?;
    fs::rename(tmp, dir.join("Iridium.wav")).map_err(io)?;
    let excerpt = if let Some((index, win)) = best {
        let clip = &clips[index];
        let mut source = hound::WavReader::open(dir.join("clips").join(&clip.file)).map_err(io)?;
        source.seek((win.start * 720) as u32).map_err(io)?;
        let tmp = dir.join("Excerpt.partial");
        let mut dest = hound::WavWriter::create(&tmp, spec).map_err(io)?;
        for sample in source.samples::<i16>().take(win.slots * 720) {
            dest.write_sample(sample.map_err(io)?).map_err(io)?;
        }
        dest.finalize().map_err(io)?;
        fs::rename(tmp, dir.join("Excerpt.wav")).map_err(io)?;
        Some(Excerpt {
            clip: clip.file.clone(),
            freq: clip.freq,
            offset_seconds: win.start as f64 * 0.09,
            seconds: win.slots as f64 * 0.09,
            active_slots: win.active,
        })
    } else {
        None
    };
    Ok((duration, excerpt))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_or_empty_windows_are_not_offered() {
        assert_eq!(choose_window(&[]), None);
        assert_eq!(choose_window(&[false; 35]), None);
        assert_eq!(choose_window(&[true; 9]), None);
    }
    #[test]
    fn limits_excerpts_and_preserves_breaks() {
        let mut status = [true; 35];
        status[10..15].fill(false);
        assert_eq!(
            choose_window(&status),
            Some(Window {
                start: 15,
                slots: 20,
                active: 20
            })
        );
        assert_eq!(choose_window(&[true; 280]).unwrap().slots, 133);
    }
}
