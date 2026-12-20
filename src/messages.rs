//! Local collection of complete, verified open messages. The parsers own
//! reassembly state. TXT and CSV contain complete texts. The separate PCAP
//! writer receives verified SMS segments with their original addresses.
use crate::{demod::Burst, pager::Pager, sms::Sms};
use serde::Serialize;
use std::{
    collections::VecDeque,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Default, Copy, Clone, Debug, Serialize)]
pub struct Totals {
    pub ibc_frames: u64,
    pub ira_frames: u64,
    pub isy_frames: u64,
    pub iip_frames: u64,
    pub sms_signals: u64,
    pub ida_candidates: u64,
    pub ida_frames: u64,
    pub sbd_segments: u64,
    pub sbd_bytes: u64,
    pub sbd_single: u64,
    pub sms_parts: u64,
    pub sms: u64,
    pub simplex_bursts: u64,
    pub ims_frames: u64,
    pub ims_empty: u64,
    pub pager_parts: u64,
    pub pages: u64,
    pub pages_checksum_ok: u64,
    pub pages_opaque: u64,
}
impl Totals {
    pub fn data(&self) -> u64 {
        self.ibc_frames
            + self.ida_frames
            + self.ims_frames
            + self.ira_frames
            + self.isy_frames
            + self.iip_frames
    }
    pub fn complete(&self) -> u64 {
        self.sms + self.pages
    }
}
pub struct Entry {
    pub ms: u64,
    pub hz: u64,
    pub kind: &'static str,
    pub text: String,
}
#[derive(Default)]
pub struct Inbox {
    pub stats: Totals,
    pub entries: VecDeque<Entry>,
    pub error: Option<String>,
    pub data: VecDeque<Entry>,
}
pub type Shared = Arc<Mutex<Inbox>>;
pub struct Collector {
    phone: Sms,
    pager: Pager,
    shared: Shared,
    dir: PathBuf,
    stats: Totals,
    next_update: f64,
    save: bool,
    save_data: bool,
    system_slots: VecDeque<(f64, u64)>,
}

// These are service classifications only. A complete message or a verified
// SBD segment gets its own, more specific label in Collector::push.
fn ida_label(service: &str) -> &'static str {
    match service {
        "CC" => "IDA · CC",
        "RR" => "IDA · RR",
        "MM" => "IDA · MM",
        "CP" | "CP-DATA" => "Сигн. SMS",
        "CP-CONT" => "Часть CP",
        "SBD-HEADER" => "Заг. SBD",
        "SBD-ACCESS" => "Доступ SBD",
        "CONT" => "IDA · CONT",
        _ => "IDA",
    }
}

fn csv_value(text: &str) -> String {
    // Quote every value and prevent a received formula executing in a spreadsheet.
    let prefix = if text.trim_start().starts_with(['=', '+', '-', '@']) {
        "'"
    } else {
        ""
    };
    format!("\"{prefix}{}\"", text.replace('"', "\"\""))
}
fn append(path: &Path, header: &str, row: &str) -> io::Result<()> {
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    if f.metadata()?.len() == 0 {
        f.write_all(header.as_bytes())?;
    }
    f.write_all(row.as_bytes())?;
    f.flush()
}
fn export(dir: &Path, e: &Entry) -> io::Result<()> {
    let secs = e.ms as f64 / 1000.;
    let freq = e.hz as f64 / 1e6;
    let txt = format!("+{secs:.3} s   {freq:.6} MHz   {}   {}\r\n", e.kind, e.text);
    append(&dir.join("messages.txt"), "\u{FEFF}", &txt)?;
    let row = format!("{},{},{},{}\r\n", e.ms, e.hz, e.kind, csv_value(&e.text));
    append(
        &dir.join("messages.csv"),
        "\u{FEFF}offset_ms,frequency_hz,type,text\r\n",
        &row,
    )
}

impl Collector {
    pub fn take_delivery(&mut self) -> Option<Vec<u8>> {
        self.phone.take_delivery()
    }

    pub fn fragment(&self) -> Option<(u8, bool, usize)> {
        self.phone.fragment()
    }

