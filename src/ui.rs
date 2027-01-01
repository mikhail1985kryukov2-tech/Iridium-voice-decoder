use crate::{
    config::{Settings, LABELS},
    engine::{self, Output, Session, Source},
    sdr,
    spectrum::{Row, N},
};
use eframe::egui::{self, *};
mod geography;
mod overlay;
mod panel;
mod protocols;
pub(crate) mod studio;
use std::{
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT},
    UI::Controls::Dialogs::*,
};
const BASE: Color32 = Color32::from_rgb(10, 16, 25);
const PANEL: Color32 = Color32::from_rgb(17, 26, 39);
const LINE: Color32 = Color32::from_rgb(39, 54, 72);
const TEXT: Color32 = Color32::from_rgb(232, 241, 249);
const DIM: Color32 = Color32::from_rgb(151, 173, 196);
const ACC: Color32 = Color32::from_rgb(69, 225, 199);
const RED: Color32 = Color32::from_rgb(255, 123, 116);
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
pub fn alert(s: &str) {
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
            std::ptr::null_mut(),
            wide(s).as_ptr(),
            wide("Iridium voice decoder").as_ptr(),
            16,
        );
    }
}
fn folder_path(path: &Path, create: bool) -> Result<Vec<u16>, String> {
    if !path.is_absolute() {
        return Err("Нужен полный путь к папке записей".into());
    }
    if create {
        std::fs::create_dir_all(path).map_err(|e| e.to_string())?;
    }
    if !path.is_dir() {
        return Err(format!("Папка не найдена · {}", path.display()));
    }
    let mut path: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .map(|c| if c == 47 { 92 } else { c })
        .collect();
    if path.contains(&0) {
        return Err("Недопустимый путь".into());
    }
    path.push(0);
    Ok(path)
}

fn open_directory(path: &Path, create: bool) -> Result<(), String> {
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let path = folder_path(path, create)?;
    let op = wide("open");
    // All buffers stay alive through the call. Pass the folder as one
    // Unicode path, separate from command-line parameters.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize <= 32 {
        return Err(format!("Проводник · ошибка {}", result as isize));
    }
    Ok(())
}

fn pcap_ready(path: &Path) -> bool {
    // Classic PCAP starts with a 24-byte file header. Wait until at least
    // one record (16-byte header and nonempty body) is on disk.
    path.is_absolute() && path.metadata().is_ok_and(|m| m.is_file() && m.len() > 40)
}

fn open_wireshark(path: &Path) -> Result<(), String> {
    if !pcap_ready(path) {
        return Err("Файл PCAP недоступен или ещё не содержит пакетов.".into());
    }
    let exe = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .ok_or("Не найден полный путь к Program Files.")?
        .join("Wireshark")
        .join("Wireshark.exe");
    if !exe.is_file() {
        return Err(format!("Wireshark не найден · {}", exe.display()));
    }
    std::process::Command::new(exe)
        .args(["-n", "-r"])
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Не удалось открыть Wireshark · {e}"))
}

fn packets_dialog() -> Option<PathBuf> {
    file_dialog("Iridium · WAV, RDV, PCAP и XNG\0*.wav;*.rdv;*.pcap;*.json;*.jsonl;*.ndjson\0")
}
fn wav_dialog() -> Option<PathBuf> {
    file_dialog("WAV · моно 8 кГц\0*.wav\0")
}
fn file_dialog(mask: &str) -> Option<PathBuf> {
    let mut path = vec![0u16; 32768];
    let filter = wide(mask);
    let mut f: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    f.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    f.lpstrFilter = filter.as_ptr();
    f.lpstrFile = path.as_mut_ptr();
    f.nMaxFile = path.len() as u32;
    f.Flags = OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST;
    if unsafe { GetOpenFileNameW(&mut f) } == 0 {
        return None;
    }
    Some(PathBuf::from(std::ffi::OsString::from_wide(
        &path[..path.iter().position(|v| *v == 0)?],
    )))
}
fn play(path: Option<&Path>) -> bool {
    let s = path.map(|p| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>());
    unsafe {
        PlaySoundW(
            s.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
            std::ptr::null_mut(),
            SND_FILENAME | SND_ASYNC | SND_NODEFAULT,
        ) != 0
    }
}
fn icon() -> IconData {
    IconData {
        rgba: crate::brand::pixels(),
        width: 64,
        height: 64,
    }
}
pub fn open(
    cfg: Settings,
    preview: Option<PathBuf>,
    pcap: Option<(PathBuf, bool)>,
) -> Result<(), String> {
    let opt = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Iridium voice decoder")
            .with_inner_size([810., 530.])
            .with_min_inner_size([618., 382.])
            .with_icon(icon()),
        ..Default::default()
    };
    eframe::run_native(
        "Iridium voice decoder",
        opt,
        Box::new(move |cc| {
            let ctx = &cc.egui_ctx;
            ctx.set_theme(Theme::Dark);
            let mut fonts = FontDefinitions::default();
            if let Ok(b) = std::fs::read(
                PathBuf::from(std::env::var_os("WINDIR").unwrap_or_default())
                    .join("Fonts/segoeui.ttf"),
            ) {
                fonts
                    .font_data
                    .insert("segoe".into(), FontData::from_owned(b).into());
                fonts
                    .families
                    .get_mut(&FontFamily::Proportional)
                    .unwrap()
                    .insert(0, "segoe".into());
            }
            ctx.set_fonts(fonts);
            let mut v = Visuals::dark();
            v.override_text_color = Some(TEXT);
            v.window_fill = PANEL;
            v.panel_fill = BASE;
            v.extreme_bg_color = BASE;
            v.widgets.inactive.bg_fill = LINE;
            v.widgets.inactive.weak_bg_fill = LINE;
            v.widgets.hovered.weak_bg_fill = Color32::from_rgb(50, 71, 94);
            v.widgets.active.weak_bg_fill = Color32::from_rgb(36, 87, 98);
            v.widgets.open.weak_bg_fill = Color32::from_rgb(36, 87, 98);
            v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
            v.widgets.hovered.bg_fill = Color32::from_rgb(47, 64, 84);
            v.selection.bg_fill = Color32::from_rgb(26, 104, 101);
            v.hyperlink_color = ACC;
            ctx.set_visuals(v);
            ctx.style_mut(|s| {
                s.animation_time = 0.06;
                s.spacing.item_spacing = vec2(6., 3.);
                s.spacing.interact_size.y = 22.;
                s.spacing.combo_height = 230.;
                s.spacing.button_padding = vec2(6., 3.);
                s.text_styles
                    .insert(TextStyle::Body, FontId::proportional(13.));
                s.text_styles
                    .insert(TextStyle::Button, FontId::proportional(13.));
            });
            let mut desk = Desk::new(cfg, preview);
            if let Some((file, map)) = pcap {
                desk.started = true;
                desk.cfg.output = desk
                    .preview
                    .as_ref()
                    .and_then(|p| p.parent())
                    .ok_or("Нет папки снимка")?
                    .display()
                    .to_string();
                desk.begin(Source::Pcap(file, false));
                if map && !desk.xng() {
                    desk.protocols.page = protocols::Page::Ira;
                }
            }
            Ok(Box::new(desk))
        }),
    )
    .map_err(|e| e.to_string())
}
const ROWS: usize = 256;
fn ramp(v: f32) -> Color32 {
    let palette = [
        [6u8, 14, 30],
        [11, 29, 60],
        [18, 57, 104],
        [18, 115, 157],
        [42, 207, 191],
        [242, 215, 112],
        [255, 120, 75],
        [255, 245, 237],
    ];
    let q = v.clamp(0., 0.99999) * 7.;
    let i = q as usize;
    let c = |k: usize| egui::lerp(palette[i][k] as f32..=palette[i + 1][k] as f32, q.fract()) as u8;
    Color32::from_rgb(c(0), c(1), c(2))
}
fn text(p: &Painter, pos: Pos2, s: impl ToString, size: f32, c: Color32) {
    p.text(pos, Align2::LEFT_CENTER, s, FontId::proportional(size), c);
}
fn right(p: &Painter, pos: Pos2, s: impl ToString, size: f32, c: Color32) {
    p.text(pos, Align2::RIGHT_CENTER, s, FontId::proportional(size), c);
}
fn time(ms: u64) -> String {
    let t = ms / 1000;
    format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}
