//! Offline A/B playback. No audio files are modified on import or audition.
use crate::audio_fx::{self, Profile};
use eframe::egui::{self, Color32, RichText};
use std::{
    fs::OpenOptions,
    io::BufWriter,
    path::{Path, PathBuf},
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const HZ: u32 = 8_000;
const LIMIT: u32 = HZ * 60 * 30;
const TEAL: Color32 = Color32::from_rgb(69, 225, 199);
const BLUE: Color32 = Color32::from_rgb(131, 177, 247);
type Result<T> = std::result::Result<T, String>;

struct Track {
    samples: Arc<[i16]>,
    peaks: Vec<(i16, i16)>,
    rms: f64,
    peak: u16,
    clipped: usize,
}

impl Track {
    fn new(samples: Vec<i16>) -> Self {
        let power = samples.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>();
        let rms = (power / samples.len().max(1) as f64).sqrt();
        let peak = samples
            .iter()
            .map(|s| s.unsigned_abs())
            .max()
            .unwrap_or_default();
        let clipped = samples
            .iter()
            .filter(|&&s| matches!(s, i16::MIN | i16::MAX))
            .count();
        let peaks = samples
            .chunks(samples.len().div_ceil(2048).max(1))
            .map(|w| {
                w.iter()
                    .fold((0i16, 0i16), |(lo, hi), &s| (lo.min(s), hi.max(s)))
            })
            .collect();
        Self {
            samples: samples.into(),
            peaks,
            rms,
            peak,
            clipped,
        }
    }
    fn stats(&self) -> String {
        let db = |v: f64| {
            if v == 0.0 {
                "−∞".into()
            } else {
                format!("{:.1}", 20.0 * (v / 32768.0).log10())
            }
        };
        format!(
            "RMS {}   пик {} дБFS   на пределе {}",
            db(self.rms),
            db(self.peak.into()),
            self.clipped
        )
    }
}

fn read(path: &Path) -> Result<Track> {
    let mut r = hound::WavReader::open(path).map_err(|e| e.to_string())?;
    let spec = r.spec();
    if spec.channels != 1
        || spec.sample_rate != HZ
        || spec.bits_per_sample != 16
        || spec.sample_format != hound::SampleFormat::Int
    {
        return Err("Нужен WAV с монофоническим PCM, 8000 Гц, 16 бит".into());
    }
    if r.duration() == 0 || r.duration() > LIMIT {
        return Err("Откройте непустой WAV длительностью до 30 минут".into());
    }
    let samples = r
        .samples::<i16>()
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(Track::new(samples))
}

fn export(source: &Path, samples: &[i16], profile: Profile) -> Result<PathBuf> {
    let name = source
        .file_stem()
        .ok_or("Нет имени файла")?
        .to_string_lossy();
    let suffix = match profile {
        Profile::VoiceOnly => "voice",
        Profile::Noise => "rnnoise",
        Profile::Speech => "speech",
        Profile::Original => return Err("Выберите обработку".into()),
    };
    for i in 1..=999 {
        let path = source.with_file_name(format!("{name}-{suffix}-{i:03}.wav"));
        let file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        };
        let res = (|| -> hound::Result<()> {
            let mut w = hound::WavWriter::new(
                BufWriter::new(file),
                hound::WavSpec {
                    channels: 1,
                    sample_rate: HZ,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )?;
            for &s in samples {
                w.write_sample(s)?;
            }
            w.finalize()
        })();
        if let Err(e) = res {
            let _ = std::fs::remove_file(&path);
            return Err(e.to_string());
        }
        return Ok(path);
    }
    Err("Нет свободного имени для экспорта".into())
}

pub(crate) fn process_file(path: &Path, profile: Profile) -> Result<PathBuf> {
    let source = read(path)?;
    export(path, &audio_fx::process(&source.samples, profile), profile)
}

enum Done {
    Open(PathBuf, Track),
    Render(Profile, Track, Duration),
    Saved(PathBuf),
}

struct Player {
    sink: rodio::Sink,
    _stream: rodio::OutputStream,
    start: Instant,
    offset: usize,
}

impl Player {
    fn open(track: &Track, offset: usize) -> Result<Self> {
        let (stream, handle) = rodio::OutputStream::try_default().map_err(|e| e.to_string())?;
        let sink = rodio::Sink::try_new(&handle).map_err(|e| e.to_string())?;
        sink.append(rodio::buffer::SamplesBuffer::new(
            1,
            HZ,
            track.samples[offset..].to_vec(),
        ));
        Ok(Self {
            sink,
            _stream: stream,
            start: Instant::now(),
            offset,
        })
    }
}

#[derive(Default)]
pub struct Studio {
    source: Option<(PathBuf, Track)>,
    processed: Option<(Profile, Track)>,
    use_fx: bool,
    position: usize,
    player: Option<Player>,
    task: Option<JoinHandle<Result<Done>>>,
    message: String,
}

impl Studio {
    pub fn finish(&mut self) {
        self.stop();
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }

    pub fn busy(&self) -> bool {
        self.task.is_some()
    }
    pub fn open(&mut self, path: PathBuf) {
        if self.busy() {
            return;
        }
        self.stop();
        self.message = "Чтение WAV…".into();
        self.task = Some(thread::spawn(move || {
            let audio = read(&path)?;
            Ok(Done::Open(path, audio))
        }));
    }
    pub fn stop(&mut self) {
        self.player = None;
        self.position = 0;
    }
    fn current(&self) -> Option<&Track> {
        if self.use_fx {
            self.processed.as_ref().map(|v| &v.1)
        } else {
            self.source.as_ref().map(|v| &v.1)
        }
    }
    fn resume(&mut self) {
        self.player = None;
        if let Some(track) = self.current() {
            let pos = if self.position >= track.samples.len() {
                0
            } else {
                self.position
            };
            match Player::open(track, pos) {
                Ok(p) => self.player = Some(p),
                Err(e) => self.message = format!("Ошибка звука — {e}"),
            }
        }
    }
    pub fn tick(&mut self, ctx: &egui::Context) {
        if self.busy() {
            ctx.request_repaint_after(Duration::from_millis(40));
        }
        if self.task.as_ref().is_some_and(|t| t.is_finished()) {
            let result = self
                .task
                .take()
                .unwrap()
                .join()
                .unwrap_or_else(|_| Err("Ошибка фоновой обработки".into()));
            match result {
                Err(e) => self.message = e,
                Ok(Done::Open(path, track)) => {
                    self.stop();
                    self.source = Some((path, track));
                    self.processed = None;
                    self.use_fx = false;
                    self.message.clear();
                }
                Ok(Done::Render(profile, track, dt)) => {
                    self.processed = Some((profile, track));
                    self.use_fx = true;
                    self.message = format!(
                        "{} · {:.0} мс. Переключайте A и B для сравнения.",
                        profile.label(),
                        dt.as_secs_f64() * 1000.
                    );
                    if self.player.is_some() {
                        self.resume();
                    }
                }
                Ok(Done::Saved(path)) => self.message = format!("Сохранено — {}", path.display()),
            }
        }
        if let Some(p) = &self.player {
            if p.sink.empty() {
                self.stop();
            } else {
                self.position = p.offset + (p.start.elapsed().as_secs_f64() * HZ as f64) as usize;
                ctx.request_repaint_after(Duration::from_millis(33));
            }
        }
    }
    fn select(&mut self, profile: Profile) {
        if profile == Profile::Original || self.processed.as_ref().is_some_and(|v| v.0 == profile) {
            self.use_fx = profile != Profile::Original;
            if self.player.is_some() {
                self.resume();
            }
        } else if let Some((_, track)) = &self.source {
            let input = Arc::clone(&track.samples);
            self.message = "Обработка копии…".into();
            self.task = Some(thread::spawn(move || {
                let start = Instant::now();
                let track = Track::new(audio_fx::process(&input, profile));
                Ok(Done::Render(profile, track, start.elapsed()))
            }));
        }
    }
    pub fn show(&mut self, ui: &mut egui::Ui, last: Option<PathBuf>) {
        let busy = self.busy();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!busy, egui::Button::new("Открыть WAV…"))
                .clicked()
            {
                if let Some(p) = super::wav_dialog() {
                    self.open(p);
                }
            }
            if let Some(p) = last {
                if ui
                    .add_enabled(!busy, egui::Button::new("Последний сеанс"))
                    .clicked()
                {
                    self.open(p);
                }
            }
            if let Some((p, _)) = &self.source {
                ui.label(
                    RichText::new(p.file_name().unwrap_or_default().to_string_lossy()).color(TEAL),
                )
                .on_hover_text(p.display().to_string());
            }
        });
        if self.source.is_none() {
            ui.add_space(12.);
            ui.label("Перетащите WAV сюда или откройте запись сеанса.");
            ui.small(
                "PCM 16 бит · моно · 8 кГц · до 30 минут. Оригинал сохраняется без изменений.",
            );
            ui.label(&self.message);
            return;
        }
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal_wrapped(|ui| {
                for p in [
                    Profile::Original,
                    Profile::Speech,
                    Profile::Noise,
                    Profile::VoiceOnly,
                ] {
                    let selected = if self.use_fx {
                        self.processed.as_ref().map(|v| v.0) == Some(p)
                    } else {
                        p == Profile::Original
                    };
                    let prefix = if p == Profile::Original { "A" } else { "B" };
                    if ui
                        .selectable_label(selected, format!("{prefix}  {}", p.label()))
                        .clicked()
                    {
                        self.select(p);
                    }
                }
                if let Some((profile, track)) = &self.processed {
                    if ui
                        .button("Сохранить B")
                        .on_hover_text("Новый WAV рядом с оригиналом")
                        .clicked()
                    {
                        let src = self.source.as_ref().unwrap().0.clone();
                        let data = Arc::clone(&track.samples);
                        let p = *profile;
                        self.message = "Сохранение…".into();
                        self.task = Some(thread::spawn(move || {
                            export(&src, &data, p).map(Done::Saved)
                        }));
                    }
                }
            });
        });
        let total = self.source.as_ref().unwrap().1.samples.len();
        let progress = self.position.min(total) as f32 / total as f32;
        let mut seek = None;
        for (name, track, color) in [
            ("A", self.source.as_ref().map(|v| &v.1), BLUE),
            ("B", self.processed.as_ref().map(|v| &v.1), TEAL),
        ] {
            if let Some(t) = track {
                ui.colored_label(color, format!("{name}    {}", t.stats()));
                if let Some(f) = waveform(ui, t, color, progress) {
                    seek = Some(f);
                }
            }
        }
        if let Some(f) = seek {
            self.position = ((total - 1) as f32 * f) as usize;
            if self.player.is_some() {
                self.resume();
            }
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(if self.player.is_some() {
                    "Пауза"
                } else {
                    "Слушать"
                })
                .clicked()
            {
                if self.player.is_some() {
                    self.player = None;
                } else {
                    self.resume();
                }
            }
            if ui.button("Стоп").clicked() {
                self.stop();
            }
            ui.monospace(format!(
                "{:.2} / {:.2} с",
                self.position.min(total) as f64 / HZ as f64,
                total as f64 / HZ as f64
            ));
            if busy {
                ui.spinner();
            }
        });
        ui.small(&self.message);
    }
}

