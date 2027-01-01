//! Adaptive controls above the spectrum. All widths are in logical points.
use super::*;
use crate::presets::{self, Tuning};

fn trim(value: f64) -> String {
    let s = format!("{value:.6}");
    s.trim_end_matches('0')
        .trim_end_matches('.')
        .replace('.', ",")
}
fn units(v: u32) -> String {
    trim(v as f64 / 1e6)
}
pub(super) fn band(t: Tuning, s: &Settings) -> String {
    let (a, b) = t.limits(s);
    format!("{}–{} МГц", trim(a as f64 / 1e6), trim(b as f64 / 1e6))
}
fn slot(ui: &mut Ui, r: Rect, add: impl FnOnce(&mut Ui)) {
    ui.scope_builder(UiBuilder::new().max_rect(r), |ui| {
        ui.spacing_mut().combo_width = r.width();
        ui.spacing_mut().interact_size.y = r.height();
        ui.spacing_mut().button_padding = vec2(6., 3.);
        add(ui);
    });
}
fn options(ui: &mut Ui, s: &mut Settings) {
    ui.set_min_width(338.);
    ui.spacing_mut().item_spacing.y = 1.;
    for p in presets::list(s.driver, s.rate) {
        let selected = p.matches(s);
        let (row, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 25.), Sense::click());
        if response.hovered() || selected {
            ui.painter().rect_filled(
                row,
                4.,
                if selected {
                    Color32::from_rgb(25, 70, 72)
                } else {
                    LINE
                },
            );
        }
        text(
            ui.painter(),
            row.left_center() + vec2(6., 0.),
            p.label,
            13.,
            if selected { ACC } else { TEXT },
        );
        right(
            ui.painter(),
            row.right_center() - vec2(6., 0.),
            band(p.tuning, s),
            12.5,
            DIM,
        );
        let t = p.tuning;
        let tip = format!(
            "{} МГц · {} Мвыб/с · полоса {} МГц\n{}",
            trim(t.hz as f64 / 1e6),
            units(t.rate),
            units(t.width(s)),
            p.note
        );
        if response
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(tip)
            .clicked()
        {
            p.apply(s);
            ui.close_menu();
        }
    }
    ui.separator();
    let favorite = Tuning::favorite(s);
    let current = Tuning::from_settings(s);
    ui.horizontal(|ui| {
        if ui
            .add_enabled(favorite.is_some(), Button::new("Мой профиль").small())
            .on_hover_text(
                favorite
                    .map(|f| {
                        format!(
                            "{} МГц · {} Мвыб/с · {}",
                            trim(f.hz as f64 / 1e6),
                            units(f.rate),
                            band(f, s)
                        )
                    })
                    .unwrap_or_else(|| "Сначала сохраните текущую настройку".into()),
            )
            .clicked()
        {
            if let Some(t) = favorite {
                t.apply(s)
            }
            ui.close_menu();
        }
        let title = if favorite == Some(current) {
            "Сохранено"
        } else if favorite.is_some() {
            "Заменить текущим"
        } else {
            "Сохранить текущий"
        };
        if ui
            .add_enabled(favorite != Some(current), Button::new(title).small())
            .on_hover_text("Запомнить частоту, скорость и полосу для этого приёмника")
            .clicked()
        {
            s.favorites[s.driver] = Some(current);
            ui.close_menu();
        }
    });
}

pub(super) fn profile_picker(ui: &mut Ui, s: &mut Settings, width: f32) {
    ComboBox::from_id_salt("preset")
        .width(width)
        .height(155.)
        .selected_text(RichText::new(presets::name(s)).color(ACC))
        .show_ui(ui, |ui| options(ui, s))
        .response
        .on_hover_text(format!(
            "Полоса поиска {}",
            band(Tuning::from_settings(s), s)
        ));
}

fn tab_titles(width: f32, counts: [u64; 3]) -> [String; 6] {
    let mut titles = [
        "Спектр".to_owned(),
        "Метки".to_owned(),
        "Данные".to_owned(),
        "Сообщения".to_owned(),
        "Протоколы".to_owned(),
        "Студия".to_owned(),
    ];
    if width >= 600. {
        for (t, n) in titles[1..4].iter_mut().zip(counts) {
            if n > 0 {
                t.push_str(&format!(
                    " {}",
                    if n > 9999 {
                        "9к+".to_owned()
                    } else {
                        n.to_string()
                    }
                ));
            }
        }
    }
    titles
}

