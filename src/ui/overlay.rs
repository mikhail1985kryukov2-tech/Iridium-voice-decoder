//! Labels use the measured carrier only. Peaks from the waterfall never
//! assign a protocol and cannot increment a decoded frame counter.
use super::*;
use crate::{
    markers::{Mark, Shared},
    peaks::Peaks,
};

const PEAK: &str = "Импульс";
const LIMIT: usize = 2048;
#[derive(Clone, Copy)]
struct Track {
    last: Mark,
    first_ms: u64,
    min: u64,
    max: u64,
    hits: u64,
    id: u64,
}
fn pulse(label: &str) -> bool {
    label.starts_with("Имп.") || label == "GSM · TSC"
}
fn partial(label: &str) -> bool {
    label.starts_with("LCW") || label.starts_with("Синхр.") || label == "Заг. IBC"
}
fn unknown(label: &str) -> bool {
    label == PEAK || label.starts_with("Имп.") || partial(label)
}
fn rank(label: &str) -> u8 {
    match label {
        PEAK => 0,
        "IBC" | "IMS" | "IRA" | "ITL" | "GSM · TSC" => 2,
        "ACARS" | "GDB" | "Часть GDB" => 4,
        "Голос" | "SBD" | "SMS" | "MSG" | "Сигн. SMS" | "Часть CP" => 4,
        _ if unknown(label) => 1,
        _ => 3,
    }
}
fn paint_color(label: &str) -> Color32 {
    match label {
        "Голос" => ACC,
        "ACARS" | "GDB" | "Часть GDB" | "SMS" | "MSG" | "SBD" | "Сигн. SMS" | "Часть CP" => {
            Color32::from_rgb(206, 173, 255)
        }
        "IMS" | "IBC" | "IRA" => Color32::from_rgb(121, 192, 255),
        "GSM · TSC" => Color32::from_rgb(244, 196, 112),
        _ if partial(label) => Color32::from_rgb(158, 167, 184),
        PEAK => Color32::from_rgb(248, 192, 99),
        _ if pulse(label) => Color32::from_rgb(255, 154, 95),
        _ => Color32::from_rgb(119, 226, 240),
    }
}
fn explanation(label: &str) -> &'static str {
    match label {
        "Голос" => "Подтверждённый голосовой кадр",
        "IBC" => "Служебное вещание спутника",
        "Заг. IBC" => "Проверены системные поля IBC, кадр неполный",
        "IRA" => "Положение спутника или центра луча · карта IRA",
        "ITL" => "Время и положение · проверка PRS v2",
        "ACARS" => "Авиационная связь через SBD · CRC и чётность проверены",
        "GDB" => "Собрана передача Iridium Burst",
        "Часть GDB" => "Сегмент Iridium Burst · CRC-16",
        "ISY" => "Синхронизация канала Iridium",
        "IIP" => "Пакетные данные · CRC-24",
        "GSM · TSC" => "Совпадение структуры GSM · услуга и источник неизвестны",
        "Синхр. DL" => "Есть синхронизация DL, тип кадра не подтверждён",
        "Синхр. IMS" => "Есть синхронизация IMS, заголовок не подтверждён",
        "LCW · 0" => "Заголовок типа 0 · голос не подтверждён",
        "LCW · 1" => "Заголовок типа 1 · пакет не подтверждён",
        "LCW · 2" => "Заголовок типа 2 · данные не подтверждены",
        "LCW · 7" => "Заголовок типа 7 · синхронизация не подтверждена",
        _ if label.starts_with("LCW") => "Только заголовок канала · содержимое не проверено",
        "IMS" => "Кадр пейджинга, возможен без текста",
        "IDA · CC" => "Управление вызовом",
        "IDA · RR" => "Управление радиоканалом",
        "IDA · MM" => "Регистрация и обслуживание сети",
        "IDA · CONT" => "Продолжение кадра данных",
        "IDA" => "Данные с проверенной CRC",
        "Сигн. SMS" => "Сигнализация SMS, текст не подтверждён",
        "Часть CP" => "Продолжение сигнализации SMS",
        "SMS" => "Собран текст SMS",
        "MSG" => "Собран текст пейджинга",
        "Заг. SBD" => "Заголовок SBD",
        "Доступ SBD" => "Служебный доступ SBD",
        "SBD" => "Собрано полное сообщение SBD",
        "Часть SBD" => "Сегмент составного сообщения SBD",
        "SBD без начала" => "Нет первого сегмента SBD",
        "Повтор SBD" => "Повтор уже принятого сегмента SBD",
        "Конфликт SBD" => "Неоднозначная последовательность SBD",
        "Ошибка SBD" => "Не удалось проверить структуру SBD",
        PEAK => "Спектральный всплеск, тип неизвестен",
        _ if pulse(label) => "Период повторения импульсов, источник не установлен",
        _ => "Радиосигнал",
    }
}
fn tag(label: &str) -> &str {
    match label {
        "IBC" => "Служебное вещание",
        "IRA" => "Оповещение IRA",
        "ISY" => "Синхронизация ISY",
        "IIP" => "Данные IIP",
        "GSM · TSC" => "Структура GSM",
        "Синхр. DL" => "Только синхр. DL",
        "Синхр. IMS" => "Синхр. IMS",
        "IMS" => "Пейджинг",
        "IDA · CC" => "Управление вызовом",
        "IDA · MM" => "Регистрация сети",
        "IDA · RR" => "Управление каналом",
        "IDA · CONT" | "IDA" => "Данные IDA",
        "Голос" => "Голос · VOC",
        "MSG" => "Текст пейджинга",
        "SMS" => "Текст SMS",
        "Сигн. SMS" | "Часть CP" => "Сигнализация SMS",
        "Заг. SBD" => "Заголовок SBD",
        PEAK => "Пик · нет кадра",
        _ if pulse(label) => "Период 4,62 мс",
        _ => label,
    }
}
fn caption(m: Mark) -> String {
    let f = m.hz as f64 / 1e6;
    if m.label == PEAK || pulse(m.label) {
        format!("≈{f:.3}")
    } else {
        format!("{f:.6}")
    }
    .replace('.', ",")
}
fn visible_x(hz: u64, center: u64, span_hz: f64, a: Rect) -> Option<f32> {
    let u = 0.5 + (hz as f64 - center as f64) / span_hz;
    (0.0..=1.0)
        .contains(&u)
        .then(|| a.left() + a.width() * u as f32)
}
pub(super) struct Labels {
    detector: Peaks,
    center: u64,
    rate: u32,
    width: u32,
    now: u64,
    serial: u64,
    tracks: Vec<Track>,
    pin: Option<u64>,
    visible: bool,
    decoded_only: bool,
}
impl Labels {
    pub(super) fn new(s: &Settings) -> Self {
        Self {
            detector: Peaks::default(),
            center: (s.freq * 1e6).round() as u64,
            rate: s.rate,
            width: s.width(),
            now: 0,
            serial: 0,
            tracks: Vec::new(),
            pin: None,
            visible: true,
            decoded_only: false,
        }
    }
    pub(super) fn options_from(&mut self, old: &Self) {
        self.visible = old.visible;
        self.decoded_only = old.decoded_only;
    }
    pub(super) fn write(&self, dir: &std::path::Path) -> std::io::Result<()> {
        use std::io::Write;
        if self.tracks.is_empty() {
            return Ok(());
        }
        let mut list = self.tracks.iter().collect::<Vec<_>>();
        list.sort_by_key(|t| t.last.hz);
        let file = std::fs::File::create(dir.join("markers.csv"))?;
        let mut f = std::io::BufWriter::new(file);
        writeln!(f,"\u{FEFF}last_estimate_hz,min_hz,max_hz,first_ms,last_ms,observations,class,description,decoded")?;
        for t in list {
            let m = t.last;
            writeln!(
                f,
                "{},{},{},{},{},{},\"{}\",\"{}\",{}",
                m.hz,
                t.min,
                t.max,
                t.first_ms,
                m.ms,
                t.hits,
                m.label,
                explanation(m.label),
                u8::from(!unknown(m.label) && !pulse(m.label))
            )?;
        }
        f.flush()
    }
    pub(super) fn len(&self) -> usize {
        self.tracks.len()
    }
    pub(super) fn observe(&mut self, row: &Row, ms: u64) {
        for hz in self
            .detector
            .update(row, self.center, self.rate, self.width)
        {
            self.note(Mark {
                ms,
                hz,
                label: PEAK,
            });
        }
    }
    pub(super) fn collect(&mut self, shared: &Shared, ms: u64) {
        self.now = ms;
        let batch = if let Ok(mut q) = shared.try_lock() {
            std::mem::take(&mut *q)
        } else {
            return;
        };
        for mark in batch {
            self.note(mark)
        }
    }
    fn note(&mut self, m: Mark) {
        let bin = u64::from(self.rate) / N as u64;
        let tol = if pulse(m.label) {
            60000
        } else if m.label == PEAK {
            (2 * bin).max(12500)
        } else {
            9500
        };
        if m.label == PEAK
            && self.tracks.iter().any(|t| {
                t.last.label != PEAK
                    && t.last.ms.abs_diff(m.ms) < 1200
                    && t.last.hz.abs_diff(m.hz)
                        < if pulse(t.last.label) {
                            99000
                        } else {
                            (2 * bin).max(18000)
                        }
            })
        {
            return;
        }
        if m.label != PEAK {
            let range = if pulse(m.label) {
                99000
            } else {
                (2 * bin).max(18000)
            };
            self.tracks.retain(|t| {
                t.last.label != PEAK
                    || t.last.ms.abs_diff(m.ms) > 1650
                    || t.last.hz.abs_diff(m.hz) > range
                    || self.pin == Some(t.id)
            });
        }
        if let Some(t) = self
            .tracks
            .iter_mut()
            .filter(|t| {
                t.last.label == m.label
                    && t.last.hz.abs_diff(m.hz) <= tol
                    && t.min.abs_diff(m.hz) <= tol * 3
                    && t.max.abs_diff(m.hz) <= tol * 3
            })
            .min_by_key(|t| t.last.hz.abs_diff(m.hz))
        {
            t.hits += 1;
            t.min = t.min.min(m.hz);
            t.max = t.max.max(m.hz);
            if m.ms >= t.last.ms {
                t.last = m
            }
            return;
        }
        if self.tracks.len() >= LIMIT {
            if let Some((i, _)) = self
                .tracks
                .iter()
                .enumerate()
                .filter(|(_, t)| Some(t.id) != self.pin)
                .min_by_key(|(_, t)| (t.last.label != PEAK, t.last.ms))
            {
                self.tracks.swap_remove(i);
            }
        }
        self.serial += 1;
        self.tracks.push(Track {
            last: m,
            first_ms: m.ms,
            min: m.hz,
            max: m.hz,
            hits: 1,
            id: self.serial,
        });
    }
    fn toggle(&mut self, id: u64) {
        self.pin = (self.pin != Some(id)).then_some(id)
    }
    fn hint(&self, t: &Track) -> String {
        let m = t.last;
        let range = if m.label == PEAK {
            format!("Шаг БПФ {:.1} кГц", self.rate as f64 / N as f64 / 1000.)
        } else if pulse(m.label) {
            "Оценка центра полосы".to_owned()
        } else {
            "Оценка по принятому кадру".to_owned()
        };
        format!(
            "{} МГц  ·  {}\n{}\n{}–{}  ·  Отметок {}\n{}\n{}",
            caption(m),
            m.label,
            explanation(m.label),
            time(t.first_ms),
            time(m.ms),
            t.hits,
            range,
            if self.pin == Some(t.id) {
                "Щелчок — открепить"
            } else {
                "Щелчок — закрепить на спектре"
            }
        )
    }
    pub(super) fn list(&mut self, ui: &mut Ui, r: Rect) -> bool {
        let mut clicked = None;
        ui.painter().rect_filled(r, 5., PANEL);
        ui.scope_builder(UiBuilder::new().max_rect(r.shrink(8.)), |ui| {
            ui.set_clip_rect(r.shrink(4.));
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.visible, "Подписи на спектре");
                if ui
                    .checkbox(&mut self.decoded_only, "Только распознанные")
                    .changed()
                {
                    self.pin = None;
                }
                if self.pin.is_some() && ui.small_button("Открепить").clicked() {
                    self.pin = None;
                }
            });
            ui.separator();
            let mut items: Vec<_> = self
                .tracks
                .iter()
                .filter(|t| !self.decoded_only || !unknown(t.last.label))
                .collect();
            items.sort_by_key(|t| t.last.hz);
            if items.is_empty() {
                ui.colored_label(DIM, "Нет меток для отображения");
                return;
            }
            let (hdr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.), Sense::hover());
            for (x, title) in [
                (0., "Частота, МГц"),
                (122., "Время"),
                (203., "Тип"),
                (
                    314.,
                    if hdr.width() < 594. {
                        "Нажмите, чтобы закрепить"
                    } else {
                        "Нажмите строку, чтобы закрепить метку"
                    },
                ),
            ] {
                text(
                    ui.painter(),
                    pos2(hdr.left() + x, hdr.center().y),
                    title,
                    12.,
                    DIM,
                );
            }
            ScrollArea::vertical()
                .id_salt("frequency_markers")
                .auto_shrink([false, false])
                .show_rows(ui, 21., items.len(), |ui, range| {
                    for t in &items[range] {
                        let m = t.last;
                        let (rect, res) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 21.), Sense::click());
                        if res.hovered() || Some(t.id) == self.pin {
                            ui.painter().rect_filled(rect, 3., LINE);
                        }
                        let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
                        let at = |x| pos2(rect.left() + x, rect.center().y);
                        let color = paint_color(m.label);
                        p.text(
                            at(0.),
                            Align2::LEFT_CENTER,
                            caption(m),
                            FontId::monospace(13.),
                            color,
                        );
                        text(&p, at(122.), time(m.ms), 12., DIM);
                        text(
                            &p.with_clip_rect(Rect::from_min_max(
                                rect.min,
                                pos2(rect.left() + 309., rect.bottom()),
                            )),
                            at(203.),
                            m.label,
                            13.,
                            color,
                        );
                        text(&p, at(314.), explanation(m.label), 12.5, TEXT);
                        if res.clicked() {
                            clicked = Some(t.id)
                        }
                        res.on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text(self.hint(t));
                    }
                });
        });
        if let Some(id) = clicked {
            self.pin = Some(id);
            self.visible = true;
        }
        clicked.is_some()
    }
    pub(super) fn draw(
        &mut self,
        ui: &mut Ui,
        res: &Response,
        a: Rect,
        mid: f32,
        view: f64,
    ) -> bool {
        if !self.visible || a.width() < 170. {
            return false;
        }
        let p = ui.painter().with_clip_rect(a.intersect(ui.clip_rect()));
        let mut items: Vec<_> = self
            .tracks
            .iter()
            .filter(|t| !self.decoded_only || !unknown(t.last.label))
            .filter(|t| {
                let expiry = if t.last.label == PEAK { 2600 } else { 10240 };
                self.pin == Some(t.id) || self.now.saturating_sub(t.last.ms) < expiry
            })
            .filter_map(|t| visible_x(t.last.hz, self.center, view * 1e6, a).map(|x| (*t, x)))
            .collect();
        items.sort_by_key(|(t, _)| {
            std::cmp::Reverse((
                self.pin == Some(t.id),
                rank(t.last.label),
                t.last.ms / 2000,
                t.hits,
                t.last.ms,
            ))
        });
        let mut shown: Vec<(Track, f32)> = Vec::new();
        for (t, x) in items {
            // Nearby rows can represent a peak and its later decoder confirmation.
            if shown.iter().any(|(_, px)| (*px - x).abs() < 4.) {
                continue;
            }
            shown.push((t, x));
            if shown.len() >= 32 {
                break;
            }
        }
        let pointer = res.hover_pos();
        let mut focus = None;
        let mut distance = 6.;
        for &(t, x) in &shown {
            let color = paint_color(t.last.label);
            let pin = self.pin == Some(t.id);
            let stroke = Stroke::new(
                if pin { 2.0_f32 } else { 1.0_f32 },
                color.gamma_multiply(if pin { 1. } else { 0.74 }),
            );
            p.vline(x, a.y_range(), stroke);
            let age = self.now.saturating_sub(t.last.ms);
            if age < 10240 {
                let yy = mid + (a.bottom() - mid) * age as f32 / 10240.;
                p.hline(x - 4.0..=x + 4.0, yy, Stroke::new(2_f32, color));
            }
            if let Some(pos) = pointer {
                let dx = (pos.x - x).abs();
                if dx < distance {
                    distance = dx;
                    focus = Some(t)
                }
            }
        }
        let mut occupied = Vec::<Rect>::new();
        let lanes = if mid - a.top() >= 92. { 2 } else { 1 };
        for (t, x) in shown {
            let m = t.last;
            let c = paint_color(m.label);
            let pinned = self.pin == Some(t.id);
            let name = format!("{}  {}", caption(m), tag(m.label));
            let g = p.layout_no_wrap(name, FontId::proportional(12.), c);
            let w = g.size().x + 14.;
            if w + 2. > a.width() {
                continue;
            }
            let layout = label_rect(a, x, w, lanes, &occupied);
            if let Some(b) = layout {
                occupied.push(b);
                p.rect_filled(
                    b,
                    4.,
                    if pinned {
                        c
                    } else {
                        Color32::from_rgb(12, 27, 42)
                    },
                );
                p.rect_stroke(
                    b,
                    4.,
                    Stroke::new(1_f32, c.gamma_multiply(0.7)),
                    StrokeKind::Inside,
                );
                if pinned {
                    p.text(
                        b.center(),
                        Align2::CENTER_CENTER,
                        format!("{}  {}", caption(m), tag(m.label)),
                        FontId::proportional(12.),
                        BASE,
                    );
                } else {
                    p.galley(b.center() - g.size() * 0.5, g, c);
                }
                let tip = pos2(x.clamp(b.left() + 4., b.right() - 4.), b.bottom());
                if tip.x != x {
                    p.line_segment([tip, pos2(x, b.bottom() + 6.)], Stroke::new(1_f32, c));
                }
                p.add(Shape::convex_polygon(
                    vec![tip + vec2(-3., 0.), tip + vec2(3., 0.), tip + vec2(0., 4.)],
                    c,
                    Stroke::NONE,
                ));
                if pointer.is_some_and(|v| b.contains(v)) {
                    focus = Some(t)
                }
            }
        }
        if res.clicked() {
            if let Some(t) = focus {
                self.toggle(t.id)
            } else {
                self.pin = None
            }
        }
        if let Some(t) = focus {
            res.clone()
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text_at_pointer(self.hint(&t));
            true
        } else {
            false
        }
    }
}

