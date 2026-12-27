//! Bounded session telemetry. One sample per completed IQ block plus a final
//! process sample, including for RDV/PCAP replays. No payloads or filenames.
use eframe::egui;
use std::{
    collections::VecDeque,
    fmt::Write,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

const HISTORY: usize = 4096;

#[cfg(windows)]
fn process_stats() -> (Option<u64>, Option<usize>) {
    use std::{ffi::c_void, mem::size_of};

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    impl FileTime {
        fn ticks(&self) -> u64 {
            ((self.high as u64) << 32) | self.low as u64
        }
    }
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        size: u32,
        page_faults: u32,
        peak_working_set: usize,
        working_set: usize,
        quotas_and_pagefile: [usize; 6],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetProcessTimes(
            process: *mut c_void,
            created: *mut FileTime,
            exited: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn K32GetProcessMemoryInfo(process: *mut c_void, pmc: *mut Counters, cb: u32) -> i32;
    }
    let mut created = FileTime::default();
    let mut exited = FileTime::default();
    let mut kernel = FileTime::default();
    let mut user = FileTime::default();
    let mut mem = Counters {
        size: size_of::<Counters>() as u32,
        ..Counters::default()
    };
    let size = mem.size;
    // SAFETY: all output buffers are live, distinct C-layout values of the
    // Windows FILETIME and PROCESS_MEMORY_COUNTERS sizes. The pseudo-handle
    // denotes only this process and must not be closed.
    unsafe {
        let process = GetCurrentProcess();
        let cpu = GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user);
        let ram = K32GetProcessMemoryInfo(process, &mut mem, size);
        (
            (cpu != 0).then(|| kernel.ticks() + user.ticks()),
            (ram != 0).then_some(mem.working_set),
        )
    }
}

#[cfg(not(windows))]
fn process_stats() -> (Option<u64>, Option<usize>) {
    (None, None)
}

#[derive(Clone, Copy, Default)]
struct Row {
    elapsed_ms: f64,
    block: u64,
    cpu: Option<f64>,
    ram: Option<usize>,
    busy: Option<f64>,
    timing: Option<(f64, f64)>,
    errors: u32,
    warnings: u32,
}

struct State {
    start: Instant,
    last: Instant,
    previous_ticks: Option<u64>,
    cpus: f64,
    rows: VecDeque<Row>,
    blocks: u64,
    csv_error: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        let cpus = std::thread::available_parallelism().map_or(1, usize::from) as f64;
        let previous_ticks = process_stats().0;
        let start = Instant::now();
        Self {
            start,
            last: start,
            previous_ticks,
            cpus,
            rows: VecDeque::new(),
            blocks: 0,
            csv_error: None,
        }
    }
}

fn percent(work: f64, seconds: f64) -> Option<f64> {
    (seconds > 0.0).then(|| (100.0 * work / seconds).clamp(0.0, 100.0))
}

impl State {
    fn sample(&mut self, timing: Option<(Duration, Duration)>, failed: bool, warning: bool) {
        let (ticks, ram) = process_stats();
        let now = Instant::now();
        let interval = now.duration_since(self.last).as_secs_f64();
        let cpu = ticks.zip(self.previous_ticks).and_then(|(end, begin)| {
            percent(
                end.saturating_sub(begin) as f64 * 1e-7,
                interval * self.cpus,
            )
        });
        self.previous_ticks = ticks;
        self.last = now;
        if timing.is_some() {
            self.blocks += 1;
        }
        let row = Row {
            elapsed_ms: now.duration_since(self.start).as_secs_f64() * 1000.,
            block: self.blocks,
            cpu,
            ram,
            busy: timing.and_then(|(_, work)| percent(work.as_secs_f64(), interval)),
            timing: timing
                .map(|(wait, work)| (wait.as_secs_f64() * 1000., work.as_secs_f64() * 1000.)),
            errors: u32::from(failed),
            warnings: u32::from(warning),
        };
        if self.rows.len() == HISTORY {
            self.rows.pop_front();
        }
        self.rows.push_back(row);
    }
}

fn number(value: Option<f64>) -> String {
    value.map_or_else(String::new, |v| format!("{v:.3}"))
}

fn csv(rows: &VecDeque<Row>) -> String {
    let mut out = String::from(
        "event,elapsed_ms,block,cpu_percent,working_set_bytes,worker_busy_percent,queue_ms,processing_ms,latency_ms,session_errors,session_warnings\n",
    );
    for r in rows {
        let _ = writeln!(
            out,
            "{},{:.3},{},{},{},{},{},{},{},{},{}",
            if r.timing.is_some() { "block" } else { "end" },
            r.elapsed_ms,
            r.block,
            number(r.cpu),
            r.ram.map(|n| n.to_string()).unwrap_or_default(),
            number(r.busy),
            number(r.timing.map(|(w, _)| w)),
            number(r.timing.map(|(_, p)| p)),
            number(r.timing.map(|(w, p)| w + p)),
            r.errors,
            r.warnings,
        );
    }
    out
}

#[derive(Default)]
pub struct Diagnostics(Mutex<State>);

