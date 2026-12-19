use crate::{
    config::{Settings, LABELS},
    engine::{self, Output, Session, Source},
    sdr,
    spectrum::{Row, N},
};
use eframe::egui::{self, *};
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
fn packets_dialog() -> Option<PathBuf> {
    let mut path = vec![0u16; 32768];
    let filter = wide("Пакеты Iridium voice decoder (*.rdv)\0*.rdv\0");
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
            .with_inner_size([1090., 754.])
            .with_min_inner_size([880., 670.])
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
            v.widgets.hovered.bg_fill = Color32::from_rgb(47, 64, 84);
            v.selection.bg_fill = Color32::from_rgb(26, 104, 101);
            v.hyperlink_color = ACC;
            ctx.set_visuals(v);
            ctx.style_mut(|s| {
                s.spacing.item_spacing = vec2(10., 9.);
                s.spacing.button_padding = vec2(12., 7.);
                s.text_styles
                    .insert(TextStyle::Body, FontId::proportional(15.));
                s.text_styles
                    .insert(TextStyle::Button, FontId::proportional(15.));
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
fn panel(p: &Painter, r: Rect) {
    p.rect_filled(r, 14., PANEL);
    p.rect_stroke(r, 14., Stroke::new(1.0_f32, LINE), StrokeKind::Inside);
}
fn time(ms: u64) -> String {
    let t = ms / 1000;
    format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}
fn mhz(hz: f64) -> String {
    format!("{hz:.3}").replace('.', ",")
}
fn key(ui: &mut Ui, r: Rect, title: &str, fill: Color32, fg: Color32, enabled: bool) -> bool {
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
    ui.painter().rect_filled(r, 9., bg);
    ui.painter().text(
        r.center(),
        Align2::CENTER_CENTER,
        title,
        FontId::proportional(16.),
        if enabled { fg } else { DIM },
    );
    if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand).clicked()
    } else {
        false
    }
}
struct Chart {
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
    fn feed(&mut self, row: Row) {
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
    fn paint(&mut self, ui: &mut Ui, r: Rect, live: bool) {
        let p = ui.painter().clone();
        panel(&p, r);
        let x = r.left() + 19.;
        text(&p, pos2(x, r.top() + 27.), "Спектр и водопад", 19., TEXT);
        right(
            &p,
            pos2(r.right() - 20., r.top() + 27.),
            if r.width() > 560. {
                format!(
                    "{} МГц   ·   обзор {} МГц",
                    mhz(self.center),
                    mhz(self.span / self.zoom as f64)
                )
            } else {
                format!("{} МГц", mhz(self.center))
            },
            14.,
            DIM,
        );
        let a = Rect::from_min_max(
            pos2(x + 29., r.top() + 59.),
            r.right_bottom() - vec2(19., 34.),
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
                    pos2(first as f32 / N as f32, 0.),
                    pos2((first + bins) as f32 / N as f32, 1.),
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
        let steps = if a.width() > 640. { 8 } else { 4 };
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
            let anchor = if i == 0 {
                Align2::LEFT_CENTER
            } else if i == steps {
                Align2::RIGHT_CENTER
            } else {
                Align2::CENTER_CENTER
            };
            p.text(
                pos2(xx, a.bottom() + 16.),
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
                let xx = a.left() + i as f32 * a.width() / (bins - 1) as f32;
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
            if let Some(pos) = ui.allocate_rect(a, Sense::hover()).hover_pos() {
                let u = ((pos.x - a.left()) / a.width()).clamp(0., 1.);
                let i = first + (u * (bins - 1) as f32).round() as usize;
                p.vline(pos.x, a.y_range(), Stroke::new(1.0_f32, TEXT));
                let b = Rect::from_min_size(
                    pos2((pos.x + 6.).min(a.right() - 185.), a.top() + 6.),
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
        } else {
            let msg = if live {
                "Ожидание данных…"
            } else {
                "Нажмите «Начать приём», чтобы увидеть сигнал"
            };
            p.text(
                pos2(a.center().x, (mid + a.bottom()) / 2.),
                Align2::CENTER_CENTER,
                msg,
                FontId::proportional(15.),
                DIM,
            );
        }
    }
}

struct Desk {
    cfg: Settings,
    draft: Settings,
    settings: bool,
    dev_msg: String,
    chart: Chart,
    job: Option<Session>,
    output: Option<Output>,
    error: String,
    replay: bool,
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
            error: String::new(),
            replay: false,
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
        self.ms = 0;
        self.bursts = 0;
        self.packets = 0;
        self.playing = None;
        play(None);
        let cfg = self.cfg.clone();
        self.chart = Chart::new(&cfg);
        self.job = Some(engine::start(cfg, source));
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
        self.bursts = job.meter.bursts.load(Ordering::Acquire);
        self.packets = job.meter.packets.load(Ordering::Acquire);
        for r in job.spectrum.try_iter() {
            self.chart.feed(r);
        }
        if job.task.is_finished() {
            match self.job.take().unwrap().task.join() {
                Ok(Ok(out)) => {
                    self.ms = out.capture_ms;
                    self.bursts = out.bursts;
                    self.packets = out.packets;
                    self.error = out.warning.clone().unwrap_or_default();
                    self.output = Some(out);
                }
                Ok(Err(e)) => self.error = e,
                Err(_) => {
                    self.error = "Обработка прервалась. Проверьте драйверы и папку записи.".into()
                }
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
        Window::new("Настройки приёма").open(&mut visible).anchor(Align2::CENTER_CENTER,Vec2::ZERO).resizable(false).collapsible(false).default_width(550.).vscroll(true).show(ctx,|ui|{
            let s=&mut self.draft;
            ui.set_min_width(525.);
            ui.horizontal(|ui|{
                ui.label("Приёмник");
                for (i,name) in LABELS.iter().enumerate(){
                    if ui.selectable_label(s.driver==i,*name).clicked() && s.driver!=i {s.select(i);self.dev_msg.clear();}
                }
            });
            ui.horizontal(|ui|{
                ui.label("Номер устройства");
                if ui.add(DragValue::new(&mut s.index).range(0..=31)).changed(){s.bias=false;}
                if ui.button("Найти устройства").clicked(){
                    let hw=s.hardware();
                    self.dev_msg=match sdr::devices(&hw.driver,&hw.dll){
                        Ok(d) if d.is_empty()=>"Устройство не найдено".into(),
                        Ok(d)=>d.join(", "),Err(e)=>e
                    };
                }
            });
            if !self.dev_msg.is_empty(){ui.colored_label(DIM,&self.dev_msg);}
            if s.driver==0 && s.rate<8_000_000{ui.small("Для HackRF производитель рекомендует скорость от 8 Мвыб/с.");}
            ui.horizontal(|ui|{
                ui.label(if s.driver==0{"Усиление LNA, дБ"}else if s.driver==2{"Чувствительность"}else{"Усиление, дБ"});
                let step=if s.driver==0{8.}else{1.};
                ui.add(Slider::new(&mut s.lna,0..=40).step_by(step));
            });
            if s.driver==0{
                ui.horizontal(|ui|{
                    ui.label("Усиление VGA, дБ");
                    ui.add(Slider::new(&mut s.vga,0..=62).step_by(2.));
                });
                ui.checkbox(&mut s.bias,"Питать активную антенну от HackRF");
                ui.small("Только для совместимой антенны без внешнего питания.");
            }
            ui.separator();
            for (name,strval) in [("Папка с DLL приёмников",&mut s.drivers),("Кодек Iridium от OnAir",&mut s.codec),("Папка записей",&mut s.output)]{
                ui.label(name);ui.add(TextEdit::singleline(strval).desired_width(520.));
            }
            ui.checkbox(&mut s.packets,"Сохранять файл голосовых пакетов .rdv рядом с WAV");
            ui.small("Записи остаются на этом компьютере. Используйте только для разрешённых сеансов.");
            ui.horizontal_wrapped(|ui|{
                ui.small("Разработчик");
                ui.hyperlink_to("kryukov-1985@yandex.ru","mailto:kryukov-1985@yandex.ru");
                ui.hyperlink_to("@khv15","https://t.me/khv15");
            });
            ui.separator();
            ui.horizontal(|ui|{
                if ui.button("Открыть .rdv").clicked(){import=true;apply=true;}
                if ui.add(Button::new(RichText::new("Сохранить").color(BASE)).fill(ACC)).clicked(){apply=true;}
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
        panel(&p, r);
        let x = r.left() + 18.;
        let y = r.top();
        let width = r.width() - 36.;
        let s = &mut self.cfg;
        let old = (s.freq, s.rate, s.bandwidth);
        let old_zoom = s.zoom;
        let col = |from: f32, to: f32| {
            Rect::from_min_size(
                pos2(x + from * width, y + 33.),
                vec2((to - from) * width - 10., 35.),
            )
        };
        for (u, label) in [
            (0., "Профиль"),
            (0.265, "Частота, МГц"),
            (0.47, "Скорость, Мвыб/с"),
            (0.68, "Полоса, МГц"),
            (0.875, "Масштаб"),
        ] {
            text(&p, pos2(x + u * width, y + 18.), label, 13.5, DIM);
        }
        let presets = [
            ("Приём 1624", 1624.0, 4_000_000, 3_500_000),
            ("Нижняя часть", 1618.0, 8_000_000, 5_000_000),
            ("Середина", 1621.0, 8_000_000, 5_000_000),
            ("Верхняя часть", 1624.0, 8_000_000, 5_000_000),
            ("Обзор 1616–1626", 1621.0, 12_000_000, 10_000_000),
            ("Обзор 1621,8", 1621.8, 12_000_000, 10_000_000),
            ("Узкий 1624,415", 1624.415, 2_048_000, 1_750_000),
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
            .filter(|&&(_, _, r, _)| s_driver == 0 || r == 8_000_000 || r == 2_048_000)
            .find(|&&(_, f, r, w)| {
                let (f, rate, b) = profile(f, r, w);
                (s.freq - f).abs() < 0.0000005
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
                    pos2(x + u * width, y + 50.),
                    v,
                    16.,
                    if u == 0. { ACC } else { TEXT },
                );
            }
        } else {
            ui.scope_builder(UiBuilder::new().max_rect(col(0., 0.265)), |ui| {
                ComboBox::from_id_salt("preset")
                    .width(ui.available_width() - 5.)
                    .selected_text(preset_name)
                    .show_ui(ui, |ui| {
                        for (i, (label, f, r, w)) in presets.into_iter().enumerate() {
                            if s.driver != 0 && ![1, 2, 3, 6].contains(&i) {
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
                            }
                        }
                    });
            });
            ui.scope_builder(UiBuilder::new().max_rect(col(0.265, 0.47)), |ui| {
                ui.add_sized(
                    [ui.available_width() - 6., 32.],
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
                .on_hover_text(
                    "Щёлкните для ввода или тяните мышью. Диапазон от 1616 до 1626,5 МГц.",
                );
            });
            ui.scope_builder(UiBuilder::new().max_rect(col(0.47, 0.68)), |ui| {
                ComboBox::from_id_salt("rate")
                    .width(ui.available_width() - 6.)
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
                    .width(ui.available_width() - 6.)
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
        let changed = old != (s.freq, s.rate, s.bandwidth);
        if changed {
            self.chart = Chart::new(s);
            self.replay = false;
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
        let running = self.job.is_some();
        let ending = self.job.as_ref().is_some_and(|j| {
            j.meter.finishing.load(Ordering::Acquire) || j.meter.stop.load(Ordering::Acquire)
        });
        let p = ui.painter().clone();
        panel(&p, r);
        let x = r.left() + 20.;
        let end = r.right() - 20.;
        let w = end - x;
        let y = r.top();
        let rate = if self.preview.is_some() {
            12.0
        } else {
            (self.cfg.minutes * 60) as f64
        };
        let fraction = (self.ms as f64 / (rate * 1000.)).clamp(0., 1.) as f32;
        text(
            &p,
            pos2(x, y + 29.),
            if self.replay {
                "Файл пакетов"
            } else {
                LABELS[self.cfg.driver]
            },
            20.,
            TEXT,
        );
        if self.cfg.bias && !self.replay {
            right(&p, pos2(end, y + 29.), "Bias-T", 14., ACC);
        }
        text(
            &p,
            pos2(x, y + 58.),
            if self.replay {
                "Локальное декодирование"
            } else {
                "Iridium  /  L-диапазон"
            },
            14.,
            DIM,
        );
        p.hline(x..=end, y + 82., Stroke::new(1.0_f32, LINE));
        let action_y = r.bottom() - 70.;
        let space = (action_y - y - 90.) / 5.;
        text(
            &p,
            pos2(x, y + 90. + space * 0.52),
            "Длительность",
            14.,
            DIM,
        );
        let mr = Rect::from_min_size(
            pos2(end - 117., y + 90. + space * 0.52 - 15.),
            vec2(117., 32.),
        );
        if running {
            let duration = if self.replay {
                "—".to_string()
            } else if self.preview.is_some() {
                "12 с".to_string()
            } else {
                format!("{} мин", self.cfg.minutes)
            };
            right(&p, pos2(end, y + 90. + space * 0.52), duration, 16., TEXT);
        } else {
            ui.scope_builder(UiBuilder::new().max_rect(mr), |ui| {
                ComboBox::from_id_salt("duration")
                    .width(116.)
                    .selected_text(format!("{} мин", self.cfg.minutes))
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
        let ty = y + 90. + space * 1.6;
        p.text(
            pos2(x, ty),
            Align2::LEFT_CENTER,
            time(self.ms),
            FontId::monospace(35.),
            TEXT,
        );
        let bar = Rect::from_min_size(pos2(x, ty + space * 0.65), vec2(w, 5.));
        p.rect_filled(bar, 3., LINE);
        p.rect_filled(
            Rect::from_min_size(bar.min, vec2(w * fraction, 5.)),
            3.,
            ACC,
        );
        for (i, (a, b)) in [
            ("Радиопосылки", self.bursts),
            ("Голосовые кадры", self.packets),
        ]
        .into_iter()
        .enumerate()
        {
            let line = y + 90. + space * (3.0 + i as f32);
            text(&p, pos2(x, line), a, 15., DIM);
            right(&p, pos2(end, line), b, 19., if i == 1 { ACC } else { TEXT });
        }
        let action = Rect::from_min_size(pos2(x, action_y), vec2(w, 49.));
        if key(
            ui,
            action,
            if ending {
                "Сохранение…"
            } else if running {
                "Остановить"
            } else {
                "Начать приём"
            },
            if running { RED } else { ACC },
            BASE,
            !ending,
        ) {
            if let Some(j) = &self.job {
                j.meter.stop.store(true, Ordering::Release);
            } else {
                self.begin(Source::Radio(self.cfg.minutes * 60));
            }
        }
    }
    fn footer(&mut self, ui: &mut Ui, r: Rect) {
        let p = ui.painter().clone();
        panel(&p, r);
        let x = r.left() + 19.;
        let y = r.center().y;
        let out = self.output.as_ref();
        let file = out.and_then(Output::file);
        let excerpt = out.and_then(|o| o.excerpt.as_ref());
        let mut note = if self.cfg.packets {
            "Сохраним пакеты, а при наличии звука и файл WAV.".into()
        } else {
            "Если удастся декодировать звук, сохраним его в WAV.".into()
        };
        let mut title = String::from("Запись и декодирование");
        if let Some(o) = out {
            if file.is_some() {
                title = "Iridium.wav".into();
                note = format!(
                    "{}  ·  Серий со звуком — {}",
                    time((o.wav_seconds * 1000.).round() as u64),
                    o.clips.len()
                );
                if let Some(e) = excerpt {
                    title = format!("{} МГц  ·  {:.1} с", mhz(e.freq as f64 / 1e6), e.seconds)
                        .replace('.', ",");
                    note = format!(
                        "Весь WAV  {}  ·  Серий {}",
                        time((o.wav_seconds * 1000.).round() as u64),
                        o.clips.len()
                    );
                }
            } else {
                title = "Нет звука для WAV".into();
                note = "Недостаточно последовательных голосовых кадров.".into();
            }
        }
        if self.job.is_some() {
            title = if self.replay {
                "Декодирование записи"
            } else {
                "Обработка сигнала"
            }
            .into();
            note = "При наличии звука WAV появится после завершения.".into();
        }
        if self
            .job
            .as_ref()
            .is_some_and(|j| j.meter.packets_only.load(Ordering::Acquire))
        {
            title = "Запись пакетов без звука".into();
            note = "Кодек OnAir недоступен. Откройте .rdv после его установки.".into();
        }
        if !self.error.is_empty() {
            title = "Проверьте параметры".into();
            note = self.error.clone();
        }
        let limit = if excerpt.is_some() {
            r.right() - 503.
        } else if file.is_some() {
            r.right() - 345.
        } else {
            r.right() - 195.
        };
        let part = p.with_clip_rect(Rect::from_min_max(
            pos2(x, r.top()),
            pos2(limit, r.bottom()),
        ));
        text(
            &part,
            pos2(x, y - 15.),
            title,
            18.,
            if self.error.is_empty() { TEXT } else { RED },
        );
        text(&part, pos2(x, y + 13.), &note, 14., DIM);
        if !self.error.is_empty() {
            ui.allocate_rect(part.clip_rect(), Sense::hover())
                .on_hover_text(note);
        }
        if let (Some(path), Some(result)) = (file, out) {
            let listen = Rect::from_min_size(pos2(r.right() - 327., y - 20.), vec2(127., 40.));
            let mut select = None;
            if self.playing.is_some() {
                if key(ui, listen, "Стоп", RED, BASE, true) {
                    play(None);
                    self.playing = None;
                }
            } else {
                if let Some(e) = excerpt {
                    let short =
                        Rect::from_min_size(pos2(r.right() - 485., y - 20.), vec2(144., 40.));
                    if key(ui, short, "Фрагмент", ACC, BASE, true) {
                        select = Some((result.dir.join("Excerpt.wav"), e.seconds));
                    }
                }
                let (label, bg, fg) = if excerpt.is_some() {
                    ("Весь WAV", LINE, TEXT)
                } else {
                    ("Слушать", ACC, BASE)
                };
                if key(ui, listen, label, bg, fg, true) {
                    select = Some((path, result.wav_seconds));
                }
            }
            if let Some((path, duration)) = select {
                if play(Some(&path)) {
                    self.playing = Some(Instant::now() + Duration::from_secs_f64(duration));
                } else {
                    self.error = "Windows не удалось воспроизвести WAV".into();
                }
            }
        }
        let folder = out
            .map(|x| x.dir.clone())
            .unwrap_or_else(|| PathBuf::from(&self.cfg.output));
        let fr = Rect::from_min_size(pos2(r.right() - 185., y - 20.), vec2(166., 40.));
        if key(ui, fr, "Открыть папку", LINE, TEXT, true) {
            if let Err(e) = std::fs::create_dir_all(&folder).and_then(|_| {
                std::process::Command::new("explorer.exe")
                    .arg(&folder)
                    .spawn()
            }) {
                self.error = e.to_string();
            }
        }
    }

    fn page(&mut self, ui: &mut Ui) {
        let area = ui.max_rect().shrink2(vec2(24., 20.));
        let p = ui.painter().clone();
        let top = area.left_top();
        let y = top.y + 22.;
        for (i, h) in [9., 21., 32., 16., 24., 10.].into_iter().enumerate() {
            p.rect_filled(
                Rect::from_center_size(pos2(top.x + 4. + 6. * i as f32, y), vec2(3.8, h)),
                2.,
                ACC,
            );
        }
        text(&p, pos2(top.x + 49., y), "Iridium voice decoder", 26., TEXT);
        let busy = self.job.is_some();
        let active = busy && self.ms > 0;
        let label = if self
            .job
            .as_ref()
            .is_some_and(|j| j.meter.finishing.load(Ordering::Acquire))
        {
            "Сохранение"
        } else if self.replay && busy {
            "Декодирование"
        } else if active {
            "Приём"
        } else if busy {
            "Запуск…"
        } else if !self.error.is_empty() {
            "Ошибка"
        } else if self.output.is_some() {
            "Завершено"
        } else {
            "Ожидание"
        };
        let secondary = if !self.error.is_empty() {
            RED
        } else if busy || self.output.is_some() {
            ACC
        } else {
            DIM
        };
        let status_x = area.right() - 168.;
        let galley = p.layout_no_wrap(label.to_string(), FontId::proportional(15.), secondary);
        p.circle_filled(
            pos2(status_x - galley.size().x - 12., y + 1.),
            4.,
            secondary,
        );
        right(&p, pos2(status_x, y), label, 15., secondary);
        if key(
            ui,
            Rect::from_center_size(pos2(area.right() - 68., y), vec2(136., 39.)),
            "Настройки",
            LINE,
            TEXT,
            !busy,
        ) {
            self.draft = self.cfg.clone();
            self.dev_msg.clear();
            self.settings = true;
        }
        self.tuning(
            ui,
            Rect::from_min_max(
                pos2(area.left(), area.top() + 60.),
                pos2(area.right(), area.top() + 142.),
            ),
            busy,
        );
        let bottom = Rect::from_min_max(pos2(area.left(), area.bottom() - 92.), area.max);
        let ctl = Rect::from_min_max(
            pos2(area.right() - 278., area.top() + 158.),
            pos2(area.right(), bottom.top() - 16.),
        );
        let chart = Rect::from_min_max(
            pos2(area.left(), ctl.top()),
            pos2(ctl.left() - 16., ctl.bottom()),
        );
        self.chart.paint(ui, chart, busy && !self.replay);
        self.controls(ui, ctl);
        self.footer(ui, bottom);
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
                    self.error =
                        "Перетащите файл пакетов Iridium voice decoder с расширением .rdv".into();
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
