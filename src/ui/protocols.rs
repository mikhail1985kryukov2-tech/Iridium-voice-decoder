//! Session protocol log and offline maps of IRA and IDA observations.
use super::*;
use crate::terminal::{Observation, RADIUS_KM};
use crate::{demod::ring::Position, messages::Shared};
use std::sync::OnceLock;
type Land = Vec<Vec<[i16; 2]>>;
static LAND: OnceLock<Land> = OnceLock::new();
const GOLD: Color32 = Color32::from_rgb(255, 195, 104);
const ACARS_TEXT: &str = "ACARS-TEXT";

#[derive(Default, PartialEq, Eq, Clone, Copy)]
pub(super) enum Page {
    #[default]
    Log,
    Ira,
    Terminals,
}

#[derive(Default)]
pub(super) struct View {
    pub(super) page: Page,
    selection: Option<u64>,
    filter: &'static str,
    diagnostics: bool,
    joined_only: bool,
    hide_original: bool,
    zoom: u8,
    center: Vec2,
}

pub(super) struct Readings {
    stats: crate::messages::Totals,
    enabled: bool,
    rows: std::collections::VecDeque<crate::messages::Reading>,
}
impl From<&crate::messages::Inbox> for Readings {
    fn from(inbox: &crate::messages::Inbox) -> Self {
        Self {
            stats: inbox.stats,
            enabled: inbox.export_sbd,
            rows: inbox.acars_text.clone(),
        }
    }
}
impl View {
    pub(super) fn readings(&mut self, ui: &mut Ui, snapshot: Readings) {
        use crate::acars::assembly::State;
        let Readings {
            stats: t,
            enabled,
            rows,
        } = snapshot;
        if enabled {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(ACC, format!("Собрано {}", t.acars_assembled));
                ui.colored_label(
                    DIM,
                    format!(
                        "В сборке {} · неполных {} · повторов {}",
                        t.acars_pending, t.acars_incomplete, t.acars_duplicates
                    ),
                );
                if t.acars_gaps + t.acars_conflicts > 0 {
                    ui.colored_label(
                        GOLD,
                        format!(
                            "Пропуски {} · конфликты {}",
                            t.acars_gaps, t.acars_conflicts
                        ),
                    );
                }
                ui.checkbox(&mut self.joined_only, "Только собранные");
                ui.checkbox(&mut self.hide_original, "Скрыть оригинал");
            });
            ui.colored_label(
                DIM,
                "Русский разбор · справочно, не для навигации. Сверяйте с оригиналом.",
            );
        } else {
            ui.colored_label(GOLD,"Включите «Настройки → Запись → SBD и ACARS» и снова откройте PCAP с сохранёнными данными SBD.");
        }
        ui.separator();
        let mut visible = rows
            .iter()
            .rev()
            .filter(|e| !enabled || !self.joined_only || e.state == State::Joined)
            .peekable();
        if visible.peek().is_none() {
            ui.colored_label(DIM,if enabled && self.joined_only {"Нет собранных многочастных сообщений среди последних записей."} else {"Пока нет проверенных блоков ACARS с текстом. Служебные подтверждения _d не содержат текста."});
        }
        ScrollArea::vertical()
            .id_salt(("acars_readings", self.joined_only, self.hide_original))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for e in visible {
                    ui.horizontal_wrapped(|ui| {
                        ui.monospace(format!("+{}.{:03}", time(e.ms), e.ms % 1000));
                        if enabled {
                            ui.colored_label(
                                if matches!(e.state, State::Single | State::Joined) {
                                    ACC
                                } else {
                                    GOLD
                                },
                                e.state.caption(),
                            );
                        }
                        if e.hz != 0 {
                            ui.colored_label(DIM, format!("{:.6} МГц", e.hz as f64 / 1e6));
                        }
                        if enabled
                            && !e.body.is_empty()
                            && ui.small_button("Копировать текст").clicked()
                        {
                            ui.ctx().copy_text(e.body.clone());
                        }
                    });
                    ui.add(
                        Label::new(RichText::new(&e.text).color(DIM))
                            .wrap()
                            .selectable(true),
                    );
                    if enabled {
                        ui.add(Label::new(&e.ru).wrap().selectable(true));
                        if !self.hide_original {
                            ui.add(
                                Label::new(RichText::new(&e.body).monospace().color(ACC))
                                    .wrap()
                                    .selectable(true),
                            );
                        }
                    }
                    ui.separator();
                }
            });
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        r: Rect,
        shared: &Shared,
        ms: u64,
        network: Option<&Path>,
    ) {
        let inbox = shared.lock().unwrap();
        let stats = inbox.stats;
        let map: Vec<_> = if self.page == Page::Ira {
            inbox.map.iter().copied().collect()
        } else {
            Vec::new()
        };
        let fixes: Vec<_> = if self.page == Page::Terminals {
            inbox.terminals.iter().copied().collect()
        } else {
            Vec::new()
        };
        let error = inbox.error.clone();
        drop(inbox);
        ui.painter().rect_filled(r, 5., PANEL);
        ui.scope_builder(UiBuilder::new().max_rect(r.shrink(8.)),|ui|{
            ui.set_clip_rect(r.shrink(4.));
            ui.horizontal_wrapped(|ui|{
                let prev=self.page;
                ui.selectable_value(&mut self.page,Page::Log,"Журнал");
                ui.selectable_value(&mut self.page,Page::Ira,"Карта IRA");
                ui.selectable_value(&mut self.page,Page::Terminals,format!("Терминалы IDA {}",stats.ida_positions))
                    .on_hover_text("Число сообщений с координатами. На карте до 512 последних наблюдений, без идентификации абонентов.");
                if self.page!=prev {self.zoom=0;self.center=Vec2::ZERO;self.selection=None;}
                ui.separator();
                if self.page!=Page::Log {
                    let mt=self.page==Page::Terminals;
                    if mt {
                        if self.selected(&fixes).is_none() {if let Some(obs)=fixes.last(){self.focus(obs);}}
                    } else {
                        ui.colored_label(ACC,format!("Спутники {}",stats.ira_orbit)).on_hover_text("Количество сообщений о положении спутника");
                        ui.colored_label(GOLD,format!("Лучи {}",stats.ira_beams)).on_hover_text("Количество сообщений о центре луча");
                    }
                    if ui.small_button("−").clicked(){self.zoom=self.zoom.saturating_sub(1)}
                    if ui.small_button("+").clicked(){self.zoom=(self.zoom+1).min(if mt{11}else{5})}
                    if ui.small_button("Мир").clicked(){self.zoom=0;self.center=Vec2::ZERO}
                    if ui.add_enabled(!map.is_empty() || !fixes.is_empty(),Button::new("К последней").small()).clicked(){
                        if let Some((_,p))=map.last(){self.zoom=2;self.center=vec2(p.lon as f32,p.lat as f32)}
                        if let Some(obs)=fixes.last(){self.focus(obs);}
                    }
                    if mt && fixes.len()>1 {
                        let idx=self.selected(&fixes).unwrap_or(fixes.len()-1);
                        let back=ui.add_enabled(idx>0,Button::new("←").small()).clicked();
                        ui.label(format!("{}/{}",idx+1,fixes.len()));
                        let next=ui.add_enabled(idx+1<fixes.len(),Button::new("→").small()).clicked();
                        if back || next {
                            let i=if back {idx-1} else {idx+1};

                            self.focus(&fixes[i]);
                        }
                    }
                }else {
                    let p=stats;
                    for (n,title) in [
                        ("","Все".to_string()),
                        ("IDA",format!("IDA {}",p.ida_frames+p.ida_replayed)),
                        ("ACARS",format!("ACARS {}",p.acars_blocks)),
                        (ACARS_TEXT,format!("Текст ACARS {}",p.acars_text_blocks)),
                        ("PPP",format!("PPP {} · IP {}",p.ppp_frames,p.ipv4)),
                        ("ITL",format!("ITL {}",p.itl_frames)),
                        ("IRA",format!("IRA {}",p.ira_frames)),
                        ("GDB",format!("GDB {}",p.gdb_complete)),
                        ("SBD","SBD · SMS · MSG".to_string()),
                    ] {
                        let response=ui.selectable_value(&mut self.filter,n,title);
                        if n==ACARS_TEXT {response.on_hover_text("Число проверенных блоков с текстом. Продолжения объединяются в одну запись.");}
                    }
                }
            });
            if let Some(err)=error {ui.colored_label(RED,err);}
            if self.page!=Page::Log {
                if self.page==Page::Terminals {
                    ui.colored_label(DIM,format!("WGS-84 · Радиус ≈ {RADIUS_KM} км по шагу XYZ · Фактическая погрешность неизвестна"))
                        .on_hover_text("Оценка при отклонении до 4 км по каждой оси. Зум колёсиком, перемещение мышью. Нажмите точку, чтобы приблизить.");
                } else {
                    ui.colored_label(DIM,"Координаты из заголовков IRA · Наведите на точку для подробностей");
                }
                let zone=ui.available_rect_before_wrap();
                if zone.height()>20.{self.draw(ui,zone,&map,&fixes,ms)}
                return;
            }
            if self.filter==ACARS_TEXT {
                let snapshot=Readings::from(&*shared.lock().unwrap());
                self.readings(ui,snapshot);
                return;
            }
            ui.horizontal_wrapped(|ui|{
                if let Some(path)=network.filter(|p|stats.ppp_frames>0 && pcap_ready(p)) {
                    if ui.small_button("Wireshark · PPP").on_hover_text("Открыть network.pcap текущего сеанса").clicked(){
                        if let Err(e)=open_wireshark(path){alert(&e)}
                    }
                }
                if stats.acars_parity_failed>0 {
                    ui.checkbox(&mut self.diagnostics,format!("ACARS? {}",stats.acars_parity_failed))
                    .on_hover_text("Показать блоки с верной CRC и ошибками чётности. В общий счётчик ACARS они не входят.");
                }
                ui.colored_label(DIM,format!("Служебных ACARS {}    LCP {} · IPCP {}    Частей GDB {} · ошибок {}",
                    stats.acars_pings,stats.ppp_lcp,stats.ppp_ipcp,stats.gdb_parts,stats.gdb_invalid));
            });
            let entries = {
                let inbox = shared.lock().unwrap();
                match self.filter {
                    "" => inbox.events.clone(),
                    group => inbox.by_protocol.get(group).cloned().unwrap_or_default(),
                }
            };
            ui.separator();
            if !entries.iter().any(|e|e.kind!="ACARS?" || self.diagnostics){
                ui.colored_label(DIM,format!("Нет событий в выборке. Собрано SBD {} · кадров IIP {} · пустых IMS {}",stats.sbd.sbd_complete,stats.iip_frames,stats.ims_empty));
            }
            ScrollArea::vertical().id_salt(("protocols",self.filter)).auto_shrink([false,false]).show(ui,|ui|{
                for e in entries.iter().rev().filter(|e|e.kind!="ACARS?" || self.diagnostics){
                    ui.horizontal_wrapped(|ui|{
                        ui.monospace(format!("+{}.{:03}",time(e.ms),e.ms%1000));
                        ui.colored_label(if e.kind=="ACARS?"{GOLD}else{ACC},e.kind);
                        if e.hz!=0 {ui.colored_label(DIM,format!("{:.6} МГц",e.hz as f64/1e6));}
                        let header = e.text.split_once('\n').map_or(e.text.as_str(), |(h,_)| h);
                        let header = if matches!(e.kind,"ACARS"|"ACARS?"|"IPv4"|"LCP"|"IPCP"|"PPP") {
                            header.strip_prefix(e.kind).and_then(|s|s.strip_prefix(' ')).unwrap_or(header)
                        } else {header};
                        ui.add(Label::new(header).wrap().selectable(true));
                    });
                    if let Some((_,body)) = e.text.split_once('\n') {
                        ui.add(Label::new(body).wrap().selectable(true));
                    }
                    ui.separator();
                }
            });
        });
    }

    fn selected(&self, fixes: &[Observation]) -> Option<usize> {
        let n = self.selection?;
        fixes.iter().position(|o| o.ordinal == n)
    }
    fn focus(&mut self, obs: &Observation) {
        self.selection = Some(obs.ordinal);
        self.center = vec2(obs.pos.lon as f32, obs.pos.lat as f32);
        self.zoom = 9;
    }

    fn draw(
        &mut self,
        ui: &mut Ui,
        area: Rect,
        points: &[(u64, Position)],
        fixes: &[Observation],
        now: u64,
    ) {
        let mt = self.page == Page::Terminals;
        let response = ui.allocate_rect(area, Sense::click_and_drag());
        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 1. {
                self.zoom = (i32::from(self.zoom) + scroll.signum() as i32)
                    .clamp(0, if mt { 11 } else { 5 }) as u8;
            }
        }
        let scale = (area.width() / 360.).min(area.height() / 180.) * (1u32 << self.zoom) as f32;
        // Preserve the local east/north scale on the detailed terminal view.
        let sx = if mt && self.zoom >= 5 {
            scale * self.center.y.to_radians().cos().max(0.08)
        } else {
            scale
        };
        if response.dragged() {
            let d = response.drag_delta() / vec2(sx, scale);
            self.center += vec2(-d.x, d.y);
        }
        if self.zoom == 0 {
            self.center = Vec2::ZERO
        }
        self.center.y = self.center.y.clamp(-90., 90.);
        self.center.x = (self.center.x + 180.).rem_euclid(360.) - 180.;
        let center = self.center;
        let project =
            |x: f32, y: f32| area.center() + vec2((x - center.x) * sx, (center.y - y) * scale);
        let painter = ui.painter_at(area);
        painter.rect_filled(area, 3., BASE);
        let grid = Stroke::new(0.65_f32, LINE);
        let land = LAND.get_or_init(|| {
            serde_json::from_str(include_str!("../../assets/land.json"))
                .expect("built-in coastline")
        });
        let mut nearest = None;
        let mut distance = 144.;
        for wrap in [-360., 0., 360.] {
            if self.zoom == 0 && wrap != 0. {
                continue;
            }
            let world = Rect::from_two_pos(project(wrap - 180., 90.), project(wrap + 180., -90.));
            if !area.intersects(world) {
                continue;
            }
            let steps = |s: f32| {
                [0.02, 0.05, 0.1, 0.2, 0.5, 1., 2., 5., 10., 15., 30.]
                    .into_iter()
                    .find(|v| mt && v * s >= 85.)
                    .unwrap_or(30.)
            };
            let dx = steps(sx);
            let dy = steps(scale);
            let x0 = (center.x - wrap - area.width() / 2. / sx).max(-180.);
            let x1 = (center.x - wrap + area.width() / 2. / sx).min(180.);
            let y0 = (center.y - area.height() / 2. / scale).max(-90.);
            let y1 = (center.y + area.height() / 2. / scale).min(90.);
            for k in (x0 / dx).ceil() as i32..=(x1 / dx).floor() as i32 {
                let x = k as f32 * dx;
                let top = project(wrap + x, y1);
                painter.line_segment([project(wrap + x, y0), top], grid);
                if mt && self.zoom > 0 && top.x + 68. < area.right() && top.x > area.left() + 5. {
                    painter.text(
                        top + vec2(4., 4.),
                        Align2::LEFT_TOP,
                        format!("{x:.2}°"),
                        FontId::monospace(11.),
                        DIM,
                    );
                }
            }
            for k in (y0 / dy).ceil() as i32..=(y1 / dy).floor() as i32 {
                let y = k as f32 * dy;
                let left = project(wrap + x0, y);
                painter.line_segment([left, project(wrap + x1, y)], grid);
                if mt && self.zoom > 0 && left.x < area.left() + 1. {
                    painter.text(
                        left + vec2(4., -3.),
                        Align2::LEFT_BOTTOM,
                        format!("{y:.2}°"),
                        FontId::monospace(11.),
                        DIM,
                    );
                }
            }
            if mt && self.zoom >= 5 {
                geography::detail(
                    &painter,
                    Rect::from_min_max(pos2(x0, y0), pos2(x1, y1)),
                    self.zoom,
                    |x, y| project(wrap + x, y),
                );
            } else {
                for shore in land {
                    let v = shore
                        .iter()
                        .map(|[x, y]| project(wrap + *x as f32 / 100., *y as f32 / 100.))
                        .collect();
                    painter.add(Shape::line(
                        v,
                        Stroke::new(1.0_f32, Color32::from_rgb(83, 126, 150)),
                    ));
                }
            }
            let mut last = std::collections::BTreeMap::new();
            for &(t, p) in points {
                let pos = project(wrap + p.lon as f32, p.lat as f32);
                if p.orbit {
                    if let Some((old, point, x)) = last.insert(p.satellite, (t, pos, p.lon)) {
                        if t.saturating_sub(old) <= 60_000 && (p.lon - x).abs() < 180. {
                            painter.line_segment(
                                [point, pos],
                                Stroke::new(1.0_f32, ACC.gamma_multiply(0.65)),
                            );
                        }
                    }
                }
                if !area.contains(pos) {
                    continue;
                }
                let color = if p.orbit { ACC } else { GOLD };
                let faded = if now.saturating_sub(t) > 120_000 {
                    0.52
                } else {
                    1.
                };
                painter.circle_filled(
                    pos,
                    if p.orbit { 3.5 } else { 2.6 },
                    color.gamma_multiply(faded),
                );
                if let Some(m) = response.hover_pos() {
                    let d = m.distance_sq(pos);
                    if d <= distance {
                        nearest = Some((t, p));
                        distance = d;
                    }
                }
            }
        }
        if mt {
            if self.zoom >= 5 && center.y.abs() < 88. && !fixes.is_empty() {
                let px_per_km = sx as f64 / crate::terminal::km_per_degree(center.y as f64);
                if let Some(km) = [1, 2, 5, 10, 20, 50, 100, 200, 500]
                    .into_iter()
                    .find(|&n| f64::from(n) * px_per_km >= 45.)
                {
                    let end = area.right_bottom() - vec2(15., 36.);
                    let start = end - vec2((f64::from(km) * px_per_km) as f32, 0.);
                    painter.rect_filled(
                        Rect::from_min_max(start - vec2(7., 23.), end + vec2(7., 6.)),
                        3.,
                        BASE.gamma_multiply(0.9),
                    );
                    let pen = Stroke::new(1.3_f32, TEXT);
                    painter.line_segment([start, end], pen);
                    for at in [start, end] {
                        painter.line_segment([at, at - vec2(0., 5.)], pen);
                    }
                    painter.text(
                        start.lerp(end, 0.5) - vec2(0., 11.),
                        Align2::CENTER_CENTER,
                        format!("{km} км"),
                        FontId::proportional(11.),
                        TEXT,
                    );
                }
            }
            self.terminals(&painter, area, fixes, &response, project, scale);
            return;
        }
        if let Some((t, p)) = nearest.or_else(|| points.last().copied()) {
            let title = format!(
                "+{}   ID {} · луч {}   {}   {:.3}°, {:.3}°",
                time(t),
                p.satellite,
                p.beam,
                if p.orbit {
                    "Спутник"
                } else {
                    "Центр луча"
                },
                p.lat,
                p.lon
            );
            let strip =
                Rect::from_min_size(area.left_bottom() - vec2(0., 22.), vec2(area.width(), 22.));
            painter.rect_filled(strip, 0., BASE.gamma_multiply(0.92));
            text(
                &painter,
                strip.left_center() + vec2(6., 0.),
                title,
                13.,
                TEXT,
            );
        } else {
            painter.text(
                area.center(),
                Align2::CENTER_CENTER,
                "Нет координат IRA",
                FontId::proportional(14.),
                TEXT,
            );
        }
    }
    fn terminals(
        &mut self,
        p: &Painter,
        area: Rect,
        fixes: &[Observation],
        response: &Response,
        project: impl Fn(f32, f32) -> Pos2,
        scale: f32,
    ) {
        let Some(last) = fixes.len().checked_sub(1) else {
            p.text(area.center(),Align2::CENTER_CENTER,
                "Пока нет полных координат IDA.\nВключите «Текст и данные» или откройте XNG JSON/JSONL.\nДля повтора PCAP нужны сохранённые XYZ.",
                FontId::proportional(14.),TEXT);
            return;
        };
        let mut selected = self.selected(fixes).unwrap_or(last);
        let mut nearest = None;
        let mut d = 144.;
        let mut visible = Vec::new();
        for (i, obs) in fixes.iter().enumerate() {
            let pos = obs.pos;
            for wrap in [-360., 0., 360.] {
                if self.zoom == 0 && wrap != 0. {
                    continue;
                }
                let at = project(wrap + pos.lon as f32, pos.lat as f32);
                if !area.contains(at) {
                    continue;
                }
                visible.push((i, at));
                if let Some(m) = response.hover_pos() {
                    let r = m.distance_sq(at);
                    if r < d || (r == d && i == selected) {
                        d = r;
                        nearest = Some(i);
                    }
                }
            }
        }
        if let Some(i) = nearest {
            selected = i;
            if response.clicked() {
                self.focus(&fixes[i]);
            }
        }
        let current = fixes[selected];
        // Draw the selected outline even when the centre moves just offscreen.
        // An unwrapped polar ring may have vertices in the previous world.
        if self.zoom > 0 && scale * 0.063 > 0.5 {
            let ring: Vec<_> = current.pos.perimeter().collect();
            for wrap in [-720., -360., 0., 360., 720.] {
                let vertices = ring
                    .iter()
                    .map(|&(y, x)| project(wrap + x as f32, y as f32))
                    .collect();
                p.add(Shape::line(vertices, Stroke::new(1.7_f32, ACC)));
            }
        }
        visible.sort_by_key(|(i, _)| *i == selected);
        for (i, at) in visible {
            let active = i == selected;
            let color = if active { ACC } else { GOLD };
            p.circle_filled(at, if active { 6. } else { 4.5 }, BASE);
            p.circle_filled(at, if active { 4.5 } else { 3. }, color);
        }
        let strip =
            Rect::from_min_size(area.left_bottom() - vec2(0., 24.), vec2(area.width(), 24.));
        p.rect_filled(strip, 0., PANEL);
        let pos = current.pos;
        let title = format!(
            "{} · {}   +{}.{:03}    {:.4}°, {:.4}°    {:.6} МГц",
            current.source,
            pos.raw.msg_type.code(),
            time(current.ms),
            current.ms % 1000,
            pos.lat,
            pos.lon,
            current.hz as f64 / 1e6
        );
        text(p, strip.left_center() + vec2(6., 0.), title, 13., ACC);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_filter_shows_the_payload_even_after_the_general_log_rotates() {
        let ctx = Context::default();
        let shared = Shared::default();
        {
            let mut inbox = shared.lock().unwrap();
            inbox.export_sbd = true;
            inbox.stats.acars_blocks = 2;
            inbox.stats.acars_text_blocks = 1;
            inbox.stats.acars_pings = 1;
            let entry = |s: &str| crate::messages::Entry {
                ms: 500,
                hz: 1_623_000_000,
                kind: "ACARS",
                text: s.into(),
            };
            inbox.events.push_back(entry("ACARS _d"));
            inbox.acars_text.push_back(crate::messages::Reading {
                id: 1,
                ms: 500,
                hz: 1_623_000_000,
                state: crate::acars::assembly::State::Single,
                text: "ACARS H1".into(),
                body: "TEST PAYLOAD".into(),
                ru: "Русский разбор".into(),
            });
        }
        let mut view = View::default();
        let mut frame = |pointer: Option<(Pos2, bool)>| {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(620., 300.))),
                ..Default::default()
            };
            if let Some((pos, pressed)) = pointer {
                input.events.push(Event::PointerMoved(pos));
                input.events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
            }
            ctx.run(input, |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    view.show(ui, ui.max_rect(), &shared, 0, None);
                });
            })
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                Shape::Text(t) => Some((t.galley.text().to_owned(), t.pos + t.galley.size() * 0.5)),
                _ => None,
            })
            .collect::<std::collections::BTreeMap<_, _>>()
        };
        frame(None);
        let drawn = frame(None);
        assert!(drawn.contains_key("_d"));
        let pos = drawn["Текст ACARS 1"];
        frame(Some((pos, true)));
        frame(Some((pos, false)));
        let drawn = frame(None);
        assert!(!drawn.contains_key("_d"));
        assert!(drawn.contains_key("TEST PAYLOAD"));
        assert!(drawn.contains_key("Русский разбор"));
        let pos = drawn["Скрыть оригинал"];
        frame(Some((pos, true)));
        frame(Some((pos, false)));
        let drawn = frame(None);
        assert!(drawn.contains_key("Русский разбор"));
        assert!(!drawn.contains_key("TEST PAYLOAD"));
        let pos = drawn["Только собранные"];
        frame(Some((pos, true)));
        frame(Some((pos, false)));
        let drawn = frame(None);
        assert!(!drawn.contains_key("Русский разбор"));
    }

    #[test]
    fn terminal_map_focus_zoom_and_rotation() {
        use crate::terminal::{Kind, Raw};
        let ctx = Context::default();
        let shared = Shared::default();
        let mut view = View {
            page: Page::Terminals,
            ..Default::default()
        };
        let add = |ordinal, x, y, z| {
            let pos = Raw {
                msg_type: Kind::Rr,
                x,
                y,
                z,
            }
            .position()
            .unwrap();
            let mut inbox = shared.lock().unwrap();
            inbox.terminals.push_back(Observation {
                ordinal,
                pos,
                ms: 1000,
                hz: 1_622_000_000,
                source: "IDA",
            });
            inbox.stats.ida_positions += 1;
        };
        let draw = |view: &mut View| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(620., 300.))),
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    view.show(ui, ui.max_rect(), &shared, 0, None);
                });
            })
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ")
        };
        assert!(draw(&mut view).contains("Пока нет полных координат"));
        add(1, 800, -800, 1120);
        add(2, -1595, 0, 0);
        let content = draw(&mut view);
        assert!(content.contains("180.0000°") && content.contains("Радиус ≈ 7 км"));
        assert_eq!((view.selection, view.zoom), (Some(2), 9));
        add(3, 0, 0, 1589);
        shared.lock().unwrap().terminals.pop_front();
        assert!(draw(&mut view).contains("180.0000°"));
        shared.lock().unwrap().terminals.pop_front();
        assert!(draw(&mut view).contains("90.0000°"));
        assert_eq!(view.selection, Some(3));
        view.zoom = 0;
        draw(&mut view);
        assert_eq!(view.center, Vec2::ZERO);
    }
    #[test]
    fn coast_data() {
        let map: super::Land =
            serde_json::from_str(include_str!("../../assets/land.json")).unwrap();
        assert_eq!(map.len(), 127);
        assert!(map
            .iter()
            .flatten()
            .all(|p| p[0].abs() <= 18000 && p[1].abs() <= 9000));
    }
}
