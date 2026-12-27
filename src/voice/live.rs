//! Opt-in local monitoring of an authorized clear speech session. Input is a
//! copy of already accepted VOC frames. No access to the SDR, RDV or WAV files.
use super::{codec::Codec, fec, slot_delta, Frame, BIN_HZ, RATE, SAMPLES};
use crate::audio_fx::Isolator;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const TICK: usize = RATE as usize / 100;
const PREFILL: Duration = Duration::from_millis(140);
const CAP: usize = RATE as usize * 2;
const POLL: Duration = Duration::from_millis(20);

pub struct Control {
    // Odd means unmuted. A new generation invalidates even already queued audio.
    epoch: AtomicU64,
    pub volume: AtomicU32,
    pub level: AtomicU32,
    pub buffered_ms: AtomicU32,
    pub skipped: AtomicU64,
    pub error: Mutex<Option<String>>,
}

impl Default for Control {
    fn default() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            volume: AtomicU32::new(65),
            level: AtomicU32::new(0),
            buffered_ms: AtomicU32::new(0),
            skipped: AtomicU64::new(0),
            error: Mutex::new(None),
        }
    }
}

impl Control {
    pub fn enabled(&self) -> bool {
        self.generation() & 1 == 1
    }
    fn generation(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }
    pub fn enable(&self, on: bool) {
        let n = self.generation();
        if (n & 1 == 1) != on {
            self.clear();
            let _ = self
                .epoch
                .compare_exchange(n, n + 1, Ordering::AcqRel, Ordering::Acquire);
        }
    }
    pub fn clear(&self) {
        self.skipped.store(0, Ordering::Relaxed);
        self.reset_meter();
        if let Ok(mut e) = self.error.lock() {
            *e = None;
        }
    }
    fn reset_meter(&self) {
        self.level.store(0, Ordering::Relaxed);
        self.buffered_ms.store(0, Ordering::Relaxed);
    }
    fn fail(&self, generation: u64, message: String) {
        if self
            .epoch
            .compare_exchange(
                generation,
                (generation | 1) + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return;
        }
        self.reset_meter();
        if let Ok(mut e) = self.error.lock() {
            *e = Some(message);
        }
    }
}

struct Ticket {
    frame: Frame,
    epoch: u64,
    sent: Instant,
}

/// The recorder never waits for a codec, neural model or audio callback.
pub struct Monitor {
    sender: Option<SyncSender<Ticket>>,
    task: Option<JoinHandle<()>>,
    control: Arc<Control>,
}

impl Monitor {
    pub fn start(control: Arc<Control>, dll: PathBuf, block_ms: u64) -> Self {
        let (tx, rx) = sync_channel::<Ticket>(64);
        let ctl = control.clone();
        let task = thread::Builder::new()
            .name("live-audio".into())
            .spawn(move || {
                while let Ok(first) = rx.recv() {
                    let epoch = first.epoch;
                    if epoch != ctl.generation() || epoch & 1 == 0 {
                        continue;
                    }
                    let result = listen(&ctl, &dll, first, &rx, block_ms);
                    ctl.reset_meter();
                    if let Err(message) = result {
                        ctl.fail(epoch, message);
                    }
                }
            });
        let (sender, task) = match task {
            Ok(j) => (Some(tx), Some(j)),
            Err(e) => {
                control.fail(control.generation(), e.to_string());
                (None, None)
            }
        };
        Self {
            sender,
            task,
            control,
        }
    }
    pub fn offer(&self, frame: &Frame) {
        let epoch = self.control.generation();
        if epoch & 1 == 0 {
            return;
        }
        if let Some(tx) = &self.sender {
            let item = Ticket {
                frame: frame.clone(),
                epoch,
                sent: Instant::now(),
            };
            match tx.try_send(item) {
                Ok(()) => (),
                Err(TrySendError::Full(_)) => {
                    self.control.skipped.fetch_add(1, Ordering::Relaxed);
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.control.fail(epoch, "Поток звука остановлен".into())
                }
            }
        }
    }
}
impl Drop for Monitor {
    fn drop(&mut self) {
        drop(self.sender.take());
        if let Some(job) = self.task.take() {
            if job.join().is_err() {
                self.control
                    .fail(self.control.generation(), "Сбой звука".into());
            }
        }
        self.control.reset_meter();
    }
}

#[derive(Default)]
struct Buffer {
    samples: VecDeque<i16>,
    waiting: Option<Instant>,
}