fn rdv_size(packets: u64) -> String {
    let b = crate::packet::stored_bytes(packets);
    let s = if b < 1024 {
        format!("{b} Б")
    } else if b < 1024 * 1024 {
        format!("{:.1} КБ", b as f64 / 1024.)
    } else {
        format!("{:.2} МБ", b as f64 / (1024. * 1024.))
    };
    format!("RDV {}", s.replace('.', ","))
}
fn mhz(hz: f64) -> String {
    format!("{hz:.3}").replace('.', ",")
}
fn key(ui: &mut Ui, r: Rect, title: &str, fill: Color32, fg: Color32, enabled: bool) -> bool {
    let enabled = enabled && ui.is_enabled();
    let resp = ui.allocate_rect(
        r,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let bg = if !enabled {
        PANEL
    } else if resp.hovered() {
        fill.gamma_multiply(0.82)
    } else {
        fill
    };
    ui.painter().rect_filled(r, 5., bg);
    ui.painter().text(
        r.center(),
        Align2::CENTER_CENTER,
        title,
        FontId::proportional(13.),
        if enabled { fg } else { DIM },
    );
    if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
    } else {
        false
    }
}
fn axis_step(view: f64, width: f32) -> f64 {
    [
        0.01, 0.02, 0.025, 0.05, 0.1, 0.125, 0.2, 0.25, 0.5, 1.0, 2.0, 2.5, 5.0,
    ]
    .into_iter()
    .find(|step| step * width as f64 >= 76. * view)
    .unwrap_or(5.)
}

