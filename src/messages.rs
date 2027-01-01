//! Local collection of complete, verified open messages. The parsers own
//! reassembly state. TXT and CSV contain complete texts. The separate PCAP
//! writer receives verified SMS segments with their original addresses.
use crate::{demod::Burst, pager::Pager, sms::Sms};
use serde::Serialize;
mod aircraft;
mod ida;
pub use aircraft::Reading;
mod content;
mod network;
mod protocols;
mod sbd;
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
    pub itl_frames: u64,
    pub ira_orbit: u64,
    pub ira_beams: u64,
    pub acars_blocks: u64,
    pub acars_text_blocks: u64,
    pub acars_assembled: u64,
    pub acars_pending: u64,
    pub acars_incomplete: u64,
    pub acars_duplicates: u64,
    pub acars_gaps: u64,
    pub acars_conflicts: u64,
    pub acars_pings: u64,
    pub acars_parity_failed: u64,
    pub ppp_frames: u64,
    pub ppp_replayed: u64,
    pub ppp_lcp: u64,
    pub ppp_ipcp: u64,
    pub ipv4: u64,
    pub gdb_parts: u64,
    pub gdb_complete: u64,
    pub gdb_invalid: u64,
    pub ira_frames: u64,
    pub isy_frames: u64,
    pub iip_frames: u64,
    pub sms_signals: u64,
    pub ida_candidates: u64,
    pub ida_frames: u64,
    pub ida_replayed: u64,
    pub ida_positions: u64,
    pub sbd_ida_lost: u64,
    pub sbd_replayed: u64,
    #[serde(flatten)]
    pub sbd: crate::sms::sbd::Stats,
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
            + self.itl_frames
            + self.ida_frames
            + self.ida_replayed
            + self.ims_frames
            + self.ira_frames
            + self.isy_frames
            + self.iip_frames
            + self.sbd_replayed
            + self.ppp_replayed
    }
    pub fn complete(&self) -> u64 {
        self.sms + self.pages + self.sbd.sbd_complete + self.gdb_complete
    }
}
#[derive(Clone)]
pub struct Entry {
    pub ms: u64,
    pub hz: u64,
    pub kind: &'static str,
    pub text: String,
}
#[derive(Default)]
pub struct Inbox {
    pub export_sbd: bool,
    pub stats: Totals,
    pub entries: VecDeque<Entry>,
    // Keep rare text blocks available after routine traffic fills the main log.
    pub acars_text: VecDeque<Reading>,
    pub error: Option<String>,
    pub data: VecDeque<Entry>,
    pub sbd_events: VecDeque<Entry>,
    pub events: VecDeque<Entry>,
    pub by_protocol: std::collections::BTreeMap<&'static str, VecDeque<Entry>>,
    pub terminals: VecDeque<crate::terminal::Observation>,
    pub map: VecDeque<(u64, crate::demod::ring::Position)>,
}
pub fn protocol_group(kind: &'static str) -> &'static str {
    match kind {
        "ACARS?" => "ACARS",
        "LCP" | "IPCP" | "IPv4" => "PPP",
        "Часть GDB" => "GDB",
        "SMS" | "MSG" => "SBD",
        _ => kind,
    }
}
pub type Shared = Arc<Mutex<Inbox>>;
pub struct Collector {
    phone: Sms,
    acars: crate::acars::assembly::Assembler,
    receiver: crate::sms::sbd::Receiver,
    export_sbd: bool,
    sbd_info: Option<serde_json::Value>,
    sbd_pdu: Option<String>,
    pager: Pager,
    pub protocol_info: Option<serde_json::Value>,
    pub export_positions: bool,
    pub ida_position: Option<crate::terminal::Raw>,
    pub export_network: bool,
    pub export_gdb: bool,
    ppp: crate::ppp::Streams,
    pub epoch_us: u64,
    save_events: bool,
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

    pub fn rr_type(&self) -> Option<u8> {
        self.phone.rr_type()
    }
    pub fn service(&self) -> &'static str {
        self.phone.class().0
    }
    pub fn new(dir: &Path, shared: Shared, export_sbd: bool) -> Self {
        shared.lock().unwrap().export_sbd = export_sbd;
        Self {
            phone: Sms::default(),
            acars: Default::default(),
            receiver: Default::default(),
            export_sbd,
            sbd_info: None,
            sbd_pdu: None,
            pager: Pager::default(),
            protocol_info: None,
            export_positions: false,
            ida_position: None,
            export_network: false,
            export_gdb: false,
            ppp: Default::default(),
            epoch_us: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros() as u64,
            save_events: true,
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
            let entry = Entry {
                ms,
                hz,
                kind,
                text: detail,
            };
            if (kind == "SBD" || kind == "IDA") && self.sbd_info.is_some() {
                if inbox.sbd_events.len() >= 200 {
                    inbox.sbd_events.pop_front();
                }
                inbox.sbd_events.push_back(entry.clone());
            }
            inbox.data.push_back(entry);
        }
        if self.save_data {
            let service = if self.stats.sbd_replayed > 0 && matches!(kind, "SBD" | "IDA") {
                "SBD-REPLAY"
            } else if kind == "IDA" || kind == "SBD" {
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
        self.protocol_info = None;
        self.ida_position = None;
        if page && burst.bits.len() == 888 && crate::demod::itl::has_header(burst.bits.as_bytes()) {
            let info = crate::demod::itl::decode(burst.bits.as_bytes())?;
            if !self.new_system_slot(burst) {
                return None;
            }
            self.timing(burst, info);
            return Some("ITL");
        }
        let extra = if page {
            // Only ring::decode emits a validated 120-bit system header.
            (burst.bits.len() == 120 && crate::demod::ring_header(burst)).then_some("IRA")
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
                    self.position(burst, crate::demod::ring::position(burst.bits.as_bytes())?);
                    return Some(kind);
                }
                "ISY" => {
                    self.stats.isy_frames += 1;
                    "Синхронизация · служебный кадр без текста"
                }
                "IIP" => {
                    let (_, payload) = crate::packet::strict_lcw(burst)?;
                    self.network(burst, &crate::packet::payload_octets(payload));
                    return Some(kind);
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
                        "Блок {}   Группа {}   Кадр {}   Слов данных {}{}",
                        h.block,
                        h.group,
                        h.frame,
                        h.body_words,
                        if h.body_words == 0 {
                            " · без сообщения"
                        } else {
                            ""
                        }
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
            if let Some(event) = self.pager.last_gdb.take() {
                return Some(self.global(burst, event));
            }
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
            let frames = self.phone.frames;
            let sms = self.phone.ingest(burst);
            self.sbd_info = None;
            self.sbd_pdu = None;
            let mark = if self.phone.frames > frames {
                if matches!(self.phone.class().0, "CP" | "CP-DATA" | "CP-CONT") {
                    self.stats.sms_signals += 1;
                }
                let mut detail = format!("{} · CRC OK", self.phone.class().1);
                if let Some((seq, more, len)) = self.phone.fragment() {
                    detail.push_str(&format!(" · seq {seq} · {len} Б"));
                    if more {
                        detail.push_str(" · ожидается продолжение");
                    }
                }
                if let Some(pos) = self.phone.position.take() {
                    self.position_event(burst, pos, "IDA");
                    detail.push_str(" · координаты на карте IDA");
                } else {
                    self.ida_row(burst, detail.clone());
                }
                if let Some(packet) = self.phone.sbd_packet.take() {
                    return Some(self.sbd_packet(burst, &packet));
                }
                self.data(burst, "IDA", detail, ",,,,,,,,".into());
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
        self.save_message(&e);
        self.record_event(
            burst,
            kind,
            e.text.clone(),
            &serde_json::json!({"text":e.text,"complete":true}),
        );
        let mut inbox = self.shared.lock().unwrap();
        if inbox.entries.len() >= 200 {
            inbox.entries.pop_front();
        }
        inbox.entries.push_back(e);
        Some(kind)
    }
    fn save_message(&mut self, entry: &Entry) {
        if self.save {
            if let Err(err) = export(&self.dir, entry) {
                self.save = false;
                self.shared.lock().unwrap().error = Some(format!("Запись сообщений · {err}"));
            }
        }
    }
    pub fn publish(&mut self, elapsed: f64) {
        self.stats.ida_candidates = self.phone.headers();
        self.stats.ida_frames = self.phone.frames;
        self.stats.sbd_ida_lost = self.phone.lost_sbd_fragments(elapsed);
        self.receiver.expire(elapsed);
        self.expire_acars(elapsed);
        self.stats.sbd = self.receiver.stats;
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
            let result = serde_json::to_vec_pretty(&self.stats)
                .map_err(io::Error::other)
                .and_then(|bytes| fs::write(&tmp, bytes))
                .and_then(|()| fs::rename(tmp, self.dir.join("messages-status.json")));
            if let Err(e) = result {
                self.shared.lock().unwrap().error = Some(format!("Запись счётчиков · {e}"));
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
    fn ira_system_header_roundtrip() {
        // Logical system fields from the published FORMAT.md example.
        let bits="001100000011000011110011010001101100110100011100100100100110111111000010001110000110000010111100001001110000110010100100";
        let b = Burst {
            time: 0.2,
            hz: 1_626_270_830,
            confidence: 100,
            bits: bits.into(),
        };
        let base = std::env::temp_dir().join(format!(
            "ivd-ira-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&base).unwrap();
        let mut inbox = Collector::new(&base, Default::default(), false);
        assert_eq!(inbox.push(&b, true), Some("IRA"));
        assert_eq!(inbox.push(&b, true), None);
        let point = inbox.shared.lock().unwrap().map[0].1;
        assert_eq!((point.satellite, point.beam), (16, 37));
        assert!(point.orbit);
        let mut writer = crate::trace::Trace::new(&base).unwrap();
        writer
            .record(
                b.time,
                b.hz,
                "IRA",
                serde_json::json!({"status":"verified","system_bits":bits}),
            )
            .unwrap();
        writer.flush().unwrap();
        drop(writer);
        let stop = std::sync::atomic::AtomicBool::new(false);
        let (count, ms) =
            crate::trace::read_pcap(&base.join("bursts.pcap"), &stop, false, |_, r| {
                assert!(matches!(r,crate::trace::Record::System(s) if s==bits));
            })
            .unwrap();
        assert_eq!((count, ms), (1, 200));
        fs::remove_dir_all(base).unwrap();
    }
    #[test]
    fn data_total_does_not_double_count_sbd_or_empty_ims() {
        let counts = Totals {
            ida_frames: 5,
            sbd: crate::sms::sbd::Stats {
                sbd_segments: 2,
                ..Default::default()
            },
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