impl Buffer {
    fn push(&mut self, pcm: &[i16], now: Instant) -> bool {
        if pcm.is_empty() {
            return false;
        }
        let overrun = self.samples.len() + pcm.len() > CAP;
        if overrun {
            self.samples.clear();
        }
        if self.samples.is_empty() {
            self.waiting = Some(now);
        }
        self.samples.extend(&pcm[pcm.len().saturating_sub(CAP)..]);
        overrun
    }
    fn pop(&mut self, now: Instant, output: &mut [i16; TICK]) {
        output.fill(0);
        if self
            .waiting
            .is_some_and(|t| now.saturating_duration_since(t) < PREFILL)
        {
            return;
        }
        self.waiting = None;
        let n = TICK.min(self.samples.len());
        for (dst, s) in output.iter_mut().zip(self.samples.drain(..n)) {
            *dst = s;
        }
    }
}

// One continuous audio source. No allocation, model evaluation, file I/O or
// blocking locks on the audio thread. Empty queues yield digital silence.
struct Speaker {
    buffer: Arc<Mutex<Buffer>>,
    control: Arc<Control>,
    epoch: u64,
    chunk: [i16; TICK],
    pos: usize,
}
impl Iterator for Speaker {
    type Item = i16;
    fn next(&mut self) -> Option<i16> {
        if self.epoch != self.control.generation() {
            return None;
        }
        if self.pos == TICK {
            self.pos = 0;
            if let Ok(mut buf) = self.buffer.try_lock() {
                buf.pop(Instant::now(), &mut self.chunk);
                self.control
                    .buffered_ms
                    .store((buf.samples.len() / 8) as u32, Ordering::Relaxed);
            } else {
                self.chunk.fill(0);
            }
            let volume = self.control.volume.load(Ordering::Relaxed).min(100) as i32;
            let mut peak = 0;
            for x in &mut self.chunk {
                *x = (*x as i32 * volume / 100) as i16;
                peak = peak.max(u32::from(x.unsigned_abs()));
            }
            self.control.level.store(peak, Ordering::Relaxed);
        }
        self.pos += 1;
        Some(self.chunk[self.pos - 1])
    }
}
impl rodio::Source for Speaker {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> u16 {
        1
    }
    fn sample_rate(&self) -> u32 {
        RATE
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[derive(Default)]
struct Audio {
    filter: Option<Isolator>,
    fresh: bool,
}

impl Audio {
    fn flush(&mut self, out: &mut Vec<i16>) {
        if let Some(filter) = self.filter.take() {
            filter.finish(out);
        }
        self.fresh = true;
    }
    fn accept(&mut self, pcm: Option<[i16; SAMPLES]>, audible: [bool; 2], out: &mut Vec<i16>) {
        let Some(pcm) = pcm else {
            self.flush(out);
            out.resize(out.len() + SAMPLES, 0);
            return;
        };
        for (part, valid) in pcm.as_chunks::<{ SAMPLES / 2 }>().0.iter().zip(audible) {
            if valid {
                self.fresh = false;
                self.filter
                    .get_or_insert_with(Isolator::default)
                    .push(part, out);
            } else {
                self.flush(out);
                out.resize(out.len() + part.len(), 0);
            }
        }
    }
}

/// Monitor a single coherent sequence at a time. Never feed two simultaneous
/// series into the same predictive decoder or mix them on the speaker.
#[derive(Default)]
struct Series {
    candidates: VecDeque<Frame>,
    last: Option<(f64, u64)>,
    audio: Audio,
}

impl Series {
    fn finish(&mut self, out: &mut Vec<i16>) {
        self.audio.flush(out);
        self.candidates.clear();
        self.last = None;
    }

    fn accept(
        &mut self,
        frame: Frame,
        out: &mut Vec<i16>,
        mut decode: impl FnMut(&Frame, bool) -> Result<(Option<[i16; SAMPLES]>, [bool; 2]), String>,
    ) -> Result<(), String> {
        if let Some((time, hz)) = self.last {
            let dt = frame.time - time;
            if dt > 0.46 {
                self.finish(out);
            } else {
                let Some(n) = slot_delta(dt).filter(|_| frame.hz.abs_diff(hz) < BIN_HZ) else {
                    return Ok(());
                };
                if n > 1 {
                    self.audio.flush(out);
                    out.resize(out.len() + (n - 1) * SAMPLES, 0);
                }
            }
        }
        if self.last.is_none() {
            self.candidates.retain(|f| frame.time - f.time < 0.10);
            let first = self
                .candidates
                .iter()
                .filter(|f| {
                    slot_delta(frame.time - f.time) == Some(1) && frame.hz.abs_diff(f.hz) < BIN_HZ
                })
                .min_by_key(|f| frame.hz.abs_diff(f.hz));
            let Some(first) = first else {
                if self.candidates.len() >= 64 {
                    self.candidates.pop_front();
                }
                self.candidates.push_back(frame);
                return Ok(());
            };
            let (pcm, mask) = decode(first, true)?;
            self.audio.accept(pcm, mask, out);
            self.candidates.clear();
        }
        let (pcm, mask) = decode(&frame, self.audio.fresh)?;
        self.audio.accept(pcm, mask, out);
        self.last = Some((frame.time, frame.hz));
        Ok(())
    }
}

fn listen(
    control: &Arc<Control>,
    dll: &std::path::Path,
    first: Ticket,
    rx: &Receiver<Ticket>,
    block_ms: u64,
) -> Result<(), String> {
    let epoch = first.epoch;
    let codec = Codec::load(dll)?;
    let mut decoder = None;
    let (_stream, handle) =
        rodio::OutputStream::try_default().map_err(|e| format!("Аудиовыход — {e}"))?;
    let sink = rodio::Sink::try_new(&handle).map_err(|e| e.to_string())?;
    let buffer = Arc::new(Mutex::new(Buffer::default()));
    sink.append(Speaker {
        buffer: buffer.clone(),
        control: control.clone(),
        epoch,
        chunk: [0; TICK],
        pos: TICK,
    });
    let mut series = Series::default();
    let mut out = Vec::with_capacity(SAMPLES * 6);
    let mut pending = Some(first);
    let mut last_input = Instant::now();
    loop {
        if control.generation() != epoch {
            break;
        }
        out.clear();
        let item = match pending.take() {
            Some(frame) => Ok(frame),
            None => rx.recv_timeout(POLL),
        };
        let mut done = false;
        match item {
            Ok(t) if t.epoch == epoch && t.sent.elapsed() < Duration::from_secs(2) => {
                last_input = Instant::now();
                series.accept(t.frame, &mut out, |f, reset| {
                    let (_, mask) = fec::inspect(&f.data).ok_or("Недопустимый голосовой кадр")?;
                    if reset || decoder.is_none() {
                        decoder = Some(codec.open()?);
                    }
                    let samples = decoder.as_mut().unwrap().decode(&f.data)?;
                    Ok((samples, mask))
                })?;
            }
            Ok(_) => {
                control.skipped.fetch_add(1, Ordering::Relaxed);
            }
            Err(RecvTimeoutError::Timeout) => {
                if last_input.elapsed() >= Duration::from_millis(block_ms + 210)
                    && series.last.is_some()
                {
                    series.finish(&mut out);
                    decoder = None;
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                series.finish(&mut out);
                done = true;
            }
        }
        if !out.is_empty() {
            let mut buf = buffer.lock().map_err(|_| "Ошибка буфера звука")?;
            if buf.push(&out, Instant::now()) {
                control.skipped.fetch_add(1, Ordering::Relaxed);
            }
        }
        if done {
            // Drain the bounded tail, but never wait indefinitely on a failed device.
            let stop = Instant::now() + Duration::from_millis(2250);
            while Instant::now() < stop && control.generation() == epoch {
                if buffer
                    .lock()
                    .map_err(|_| "Ошибка буфера звука")?
                    .samples
                    .is_empty()
                {
                    thread::sleep(Duration::from_millis(40));
                    break;
                }
                thread::sleep(POLL);
            }
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(ms: u32, hz: u64) -> Frame {
        Frame {
            time: f64::from(ms) / 1000.,
            hz,
            data: [0; 39],
            confidence: 100,
        }
    }
    const HZ: u64 = 1_620_000_000;
    #[test]
    fn calls_do_not_mix_and_a_gap_resets_prediction() {
        let mut series = Series::default();
        let mut seen = Vec::new();
        let mut out = Vec::new();
        for (time, hz) in [
            (0, HZ),
            (15, HZ + 50_000),
            (90, HZ),
            (105, HZ + 50_000),
            (270, HZ),
            (360, HZ),
        ] {
            series
                .accept(frame(time, hz), &mut out, |f, reset| {
                    seen.push((f.hz, reset));
                    Ok((Some([0; SAMPLES]), [true, true]))
                })
                .unwrap();
        }
        assert_eq!(seen, vec![(HZ, true), (HZ, false), (HZ, true), (HZ, false)]);
        assert!(!out.is_empty());
        series.finish(&mut out);
        assert_eq!(out, vec![0; 5 * SAMPLES]);
    }

    #[test]
    fn masked_audio_and_decoder_erasures_are_silent() {
        let mut a = Audio::default();
        let mut out = vec![];
        a.accept(Some([32000; SAMPLES]), [false, false], &mut out);
        a.accept(None, [true, true], &mut out);
        assert_eq!(out, vec![0; 2 * SAMPLES]);
        assert!(a.fresh);
    }

    #[test]
    fn queue_stays_bounded_and_mute_invalidates_pending_sound() {
        let control = Arc::new(Control::default());
        assert!(!control.enabled());
        control.enable(true);
        let epoch = control.generation();
        let t = Instant::now() - Duration::from_secs(1);
        let mut b = Buffer::default();
        b.push(&[300; TICK], t);
        let mut data = [42; TICK];
        b.pop(t, &mut data);
        assert_eq!(data, [0; TICK]);
        assert!(b.push(&vec![1000; CAP + 1], t));
        assert_eq!(b.samples.len(), CAP);
        let mut player = Speaker {
            buffer: Arc::new(Mutex::new(b)),
            control: control.clone(),
            epoch,
            chunk: [0; TICK],
            pos: TICK,
        };
        assert_eq!(player.next(), Some(650));
        control.enable(false);
        control.enable(true);
        assert_eq!(player.next(), None);
        control.fail(epoch, "stale error".into());
        assert!(control.enabled());
    }

    #[test]
    fn preview_overload_does_not_block_recording() {
        let control = Arc::new(Control::default());
        control.enable(true);
        let (tx, rx) = sync_channel(1);
        let monitor = Monitor {
            sender: Some(tx),
            task: None,
            control: control.clone(),
        };
        monitor.offer(&frame(0, HZ));
        monitor.offer(&frame(90, HZ));
        assert_eq!(control.skipped.load(Ordering::Relaxed), 1);
        assert_eq!(rx.try_recv().unwrap().frame.time, 0.);
        drop(rx);
        monitor.offer(&frame(180, HZ));
        assert!(!control.enabled());
        assert!(control.error.lock().unwrap().is_some());
    }

    #[test]
    fn codec_failure_is_local_to_the_preview() {
        let control = Arc::new(Control::default());
        control.enable(true);
        let monitor = Monitor::start(
            control.clone(),
            PathBuf::from("nonexistent-test-codec.invalid"),
            180,
        );
        monitor.offer(&frame(0, HZ));
        drop(monitor);
        assert!(!control.enabled());
        assert!(control.error.lock().unwrap().is_some());
    }

    // Windows CI generates this synthetic spoken phrase with SAPI. The mock
    // returns PCM instead of invoking a third-party speech DLL or an SDR.
    #[test]
    #[ignore = "requires an 8 kHz mono SAPI test fixture"]
    fn speech_reaches_speaker_before_capture_finishes() {
        let pcm = hound::WavReader::open("speech-fixture.wav")
            .unwrap()
            .samples::<i16>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let mut series = Series::default();
        let mut queue = Buffer::default();
        let mut out = Vec::new();
        let mut heard = None;
        let mut audible = 0;
        let begin = Instant::now();
        let mut input = pcm.chunks_exact(SAMPLES);
        let slots = input.len();
        for i in 0..slots {
            let time = begin + Duration::from_millis(i as u64 * 90);
            series
                .accept(frame(90 * i as u32, HZ), &mut out, |_, _| {
                    Ok((
                        Some(input.next().unwrap().try_into().unwrap()),
                        [true, true],
                    ))
                })
                .unwrap();
            assert!(!queue.push(&out, time));
            out.clear();
            for j in 0..9 {
                let mut chunk = [0; TICK];
                queue.pop(time + Duration::from_millis(j * 10), &mut chunk);
                if chunk.iter().any(|&v| v.unsigned_abs() > 30) {
                    audible += 1;
                    heard.get_or_insert(i);
                }
            }
        }
        println!(
            "Speech reached output at slot {heard:?} of {slots}, audible 10 ms chunks {audible}"
        );
        assert!(heard.is_some_and(|i| i < slots / 2));
        assert!(audible > 60);
        assert!(input.next().is_none());
    }
}