fn waveform(ui: &mut egui::Ui, track: &Track, color: Color32, progress: f32) -> Option<f32> {
    let (r, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 42.), egui::Sense::click());
    let p = ui.painter();
    p.rect_filled(r, 3., Color32::from_rgb(17, 26, 39));
    let y = |v: i16| r.center().y - v as f32 * r.height() / 65536.;
    let bins = track.peaks.len();
    let columns = (r.width().ceil() as usize).max(1).min(bins);
    for i in 0..columns {
        let (lo, hi) = track.peaks[i * bins / columns..(i + 1) * bins / columns]
            .iter()
            .fold((0i16, 0i16), |(a, b), &(c, d)| (a.min(c), b.max(d)));
        let x = r.left() + (i as f32 + 0.5) * r.width() / columns as f32;
        p.vline(x, y(hi)..=y(lo) + 0.5, (1., color));
    }
    p.vline(
        r.left() + progress * r.width(),
        r.y_range(),
        (1.5, Color32::WHITE),
    );
    if response.clicked() {
        return response
            .interact_pointer_pos()
            .map(|v| ((v.x - r.left()) / r.width().max(1.)).clamp(0., 1.));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compare_view_paints_both_profiles_without_audio_device() {
        let ctx = egui::Context::default();
        let mut studio = Studio {
            source: Some((PathBuf::from("Тест.wav"), Track::new(vec![100; 801]))),
            processed: Some((Profile::Speech, Track::new(vec![200; 801]))),
            ..Default::default()
        };
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| studio.show(ui, None));
        });
        assert!(!output.shapes.is_empty());
        studio.position = 400;
        studio.select(Profile::Speech);
        assert_eq!(studio.position, 400);
        assert_eq!(studio.current().unwrap().samples[400], 200);
        studio.select(Profile::Original);
        assert_eq!(studio.position, 400);
        assert_eq!(studio.current().unwrap().samples[400], 100);
    }

    #[test]
    fn compares_full_scale_without_signed_overflow() {
        let track = Track::new(vec![i16::MIN, 0, i16::MAX]);
        assert_eq!((track.peak, track.clipped), (32768, 2));
        assert_eq!(track.peaks[0], (i16::MIN, 0));
    }
    #[test]
    fn copies_never_overwrite_an_original_or_each_other() {
        let dir = std::env::temp_dir().join(format!(
            "ivd-studio-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let src = dir.join("Тест.wav");
        std::fs::write(&src, b"untouched").unwrap();
        let a = export(&src, &[1, -2, 3], Profile::Speech).unwrap();
        let b = export(&src, &[4, 5, 6], Profile::Speech).unwrap();
        assert_ne!(a, b);
        assert_eq!(&*read(&a).unwrap().samples, &[1, -2, 3]);
        assert_eq!(&*read(&b).unwrap().samples, &[4, 5, 6]);
        assert_eq!(std::fs::read(&src).unwrap(), b"untouched");
        for p in [a, b, src] {
            std::fs::remove_file(p).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }
}
