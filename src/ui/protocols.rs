//! Session protocol log and an offline geographic view of checked IRA headers.
use super::*;
use crate::{demod::ring::Position, messages::Shared};
use std::sync::OnceLock;
type Land = Vec<Vec<[i16; 2]>>;
static LAND: OnceLock<Land> = OnceLock::new();
const GOLD: Color32 = Color32::from_rgb(255, 195, 104);
const ACARS_TEXT: &str = "ACARS-TEXT";

#[derive(Default)]
pub(super) struct View {
    pub(super) map: bool,
    filter: &'static str,
    diagnostics: bool,
    zoom: u8,
    center: Vec2,
}
impl View {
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
        let export_sbd = inbox.export_sbd;
        let map: Vec<_> = if self.map {
            inbox.map.iter().copied().collect()
        } else {
            Vec::new()
        };
        let error = inbox.error.clone();
        drop(inbox);
        ui.painter().rect_filled(r, 5., PANEL);
        ui.scope_builder(UiBuilder::new().max_rect(r.shrink(8.)),|ui|{
            ui.set_clip_rect(r.shrink(4.));
            ui.horizontal_wrapped(|ui|{
                ui.selectable_value(&mut self.map,false,"Журнал");
                ui.selectable_value(&mut self.map,true,"Карта IRA");
                ui.separator();
                if self.map {
                    ui.colored_label(ACC,format!("Спутники {}",stats.ira_orbit)).on_hover_text("Количество сообщений о положении спутника");
                    ui.colored_label(GOLD,format!("Лучи {}",stats.ira_beams)).on_hover_text("Количество сообщений о центре луча");
                    if ui.small_button("−").clicked(){self.zoom=self.zoom.saturating_sub(1)}
                    if ui.small_button("+").clicked(){self.zoom=(self.zoom+1).min(5)}
                    if ui.small_button("Мир").clicked(){self.zoom=0;self.center=Vec2::ZERO}
                    if ui.add_enabled(!map.is_empty(),Button::new("К последней").small()).clicked(){
                        if let Some((_,p))=map.last(){self.zoom=2;self.center=vec2(p.lon as f32,p.lat as f32)}
                    }
                }else {
                    let p=stats;
                    for (n,title) in [
                        ("","Все".to_string()),
                        ("ACARS",format!("ACARS {}",p.acars_blocks)),
                        (ACARS_TEXT,format!("Текст ACARS {}",p.acars_text_blocks)),
                        ("PPP",format!("PPP {} · IP {}",p.ppp_frames,p.ipv4)),
                        ("ITL",format!("ITL {}",p.itl_frames)),
                        ("IRA",format!("IRA {}",p.ira_frames)),
                        ("GDB",format!("GDB {}",p.gdb_complete)),
                        ("SBD","SBD · SMS · MSG".to_string()),
                    ] {
                        ui.selectable_value(&mut self.filter,n,title);
                    }
                }
            });
            if let Some(err)=error {ui.colored_label(RED,err);}
            if self.map{
                ui.colored_label(DIM,"Координаты из заголовков IRA · Наведите на точку для подробностей");
                let zone=ui.available_rect_before_wrap();
                if zone.height()>20.{self.draw(ui,zone,&map,ms)}
                return;
            }
            ui.horizontal_wrapped(|ui|{
                if let Some(path)=network.filter(|p|stats.ppp_frames>0 && pcap_ready(p)) {
                    if ui.small_button("Wireshark · PPP").on_hover_text("Открыть network.pcap текущего сеанса").clicked(){
                        if let Err(e)=open_wireshark(path){alert(&e)}
                    }
                }
                if stats.acars_parity_failed>0 && self.filter != ACARS_TEXT {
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
                    ACARS_TEXT => inbox.acars_text.clone(),
                    group => inbox.by_protocol.get(group).cloned().unwrap_or_default(),
                }
            };
            ui.separator();
            if self.filter == ACARS_TEXT && entries.is_empty() {
                ui.colored_label(DIM,"Пока нет проверенных блоков ACARS с текстом. Служебные подтверждения _d не содержат текста.");
            } else if self.filter == ACARS_TEXT && !export_sbd {
                ui.colored_label(GOLD,"Включите «Настройки → Запись → SBD и ACARS» и снова откройте PCAP с сохранёнными данными SBD.");
            } else if !entries.iter().any(|e|e.kind!="ACARS?" || self.diagnostics){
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

    fn draw(&mut self, ui: &mut Ui, area: Rect, points: &[(u64, Position)], now: u64) {
        let response = ui.allocate_rect(area, Sense::drag());
        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 1. {
                self.zoom = (i32::from(self.zoom) + scroll.signum() as i32).clamp(0, 5) as u8;
            }
        }
        let scale = (area.width() / 360.).min(area.height() / 180.) * (1u32 << self.zoom) as f32;
        if response.dragged() {
            let d = response.drag_delta() / scale;
            self.center += vec2(-d.x, d.y);
        }
        if self.zoom == 0 {
            self.center = Vec2::ZERO
        }
        self.center.y = self.center.y.clamp(-90., 90.);
        self.center.x = (self.center.x + 180.).rem_euclid(360.) - 180.;
        let project =
            |x: f32, y: f32| area.center() + vec2(x - self.center.x, self.center.y - y) * scale;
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
            for k in (-180..=180).step_by(30) {
                painter.line_segment(
                    [
                        project(wrap + k as f32, -90.),
                        project(wrap + k as f32, 90.),
                    ],
                    grid,
                );
            }
            for k in (-60..=60).step_by(30) {
                painter.line_segment(
                    [
                        project(wrap - 180., k as f32),
                        project(wrap + 180., k as f32),
                    ],
                    grid,
                );
            }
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
            inbox.acars_text.push_back(entry("ACARS H1\nTEST PAYLOAD"));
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
