use crate::{
    config::{session_path, Settings},
    demod, markers,
    messages::{self, Collector},
    packet, sdr,
    spectrum::{Row, Spectrum},
    voice::{self, live, Clip, Frame},
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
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
    live: Option<Arc<live::Control>>,
    pub diagnostics: crate::diagnostics::Diagnostics,
    pub directory: std::sync::OnceLock<PathBuf>,
    pub inbox: messages::Shared,
    pub marks: markers::Shared,
    pub stop: Arc<AtomicBool>,
    pub ms: AtomicU64,
    pub bursts: AtomicU64,
    pub packets: AtomicU64,
    pub doppler_trials: AtomicU64,
    pub additional_voice_frames: AtomicU64,
    pub finishing: AtomicBool,
    pub packets_only: AtomicBool,
}
impl Meter {
    fn open_directory(&self, root: &Path) -> Result<PathBuf, String> {
        let dir = session_path(root)?;
        self.directory
            .set(dir.clone())
            .map_err(|_| "Папка сеанса уже создана")?;
        Ok(dir)
    }
}
#[derive(Clone)]
pub enum Source {
    Radio(u32),
    Replay(PathBuf),
    Pcap(PathBuf, bool),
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub messages: Option<messages::Totals>,
    pub bursts: u64,
    pub packets: u64,
    pub doppler_enabled: bool,
    pub doppler_trials: u64,
    /// Subset of packets recovered by the second pass, excluding duplicates.
    pub additional_voice_frames: u64,
    pub rdv_records: Option<u64>,
    pub wav_frames: u64,
    pub clips: Vec<Clip>,
    pub wav_seconds: f64,
    pub excerpt: Option<Excerpt>,
    pub warning: Option<String>,
    pub source: String,
    pub center_hz: u64,
    pub rate: u32,
    pub bandwidth_hz: u32,
    /// Inclusive software filter limits. RDV files have no receiver settings.
    pub capture_band_hz: Option<[u64; 2]>,
    /// All accepted frames, including those that produce no audible clip.
    pub packets_by_mhz: BTreeMap<u64, usize>,
}
impl Output {
    pub fn file(&self) -> Option<PathBuf> {
        (!self.clips.is_empty()).then(|| self.dir.join("Iridium.wav"))
    }
}
pub fn start(cfg: Settings, source: Source, live: Option<Arc<live::Control>>) -> Session {
    let meter = Arc::new(Meter {
        live,
        ..Meter::default()
    });
    let m = meter.clone();
    let (tx, spectrum) = sync_channel(32);
    let task = thread::spawn(move || {
        let result = run(cfg, source, m.clone(), tx);
        m.diagnostics.finish(
            m.directory.get().map(PathBuf::as_path),
            result.is_err(),
            result.as_ref().is_ok_and(|o| o.warning.is_some()),
        );
        result
    });
    Session {
        meter,
        spectrum,
        task,
    }
}
fn io(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn capture_band(center_hz: u64, bandwidth_hz: u32) -> [u64; 2] {
    let half = u64::from(bandwidth_hz) / 2;
    [
        center_hz.saturating_sub(half),
        center_hz.saturating_add(half),
    ]
}

fn count_by_mhz(frequencies: impl IntoIterator<Item = u64>) -> BTreeMap<u64, usize> {
    let mut counts = BTreeMap::new();
    for hz in frequencies {
        *counts.entry(hz / 1_000_000).or_insert(0) += 1;
    }
    counts
}

fn run(
    cfg: Settings,
    source: Source,
    m: Arc<Meter>,
    spec: SyncSender<Row>,
) -> Result<Output, String> {
    let hw = cfg.hardware();
    let codec = Path::new(cfg.codec.trim());
    let codec_check = if matches!(source, Source::Pcap(..)) {
        Ok(())
    } else if codec.is_absolute() {
        voice::check_codec(codec)
    } else {
        Err("Укажите полный путь к кодеку OnAir.".into())
    };
    let codec_error = match codec_check {
        Ok(()) => None,
        Err(e) if matches!(source, Source::Radio(_)) && (cfg.packets || cfg.messages) => {
            m.packets_only.store(true, Ordering::Release);
            Some(e)
        }
        Err(e) => return Err(e),
    };
    let root = Path::new(cfg.output.trim());
    // Give the UI the exact directory allocated for this job, including any
    // suffix added for two sessions started during the same second.
    let (dir, frames, mut warning, kind, rdv_records) = match source {
        Source::Pcap(file, only_sbd) => {
            // Validate the entire bounded PCAP before creating output. A
            // truncated capture must not leave a partially decoded session.
            let mut packets = Vec::new();
            let (records, ms) =
                crate::trace::read_pcap(&file, &m.stop, only_sbd, |burst, packet| {
                    packets.push((burst.time, burst.hz, packet));
                })
                .map_err(io)?;
            let dir = m.open_directory(root)?;
            let mut inbox = Collector::new(&dir, m.inbox.clone(), cfg.export_sbd);
            inbox.export_network = cfg.export_network;
            inbox.export_positions = cfg.export_positions;
            for (time, hz, packet) in packets {
                if m.stop.load(Ordering::Acquire) {
                    break;
                }
                let mut b = demod::Burst {
                    time,
                    hz,
                    confidence: 0,
                    bits: String::new(),
                };
                use crate::trace::Record;
                match packet {
                    Record::Sbd(pdu) => inbox.replay_packet(&b, &pdu),
                    Record::Fragment(text) => inbox.replay_fragment(&b, text),
                    Record::Ida(pos, source) => {
                        inbox.replay_position(&b, pos, source);
                    }
                    Record::Ppp(frame, stamp) => inbox.replay_ppp(&b, frame, stamp),
                    Record::Network(frame, stamp) => {
                        inbox.epoch_us = stamp.saturating_sub((time * 1e6).round() as u64);
                        inbox.network(&b, &frame);
                    }
                    Record::System(raw) => {
                        b.bits = raw;
                        inbox.push(&b, true);
                    }
                }
                m.ms.store((time * 1000.) as u64, Ordering::Release);
                m.bursts.fetch_add(1, Ordering::Release);
            }
            let warning = if m.bursts.load(Ordering::Acquire) < records {
                Some("Повтор PCAP остановлен. Сохранены обработанные пакеты.".to_string())
            } else {
                m.ms.store(ms, Ordering::Release);
                None
            };
            inbox.publish(f64::INFINITY);
            (
                dir,
                Vec::new(),
                warning,
                String::from(if only_sbd {
                    "sbd-pcap"
                } else if crate::trace::is_xng(&file) {
                    "xng"
                } else {
                    "pcap"
                }),
                None,
            )
        }
        Source::Replay(file) => {
            let v = packet::read_frames(&file)?;
            let records = v.len() as u64;
            let v = voice::unique_frames(v)?;
            m.packets.store(v.len() as u64, Ordering::Release);
            (
                m.open_directory(root)?,
                v,
                None,
                String::from("rdv"),
                Some(records),
            )
        }
        Source::Radio(seconds) => {
            let dir = m.open_directory(root)?;
            let (frames, warning) = capture(&hw, &dir, seconds, &cfg, m.clone(), spec)?;
            let records = if cfg.packets {
                let bytes = fs::metadata(dir.join("packets.rdv")).map_err(io)?.len();
                let n = packet::record_count(bytes)?;
                if n != frames.len() {
                    return Err("Размер RDV не совпадает с числом записанных пакетов".into());
                }
                Some(n as u64)
            } else {
                None
            };
            (dir, frames, warning, hw.driver.clone(), records)
        }
    };
    m.finishing.store(true, Ordering::Release);
    let packets = frames.len() as u64;
    let packets_by_mhz = count_by_mhz(frames.iter().map(|frame| frame.hz));
    let clips = if let Some(e) = codec_error {
        let message = format!("Только пакеты. {e}");
        warning = Some(warning.map_or_else(|| message.clone(), |w| format!("{w} {message}")));
        Vec::new()
    } else {
        voice::render(codec, frames, &dir.join("clips"), "clip")
            .map_err(|e| format!("{e} · {}", dir.display()))?
    };
    let (wav_seconds, excerpt) = combine(&dir, &clips)?;
    let radio = !matches!(kind.as_str(), "rdv" | "sbd-pcap" | "pcap" | "xng");
    let messages =
        if (cfg.messages && radio) || matches!(kind.as_str(), "sbd-pcap" | "pcap" | "xng") {
            let inbox = m.inbox.lock().unwrap();
            if let Some(err) = &inbox.error {
                warning = Some(warning.map_or_else(|| err.clone(), |w| format!("{w} {err}")));
            }
            Some(inbox.stats)
        } else {
            None
        };
    let output = Output {
        dir: dir.clone(),
        messages,
        capture_ms: m.ms.load(Ordering::Acquire),
        packets,
        doppler_enabled: radio && cfg.doppler,
        doppler_trials: m.doppler_trials.load(Ordering::Acquire),
        additional_voice_frames: m.additional_voice_frames.load(Ordering::Acquire),
        rdv_records,
        wav_frames: clips.iter().map(|clip| clip.frames as u64).sum(),
        bursts: m.bursts.load(Ordering::Acquire),
        clips,
        wav_seconds,
        excerpt,
        warning,
        center_hz: if radio { hw.freq } else { 0 },
        bandwidth_hz: if radio { hw.bandwidth } else { 0 },
        rate: if radio { hw.rate } else { 0 },
        capture_band_hz: radio.then(|| capture_band(hw.freq, hw.bandwidth)),
        packets_by_mhz,
        source: kind,
    };
    fs::write(
        dir.join("session.json"),
        serde_json::to_vec_pretty(&output).map_err(io)?,
    )
    .map_err(io)?;
    Ok(output)
}

// The tail of each block overlaps the next block. Process the overlap
// after both passes so a good detection on either side is retained.
#[derive(Default)]
struct Recent {
    seen: std::collections::VecDeque<(f64, u64)>,
}
impl Recent {
    fn first(&mut self, time: f64, hz: u64) -> bool {
        while self.seen.front().is_some_and(|(t, _)| time - t >= 0.00028) {
            self.seen.pop_front();
        }
        if self.seen.iter().any(|(_, freq)| freq.abs_diff(hz) < 1800) {
            return false;
        }
        self.seen.push_back((time, hz));
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Detection {
    Duplex,
    Simplex,
    Recovered,
}

// A retry from the previous block's overlap can precede a regular detection
// by a few samples. Prefer the regular frame regardless of its timestamp.
fn prefer_regular(list: &mut Vec<(demod::Burst, Detection)>) {
    if !list.iter().any(|(_, kind)| *kind == Detection::Recovered) {
        return;
    }
    let regular: Vec<_> = list
        .iter()
        .filter(|(b, kind)| *kind == Detection::Duplex && packet::parse(b).is_some())
        .map(|(b, _)| (b.time, b.hz))
        .collect();
    list.retain(|(b, kind)| {
        *kind != Detection::Recovered
            || !regular
                .iter()
                .any(|&(time, hz)| (b.time - time).abs() < 0.00028 && b.hz.abs_diff(hz) < 1800)
    });
}

// Keep the data decoder's one-second timeline and live audio's 180 ms cadence.
// In voice-only recording mode the 0.1.7 tracker needs frequent observations.
fn stride_samples(rate: u32, messages: bool, live: bool, doppler: bool) -> usize {
    if messages {
        rate as usize
    } else if live {
        rate as usize * 180 / 1000
    } else if doppler {
        rate as usize / 8
    } else {
        rate as usize
    }
}

fn capture(
    hw: &sdr::Config,
    dir: &Path,
    seconds: u32,
    cfg: &Settings,
    m: Arc<Meter>,
    spec: SyncSender<Row>,
) -> Result<(Vec<Frame>, Option<String>), String> {
    let text_enabled = cfg.messages;
    let mut predictor = cfg.doppler.then(demod::doppler::Tracker::default);
    let mut file = if cfg.packets {
        let mut f = File::create(dir.join("packets.rdv")).map_err(io)?;
        f.write_all(packet::MAGIC).map_err(io)?;
        Some(f)
    } else {
        None
    };
    let (tx, rx) = sync_channel::<Vec<u8>>(128);
    let rate = hw.rate;
    let live_control = m
        .live
        .clone()
        .filter(|_| !m.packets_only.load(Ordering::Acquire));
    let monitoring = live_control.as_ref().is_some_and(|c| c.enabled());
    let stride = stride_samples(rate, text_enabled, monitoring, cfg.doppler);
    let fast = stride < rate as usize;
    let stride_sec = stride as f64 / rate as f64;
    let (jobs, worker) = sync_channel::<(u64, Vec<u8>, Instant)>(if fast { 32 } else { 6 });
    let codec = PathBuf::from(cfg.codec.trim());
    let freq = hw.freq;
    let [low, high] = capture_band(freq, hw.bandwidth);
    let count = m.clone();
    let mut messages = text_enabled.then(|| Collector::new(dir, m.inbox.clone(), cfg.export_sbd));
    if let Some(inbox) = messages.as_mut() {
        inbox.export_network = cfg.export_network;
        inbox.export_positions = cfg.export_positions;
        inbox.export_gdb = cfg.export_gdb;
    }
    let mut log = text_enabled.then(|| crate::monitor::Log::new(dir, m.inbox.clone()));
    let simplex = text_enabled && high >= 1_626_000_000 && low <= 1_626_500_000;
    let decode = thread::spawn(move || -> Result<Vec<Frame>, String> {
        let audio = live_control
            .map(|c| live::Monitor::start(c, codec, (stride_sec * 1000.).round() as u64));
        let mut all: Vec<Frame> = Vec::new();
        let mut tail: Vec<(demod::Burst, Detection)> = Vec::new();
        let mut last_time = 0.0;
        let mut channel = Recent::default();
        let mut radio = Recent::default();
        let mut accepted = Recent::default();
        let mut marks = markers::Batch::default();
        let mut pulses = text_enabled.then(|| demod::pulse::Detector::new(rate, freq, low, high));
        let mut workspace = demod::Workspace::default();
        // One final iteration flushes detections held back for the next block.
        for block in worker.into_iter().map(Some).chain(std::iter::once(None)) {
            let started = Instant::now();
            let queued = block.as_ref().map(|(_, _, instant)| *instant);
            let mut list = std::mem::take(&mut tail);
            if let Some((start, buf, _)) = block {
                let origin = start as f64 / rate as f64;
                last_time = origin + buf.len() as f64 / (2. * rate as f64);
                let long = if simplex {
                    demod::demod_messages(&buf, rate, freq)
                } else {
                    Vec::new()
                };
                let short = workspace.demod(&buf, rate, freq, text_enabled, pulses.as_mut());
                let extra = if let Some(tracker) = &mut predictor {
                    let extra = tracker.recover(&mut workspace, &buf, rate, freq, origin, &short);
                    count
                        .doppler_trials
                        .store(tracker.trials, Ordering::Release);
                    extra
                } else {
                    Vec::new()
                };
                if let (Some(p), Some(rec)) = (pulses.as_mut(), log.as_mut()) {
                    p.refine(&buf, rate, freq, origin);
                    for (t, hz, evidence) in p.events.drain(..) {
                        rec.pulse(t, hz, evidence);
                    }
                }
                for (mut burst, kind) in short
                    .into_iter()
                    .map(|b| (b, Detection::Duplex))
                    .chain(long.into_iter().map(|b| (b, Detection::Simplex)))
                    .chain(extra.into_iter().map(|b| (b, Detection::Recovered)))
                {
                    if !(low..=high).contains(&burst.hz) {
                        continue;
                    }
                    let overlap = burst.time >= stride_sec;
                    burst.time += origin;
                    if overlap {
                        tail.push((burst, kind));
                    } else {
                        list.push((burst, kind));
                    }
                }
            }
            prefer_regular(&mut list);
            list.sort_by(|(a, _), (b, _)| {
                a.time
                    .total_cmp(&b.time)
                    .then_with(|| b.confidence.cmp(&a.confidence))
            });
            for (burst, kind) in list {
                let page = kind == Detection::Simplex;
                if radio.first(burst.time, burst.hz) {
                    count.bursts.fetch_add(1, Ordering::Release);
                }
                let frame = if page { None } else { packet::parse(&burst) };
                if let (Some(inbox), Some(rec)) = (messages.as_mut(), log.as_mut()) {
                    if !page || channel.first(burst.time, burst.hz) {
                        let label = inbox
                            .push(&burst, page)
                            .or_else(|| frame.as_ref().map(|_| "Голос"));
                        rec.burst(&burst, page, label, inbox);
                    }
                }
                let Some(f) = frame else {
                    continue;
                };
                if !accepted.first(f.time, f.hz) {
                    continue;
                }
                if all.len() >= packet::MAX_RECORDS {
                    return Err("Превышен лимит пакетов RDV, сократите сеанс".into());
                }
                if let Some(w) = file.as_mut() {
                    packet::write_frame(w, &f).map_err(io)?;
                }
                if !text_enabled {
                    marks.push(f.time, f.hz, "Голос");
                }
                if let Some(tracker) = &mut predictor {
                    tracker.observe(f.time, f.hz);
                    if kind == Detection::Recovered {
                        count
                            .additional_voice_frames
                            .fetch_add(1, Ordering::Release);
                    }
                }
                if let Some(monitor) = &audio {
                    monitor.offer(&f);
                }
                all.push(f);
                count.packets.store(all.len() as u64, Ordering::Release);
            }
            if let Some(rec) = log.as_mut() {
                rec.publish(&mut marks);
            }
            marks.publish(&count.marks);
            if let Some(inbox) = messages.as_mut() {
                inbox.publish(last_time);
            }
            if let Some(sent) = queued {
                count
                    .diagnostics
                    .block(started.duration_since(sent), started.elapsed());
            }
        }
        if let Some(inbox) = messages.as_mut() {
            inbox.publish(f64::INFINITY);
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
    let block = stride * 2;
    let overlap = if simplex {
        rate as usize * 2 * demod::MESSAGE_OVERLAP_MS / 1000
    } else {
        rate as usize * 2 / 50
    };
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
            // Bound look-ahead independently of the size of the USB transfer.
            if fast {
                buf.truncate(block + overlap);
            }
            if let Err(
                std::sync::mpsc::TrySendError::Full(data)
                | std::sync::mpsc::TrySendError::Disconnected(data),
            ) = jobs.try_send((base, std::mem::replace(&mut buf, next), Instant::now()))
            {
                pending = Some(data);
                base += stride as u64;
                err = Some(String::from(
                    "Декодер не успевает. Снизьте частоту дискретизации.",
                ));
                break;
            }
            base += stride as u64;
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
        let _ = jobs.send((base, buf, Instant::now()));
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
    fn full_band_includes_both_limits() {
        let [low, high] = capture_band(1_621_000_000, 10_000_000);
        assert_eq!([low, high], [1_616_000_000, 1_626_000_000]);
        let band = low..=high;
        assert!(!band.contains(&1_615_999_999));
        assert!(band.contains(&1_616_000_000));
        assert!(band.contains(&1_626_000_000));
        assert!(!band.contains(&1_626_000_001));
        assert_eq!(
            capture_band(1_624_000_000, 3_500_000),
            [1_622_250_000, 1_625_750_000]
        );
    }

    #[test]
    fn packets_are_counted_by_whole_mhz_without_rounding() {
        let counts = count_by_mhz([
            1_616_000_000,
            1_616_999_999,
            1_617_000_000,
            1_625_999_999,
            1_626_000_000,
        ]);
        assert_eq!(
            counts,
            BTreeMap::from([(1616, 2), (1617, 1), (1625, 1), (1626, 1)])
        );
        assert_eq!(counts.values().sum::<usize>(), 5);
        assert!(count_by_mhz([]).is_empty());
    }

    #[test]
    fn preview_keeps_overlap_and_sample_clock_in_sync() {
        for rate in [1_024_000, 2_500_000, 8_000_000, 20_000_000] {
            let stride = stride_samples(rate, false, true, true);
            assert_eq!(stride * 1000, rate as usize * 180);
            assert_eq!(stride_samples(rate, false, true, false), stride);
            assert_eq!(stride_samples(rate, false, false, false), rate as usize);
            assert_eq!(stride * 50, rate as usize * 9);
        }
    }

    #[test]
    fn voice_recording_updates_predictor_between_short_blocks() {
        for rate in [1_024_000, 2_500_000, 8_000_000, 12_000_000, 20_000_000] {
            assert_eq!(stride_samples(rate, false, false, true) * 8, rate as usize);
            for live in [true, false] {
                for doppler in [true, false] {
                    assert_eq!(stride_samples(rate, true, live, doppler), rate as usize);
                }
            }
        }
    }

    #[test]
    fn overlap_counts_one_carrier_once_but_keeps_simultaneous_channels() {
        let mut r = Recent::default();
        let h = 1_623_720_000;
        assert!(r.first(0.99995, h));
        assert!(r.first(0.99997, h + 41_667));
        assert!(!r.first(1.00002, h + 120));
        assert!(!r.first(1.00004, h + 41_659));
        assert!(r.first(1.08995, h - 200));
    }
    #[test]
    fn directory_is_visible_before_capture_finishes() {
        let m = Meter::default();
        let base = std::env::temp_dir().join(format!(
            "ivd folder {} {}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert!(m.directory.get().is_none());
        let dir = m.open_directory(&base).unwrap();
        assert_eq!(m.directory.get(), Some(&dir));
        assert!(dir.is_dir());
        assert!(!m.finishing.load(Ordering::Acquire));
        std::fs::remove_dir(&dir).unwrap();
        std::fs::remove_dir(&base).unwrap();
    }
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