impl Diagnostics {
    pub fn block(&self, wait: Duration, work: Duration) {
        if let Ok(mut state) = self.0.lock() {
            state.sample(Some((wait, work)), false, false);
        }
    }

    pub fn finish(&self, dir: Option<&Path>, failed: bool, warning: bool) {
        let Ok(mut state) = self.0.lock() else {
            return;
        };
        state.sample(None, failed, warning);
        if let Some(dir) = dir {
            let data = csv(&state.rows);
            drop(state);
            if let Err(e) = std::fs::write(dir.join("diagnostics.csv"), data) {
                if let Ok(mut state) = self.0.lock() {
                    state.csv_error = Some(e.to_string());
                }
            }
        }
    }

    pub fn ui(&self, ui: &mut egui::Ui) {
        let Ok(state) = self.0.lock() else {
            ui.label("Диагностика недоступна");
            return;
        };
        let Some(row) = state.rows.back().copied() else {
            ui.label("Ждём готовый блок или завершение сеанса…");
            return;
        };
        let error = state.csv_error.clone();
        let mut recent: Vec<_> = state
            .rows
            .iter()
            .rev()
            .filter_map(|r| r.timing.map(|time| (time, r.busy)))
            .take(120)
            .collect();
        drop(state);
        recent.reverse();
        let fmt = |v: Option<f64>| v.map_or_else(|| "—".to_string(), |x| format!("{x:.1}"));
        ui.label(format!(
            "CPU процесса  {} %    Память  {} МиБ    Блоков  {}",
            fmt(row.cpu),
            fmt(row.ram.map(|r| r as f64 / 1048576.)),
            row.block
        ));
        if let Some(&((wait, work), busy)) = recent.last() {
            ui.label(format!(
                "Декодер занят  {} %    Обработка  {work:.1} мс    Очередь  {wait:.1} мс",
                fmt(busy)
            ));
            ui.label(format!(
                "От передачи блока до результата  {:.1} мс",
                wait + work
            ));
            plot(ui, &recent);
        } else {
            ui.label("Повтор файла без IQ-блоков");
        }
        ui.label(format!(
            "Время  {:.2} с    Ошибки сеанса  {}    Предупреждения  {}",
            row.elapsed_ms / 1000.,
            row.errors,
            row.warnings
        ));
        if ui.button("Скопировать CSV").clicked() {
            if let Ok(state) = self.0.lock() {
                ui.ctx().copy_text(csv(&state.rows));
            }
        }
        ui.small("В папке сеанса сохраняется diagnostics.csv. До 4096 последних замеров.");
        if let Some(e) = error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Ошибка записи CSV — {e}"),
            );
        }
    }
}

type PlotEntry = ((f64, f64), Option<f64>);
fn plot(ui: &mut egui::Ui, data: &[PlotEntry]) {
    let max = data.iter().map(|((q, p), _)| q + p).fold(1.0, f64::max);
    let (area, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 60.0), egui::Sense::hover());
    let painter = ui.painter_at(area);
    let work = egui::Color32::from_rgb(28, 166, 157);
    let wait = egui::Color32::from_rgb(229, 147, 53);
    let dx = area.width() / data.len() as f32;
    for (i, &((q, p), _)) in data.iter().enumerate() {
        let x = area.left() + dx * (i as f32 + 0.5);
        let y = |ms: f64| area.bottom() - area.height() * (ms / max) as f32;
        let width = dx.clamp(1.0, 10.0);
        for (start, end, color) in [(0., p, work), (p, p + q, wait)] {
            if end > start {
                painter.line_segment(
                    [egui::pos2(x, y(start)), egui::pos2(x, y(end))],
                    egui::Stroke::new(width, color),
                );
            }
        }
    }
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(work, "Обработка");
        ui.colored_label(wait, "Очередь");
        ui.small(format!("{} блоков · максимум {max:.1} мс", data.len()));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_is_bounded_even_for_short_wall_intervals() {
        assert_eq!(percent(0., 0.), None);
        assert_eq!(percent(2., 4.), Some(50.));
        assert_eq!(percent(1., 0.01), Some(100.));
    }

    #[test]
    fn csv_preserves_block_timing_and_terminal_status() {
        let d = Diagnostics::default();
        d.block(Duration::from_millis(12), Duration::from_millis(21));
        d.finish(None, false, true);
        let state = d.0.lock().unwrap();
        let data = csv(&state.rows);
        assert!(data.contains(",12.000,21.000,33.000,0,0\n"));
        assert!(data.ends_with(",,,,,0,1\n"));
        assert_eq!(data.lines().count(), 3);
        assert!(data.lines().all(|l| l.split(',').count() == 11));
    }

    #[test]
    fn failing_before_any_block_keeps_error_without_fake_block() {
        let d = Diagnostics::default();
        d.finish(None, true, false);
        let state = d.0.lock().unwrap();
        assert_eq!(state.rows[0].block, 0);
        assert_eq!(state.rows[0].errors, 1);
        assert!(state.rows[0].timing.is_none());
    }
}
