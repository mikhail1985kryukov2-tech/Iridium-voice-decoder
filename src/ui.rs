use crate::{
    config::{Settings, LABELS},
    engine::{self, Output, Session, Source},
    sdr,
    spectrum::{Row, N},
};
use eframe::egui::{self, *};
mod overlay;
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
        return Err("Файл bursts.pcap недоступен или ещё не содержит пакетов.".into());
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
    let mut path = vec![0u16; 32768];
    let filter = wide("Пакеты Iridium (*.rdv)\0*.rdv\0");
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
pub fn open(cfg: Settings, preview: Option<PathBuf>) -> Result<(), String> {
    let opt = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Iridium voice decoder")
            .with_inner_size([816., 472.])
            .with_min_inner_size([680., 360.])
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
                s.spacing.item_spacing = vec2(7., 5.);
                s.spacing.interact_size.y = 26.;
                s.spacing.combo_height = 230.;
                s.spacing.button_padding = vec2(9., 5.);
                s.text_styles
                    .insert(TextStyle::Body, FontId::proportional(14.));
                s.text_styles
                    .insert(TextStyle::Button, FontId::proportional(14.));
            });
            Ok(Box::new(Desk::new(cfg, preview)))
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
        FontId::proportional(14.),
        if enabled { fg } else { DIM },
    );
    if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
    } else {
        false
    }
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
            let db = -20 * i;
            let yy = y(db as f32);
            p.hline(a.x_range(), yy, Stroke::new(1.0_f32, LINE));
            right(&p, pos2(a.left() - 7., yy), db, 11.5, DIM);
        }
        let full_view = (view - 12.).abs() < 1e-6 && (self.center - 1621.).abs() < 1e-6;
        let steps = if full_view {
            12
        } else if a.width() > 675. {
            8
        } else {
            4
        };
        for i in 0..=steps {
            let u = i as f32 / steps as f32;
            let xx = a.left() + a.width() * u;
            p.vline(
                xx,
                a.y_range(),
                Stroke::new(
                    1.0_f32,
                    if i * 2 == steps {
                        Color32::from_rgba_unmultiplied(130, 160, 197, 74)
                    } else {
                        Color32::from_rgba_unmultiplied(130, 160, 197, 35)
                    },
                ),
            );
            if full_view && i % 2 == 0 && i != steps / 2 {
                continue;
            }
            let anchor = if i == 0 {
                Align2::LEFT_CENTER
            } else if i == steps {
                Align2::RIGHT_CENTER
            } else {
                Align2::CENTER_CENTER
            };
            p.text(
                pos2(xx, a.bottom() + 12.),
                anchor,
                mhz(freq(u)),
                FontId::proportional(12.),
                if i * 2 == steps { ACC } else { DIM },
            );
        }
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
                    format!("{} МГц    {:.1} dBFS", mhz(freq(u)), self.level[i]),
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
}
struct Desk {
    cfg: Settings,
    draft: Settings,
    settings: bool,
    dev_msg: String,
    chart: Chart,
    job: Option<Session>,
    output: Option<Output>,
    last_dir: Option<PathBuf>,
    error: String,
    replay: bool,
    pane: Pane,
    inbox: crate::messages::Shared,
    close: bool,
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
            dev_msg: String::new(),
            chart: Chart::new(&cfg),
            cfg,
            job: None,
            output: None,
            last_dir: None,
            error: String::new(),
            replay: false,
            pane: Pane::Spectrum,
            inbox: Default::default(),
            close: false,
            playing: None,
            preview,
            shot: false,
            started: false,
            ms: 0,
            bursts: 0,
            packets: 0,
        }
    }
    fn begin(&mut self, source: Source) {
        if self.job.is_some() {
            return;
        }
        self.replay = matches!(source, Source::Replay(_));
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
        let job = engine::start(cfg, source);
        self.inbox = job.meter.inbox.clone();
        if self.replay {
            self.pane = Pane::Spectrum;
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
        Window::new("Настройки приёма")
            .open(&mut visible)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .resizable(false)
            .collapsible(false)
            .default_width(506.)
            .show(ctx, |ui| {
                ui.set_width(506.);
                ScrollArea::vertical()
                    .max_height((ctx.screen_rect().height() - 112.).clamp(72., 320.))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let s = &mut self.draft;
                        ui.horizontal(|ui| {
                            ui.colored_label(DIM, "Приёмник");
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
                            ui.spacing_mut().slider_width = if s.driver == 0 { 109. } else { 248. };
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
                        ui.separator();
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
                                    ui.add(TextEdit::singleline(path).desired_width(355.));
                                    ui.end_row();
                                }
                            });
                        ui.checkbox(&mut s.packets, "Запись голосовых пакетов (.rdv)")
                            .on_hover_text("56 байт на кадр. Поток I/Q на диск не записывается.");
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(DIM, "Разработчик");
                            ui.hyperlink_to("kryukov-1985@yandex.ru", "mailto:kryukov-1985@yandex.ru");
                            ui.hyperlink_to("@khv15", "https://t.me/khv15");
                        });
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Открыть .rdv").clicked() {
                        import = true;
                        apply = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let save = Button::new(RichText::new("Сохранить").color(BASE)).fill(ACC);
                        if ui.add(save).clicked() {
                            apply = true;
                        }
                    });
                });
            });
        if apply {
            if let Err(e) = self.draft.save() {
                self.dev_msg = e;
                return;
            }
            self.cfg = self.draft.clone();
            self.chart = Chart::new(&self.cfg);
            self.error.clear();
            visible = false;
            if import {
                if let Some(f) = packets_dialog() {
                    self.begin(Source::Replay(f));
                }
            }
        }
        self.settings = visible;
    }

    fn tuning(&mut self, ui: &mut Ui, r: Rect, busy: bool) {
        let p = ui.painter().clone();
        let x = r.left();
        let y = r.top();
        let width = r.width() + 7.;
        let s = &mut self.cfg;
        let old = (s.freq, s.rate, s.bandwidth, s.messages);
        let old_zoom = s.zoom;
        let col = |from: f32, to: f32| {
            Rect::from_min_size(
                pos2(x + from * width, y + 19.),
                vec2((to - from) * width - 7., 27.),
            )
        };
        for (u, label) in [
            (0., "Профиль"),
            (0.265, "Частота, МГц"),
            (0.47, "Скорость, Мвыб/с"),
            (0.68, "Полоса, МГц"),
            (0.875, "Масштаб"),
        ] {
            text(&p, pos2(x + u * width, y + 8.), label, 12.5, DIM);
        }
        let presets = [
            ("Весь 1616–1626", 1621.0, 12_000_000, 10_000_000),
            ("Приём 1624", 1624.0, 4_000_000, 3_500_000),
            ("Нижняя часть", 1618.0, 8_000_000, 5_000_000),
            ("Середина", 1621.0, 8_000_000, 5_000_000),
            ("Верхняя часть", 1624.0, 8_000_000, 5_000_000),
            ("Обзор 1621,8", 1621.8, 12_000_000, 10_000_000),
            ("Узкий 1624,415", 1624.415, 2_048_000, 1_750_000),
            ("Голос + данные", 1621.25, 12_000_000, 12_000_000),
            ("Пейджинг", 1625.5, 4_000_000, 3_500_000),
        ];
        let s_driver = s.driver;
        let default_rate = s.rates()[0];
        let profile = |f: f64, rate: u32, w: u32| {
            (
                f,
                if s_driver == 0 { rate } else { default_rate },
                if s_driver == 0 { w } else { 0 },
            )
        };
        let preset_name = presets
            .iter()
            .filter(|&&(_, _, r, _)| {
                s_driver == 0
                    || r == 8_000_000
                    || r == 2_048_000
                    || (r == 4_000_000 && s.freq == 1625.5)
            })
            .find(|&&(_, f, r, w)| {
                let (f, rate, b) = profile(f, r, w);
                (s.messages || (f != 1621.25 && f != 1625.5))
                    && (s.freq - f).abs() < 0.0000005
                    && s.rate == rate
                    && (s.bandwidth == b || (b != 0 && s.width() == b))
            })
            .map_or("Вручную", |v| {
                if s_driver != 0 && v.1 == 1624.415 {
                    "1624,415"
                } else {
                    v.0
                }
            });
        let freq_string = format!("{:.6}", s.freq).replace('.', ",");
        let rate_string = mhz(s.rate as f64 / 1e6);
        let width_string = format!(
            "{}{}",
            if s.bandwidth == 0 { "Авто · " } else { "" },
            mhz(s.width() as f64 / 1e6)
        );
        if busy {
            for (u, v) in [
                (0., preset_name),
                (0.265, &freq_string),
                (0.47, &rate_string),
                (0.68, &width_string),
            ] {
                text(
                    &p,
                    pos2(x + u * width, y + 32.),
                    v,
                    14.,
                    if u == 0. { ACC } else { TEXT },
                );
            }
        } else {
            ui.scope_builder(UiBuilder::new().max_rect(col(0., 0.265)), |ui| {
                ComboBox::from_id_salt("preset")
                    .width(ui.available_width())
                    .selected_text(preset_name)
                    .show_ui(ui, |ui| {
                        for (i, (label, f, r, w)) in presets.into_iter().enumerate() {
                            if s.driver != 0 && ![2, 3, 4, 6, 8].contains(&i) {
                                continue;
                            }
                            let (f, rate, b) = profile(f, r, w);
                            let name = if s.driver != 0 && i == 6 {
                                "1624,415"
                            } else {
                                label
                            };
                            let label = format!(
                                "{name}  ·  {} МГц  /  {} Мвыб/с  /  {} МГц",
                                mhz(f),
                                mhz(rate as f64 / 1e6),
                                mhz(if b == 0 { rate } else { b } as f64 / 1e6)
                            );
                            if ui.selectable_label(preset_name == name, label).clicked() {
                                s.freq = f;
                                s.rate = rate;
                                s.bandwidth = b;
                                if i >= 7 {
                                    s.messages = true;
                                }
                                if i == 0 || i >= 7 {
                                    s.zoom = 1;
                                }
                            }
                        }
                    });
            });
            ui.scope_builder(UiBuilder::new().max_rect(col(0.265, 0.47)), |ui| {
                ui.add_sized(
                    [ui.available_width(), 26.],
                    DragValue::new(&mut s.freq)
                        .range(1616.0..=1626.5)
                        .speed(0.001)
                        .fixed_decimals(6)
                        .custom_parser(|v| {
                            v.trim()
                                .replace(',', ".")
                                .parse::<f64>()
                                .ok()
                                .filter(|v| v.is_finite())
                        })
                        .custom_formatter(|v, _| format!("{v:.6}").replace('.', ",")),
                )
                .on_hover_text("1616–1626,5 МГц");
            });
            ui.scope_builder(UiBuilder::new().max_rect(col(0.47, 0.68)), |ui| {
                ComboBox::from_id_salt("rate")
                    .width(ui.available_width())
                    .selected_text(rate_string)
                    .show_ui(ui, |ui| {
                        for &v in s.rates() {
                            if ui
                                .selectable_value(&mut s.rate, v, mhz(v as f64 / 1e6))
                                .changed()
                            {
                                s.normalize_width();
                            }
                        }
                    });
            });
            ui.scope_builder(UiBuilder::new().max_rect(col(0.68, 0.875)), |ui| {
                ComboBox::from_id_salt("width")
                    .width(ui.available_width())
                    .selected_text(width_string)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut s.bandwidth, 0, "Авто");
                        for w in s.widths() {
                            ui.selectable_value(&mut s.bandwidth, w, mhz(w as f64 / 1e6));
                        }
                    })
                    .response
                    .on_hover_text(if s.driver == 0 {
                        "Фильтр HackRF и полоса поиска пакетов"
                    } else {
                        "Цифровая полоса поиска пакетов"
                    });
            });
        }
        ui.scope_builder(UiBuilder::new().max_rect(col(0.875, 1.)), |ui| {
            ComboBox::from_id_salt("zoom")
                .width(ui.available_width())
                .selected_text(format!("×{}", s.zoom))
                .show_ui(ui, |ui| {
                    for z in [1, 2, 4, 8] {
                        ui.selectable_value(&mut s.zoom, z, format!("×{z}"));
                    }
                });
        });
        let changed = old != (s.freq, s.rate, s.bandwidth, s.messages);
        if changed {
            let mut next = Chart::new(s);
            next.labels.options_from(&self.chart.labels);
            self.chart = next;
        }
        if changed || old_zoom != s.zoom {
            self.chart.zoom = s.zoom as usize;
            if self.preview.is_none() {
                if let Err(e) = s.save() {
                    self.error = e;
                }
            }
        }
    }

    fn controls(&mut self, ui: &mut Ui, r: Rect) {
        let p = ui.painter().clone();
        let x = r.left();
        let y = r.center().y;
        let running = self.job.is_some();
        let ending = self.job.as_ref().is_some_and(|j| {
            j.meter.finishing.load(Ordering::Acquire) || j.meter.stop.load(Ordering::Acquire)
        });
        let capture = running && !self.replay;
        let button = |left, w| Rect::from_min_size(pos2(left, y - 14.), vec2(w, 28.));
        let title = if ending {
            "Сохранение"
        } else if capture {
            "Остановить"
        } else if running {
            "Декодирование"
        } else {
            "Начать приём"
        };
        if key(
            ui,
            button(x, 115.),
            title,
            if running { RED } else { ACC },
            BASE,
            !ending && (!running || capture),
        ) {
            if let Some(j) = &self.job {
                j.meter.stop.store(true, Ordering::Release);
            } else {
                self.begin(Source::Radio(self.cfg.minutes * 60));
            }
        }
        let minutes = format!("{} мин", self.cfg.minutes);
        if running {
            let duration = if self.replay {
                "RDV"
            } else if self.preview.is_some() {
                "12 с"
            } else {
                &minutes
            };
            text(&p, pos2(x + 132., y), duration, 14., DIM);
        } else {
            ui.scope_builder(UiBuilder::new().max_rect(button(x + 122., 89.)), |ui| {
                ComboBox::from_id_salt("duration")
                    .width(89.)
                    .selected_text(minutes)
                    .show_ui(ui, |ui| {
                        for d in [1, 5, 10, 15, 20, 30, 60, 90, 120, 180, 240] {
                            if ui
                                .selectable_value(&mut self.cfg.minutes, d, format!("{d} мин"))
                                .changed()
                            {
                                if let Err(e) = self.cfg.save() {
                                    self.error = e;
                                }
                            }
                        }
                    });
            });
        }
        p.text(
            pos2(x + 222., y),
            Align2::LEFT_CENTER,
            time(self.ms),
            FontId::monospace(17.),
            if capture { ACC } else { TEXT },
        );
        p.vline(x + 317., y - 10.0..=y + 10.0, Stroke::new(1.0_f32, LINE));
        text(&p, pos2(x + 330., y), LABELS[self.cfg.driver], 14., TEXT);
        if self.cfg.bias {
            text(&p, pos2(x + 419., y), "Bias-T", 12.5, ACC);
        }
        let right_edge = r.right() - 108.;
        let (state, color) = if !self.error.is_empty() {
            ("Ошибка", RED)
        } else if ending {
            ("WAV", ACC)
        } else if self.replay && running {
            ("RDV", ACC)
        } else if capture && self.ms == 0 {
            ("Запуск", DIM)
        } else if capture {
            ("Приём", ACC)
        } else if self.playing.is_some() {
            ("Звук", ACC)
        } else if self.output.is_some() {
            ("Готово", ACC)
        } else {
            ("Готов", DIM)
        };
        right(&p, pos2(right_edge, y), state, 13., color);
        let size = p
            .layout_no_wrap(state.into(), FontId::proportional(13.), color)
            .size()
            .x;
        p.circle_filled(pos2(right_edge - size - 8., y), 3., color);
        if key(
            ui,
            button(r.right() - 96., 96.),
            "Настройки",
            LINE,
            TEXT,
            !running,
        ) {
            self.draft = self.cfg.clone();
            self.dev_msg.clear();
            self.settings = true;
        }
        let elapsed = if self.preview.is_some() {
            12_000.
        } else {
            self.cfg.minutes as f32 * 60_000.
        };
        p.hline(r.x_range(), r.bottom(), Stroke::new(1.0_f32, LINE));
        if capture {
            let end = x + (self.ms as f32 / elapsed).min(1.) * r.width();
            p.hline(x..=end, r.bottom(), Stroke::new(2.0_f32, ACC));
        }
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

    fn session_pcap(&self) -> Option<PathBuf> {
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
            let a = Rect::from_min_size(pos2(edge - width, y - 13.), vec2(width, 26.));
            edge -= width + 6.;
            a
        };
        let folder_button = button(119.);
        let open_folder = key(
            ui,
            folder_button,
            "Открыть папку",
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
            import = key(ui, button(55.), "RDV…", LINE, TEXT, true);
        }
        let mut note = String::new();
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
                    if key(ui, button(83.), title, bg, fg, true) {
                        audio = Some((path, result.wav_seconds));
                    }
                    if let Some(e) = short {
                        if key(ui, button(94.), "Фрагмент", ACC, BASE, true) {
                            audio = Some((result.dir.join("Excerpt.wav"), e.seconds));
                        }
                        note = format!("{} МГц", mhz(e.freq as f64 / 1e6));
                    }
                }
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
                self.begin(Source::Replay(f));
                return;
            }
        }
        if stop {
            play(None);
            self.playing = None;
        }
        if let Some((path, duration)) = audio {
            if play(Some(&path)) {
                self.playing = Some(Instant::now() + Duration::from_secs_f64(duration));
            } else {
                self.error = "Ошибка воспроизведения WAV".into();
            }
        }
        let mut cursor = x;
        let out = self.output.as_ref();
        let radio = if self.replay {
            (
                "RDV",
                out.and_then(|o| o.rdv_records).unwrap_or(self.packets),
                TEXT,
                "Записей в исходном RDV",
            )
        } else {
            ("Посылки", self.bursts, TEXT, "Радиопосылки без повторов")
        };
        let voc = (
            "Голос",
            self.packets,
            ACC,
            "Проверенные голосовые кадры без повторов",
        );
        let wav = out.map(|o| {
            (
                "В WAV",
                o.wav_frames,
                TEXT,
                "Кадры в звуковых файлах без учёта пауз",
            )
        });
        for (name, value, color, tip) in [Some(radio), Some(voc), wav].into_iter().flatten() {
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

    fn tabs(&mut self, ui: &mut Ui, r: Rect) {
        let t = self.inbox.lock().unwrap().stats;
        let y = r.center().y;
        for (pane, x, w, label) in [
            (Pane::Spectrum, 0., 82., "Спектр".to_string()),
            (
                Pane::Messages,
                88.,
                142.,
                format!("Сообщения  {}", t.complete()),
            ),
            (Pane::Data, 236., 132., format!("Данные  {}", t.data())),
            (
                Pane::Marks,
                374.,
                116.,
                format!("Метки  {}", self.chart.labels.len()),
            ),
        ] {
            let selected = self.pane == pane;
            let rect = Rect::from_min_size(pos2(r.left() + x, y - 13.), vec2(w, 26.));
            if key(
                ui,
                rect,
                &label,
                if selected { LINE } else { BASE },
                if selected { ACC } else { DIM },
                true,
            ) {
                self.pane = pane;
            }
        }
        let busy = self.job.is_some();
        let cb = Rect::from_min_size(pos2(r.right() - 137., y - 13.), vec2(137., 26.));
        ui.scope_builder(UiBuilder::new().max_rect(cb), |ui| {
            let enabled =
                ui.add_enabled(!busy, Checkbox::new(&mut self.cfg.messages, "Текст и данные"));
            if enabled.changed() {
                if let Err(e) = self.cfg.save() {
                    self.error = e;
                }
            }
            enabled.on_hover_text("SMS и пейджинг сохраняются в TXT и CSV. В bursts.pcap попадают части SMS с исходными адресами. Для SBD учитываются сегменты и байты.");
        });
        if self.cfg.messages || t.complete() > 0 || t.data() > 0 {
            let stats = format!(
                "SMS  {}     MSG  {}     SBD  {}",
                t.sms, t.pages, t.sbd_segments
            );
            let free = cb.left() - r.left() - 509.;
            if ui
                .painter()
                .layout_no_wrap(stats.clone(), FontId::proportional(13.), DIM)
                .size()
                .x
                <= free
            {
                text(ui.painter(), pos2(r.left() + 501., y), stats, 13., DIM);
            }
        }
    }

    fn inbox_view(&self, ui: &mut Ui, r: Rect) {
        let pcap = self.session_pcap().filter(|path| pcap_ready(path));
        let mut open = false;
        let inbox = self.inbox.lock().unwrap();
        let t = inbox.stats;
        let connected = self.cfg.messages && !self.replay;
        let data = self.pane == Pane::Data;
        let entries = if data { &inbox.data } else { &inbox.entries };
        ui.painter().rect_filled(r, 5., PANEL);
        ui.scope_builder(UiBuilder::new().max_rect(r.shrink(8.)), |ui| {
            ui.set_clip_rect(r.shrink(4.));
            ui.horizontal_wrapped(|ui| {
                if data {
                    for (name, value) in [
                        ("IBC", t.ibc_frames), ("IRA", t.ira_frames), ("ISY", t.isy_frames),
                        ("IIP", t.iip_frames), ("IDA", t.ida_frames), ("IMS", t.ims_frames),
                        ("Пустых IMS", t.ims_empty),
                    ] {
                        ui.colored_label(DIM, format!("{name}  {value}"));
                    }
                } else {
                    ui.colored_label(DIM, format!(
                        "SMS  {}    Части SMS  {}       MSG  {}    Части MSG  {}       Без текста  {}",
                        t.sms, t.sms_parts, t.pages, t.pager_parts, t.pages_opaque
                    ));
                }
            });
            ui.horizontal_wrapped(|ui| {
                let button = ui.add_enabled(pcap.is_some(), Button::new("Wireshark").small());
                open = button.clicked();
                if pcap.is_some() {
                    button.on_hover_text("Открыть bursts.pcap этого сеанса. Для новых пакетов откройте файл повторно.");
                } else {
                    button.on_disabled_hover_text("Кнопка станет доступна после записи первого пакета в bursts.pcap.");
                }
                ui.colored_label(DIM, "Фильтр SMS");
                ui.monospace("gsm_sms");
                if data {
                    ui.separator();
                    ui.colored_label(DIM, format!("Сигн. SMS  {}", t.sms_signals))
                        .on_hover_text("Кадры сигнализации SMS, включая продолжения CP-DATA");
                    ui.colored_label(DIM, format!("SBD  {} сегм. / {} Б", t.sbd_segments, t.sbd_bytes));
                }
            });
            ui.separator();
            if let Some(e) = &inbox.error {
                ui.colored_label(RED, e);
            }
            if entries.is_empty() {
                ui.colored_label(
                    DIM,
                    if self.replay {
                        "В RDV только голос"
                    } else if !connected {
                        "Приём текста и данных выключен"
                    } else if data {
                        "Нет подтверждённых кадров данных"
                    } else {
                        "Нет полных сообщений"
                    },
                );
            }
            ScrollArea::vertical()
                .id_salt(("local_messages",data))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for item in entries.iter().rev() {
                        ui.horizontal_wrapped(|ui| {
                            ui.monospace(format!("+{}.{:03}", time(item.ms), item.ms % 1000));
                            ui.colored_label(ACC, item.kind);
                            ui.colored_label(DIM, format!("{:.6} МГц", item.hz as f64 / 1e6));
                            if data {ui.label(&item.text);}
                        });
                        if !data{ui.add(Label::new(&item.text).selectable(true).wrap());}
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

    fn page(&mut self, ui: &mut Ui) {
        let area = ui.max_rect().shrink2(vec2(10., 0.));
        let row = |start: f32, height: f32| {
            Rect::from_min_size(
                pos2(area.left(), area.top() + start),
                vec2(area.width(), height),
            )
        };
        self.controls(ui, row(0., 44.));
        self.tuning(ui, row(48., 46.), self.job.is_some());
        self.tabs(ui, row(99., 31.));
        let plot = Rect::from_min_max(area.min + vec2(0., 133.), area.max - vec2(0., 41.));
        if self.pane == Pane::Marks {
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
            area.bottom() - 41.,
            Stroke::new(1.0_f32, LINE),
        );
        self.footer(ui, row(area.height() - 41., 41.));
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
        if !self.shot && (self.ms >= 11200 || self.job.is_none()) {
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
                if f.extension().is_some_and(|s| s.eq_ignore_ascii_case("rdv")) {
                    self.begin(Source::Replay(f));
                } else {
                    self.error = "Нужен файл .rdv".into();
                }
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