impl Desk {
    pub(super) fn controls(&mut self, ui: &mut Ui, r: Rect) {
        let x = r.left();
        let y = r.center().y;
        let p = ui.painter().clone();
        let running = self.job.is_some();
        let capture = running && !self.replay;
        let ending = self.job.as_ref().is_some_and(|j| {
            j.meter.finishing.load(Ordering::Acquire) || j.meter.stop.load(Ordering::Acquire)
        });
        let button = |left, w| Rect::from_min_size(pos2(left, y - 12.), vec2(w, 24.));
        let title = if ending {
            "Запись…"
        } else if capture {
            "Стоп"
        } else if running {
            "Разбор…"
        } else {
            "Приём"
        };
        let action = button(x, 88.);
        let enabled = !ending && (!running || capture);
        let a = ui.allocate_rect(
            action,
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let fill = if !enabled {
            PANEL
        } else if capture {
            RED
        } else {
            ACC
        };
        p.rect_filled(
            action,
            5.,
            if a.hovered() {
                fill.gamma_multiply(0.86)
            } else {
                fill
            },
        );
        if enabled {
            let c = action.left_center() + vec2(16., 0.);
            if capture {
                p.rect_filled(Rect::from_center_size(c, vec2(9., 9.)), 1., BASE);
            } else {
                p.add(Shape::convex_polygon(
                    vec![c + vec2(-3.5, -5.), c + vec2(5., 0.), c + vec2(-3.5, 5.)],
                    BASE,
                    Stroke::NONE,
                ));
            }
            text(&p, action.left_center() + vec2(29., 0.), title, 13.5, BASE);
            if a.on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text(if capture {
                    "Остановить и сохранить"
                } else {
                    "Начать приём с SDR"
                })
                .clicked()
            {
                if let Some(j) = self.job.as_ref() {
                    j.meter.stop.store(true, Ordering::Release)
                } else {
                    self.begin(Source::Radio(self.cfg.minutes * 60))
                }
            }
        } else {
            p.text(
                action.center(),
                Align2::CENTER_CENTER,
                title,
                FontId::proportional(13.),
                DIM,
            );
        }
        let duration = button(x + 94., 78.);
        let timer = format!("{} мин", self.cfg.minutes);
        if running {
            let v = if self.xng() {
                "XNG"
            } else if self.sbd_source.is_some() {
                "PCAP"
            } else if self.replay {
                "RDV"
            } else if self.preview.is_some() {
                "12 с"
            } else {
                &timer
            };
            p.text(
                duration.center(),
                Align2::CENTER_CENTER,
                v,
                FontId::proportional(13.),
                DIM,
            );
        } else {
            slot(ui, duration, |ui| {
                ComboBox::from_id_salt("duration")
                    .width(duration.width())
                    .selected_text(timer)
                    .show_ui(ui, |ui| {
                        for d in [1, 5, 10, 15, 20, 30, 60, 90, 120, 180, 240, 360, 720] {
                            if ui
                                .selectable_value(&mut self.cfg.minutes, d, format!("{d} мин"))
                                .changed()
                                && self.preview.is_none()
                            {
                                if let Err(e) = self.cfg.save() {
                                    self.error = e
                                }
                            }
                        }
                    })
                    .response
                    .on_hover_text("Длительность записи");
            });
        }
        p.text(
            pos2(x + 184., y),
            Align2::LEFT_CENTER,
            time(self.ms),
            FontId::monospace(15.),
            if capture { ACC } else { TEXT },
        );
        p.vline(x + 268., y - 8.0..=y + 8., Stroke::new(1.0_f32, LINE));
        let device = if self.xng() && self.pane != Pane::Spectrum {
            "XNG"
        } else if self.sbd_source.is_some() && self.pane != Pane::Spectrum {
            "PCAP"
        } else if self.replay && self.pane != Pane::Spectrum {
            "RDV"
        } else {
            LABELS[self.cfg.driver]
        };
        let dev = p.text(
            pos2(x + 280., y),
            Align2::LEFT_CENTER,
            device,
            FontId::proportional(13.),
            TEXT,
        );
        let (state, color) = if !self.error.is_empty() {
            ("Ошибка", RED)
        } else if ending {
            ("Сохранение", ACC)
        } else if running && self.replay {
            ("Разбор", ACC)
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
        let end = r.right() - 96.;
        let tag = p.text(
            pos2(end, y),
            Align2::RIGHT_CENTER,
            state,
            FontId::proportional(12.5),
            color,
        );
        p.circle_filled(pos2(tag.left() - 7., y), 2.8, color);
        if self.cfg.bias && device == LABELS[0] && tag.left() - dev.right() > 59. {
            text(&p, pos2(dev.right() + 8., y), "Bias-T", 12., ACC);
        }
        if !self.error.is_empty() {
            ui.interact(tag.expand(3.), Id::new("last_error"), Sense::hover())
                .on_hover_text(&self.error);
        }
        if key(
            ui,
            button(r.right() - 84., 84.),
            "Настройки",
            LINE,
            TEXT,
            !running,
        ) {
            self.draft = self.cfg.clone();
            self.dev_msg.clear();
            self.settings = true;
        }
        p.hline(r.x_range(), r.bottom(), Stroke::new(1.0_f32, LINE));
        if capture {
            let limit = if self.preview.is_some() {
                12000.
            } else {
                self.cfg.minutes as f32 * 60000.
            };
            p.hline(
                x..=x + (self.ms as f32 / limit).min(1.) * r.width(),
                r.bottom(),
                Stroke::new(2.0_f32, ACC),
            );
        }
    }

    pub(super) fn tuning(&mut self, ui: &mut Ui, r: Rect, locked: bool) {
        let s = &mut self.cfg;
        let before = Tuning::from_settings(s);
        let switches = (s.zoom, s.messages, s.favorites);
        let name = presets::name(s);
        let needle = band(before, s);
        let y = r.bottom() - 12.;
        let w = r.width();
        let zoom = Rect::from_min_size(pos2(r.right() - 59., y - 11.), vec2(59., 22.));
        if locked {
            let freq = trim(s.freq);
            let line = format!(
                "{name}    ·    {freq} МГц    ·    {} Мвыб/с    ·    {} МГц",
                units(s.rate),
                units(s.width())
            );
            let label = ui.painter().text(
                pos2(r.left() + 2., y),
                Align2::LEFT_CENTER,
                line,
                FontId::proportional(13.),
                DIM,
            );
            ui.allocate_rect(label, Sense::hover())
                .on_hover_text(needle);
        } else {
            let free = w - 59. - 4. * 5.;
            let widths = [free * 0.302, free * 0.258, free * 0.213, free * 0.227];
            let mut cursor = r.left();
            let cols = widths.map(|a| {
                let v = Rect::from_min_size(pos2(cursor, y - 11.), vec2(a, 22.));
                cursor += a + 5.;
                v
            });
            for (slot, title) in cols.into_iter().chain([zoom]).zip([
                "Профиль",
                "Частота, МГц",
                "Мвыб/с",
                "Полоса, МГц",
                "Масштаб",
            ]) {
                text(
                    ui.painter(),
                    pos2(slot.left() + 1., r.top() + 7.),
                    title,
                    11.8,
                    DIM,
                );
            }
            slot(ui, cols[0], |ui| {
                profile_picker(ui, s, cols[0].width());
            });
            slot(ui, cols[1], |ui| {
                ui.add_sized(
                    cols[1].size(),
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
                .on_hover_text("Центр 1616–1626,5 МГц. Нажмите для ввода или потяните мышью.");
            });
            slot(ui, cols[2], |ui| {
                ComboBox::from_id_salt("rate")
                    .width(cols[2].width())
                    .selected_text(units(s.rate))
                    .show_ui(ui, |ui| {
                        let mut rates = s.rates().to_vec();
                        rates.sort_unstable();
                        for v in rates {
                            if ui.selectable_value(&mut s.rate, v, units(v)).changed() {
                                s.normalize_width()
                            }
                        }
                    })
                    .response
                    .on_hover_text("Частота дискретизации, млн отсчётов в секунду");
            });
            slot(ui, cols[3], |ui| {
                let title = if s.bandwidth == 0 {
                    format!("Авто {}", units(s.width()))
                } else {
                    units(s.width())
                };
                ComboBox::from_id_salt("width")
                    .width(cols[3].width())
                    .selected_text(title)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut s.bandwidth, 0, "Авто");
                        for w in s.widths() {
                            ui.selectable_value(&mut s.bandwidth, w, units(w));
                        }
                    })
                    .response
                    .on_hover_text(format!("Полоса поиска {needle}"));
            });
        }
        slot(ui, zoom, |ui| {
            ComboBox::from_id_salt("zoom")
                .width(zoom.width())
                .selected_text(format!("×{}", s.zoom))
                .show_ui(ui, |ui| {
                    for z in [1, 2, 4, 8] {
                        ui.selectable_value(&mut s.zoom, z, format!("×{z}"));
                    }
                })
                .response
                .on_hover_text("Масштаб спектра. Полоса приёма остаётся прежней.");
        });
        let changed = before != Tuning::from_settings(s);
        if changed {
            let mut next = Chart::new(s);
            next.labels.options_from(&self.chart.labels);
            self.chart = next;
        }
        if changed || switches != (s.zoom, s.messages, s.favorites) {
            self.chart.zoom = s.zoom as usize;
            if self.preview.is_none() {
                if let Err(e) = s.save() {
                    self.error = e
                }
            }
        }
    }