    pub fn service(&self) -> &'static str {
        self.phone.class().0
    }
    pub fn new(dir: &Path, shared: Shared) -> Self {
        Self {
            phone: Sms::default(),
            pager: Pager::default(),
            shared,
            dir: dir.to_owned(),
            stats: Totals::default(),
            next_update: 0.,
            save: true,
            save_data: true,
            system_slots: VecDeque::new(),
        }
    }
    fn data(&mut self, burst: &Burst, kind: &'static str, detail: String, fields: String) {
        let ms = (burst.time * 1000.).round() as u64;
        let hz = burst.hz;
        {
            let mut inbox = self.shared.lock().unwrap();
            if inbox.data.len() >= 200 {
                inbox.data.pop_front();
            }
            inbox.data.push_back(Entry {
                ms,
                hz,
                kind,
                text: detail,
            });
        }
        if self.save_data {
            let service = if kind == "IDA" {
                self.phone.class().0
            } else {
                ""
            };
            let row = format!("{ms},{hz},{kind},{fields},{service}\r\n");
            let header = concat!(
                "\u{feff}offset_ms,frequency_hz,type,block,group,frame,bch_pairs,",
                "body_words,sbd_bytes,satellite,beam,frame_counter,ida_service\r\n"
            );
            debug_assert_eq!(row.matches(',').count(), header.matches(',').count());
            if let Err(e) = append(&self.dir.join("data.csv"), header, &row) {
                self.save_data = false;
                self.shared.lock().unwrap().error = Some(format!("Запись данных · {e}"));
            }
        }
    }
    // Successive one-second input buffers overlap. Deduplicate only after
    // validation, since a stronger copy can be present in the next buffer.
    fn new_system_slot(&mut self, burst: &Burst) -> bool {
        self.system_slots.retain(|(t, _)| burst.time - t < 0.00028);
        if self
            .system_slots
            .iter()
            .any(|(_, f)| f.abs_diff(burst.hz) < 1800)
        {
            return false;
        }
        self.system_slots.push_back((burst.time, burst.hz));
        true
    }

    /// Return at most one label per accepted burst. A completed message
    /// labels its final fragment instead of overlaying two annotations.
    pub fn push(&mut self, burst: &Burst, page: bool) -> Option<&'static str> {
        let extra = if page {
            // Only ring::decode emits a validated 120-bit system header.
            (burst.bits.len() == 120).then_some("IRA")
        } else if crate::demod::ring_header(burst) {
            Some("IRA")
        } else {
            crate::traffic::classify(burst)
        };
        if let Some(kind) = extra {
            if !self.new_system_slot(burst) {
                return None;
            }
            let detail = match kind {
                "IRA" => {
                    self.stats.ira_frames += 1;
                    "Оповещение сети · заголовок BCH"
                }
                "ISY" => {
                    self.stats.isy_frames += 1;
                    "Синхронизация · LCW и 156 символов"
                }
                "IIP" => {
                    self.stats.iip_frames += 1;
                    "Пакетные данные · LCW и CRC-24"
                }
                _ => return None,
            };
            self.data(burst, kind, detail.into(), ",,,,,,,,".into());
            return Some(kind);
        }
        let (kind, decoded, mark) = if page {
            self.stats.simplex_bursts += 1;
            let msg = self.pager.ingest(burst);
            let mark = if let Some(h) = self.pager.last_header.take() {
                self.data(
                    burst,
                    "IMS",
                    format!(
                        "Блок {}   Группа {}   Кадр {}   Слов данных {}",
                        h.block, h.group, h.frame, h.body_words
                    ),
                    format!(
                        "{},{},{},{},{},,,,",
                        h.block, h.group, h.frame, h.pairs, h.body_words
                    ),
                );
                Some("IMS")
            } else {
                None
            };
            ("MSG", msg, mark)
        } else if burst.bits.len() == 382 {
            if let Some(b) = crate::broadcast::decode(burst) {
                if !self.new_system_slot(burst) {
                    return None;
                }
                self.stats.ibc_frames += 1;
                let counter = b.frame_counter.map(|n| n.to_string()).unwrap_or_default();
                let mut detail = format!("Спутник {}   Луч {}", b.satellite, b.beam);
                if !counter.is_empty() {
                    detail.push_str(&format!("   Счётчик кадров {counter}"));
                }
                self.data(
                    burst,
                    "IBC",
                    detail,
                    format!(",,,,,,{},{},{}", b.satellite, b.beam, counter),
                );
                return Some("IBC");
            }
            let before = self.phone.sbd_bytes;
            let frames = self.phone.frames;
            let sms = self.phone.ingest(burst);
            let n = self.phone.sbd_bytes - before;
            let mark = if n > 0 {
                self.data(
                    burst,
                    "SBD",
                    format!("Сегмент, {n} Б"),
                    format!(",,,,,{n},,,"),
                );
                Some("SBD")
            } else if self.phone.frames > frames {
                if matches!(self.phone.class().0, "CP" | "CP-DATA" | "CP-CONT") {
                    self.stats.sms_signals += 1;
                }
                self.data(
                    burst,
                    "IDA",
                    format!("{}   CRC OK", self.phone.class().1),
                    ",,,,,,,,".into(),
                );
                Some(ida_label(self.phone.class().0))
            } else {
                None
            };
            ("SMS", sms, mark)
        } else {
            return None;
        };
        // Sms and Pager already reject repeats using protocol identifiers.
        // Different senders may deliver the same text on the same carrier.
        let Some(text) = decoded else { return mark };
        if text.trim().is_empty() {
            return mark;
        }
        let e = Entry {
            ms: (burst.time * 1000.).round() as u64,
            hz: burst.hz,
            kind,
            text,
        };
        if page {
            self.stats.pages += 1;
        } else {
            self.stats.sms += 1;
        }
        if self.save {
            if let Err(err) = export(&self.dir, &e) {
                self.save = false;
                self.shared.lock().unwrap().error = Some(format!("Запись сообщений · {err}"));
            }
        }
        let mut inbox = self.shared.lock().unwrap();
        if inbox.entries.len() >= 200 {
            inbox.entries.pop_front();
        }
        inbox.entries.push_back(e);
        Some(kind)
    }
    pub fn publish(&mut self, elapsed: f64) {
        self.stats.ida_candidates = self.phone.headers();
        self.stats.ida_frames = self.phone.frames;
        self.stats.sbd_segments = self.phone.sbd_segments;
        self.stats.sbd_bytes = self.phone.sbd_bytes;
        self.stats.sbd_single = self.phone.sbd_single;
        self.stats.sms_parts = self.phone.parts;
        self.stats.ims_frames = self.pager.frames;
        self.stats.ims_empty = self.pager.empty;
        self.stats.pager_parts = self.pager.parts;
        self.stats.pages_checksum_ok = self.pager.checksum_ok;
        self.stats.pages_opaque = self.pager.opaque;
        self.shared.lock().unwrap().stats = self.stats;
        if elapsed >= self.next_update {
            self.next_update = elapsed + 10.;
            let tmp = self.dir.join("messages-status.tmp");
            if let Ok(bytes) = serde_json::to_vec_pretty(&self.stats) {
                if fs::write(&tmp, bytes).is_ok() {
                    let _ = fs::rename(tmp, self.dir.join("messages-status.json"));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn service_headers_are_not_completed_messages() {
        for (service, label) in [
            ("CC", "IDA · CC"),
            ("RR", "IDA · RR"),
            ("MM", "IDA · MM"),
            ("CP-DATA", "Сигн. SMS"),
            ("CP", "Сигн. SMS"),
            ("CP-CONT", "Часть CP"),
            ("SBD-HEADER", "Заг. SBD"),
            ("SBD-ACCESS", "Доступ SBD"),
            ("CONT", "IDA · CONT"),
            ("", "IDA"),
            ("unknown", "IDA"),
        ] {
            assert_eq!(ida_label(service), label);
        }
    }

    #[test]
    fn escape_csv_content() {
        assert_eq!(csv_value("  =1"), "\"'  =1\"");
        assert_eq!(csv_value("a,\"b\""), "\"a,\"\"b\"\"\"");
    }

    #[test]
    fn data_total_does_not_double_count_sbd_or_empty_ims() {
        let counts = Totals {
            ida_frames: 5,
            sbd_segments: 2,
            ims_frames: 8,
            ims_empty: 7,
            ibc_frames: 3,
            sms: 1,
            pages: 1,
            ..Totals::default()
        };
        assert_eq!(counts.data(), 16);
        assert_eq!(counts.complete(), 2);
    }
}