// Try centred positions first, then slide a label up to a neighbour.
// The carrier stays under its own label even when the text is shifted.
fn label_rect(a: Rect, x: f32, w: f32, lanes: usize, used: &[Rect]) -> Option<Rect> {
    let left = (x - w * 0.5).clamp(a.left() + 1., a.right() - w - 1.);
    let mut best = None;
    let mut cost = f32::INFINITY;
    for lane in 0..lanes {
        let y = a.top() + 3. + lane as f32 * 22.;
        let candidates = std::iter::once(left).chain(
            used.iter()
                .flat_map(|u| [u.right() + 4., u.left() - w - 4.]),
        );
        for at in candidates {
            let b = Rect::from_min_size(pos2(at, y), vec2(w, 19.));
            if !a.contains_rect(b)
                || x < b.left() - 2.
                || x > b.right() + 2.
                || used.iter().any(|u| u.expand(2.).intersects(b))
            {
                continue;
            }
            let score = (x - b.center().x).abs() + lane as f32 * 18.;
            if score < cost {
                cost = score;
                best = Some(b)
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adjacent_labels_fit_and_stay_over_their_frequencies() {
        let area = Rect::from_min_size(Pos2::ZERO, vec2(760., 260.));
        let mut used = Vec::new();
        for x in [325., 525., 441., 640.] {
            let r = label_rect(area, x, 180., 2, &used).unwrap();
            assert!(r.x_range().contains(x));
            assert!(!used.iter().any(|a| r.intersects(*a)));
            used.push(r);
        }
    }
    #[test]
    fn marker_maps_hz_in_zoomed_view() {
        let rect = Rect::from_min_size(pos2(0., 1.), vec2(800., 200.));
        assert_eq!(
            visible_x(1_622_800_000, 1_622_500_000, 4e6, rect),
            Some(460.)
        );
        assert_eq!(visible_x(1_622_800_000, 1_622_500_000, 0.5e6, rect), None);
    }
    #[test]
    fn nearby_verified_mark_replaces_peak_without_hiding_next_channel() {
        let mut view = Labels::new(&Settings::default());
        let peak = Mark {
            ms: 700,
            hz: 1_622_800_000,
            label: PEAK,
        };
        view.note(peak);
        view.note(Mark {
            label: "IBC",
            hz: peak.hz + 1200,
            ..peak
        });
        view.note(Mark {
            label: "IBC",
            hz: peak.hz + 41667,
            ..peak
        });
        view.note(Mark {
            label: "IBC",
            hz: peak.hz + 1250,
            ms: 800,
        });
        assert_eq!(view.len(), 2);
        assert_eq!(view.tracks[0].hits, 2);
        assert_eq!(view.tracks[0].first_ms, 700);
    }
}