struct Chart {
    labels: overlay::Labels,
    image: ColorImage,
    texture: Option<TextureHandle>,
    count: usize,
    level: Row,
    dirty: bool,
    center: f64,
    span: f64,
    width: f64,
    zoom: usize,
}
impl Chart {
    fn new(cfg: &Settings) -> Self {
        Self {
            labels: overlay::Labels::new(cfg),
            image: ColorImage::new([N, ROWS], Color32::from_rgb(7, 15, 28)),
            texture: None,
            count: 0,
            level: [-110.; N],
            dirty: false,
            center: cfg.freq,
            span: cfg.rate as f64 / 1e6,
            width: cfg.width() as f64 / 1e6,
            zoom: cfg.zoom as usize,
        }
    }
    fn feed(&mut self, row: Row, ms: u64) {
        self.labels.observe(&row, ms);
        self.image.pixels.copy_within(0..(ROWS - 1) * N, N);
        let mut sorted = row;
        let floor = *sorted
            .select_nth_unstable_by(N / 2, |x, y| x.total_cmp(y))
            .1;
        for i in 0..N {
            self.level[i] = if self.count == 0 {
                row[i]
            } else {
                row[i].max(self.level[i] - 1.65)
            };
            self.image.pixels[i] = ramp(0.24 + (row[i] - floor) / 21.);
        }
        self.count += 1;
        self.dirty = true;
    }
    fn paint(&mut self, ui: &mut Ui, r: Rect) {
        let p = ui.painter().clone();
        let a = Rect::from_min_max(
            pos2(r.left() + 34., r.top() + 10.),
            r.right_bottom() - vec2(2., 24.),
        );
        let mid = a.top() + a.height() * 0.43;
        let view = self.span / self.zoom as f64;
        let bins = N / self.zoom;
        let first = (N - bins) / 2;
        let freq = |u: f32| self.center + (u as f64 - 0.5) * view;
        let y = |v: f32| mid - (mid - a.top()) * ((v + 95.) / 95.).clamp(0., 1.);
        p.rect_filled(a, 2., Color32::from_rgb(7, 15, 28));
        if self.dirty {
            if let Some(t) = self.texture.as_mut() {
                t.set(self.image.clone(), TextureOptions::LINEAR);
            } else {
                self.texture = Some(ui.ctx().load_texture(
                    "waterfall",
                    self.image.clone(),
                    TextureOptions::LINEAR,
                ));
            }
            self.dirty = false;
        }
        if let Some(t) = &self.texture {
            p.image(
                t.id(),
                Rect::from_min_max(pos2(a.left(), mid + 1.), a.max),
                Rect::from_min_max(
                    pos2((first as f32 + 0.5) / N as f32, 0.),
                    pos2(((first + bins) as f32 + 0.5) / N as f32, 1.),
                ),
                Color32::WHITE,
            );
        }
        if self.width < view {
            let border = (0.5 * (1. - self.width / view)) as f32 * a.width();
            for x0 in [a.left(), a.right() - border] {
                p.rect_filled(
                    Rect::from_min_size(pos2(x0, a.top()), vec2(border, a.height())),
                    0.,
                    Color32::from_rgba_unmultiplied(5, 11, 17, 150),
                );
            }
            for at in [a.left() + border, a.right() - border] {
                p.vline(
                    at,
                    a.y_range(),
                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 195, 96, 145)),
                );
            }
        }
        for i in 0..=4 {
            if mid - a.top() < 78. && i % 2 == 1 {
                continue;
            }
            let db = -20 * i;
            let yy = y(db as f32);
            p.hline(a.x_range(), yy, Stroke::new(1.0_f32, LINE));
            right(&p, pos2(a.left() - 7., yy), db, 11.5, DIM);
        }
        // Keep the receiver's exact centre visible between grid lines.
        let step = axis_step(view, a.width());
        let lo = self.center - view * 0.5;
        let hi = self.center + view * 0.5;
        let axis_y = a.bottom() + 12.;
        let c = a.center().x;
        for tick in (lo / step).ceil() as i64..=(hi / step).floor() as i64 {
            let f = tick as f64 * step;
            let at = a.left() + ((f - lo) / view) as f32 * a.width();
            if (at - c).abs() < 2. {
                continue;
            }
            p.vline(
                at,
                a.y_range(),
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(130, 160, 197, 35)),
            );
            let x = at.clamp(a.left() + 25., a.right() - 25.);
            if (x - c).abs() < 62. {
                continue;
            }
            p.text(
                pos2(x, axis_y),
                Align2::CENTER_CENTER,
                mhz(f),
                FontId::proportional(11.8),
                DIM,
            );
        }
        p.vline(
            c,
            a.y_range(),
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(130, 160, 197, 85)),
        );
        let center = if (self.center * 1000.).fract().abs() < 1e-6 {
            mhz(self.center)
        } else {
            format!("{:.6}", self.center).replace('.', ",")
        };
        p.text(
            pos2(c, axis_y),
            Align2::CENTER_CENTER,
            center,
            FontId::proportional(12.5),
            ACC,
        );
        p.hline(a.x_range(), mid, Stroke::new(1.0_f32, LINE));
        if self.count > 0 {
            let mut curve = Vec::with_capacity(N);
            let mut mesh = Mesh::default();
            for (i, &value) in self.level[first..first + bins].iter().enumerate() {
                let xx = a.left() + i as f32 * a.width() / bins as f32;
                let top = pos2(xx, y(value));
                curve.push(top);
                mesh.colored_vertex(top, Color32::from_rgba_unmultiplied(55, 220, 207, 70));
                mesh.colored_vertex(
                    pos2(xx, mid),
                    Color32::from_rgba_unmultiplied(23, 115, 157, 8),
                );
                if i > 0 {
                    let k = i as u32 * 2;
                    mesh.add_triangle(k - 2, k - 1, k);
                    mesh.add_triangle(k, k - 1, k + 1);
                }
            }
            p.add(Shape::mesh(mesh));
            p.add(Shape::line(curve, Stroke::new(1.3_f32, ACC)));
            let response = ui.allocate_rect(a, Sense::click());
            let focus = self.labels.draw(ui, &response, a, mid, view);
            if let Some(pos) = response.hover_pos().filter(|_| !focus) {
                let u = ((pos.x - a.left()) / a.width()).clamp(0., 1.);
                let i = first + ((u * bins as f32).round() as usize).min(bins - 1);
                p.vline(pos.x, a.y_range(), Stroke::new(1.0_f32, TEXT));
                let b = Rect::from_min_size(
                    pos2((pos.x + 6.).min(a.right() - 185.), mid + 6.),
                    vec2(180., 27.),
                );
                p.rect_filled(b, 5., PANEL);
                text(
                    &p,
                    b.center_bottom() + vec2(-80., -14.),
                    format!("{:.6} МГц   {:.1} dBFS", freq(u), self.level[i]).replace('.', ","),
                    13.,
                    TEXT,
                );
            }
        }
        right(&p, pos2(a.left() - 5., mid + 11.), "dBFS", 10.5, DIM);
        right(&p, pos2(a.left() - 5., a.bottom() + 12.), "МГц", 11., DIM);
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Spectrum,
    Messages,
    Data,
    Marks,
    Protocols,
    Studio,
}
struct Desk {
    cfg: Settings,
    draft: Settings,
    settings: bool,
    options_tab: u8,
    dev_msg: String,
    chart: Chart,
    job: Option<Session>,
    output: Option<Output>,
    last_dir: Option<PathBuf>,
    error: String,
    replay: bool,
    sbd_source: Option<PathBuf>,
    only_sbd: bool,
    only_acars_text: bool,
    protocols: protocols::View,
    pane: Pane,
    inbox: crate::messages::Shared,
    close: bool,
    studio: studio::Studio,
    live: std::sync::Arc<crate::voice::live::Control>,
    stats_tab: bool,
    telemetry: Option<std::sync::Arc<engine::Meter>>,
    playing: Option<Instant>,
    preview: Option<PathBuf>,
    shot: bool,
    started: bool,
    ms: u64,
    bursts: u64,
    packets: u64,
}
impl Desk {
    fn new(cfg: Settings, preview: Option<PathBuf>) -> Self {
        Self {
            draft: cfg.clone(),
            settings: false,
            options_tab: 0,
            dev_msg: String::new(),
            chart: Chart::new(&cfg),
            cfg,
            job: None,
            output: None,
            last_dir: None,
            error: String::new(),
            replay: false,
            sbd_source: None,
            only_sbd: false,
            only_acars_text: false,
            protocols: Default::default(),
            pane: Pane::Spectrum,
            inbox: Default::default(),
            close: false,
            studio: Default::default(),
            live: Default::default(),
            stats_tab: false,
            telemetry: None,
            playing: None,
            preview,
            shot: false,
            started: false,
            ms: 0,
            bursts: 0,
            packets: 0,
        }
    }
    fn import_file(&mut self, f: PathBuf) {
        if f.extension().is_some_and(|s| s.eq_ignore_ascii_case("wav")) {
            self.pane = Pane::Studio;
            self.stats_tab = false;
            self.playing = None;
            play(None);
            self.error.clear();
            self.studio.open(f);
        } else if crate::trace::is_xng(&f)
            || f.extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("pcap"))
        {
            self.begin(Source::Pcap(f, false));
        } else if f.extension().is_some_and(|s| s.eq_ignore_ascii_case("rdv")) {
            self.begin(Source::Replay(f));
        } else {
            self.error = "Выберите WAV, RDV, PCAP или XNG JSON/JSONL".into();
        }
    }

    fn begin(&mut self, source: Source) {
        if self.job.is_some() {
            return;
        }
        self.studio.stop();
        self.protocols = Default::default();
        self.only_acars_text = false;
        self.sbd_source = if let Source::Pcap(file, _) = &source {
            Some(file.clone())
        } else {
            None
        };
        if self.xng() {
            self.protocols.page = protocols::Page::Terminals;
        }
        self.replay = !matches!(source, Source::Radio(_));
        self.error.clear();
        self.output = None;
        self.last_dir = None;
        self.ms = 0;
        self.bursts = 0;
        self.packets = 0;
        self.playing = None;
        play(None);
        let cfg = self.cfg.clone();
        let mut next = Chart::new(&cfg);
        next.labels.options_from(&self.chart.labels);
        self.chart = next;
        self.live.clear();
        let monitor = (!self.replay && self.preview.is_none()).then(|| self.live.clone());
        let job = engine::start(cfg, source, monitor);
        self.inbox = job.meter.inbox.clone();
        self.telemetry = Some(job.meter.clone());
        if self.replay {
            self.pane = if self.sbd_source.is_some() {
                Pane::Protocols
            } else {
                Pane::Spectrum
            };
        }
        self.job = Some(job);
    }
    fn poll(&mut self, ctx: &Context) {
        if let Some(deadline) = self.playing {
            if Instant::now() >= deadline {
                self.playing = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
        let Some(job) = self.job.as_ref() else { return };
        self.ms = job.meter.ms.load(Ordering::Acquire);
        self.packets = job.meter.packets.load(Ordering::Acquire);
        self.bursts = job.meter.bursts.load(Ordering::Acquire);
        for r in job.spectrum.try_iter() {
            self.chart.feed(r, self.ms);
        }
        self.chart.labels.collect(&job.meter.marks, self.ms);
        if job.task.is_finished() {
            let job = self.job.take().unwrap();
            self.last_dir = job.meter.directory.get().cloned();
            match job.task.join() {
                Ok(Ok(out)) => {
                    self.chart.labels.collect(&job.meter.marks, out.capture_ms);
                    self.ms = out.capture_ms;
                    self.bursts = out.bursts;
                    self.packets = out.packets;
                    self.error = out.warning.clone().unwrap_or_default();
                    if !self.replay {
                        if let Err(e) = self.chart.labels.write(&out.dir) {
                            self.error = format!("{} Запись меток · {e}", self.error);
                        }
                    }
                    self.output = Some(out);
                }
                Ok(Err(e)) => self.error = e,
                Err(_) => self.error = "Сбой обработки".into(),
            }
            if self.close {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
        ctx.request_repaint_after(Duration::from_millis(25));
    }
    fn options(&mut self, ctx: &Context) {
        let mut visible = true;
        let mut apply = false;
        let mut import = false;
        let mut cancel = false;
        Window::new("Настройки")
            .open(&mut visible)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .resizable(false)
            .collapsible(false)
            .default_width(472.)
            .show(ctx, |ui| {
                ui.set_width(472.);
                ui.horizontal(|ui|{
                    for (id,title) in [(0,"Приёмник"),(1,"Запись"),(2,"Файлы и пути")] {
                        ui.selectable_value(&mut self.options_tab,id,title);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center),|ui|{ui.colored_label(DIM,concat!("v",env!("CARGO_PKG_VERSION")));});
                });
                ui.separator();
                ScrollArea::vertical()
                    .id_salt(("options",self.options_tab))
                    .max_height((ctx.screen_rect().height() - 142.).clamp(96., 210.))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let s = &mut self.draft;
                        ui.set_min_height(153.);
                        if self.options_tab==0{
                        ui.horizontal(|ui| {
                            ui.colored_label(DIM, "SDR");
                            for (i, name) in LABELS.iter().enumerate() {
                                let choice = ui.selectable_label(s.driver == i, *name);
                                if choice.clicked() && s.driver != i {
                                    s.select(i);
                                    self.dev_msg.clear();
                                }
                                if i == 0 && s.driver == 0 && s.rate < 8_000_000 {
                                    choice.on_hover_text(
                                        "Для HackRF рекомендуется частота дискретизации от 8 Мвыб/с.",
                                    );
                                }
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.colored_label(DIM, "Профиль");
                            panel::profile_picker(ui, s, 144.);
                            ui.colored_label(ACC, panel::band(crate::presets::Tuning::from_settings(s), s));
                        });
                        ui.horizontal(|ui| {
                            ui.colored_label(DIM, "Устройство №");
                            if ui.add(DragValue::new(&mut s.index).range(0..=31)).changed() {
                                s.bias = false;
                            }
                            if ui.button("Найти устройства").clicked() {
                                let hw = s.hardware();
                                self.dev_msg = match sdr::devices(&hw.driver, &hw.dll) {
                                    Ok(d) if d.is_empty() => "Устройства не найдены".into(),
                                    Ok(d) => d.join(", "),
                                    Err(e) => e,
                                };
                            }
                        });
                        if !self.dev_msg.is_empty() {
                            ui.add(Label::new(RichText::new(&self.dev_msg).small()).wrap());
                        }
                        ui.horizontal(|ui| {
                            let (name, step) = match s.driver {
                                0 => ("LNA, дБ", 8.),
                                2 => ("Чувствительность", 1.),
                                _ => ("Усиление, дБ", 1.),
                            };
                            ui.spacing_mut().slider_width = if s.driver == 0 { 96. } else { 248. };
                            ui.colored_label(DIM, name);
                            ui.add(Slider::new(&mut s.lna, 0..=40).step_by(step));
                            if s.driver == 0 {
                                ui.add_space(10.);
                                ui.colored_label(DIM, "VGA, дБ");
                                ui.add(Slider::new(&mut s.vga, 0..=62).step_by(2.));
                            }
                        });
                        if s.driver == 0 {
                            ui.checkbox(&mut s.bias, "Питание антенны от HackRF · 3,3 В, до 50 мА");
                            ui.label(
                                RichText::new("Только для совместимой антенны без внешнего питания.")
                                    .small()
                                    .color(if s.bias { RED } else { TEXT }),
                            );
                        }
                        }else if self.options_tab==2 {
                        Grid::new("ivd_paths")
                            .num_columns(2)
                            .spacing([10., 5.])
                            .show(ui, |ui| {
                                for (name, path, tip) in [
                                    ("DLL приёмников", &mut s.drivers, "Папка с DLL приёмников"),
                                    ("Кодек OnAir", &mut s.codec, "Файл DLL кодека Iridium от OnAir"),
                                    ("Папка записей", &mut s.output, "Папка для WAV и .rdv"),
                                ] {
                                    ui.colored_label(DIM, name).on_hover_text(tip);
                                    ui.add(TextEdit::singleline(path).desired_width(315.));
                                    ui.end_row();
                                }
                            });
                        ui.add_space(9.);
                        ui.horizontal_wrapped(|ui|{
                            ui.colored_label(DIM, "Разработчик");
                            ui.hyperlink_to("kryukov-1985@yandex.ru", "mailto:kryukov-1985@yandex.ru");
                            ui.hyperlink_to("@khv15", "https://t.me/khv15");
                        });
                        }else{
                        ui.checkbox(&mut s.packets, "Голосовые пакеты · RDV")
                            .on_hover_text("56 байт на кадр. Поток I/Q на диск не записывается.");
                        ui.checkbox(&mut s.doppler, "Компенсация Доплера для голоса")
                            .on_hover_text("После трёх кадров программа следит за изменением частоты и повторно ищет пропущенные кадры. Работает с живым звуком и записью.");
                        ui.checkbox(&mut s.messages,"Текст и данные · PCAP, CSV и журналы");
                        ui.separator();
                        ui.colored_label(DIM,"Сохранять содержимое разрешённых передач");
                        ui.checkbox(&mut s.export_gdb, "Рассылки GDB · BIN и предпросмотр")
                            .on_hover_text("Только свои или разрешённые открытые данные. Записывает содержимое после проверки всех частей.");
                        ui.checkbox(&mut s.export_network, "PPP и IPv4 · PCAP, адреса и HEX")
                            .on_hover_text("Только свои или разрешённые открытые данные. Сохраняет network.pcap до 64 МиБ. Включает адреса, порты и до 48 байт TCP/UDP в журнале протоколов.");
                        ui.checkbox(&mut s.export_sbd, "SBD и ACARS · PCAP, BIN и текст")
                            .on_hover_text("Для своих или разрешённых данных. Сохраняет байты SBD, собирает части ACARS и показывает русский разбор. В protocols.jsonl попадут адрес, текст и разбор, в messages.txt и messages.csv — исходные тексты и собранные сообщения. При повторе PCAP создаётся новая папка.");
                        ui.checkbox(&mut s.export_positions, "IDA · сохранять координаты в PCAP и JSONL")
                            .on_hover_text("Для своих или разрешённых данных. Карта работает и без записи координат. При записи XYZ попадают в bursts.pcap, XYZ и WGS-84 в protocols.jsonl.");
                        if !s.messages&&(s.export_sbd||s.export_gdb||s.export_network||s.export_positions){
                            ui.colored_label(DIM,"Для записи из эфира включите «Текст и данные».");
                        }
                        }
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Открыть RDV, PCAP или XNG").clicked() {
                        import = true;
                        apply = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let save = Button::new(RichText::new("Сохранить").color(BASE)).fill(ACC);
                        if ui.add(save).clicked() {
                            apply = true;
                        }
                        cancel=ui.button("Отмена").clicked();
                    });
                });
            });
        if cancel || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.settings = false;
            return;
        }
        if apply {
            if let Err(e) = self.draft.save() {
                self.dev_msg = e;
                return;
            }
            if self.cfg.driver != self.draft.driver
                || crate::presets::Tuning::from_settings(&self.cfg)
                    != crate::presets::Tuning::from_settings(&self.draft)
            {
                let mut next = Chart::new(&self.draft);
                next.labels.options_from(&self.chart.labels);
                self.chart = next;
            }
            self.chart.zoom = self.draft.zoom as usize;
            self.cfg = self.draft.clone();
            self.error.clear();
            visible = false;
            if import {
                if let Some(f) = packets_dialog() {
                    self.import_file(f);
                }
            }
        }
        self.settings = visible;
    }

    fn folder(&self) -> Option<&Path> {
        if let Some(job) = &self.job {
            return job.meter.directory.get().map(PathBuf::as_path);
        }
        self.output
            .as_ref()
            .map(|o| o.dir.as_path())
            .or(self.last_dir.as_deref())
            .or_else(|| Some(Path::new(self.cfg.output.trim())))
    }

    fn xng(&self) -> bool {
        self.sbd_source.as_deref().is_some_and(crate::trace::is_xng)
    }

    fn session_pcap(&self) -> Option<PathBuf> {
        if let Some(path) = &self.sbd_source {
            return (!self.xng()).then(|| path.clone());
        }
        // Never pick up an unrelated capture from the default output folder.
        if self.replay || (self.job.is_none() && self.output.is_none() && self.last_dir.is_none()) {
            return None;
        }
        self.folder().map(|dir| dir.join("bursts.pcap"))
    }

    fn footer(&mut self, ui: &mut Ui, r: Rect) {
        let p = ui.painter().clone();
        let y = r.center().y;
        let x = r.left();
        let mut edge = r.right();
        let mut button = |width: f32| {
            let a = Rect::from_min_size(pos2(edge - width, y - 11.5), vec2(width, 23.));
            edge -= width + 6.;
            a
        };
        let small = r.width() < 625.;
        let folder_button = button(if small { 65. } else { 106. });
        let open_folder = key(
            ui,
            folder_button,
            if small {
                "Папка"
            } else {
                "Открыть папку"
            },
            LINE,
            TEXT,
            self.folder().is_some(),
        );
        if let Some(dir) = self.folder() {
            ui.interact(folder_button, Id::new("folder_path"), Sense::hover())
                .on_hover_text(dir.display().to_string());
        }
        let mut import = false;
        if self.job.is_none() {
            import = key(ui, button(56.), "Файл…", LINE, TEXT, true);
        }
        let mut note = if self.output.is_none() && self.job.is_none() {
            panel::band(crate::presets::Tuning::from_settings(&self.cfg), &self.cfg)
        } else {
            String::new()
        };
        let mut audio = None;
        let mut stop = false;
        if let Some(result) = &self.output {
            if let Some(path) = result.file() {
                note = format!("WAV  {:.1} с", result.wav_seconds).replace('.', ",");
                if self.playing.is_some() {
                    stop = key(ui, button(66.), "Стоп", RED, BASE, true);
                } else {
                    let short = result.excerpt.as_ref();
                    let (title, bg, fg) = if short.is_some() {
                        ("Весь WAV", LINE, TEXT)
                    } else {
                        ("Слушать", ACC, BASE)
                    };
                    if key(ui, button(72.), title, bg, fg, true) {
                        audio = Some((path, result.wav_seconds));
                    }
                    if let Some(e) = short {
                        if key(ui, button(80.), "Фрагмент", ACC, BASE, true) {
                            audio = Some((result.dir.join("Excerpt.wav"), e.seconds));
                        }
                        note = format!("{} МГц", mhz(e.freq as f64 / 1e6));
                    }
                }
            } else if result.source == "xng" {
                note = "Позиции XNG".into();
            } else if matches!(result.source.as_str(), "sbd-pcap" | "pcap") {
                note = "Повтор PCAP".into();
            } else if let Some(t) = result.messages.filter(|t| t.data() > 0) {
                note = if t.complete() > 0 {
                    format!("Сообщений  {}", t.complete())
                } else {
                    format!("Кадров данных  {}", t.data())
                };
            } else if self.packets == 0 {
                note = "Нет голосовых кадров".into();
            } else {
                note = "Нет звука".into();
            }
        }
        if let Some(j) = &self.job {
            note = if j.meter.packets_only.load(Ordering::Acquire) {
                format!("{} · нет кодека", rdv_size(self.packets))
            } else if self.xng() {
                "Импорт XNG".into()
            } else if self.sbd_source.is_some() {
                "Повтор PCAP".into()
            } else if self.replay {
                "RDV → WAV".into()
            } else if self.cfg.messages && self.pane != Pane::Spectrum {
                "Приём данных".into()
            } else if self.cfg.packets && self.ms > 0 {
                rdv_size(self.packets)
            } else if self.packets == 0 {
                "Поиск голоса".into()
            } else {
                "Приём VOC".into()
            };
        }
        if !self.error.is_empty() {
            note = self.error.clone();
        }
        if open_folder {
            if let Some(dir) = self.folder() {
                let create = self.output.is_none() && self.job.is_none() && self.last_dir.is_none();
                if let Err(e) = open_directory(dir, create) {
                    self.error = e;
                }
            }
        }
        if import {
            if let Some(f) = packets_dialog() {
                self.import_file(f);
                return;
            }
        }
        if stop {
            play(None);
            self.playing = None;
        }
        if let Some((path, duration)) = audio {
            self.studio.stop();
            if play(Some(&path)) {
                self.playing = Some(Instant::now() + Duration::from_secs_f64(duration));
            } else {
                self.error = "Ошибка воспроизведения WAV".into();
            }
        }
        let mut cursor = x;
        let out = self.output.as_ref();
        let radio = if self.xng() {
            ("XNG", self.bursts, TEXT, "Позиции из JSON или JSONL")
        } else if self.sbd_source.is_some() {
            (
                "PCAP",
                self.bursts,
                TEXT,
                "Повторно разобранные записи PCAP",
            )
        } else if self.replay {
            (
                "RDV",
                out.and_then(|o| o.rdv_records).unwrap_or(self.packets),
                TEXT,
                "Записей в исходном RDV",
            )
        } else {
            ("Посылки", self.bursts, TEXT, "Радиопосылки без повторов")
        };
        let voc = if self.xng() {
            (
                "IDA",
                self.inbox.lock().unwrap().stats.ida_positions,
                ACC,
                "Проверенные позиции из XNG",
            )
        } else if self.sbd_source.is_some() && self.inbox.lock().unwrap().stats.ppp_replayed > 0 {
            (
                "IPv4",
                self.inbox.lock().unwrap().stats.ipv4,
                ACC,
                "Пакеты IPv4 из network.pcap",
            )
        } else if self.sbd_source.is_some() {
            (
                "SBD",
                self.inbox.lock().unwrap().stats.sbd.sbd_complete,
                ACC,
                "Полные сообщения SBD",
            )
        } else {
            (
                "Голос",
                self.packets,
                ACC,
                "Проверенные голосовые кадры без повторов",
            )
        };
        let wav = out.filter(|_| self.sbd_source.is_none()).map(|o| {
            (
                "В WAV",
                o.wav_frames,
                TEXT,
                "Кадры в звуковых файлах без учёта пауз",
            )
        });
        let stats = if let Some(o) = out {
            o.doppler_enabled
                .then_some((o.doppler_trials, o.additional_voice_frames))
        } else {
            self.job
                .as_ref()
                .filter(|_| !self.replay && self.cfg.doppler)
                .map(|job| {
                    (
                        job.meter.doppler_trials.load(Ordering::Acquire),
                        job.meter.additional_voice_frames.load(Ordering::Acquire),
                    )
                })
        };
        let doppler_tip = stats.map(|(trials, _)| format!(
            "Кадры, найденные при компенсации Доплера, уже включены в «Голос». Повторных проверок — {trials}."
        ));
        let doppler = stats
            .zip(doppler_tip.as_deref())
            .map(|((_, recovered), tip)| ("Доплер", recovered, ACC, tip));
        for (name, value, color, tip) in
            [Some(radio), Some(voc), wav, doppler].into_iter().flatten()
        {
            let needed = p
                .layout_no_wrap(name.into(), FontId::proportional(13.), DIM)
                .size()
                .x
                + 6.
                + p.layout_no_wrap(value.to_string(), FontId::monospace(14.), TEXT)
                    .size()
                    .x;
            if cursor + needed > edge {
                break;
            }
            let label = p.text(
                pos2(cursor, y),
                Align2::LEFT_CENTER,
                name,
                FontId::proportional(13.),
                DIM,
            );
            let qty = p.text(
                pos2(label.right() + 6., y),
                Align2::LEFT_CENTER,
                value,
                FontId::monospace(14.),
                color,
            );
            ui.allocate_rect(label.union(qty), Sense::hover())
                .on_hover_text(tip);
            cursor = qty.right() + 12.;
        }
        if !note.is_empty() && edge > cursor + 6. {
            let bounds = Rect::from_min_max(pos2(cursor, r.top()), pos2(edge, r.bottom()));
            let fg = if self.error.is_empty() { DIM } else { RED };
            let galley = p.layout_no_wrap(note.clone(), FontId::proportional(13.), fg);
            if !self.error.is_empty() || bounds.width() >= galley.size().x {
                p.with_clip_rect(bounds).galley(
                    pos2(cursor, y - galley.size().y * 0.5),
                    galley.clone(),
                    fg,
                );
            }
            if galley.size().x > bounds.width() {
                ui.allocate_rect(bounds, Sense::hover()).on_hover_text(note);
            }
        }
    }

    fn inbox_view(&mut self, ui: &mut Ui, r: Rect) {
        let xng = self.xng();
        let pcap = self.session_pcap().filter(|path| pcap_ready(path));
        let mut open = false;
        let inbox = self.inbox.lock().unwrap();
        let t = inbox.stats;
        let connected = (self.cfg.messages && !self.replay) || self.sbd_source.is_some();
        let data = self.pane == Pane::Data;
        ui.painter().rect_filled(r, 5., PANEL);
        ui.scope_builder(UiBuilder::new().max_rect(r.shrink(8.)), |ui| {
            ui.set_clip_rect(r.shrink(4.));
            ui.horizontal_wrapped(|ui| {
                if t.ppp_replayed>0 {
                    ui.colored_label(ACC,format!("Кадров PPP {} · IPv4 {} · см. Протоколы → PPP",t.ppp_replayed,t.ipv4));
                }else if xng {
                    ui.colored_label(ACC,format!("XNG · позиций {} · см. Протоколы → Терминалы IDA", t.ida_positions));
                }else if self.sbd_source.is_some() && !data{
                    ui.colored_label(ACC,format!("Пакетов SBD  {}    Составных сообщений  {}",t.sbd_replayed,t.sbd.sbd_multi));
                    ui.colored_label(DIM,if inbox.export_sbd {"Экспорт BIN"} else {"Без экспорта BIN"});
                }else if data {
                    ui.checkbox(&mut self.only_sbd,"Только SBD");
                    if self.only_sbd{
                        let s=t.sbd;
                        ui.colored_label(DIM,format!("Заголовки {} · доступ {} · без начала {} · конфликты {} · ошибки {}",
                            s.sbd_headers,s.sbd_access,s.sbd_orphans,s.sbd_conflicts,s.sbd_invalid));
                    }else{for (name, value) in [
                        ("IBC", t.ibc_frames), ("IRA", t.ira_frames), ("ISY", t.isy_frames),
                        ("IIP", t.iip_frames), ("IDA", t.ida_frames+t.ida_replayed), ("IMS", t.ims_frames),
                        ("ITL", t.itl_frames),
                    ] {
                        ui.colored_label(DIM, format!("{name}  {value}"));
                    }}
                } else {
                    ui.colored_label(DIM, format!(
                        "SMS  {}    Части SMS  {}       MSG  {}    Части MSG  {}       Без текста  {}",
                        t.sms, t.sms_parts, t.pages, t.pager_parts, t.pages_opaque
                    ));
                }
            });
            ui.horizontal_wrapped(|ui| {
                if t.ppp_replayed>0 {
                    ui.colored_label(DIM,format!("LCP {} · IPCP {} · время от первого пакета в файле",t.ppp_lcp,t.ppp_ipcp));
                    return;
                }
                if xng {
                    ui.colored_label(DIM,"Время от первой позиции XNG · координаты пересчитаны из XYZ.");
                    return;
                }
                let button = ui.add_enabled(pcap.is_some(), Button::new("Wireshark").small());
                open = button.clicked();
                if pcap.is_some() {
                    button.on_hover_text("Открыть bursts.pcap этого сеанса. Для новых пакетов откройте файл повторно.");
                } else {
                    button.on_disabled_hover_text("Кнопка станет доступна после записи первого пакета в bursts.pcap.");
                }
                if self.sbd_source.is_none() && !data {
                    ui.colored_label(DIM, "Фильтр SMS");
                    ui.monospace("gsm_sms");
                }
                if !data {
                    ui.checkbox(&mut self.only_acars_text,format!("Только ACARS с текстом ({})",t.acars_text_blocks))
                        .on_hover_text("Последние 200 записей с русским разбором. Счётчик показывает число проверенных блоков.");
                }
                if data && self.sbd_source.is_none() && !self.only_sbd {
                    ui.separator();
                    ui.colored_label(DIM, format!("Сигн. SMS  {}", t.sms_signals))
                        .on_hover_text("Кадры сигнализации SMS, включая продолжения CP-DATA");
                }
                let s=t.sbd;
                let tip=format!("Частей {} · односегментных {} · составных {}\nВ сборке {} · неполных {} · повторов {}\nЗаголовков {} · доступ {} · без начала {}\nКонфликтов {} · ошибок {} · потерь IDA {}\nПустых IMS {}",s.sbd_segments,s.sbd_single,s.sbd_multi,s.sbd_pending,s.sbd_incomplete,s.sbd_duplicates,s.sbd_headers,s.sbd_access,s.sbd_orphans,s.sbd_conflicts,s.sbd_invalid,t.sbd_ida_lost,t.ims_empty);
                ui.colored_label(ACC,format!("SBD {} · {} Б",s.sbd_complete,s.sbd_delivered_bytes)).on_hover_text(tip);
                if data && (s.sbd_pending+s.sbd_incomplete+s.sbd_duplicates>0){
                    ui.colored_label(DIM,format!("В сборке {} · неполных {} · повторов {}",s.sbd_pending,s.sbd_incomplete,s.sbd_duplicates));
                }else if data && t.ims_empty>0{
                    ui.colored_label(DIM,format!("Пустых IMS {}",t.ims_empty));
                }else if !data && s.sbd_complete>0 && self.sbd_source.is_none(){
                    ui.colored_label(DIM,if inbox.export_sbd {"Экспорт BIN"}else{"Без экспорта BIN"});
                }
            });
            ui.separator();
            if let Some(e) = &inbox.error {
                ui.colored_label(RED, e);
            }
            if !data && self.only_acars_text {
                let snapshot=protocols::Readings::from(&*inbox);
                self.protocols.readings(ui,snapshot);
                return;
            }
            let entries=if xng || (data && t.ppp_replayed>0) {
                &inbox.events
            } else if !data {
                &inbox.entries
            } else if self.only_sbd {
                &inbox.sbd_events
            } else {
                &inbox.data
            };
            if entries.is_empty() {
                ui.colored_label(
                    DIM,
                    if t.ppp_replayed>0 {
                        "В network.pcap находятся сетевые кадры. Откройте «Протоколы» или «Данные»."
                    }else if self.sbd_source.is_some() {
                        "Нет записей для этой вкладки"
                    }else if self.replay {
                        "В RDV только голос"
                    } else if !connected {
                        "Приём текста и данных выключен"
                    } else if data && self.only_sbd {
                        "Нет событий SBD"
                    } else if data {
                        "Нет подтверждённых кадров данных"
                    } else {
                        "Нет полных сообщений"
                    },
                );
            }
            ScrollArea::vertical()
                .id_salt(("local_messages",data,self.only_sbd,self.only_acars_text))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for item in entries.iter().rev() {
                        ui.horizontal_wrapped(|ui| {
                            ui.monospace(format!("+{}.{:03}", time(item.ms), item.ms % 1000));
                            ui.colored_label(ACC, item.kind);
                            if item.hz!=0 {ui.colored_label(DIM, format!("{:.6} МГц", item.hz as f64 / 1e6));}
                            if data && t.ppp_replayed==0 {ui.label(&item.text);}
                        });
                        if !data || t.ppp_replayed>0 {ui.add(Label::new(&item.text).selectable(true).wrap());}
                        ui.separator();
                    }
                });
        });
        drop(inbox);
        if let Some(path) = pcap.filter(|_| open) {
            if let Err(e) = open_wireshark(&path) {
                alert(&e);
            }
        }
    }

    fn live_bar(&mut self, ui: &mut Ui, area: Rect) {
        let p = ui.painter().clone();
        p.rect_filled(area.shrink2(vec2(0., 2.)), 4., PANEL);
        let ctrl = &self.live;
        let running = self.job.is_some();
        let no_codec = self
            .job
            .as_ref()
            .is_some_and(|j| j.meter.packets_only.load(Ordering::Acquire));
        let mut enabled = ctrl.enabled();
        let mut volume = ctrl.volume.load(Ordering::Relaxed);
        let peak = ctrl.level.load(Ordering::Relaxed);
        let queue = ctrl.buffered_ms.load(Ordering::Relaxed);
        let skipped = ctrl.skipped.load(Ordering::Relaxed);
        let error = ctrl.error.lock().ok().and_then(|e| e.clone());
        let (state, color) = if no_codec {
            ("Нет кодека", RED)
        } else if error.is_some() {
            ("Сбой звука", RED)
        } else if !enabled {
            ("Выключен", DIM)
        } else if !running {
            ("При старте", ACC)
        } else if peak > 0 {
            ("Речь", ACC)
        } else if queue > 0 {
            ("Пауза", DIM)
        } else {
            ("Ждём речь", DIM)
        };
        ui.scope_builder(UiBuilder::new().max_rect(area.shrink2(vec2(6.,3.))),|ui|{
            ui.horizontal_centered(|ui|{
                let toggle=ui.add_enabled(!no_codec,Checkbox::new(&mut enabled,RichText::new("Живой звук").strong().color(TEXT)))
                    .on_hover_text("Для своих открытых сеансов. Включите до старта без «Текст и данные» для короткой буферизации. Запись сохраняется отдельно.");
                if toggle.changed(){
                    ctrl.enable(enabled);
                    if enabled {self.studio.stop();play(None);self.playing=None;}
                }
                ui.colored_label(if enabled{ACC}else{DIM},"Только речь")
                    .on_hover_text("RNNoise и детектор речи. Шум и сомнительные фрагменты заглушаются.");
                let level=ui.allocate_exact_size(vec2(if area.width()>700.{60.}else{32.},7.), Sense::hover()).0;
                p.rect_filled(level,2.,LINE);
                if peak>0{
                    let fraction=(peak as f32 / 32768.).sqrt().min(1.);
                    p.rect_filled(Rect::from_min_size(level.min,vec2(level.width()*fraction,level.height())),2.,ACC);
                }
                ui.spacing_mut().slider_width=72.;
                if ui.add(Slider::new(&mut volume,0..=100).suffix(" %")).on_hover_text("Громкость только для прослушивания").changed(){
                    ctrl.volume.store(volume,Ordering::Relaxed);
                }
                let info=error.unwrap_or_else(||format!("В очереди {queue} мс звука. Пропущено при прослушивании — {skipped}."));
                ui.colored_label(color,state).on_hover_text(info);
                if enabled && running && area.width()>=650. {
                    ui.small(format!("Буфер {queue} мс")).on_hover_text("Длина очереди воспроизведения. Не включает задержку приёмника и звуковой карты.");
                }
            });
        });
    }

    fn page(&mut self, ui: &mut Ui) {
        let area = ui.max_rect().shrink2(vec2(8., 0.));
        let row = |start: f32, height: f32| {
            Rect::from_min_size(
                pos2(area.left(), area.top() + start),
                vec2(area.width(), height),
            )
        };
        self.controls(ui, row(0., 35.));
        let locked = self.job.is_some();
        let tune = if self.pane == Pane::Spectrum || self.pane == Pane::Marks {
            if locked {
                26.
            } else {
                40.
            }
        } else {
            0.
        };
        if tune > 0. {
            self.tuning(ui, row(37., tune), locked);
        }
        self.tabs(ui, row(37. + tune, 27.));
        let bar = if self.preview.is_some() || (locked && self.replay) {
            0.
        } else {
            32.
        };
        if bar > 0. {
            self.live_bar(ui, row(65. + tune, bar));
        }
        let plot = Rect::from_min_max(
            area.min + vec2(0., 65. + tune + bar),
            area.max - vec2(0., 33.),
        );
        if self.pane == Pane::Studio {
            ui.scope_builder(UiBuilder::new().max_rect(plot.shrink2(vec2(4.,4.))), |ui| {
                ui.horizontal(|ui|{
                    ui.selectable_value(&mut self.stats_tab,false,"Аудио A/B");
                    ui.selectable_value(&mut self.stats_tab,true,"Диагностика");
                });
                ScrollArea::vertical().id_salt(self.stats_tab).show(ui,|ui|{
                    if self.stats_tab {
                        if let Some(m)=&self.telemetry {m.diagnostics.ui(ui);} else {ui.label("Начните приём или обработку файла RDV для сбора статистики.");}
                    } else {
                        if locked && self.live.enabled() {
                            ui.label("Идёт прослушивание. Для сравнения WAV выключите «Живой звук».");
                        } else {
                            self.studio.show(ui,self.output.as_ref().and_then(Output::file));
                        }
                    }
                });
            });
        } else if self.pane == Pane::Protocols {
            let network = (self.job.is_some() || self.output.is_some())
                .then(|| self.folder().map(|dir| dir.join("network.pcap")))
                .flatten();
            self.protocols.show(
                ui,
                plot.shrink2(vec2(0., 3.)),
                &self.inbox,
                self.ms,
                network.as_deref(),
            );
        } else if self.pane == Pane::Marks {
            if self.chart.labels.list(ui, plot.shrink2(vec2(0., 3.))) {
                self.pane = Pane::Spectrum;
                self.chart.zoom = 1;
                self.cfg.zoom = 1;
            }
        } else if self.pane != Pane::Spectrum {
            self.inbox_view(ui, plot.shrink2(vec2(0., 3.)));
        } else {
            self.chart.paint(ui, plot);
        }
        ui.painter().hline(
            area.x_range(),
            area.bottom() - 33.,
            Stroke::new(1.0_f32, LINE),
        );
        self.footer(ui, row(area.height() - 33., 33.));
    }

    fn preview(&mut self, ctx: &Context) {
        let Some(file) = self.preview.as_ref() else {
            return;
        };
        if !self.started {
            self.started = true;
            self.cfg.output = file.parent().unwrap().display().to_string();
            self.begin(Source::Radio(12));
            return;
        }
        if !self.shot && ((!self.replay && self.ms >= 11200) || self.job.is_none()) {
            self.shot = true;
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(Default::default()));
        }
        let picture = ctx.input(|i| {
            i.events.iter().find_map(|e| {
                if let Event::Screenshot { image, .. } = e {
                    Some(image.clone())
                } else {
                    None
                }
            })
        });
        if let Some(img) = picture {
            if let Ok(f) = std::fs::File::create(file) {
                let mut png = png::Encoder::new(f, img.width() as u32, img.height() as u32);
                png.set_color(png::ColorType::Rgba);
                png.set_depth(png::BitDepth::Eight);
                if let Ok(mut writer) = png.write_header() {
                    let bytes: Vec<_> = img.pixels.iter().flat_map(|x| x.to_array()).collect();
                    let _ = writer.write_image_data(&bytes);
                }
            }
            self.preview = None;
            self.close = true;
            if self.job.is_none() {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }
}
impl eframe::App for Desk {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.poll(ctx);
        self.studio.tick(ctx);
        if ctx.input(|i| i.viewport().close_requested()) {
            if let Some(job) = self.job.as_ref() {
                self.close = true;
                job.meter.stop.store(true, Ordering::Release);
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            }
        }
        if !self.settings && self.job.is_none() {
            if let Some(f) = ctx.input(|i| i.raw.dropped_files.first().and_then(|f| f.path.clone()))
            {
                self.import_file(f);
            }
        }
        CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BASE))
            .show(ctx, |ui| {
                if self.settings {
                    ui.disable();
                }
                self.page(ui);
            });
        if self.settings {
            self.options(ctx);
        }
        self.preview(ctx);
    }
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        play(None);
        self.live.enable(false);
        self.studio.finish();
        if let Some(j) = self.job.take() {
            j.meter.stop.store(true, Ordering::Release);
            let _ = j.task.join();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_pick_a_profile_then_cancel_without_retuning() {
        let ctx = egui::Context::default();
        let mut desk = Desk::new(Settings::default(), None);
        desk.settings = true;
        let frame = |desk: &mut Desk, click: Option<(Pos2, bool)>| {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(720., 510.))),
                ..Default::default()
            };
            if let Some((pos, pressed)) = click {
                input.events.push(Event::PointerMoved(pos));
                input.events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
            }
            ctx.run(input, |ctx| desk.options(ctx))
                .shapes
                .into_iter()
                .filter_map(|s| match s.shape {
                    Shape::Text(t) => {
                        Some((t.galley.text().to_owned(), t.pos + t.galley.size() * 0.5))
                    }
                    _ => None,
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        frame(&mut desk, None);
        for label in ["Голос", "Голос · 1624", "Отмена"] {
            frame(&mut desk, None);
            let drawn = frame(&mut desk, None);
            let at = drawn[label];
            frame(&mut desk, Some((at, true)));
            frame(&mut desk, Some((at, false)));
            if label == "Голос · 1624" {
                assert_eq!(desk.draft.freq, 1624.);
                assert_eq!(desk.draft.width(), 3_500_000);
            }
        }
        assert!(!desk.settings);
        assert_eq!(desk.cfg.freq, 1622.);
        assert_eq!(desk.cfg.width(), 9_000_000);
    }

    #[test]
    fn live_controls_paint_without_a_radio_or_device() {
        let ctx = egui::Context::default();
        let mut desk = Desk::new(Settings::default(), None);
        for width in [618., 810.] {
            for enabled in [false, true] {
                desk.live.enable(enabled);
                let output = ctx.run(egui::RawInput::default(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let rect = Rect::from_min_size(ui.min_rect().min, vec2(width - 16., 32.));
                        desk.live_bar(ui, rect);
                    });
                });
                assert!(!output.shapes.is_empty());
                assert_eq!(desk.live.enabled(), enabled);
            }
        }
    }

    #[test]
    fn scale_preserves_label_spacing() {
        for width in [506., 636., 780., 1200.] {
            for view in [0.128, 0.25, 1.75, 2.048, 4., 8., 12., 16., 20.] {
                let step = axis_step(view, width);
                assert!(step * width as f64 / view >= 76.);
            }
        }
        assert_eq!(axis_step(8., 636.), 1.);
        assert_eq!(axis_step(12., 636.), 2.);
    }
    #[test]
    fn rdv_size_matches_disk_layout() {
        assert_eq!(crate::packet::stored_bytes(39), 2192);
        for n in [0, 1, 39, 165, 245, crate::packet::MAX_RECORDS as u64] {
            assert_eq!(
                crate::packet::record_count(crate::packet::stored_bytes(n)).unwrap() as u64,
                n
            );
        }
        assert_eq!(rdv_size(0), "RDV 8 Б");
        assert_eq!(rdv_size(39), "RDV 2,1 КБ");
    }
    #[test]
    fn explorer_paths_handle_spaces_and_cyrillic() {
        let folder = std::env::temp_dir().join(format!("Приём {}  09-30-02", std::process::id()));
        let raw = folder.to_string_lossy().replace('\\', "/");
        assert!(folder_path(&folder, false).is_err());
        let path = folder_path(Path::new(&raw), true).unwrap();
        assert_eq!(path, wide(&folder.to_string_lossy()));
        assert!(folder_path(Path::new("relative"), true).is_err());
        std::fs::remove_dir(&folder).unwrap();
    }
    #[test]
    fn session_folder_wins_over_default() {
        let mut desk = Desk::new(Settings::default(), None);
        assert_eq!(desk.folder(), Some(Path::new(&desk.cfg.output)));
        assert_eq!(desk.session_pcap(), None);
        let dest = PathBuf::from(r"C:\Приём\2026-02-21 21-55-33");
        let meter = std::sync::Arc::new(engine::Meter::default());
        let (_, spectrum) = std::sync::mpsc::channel();
        let task = std::thread::spawn(|| Err("SDR".into()));
        desk.job = Some(Session {
            meter: meter.clone(),
            spectrum,
            task,
        });
        assert_eq!(desk.folder(), None);
        assert_eq!(desk.session_pcap(), None);
        meter.directory.set(dest.clone()).unwrap();
        assert_eq!(desk.folder(), Some(dest.as_path()));
        assert_eq!(desk.session_pcap(), Some(dest.join("bursts.pcap")));
        let job = desk.job.take().unwrap();
        desk.last_dir = job.meter.directory.get().cloned();
        assert!(job.task.join().unwrap().is_err());
        assert_eq!(desk.folder(), Some(dest.as_path()));
        assert_eq!(desk.session_pcap(), Some(dest.join("bursts.pcap")));
        desk.replay = true;
        assert_eq!(desk.session_pcap(), None);
    }
}