    pub(super) fn tabs(&mut self, ui: &mut Ui, r: Rect) {
        let p = ui.painter().clone();
        let t = self.inbox.lock().unwrap().stats;
        let counts = [self.chart.labels.len() as u64, t.data(), t.complete()];
        let labels = tab_titles(r.width(), counts);
        let y = r.center().y;
        let x = r.left();
        let compact = r.width() < 720.;
        let button_width = if compact { 120. } else { 126. };
        let free = r.width() - button_width - 7.;
        let unit = free.min(650.) / 100.;
        let mut left = x;
        let panes = [
            Pane::Spectrum,
            Pane::Marks,
            Pane::Data,
            Pane::Messages,
            Pane::Protocols,
            Pane::Studio,
        ];
        let weights = if compact {
            [14., 12., 15., 22., 22., 15.]
        } else {
            [12., 15., 17., 23., 19., 14.]
        };
        p.hline(r.x_range(), r.bottom() - 1., Stroke::new(1.0_f32, LINE));
        for (i, pane) in panes.into_iter().enumerate() {
            let w = weights[i] * unit;
            let rect = Rect::from_min_size(pos2(left, r.top() + 2.), vec2(w, r.height() - 4.));
            left += w;
            let selected = self.pane == pane;
            let resp = ui
                .allocate_rect(rect, Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            if resp.clicked() {
                if pane != Pane::Studio {
                    self.studio.stop();
                } else {
                    self.playing = None;
                    play(None);
                }
                self.pane = pane
            }
            if resp.hovered() {
                p.rect_filled(rect.shrink(1.), 4., PANEL);
            }
            if selected {
                p.hline(
                    rect.left() + 4.0..=rect.right() - 4.,
                    r.bottom() - 1.,
                    Stroke::new(2.0_f32, ACC),
                );
            }
            let font = FontId::proportional(if compact { 12.5 } else { 13. });
            let mut label = labels[i].clone();
            if p.layout_no_wrap(label.clone(), font.clone(), TEXT).size().x > w - 3. {
                label.truncate(label.find(' ').unwrap_or(label.len()));
            }
            p.text(
                rect.center(),
                Align2::CENTER_CENTER,
                label,
                font,
                if selected {
                    ACC
                } else if resp.hovered() {
                    TEXT
                } else {
                    DIM
                },
            );
            if (1..=3).contains(&i) {
                resp.on_hover_text(format!(
                    "{} · {}",
                    ["Метки", "Кадры данных", "Сообщения"][i - 1],
                    counts[i - 1]
                ));
            }
        }
        let cb = Rect::from_min_size(
            pos2(r.right() - button_width + 3., y - 10.),
            vec2(button_width - 3., 20.),
        );
        slot(ui, cb, |ui| {
            let enabled = ui.add_enabled(
                self.job.is_none(),
                Checkbox::new(&mut self.cfg.messages, "Текст и данные"),
            );
            if enabled.changed() && self.preview.is_none() {
                if let Err(e) = self.cfg.save() {
                    self.error = e;
                }
            }
            enabled.on_hover_text("Включить декодирование сообщений, карты IRA и данных при следующем приёме. Экспорт содержимого настраивается отдельно.");
        });
    }
}
