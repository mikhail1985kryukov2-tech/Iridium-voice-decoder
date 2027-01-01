use super::{append, Collector, Entry};
use crate::{
    demod::{itl::Frame, ring::Position, Burst},
    gdb::Event,
};
use serde_json::{json, Value};
use std::fmt::Write as _;

fn header_char(c: u8) -> String {
    match c {
        0x15 => "NAK".into(),
        0x06 => "ACK".into(),
        33..=126 => char::from(c).to_string(),
        _ => format!("0x{c:02X}"),
    }
}

impl Collector {
    fn event(&mut self, b: &Burst, kind: &'static str, text: String, info: Value) {
        self.record_event(b, kind, text, &info);
        self.protocol_info = Some(info);
    }

    pub(super) fn record_event(
        &mut self,
        b: &Burst,
        kind: &'static str,
        text: String,
        info: &Value,
    ) {
        let ms = (b.time * 1000.).round() as u64;
        let mut inbox = self.shared.lock().unwrap();
        if inbox.events.len() >= 500 {
            inbox.events.pop_front();
        }
        let entry = Entry {
            ms,
            hz: b.hz,
            kind,
            text,
        };
        let recent = inbox
            .by_protocol
            .entry(super::protocol_group(kind))
            .or_default();
        if recent.len() >= 200 {
            recent.pop_front();
        }
        recent.push_back(entry.clone());
        inbox.events.push_back(entry);
        drop(inbox);
        if self.save_events {
            let record = json!({"offset_us":(b.time*1e6).round() as u64,"frequency_hz":(b.hz != 0).then_some(b.hz),"type":kind,"fields":info});
            if let Err(e) = append(
                &self.dir.join("protocols.jsonl"),
                "",
                &format!("{record}\n"),
            ) {
                self.save_events = false;
                self.shared.lock().unwrap().error = Some(format!("Журнал протоколов · {e}"));
            }
        }
    }

    pub(super) fn aircraft(&mut self, b: &Burst, block: crate::acars::Block) -> String {
        let mut fields = json!(block);
        // PCAP already carries the opt-in raw PDU. Keep protocol metadata
        // small and avoid copying the decoded payload back into the trace.
        self.protocol_info = Some(fields.clone());
        if block.parity_errors != 0 {
            self.stats.acars_parity_failed += 1;
            let text = format!(
                "ACARS? {} · CRC OK · ошибок чётности {} · {}",
                block.label,
                block.parity_errors,
                if block.ping {
                    "служебный блок без текста"
                } else {
                    "содержимое не подтверждено"
                }
            );
            self.record_event(b, "ACARS?", text.clone(), &fields);
            return text;
        }
        self.stats.acars_blocks += 1;
        self.stats.acars_pings += u64::from(block.ping);
        let mut text = format!("ACARS {}", block.label);
        let address = block.address.trim_matches(['.', ' ']);
        if self.export_sbd && !address.is_empty() {
            fields["address"] = json!(block.address);
            let _ = write!(text, " · борт {address}");
        }
        let _ = write!(
            text,
            " · блок {} · ACK {} · режим {}",
            header_char(block.block_id),
            header_char(block.ack),
            block.mode
        );
        if block.ping {
            text.push_str(" · служебное подтверждение без текста");
        } else {
            if block.continued {
                text.push_str(" · фрагмент ETB, ожидается продолжение");
            }
            if block.text_bytes == 0 {
                text.push_str(" · без текста");
            } else {
                self.stats.acars_text_blocks += 1;
                let _ = write!(text, " · текст {} Б", block.text_bytes);
                let ms = (b.time * 1000.).round() as u64;
                if self.export_sbd {
                    fields["text"] = json!(block.text);
                    text.push('\n');
                    text.push_str(&block.text);
                    self.save_message(&Entry {
                        ms,
                        hz: b.hz,
                        kind: if block.continued {
                            "ACARS-ETB"
                        } else {
                            "ACARS"
                        },
                        text: block.text,
                    });
                } else {
                    text.push_str(" · показ текста отключён в «Настройки → Запись → SBD и ACARS»");
                }
                let mut inbox = self.shared.lock().unwrap();
                if inbox.acars_text.len() >= 200 {
                    inbox.acars_text.pop_front();
                }
                inbox.acars_text.push_back(Entry {
                    ms,
                    hz: b.hz,
                    kind: "ACARS",
                    text: text.clone(),
                });
            }
        }
        self.record_event(b, "ACARS", text.clone(), &fields);
        text
    }
    pub(super) fn position(&mut self, b: &Burst, pos: Position) {
        self.stats.ira_frames += 1;
        if pos.orbit {
            self.stats.ira_orbit += 1
        } else {
            self.stats.ira_beams += 1
        }
        let mut inbox = self.shared.lock().unwrap();
        if inbox.map.len() >= 4096 {
            inbox.map.pop_front();
        }
        inbox.map.push_back(((b.time * 1000.).round() as u64, pos));
        drop(inbox);
        let mut s = format!(
            "Спутник {} · луч {} · {} · {:.3}°, {:.3}°",
            pos.satellite,
            pos.beam,
            if pos.orbit {
                "подспутниковая точка"
            } else {
                "центр луча"
            },
            pos.lat,
            pos.lon
        );
        if pos.orbit {
            s.push_str(&format!(" · {:.0} км", pos.altitude_km))
        }
        self.event(b, "IRA", s.clone(), json!(pos));
        self.data(
            b,
            "IRA",
            s,
            format!(",,,,,,{},{},", pos.satellite, pos.beam),
        );
    }
    pub(super) fn timing(&mut self, b: &Burst, f: Frame) {
        self.stats.itl_frames += 1;
        let text = format!(
            "V{} · P{} {} {} · {:07b} {:07b} {:07b} · ошибок PRS {}",
            f.version, f.plane, f.slot, f.kind, f.words[0], f.words[1], f.words[2], f.errors
        );
        self.event(b, "ITL", text.clone(), json!(f));
        self.data(b, "ITL", text, ",,,,,,,,".into());
    }
    pub fn network(&mut self, b: &Burst, raw: &[u8; 39]) {
        if !crate::traffic::valid_iip(raw) {
            return;
        }
        self.stats.iip_frames += 1;
        let mut info = json!({"type":raw[0],"seq":raw[1],"ack":raw[2],"crc24_ok":true});
        let mut text = format!("Тип {} · seq {} · ack {} · CRC-24", raw[0], raw[1], raw[2]);
        let mut summary = Vec::new();
        for f in self.ppp.accept(b.time, b.hz, raw) {
            let stamp = self.epoch_us + (b.time * 1e6).round() as u64;
            let (title, details) = self.ppp_event(b, f, stamp, false);
            text.push_str(" · ");
            text.push_str(title.lines().next().unwrap_or_default());
            summary.push(details);
        }
        if !summary.is_empty() {
            info["ppp"] = json!(summary);
        }
        self.protocol_info = Some(info);
        self.data(b, "IIP", text, ",,,,,,,,".into());
    }

    pub(super) fn global(&mut self, b: &Burst, e: Event) -> &'static str {
        match e {
            Event::Part {
                index,
                total,
                received,
                bytes,
            } => {
                self.stats.gdb_parts += 1;
                self.event(b,"Часть GDB",format!("Часть {index}/{total} · {bytes} Б · получено {received} из {total} · CRC-16 OK"),
                    json!({"crc16_ok":true,"complete":false,"index":index,"total":total,"received":received,"bytes":bytes}));
                "Часть GDB"
            }
            Event::Repeat => "IMS",
            Event::Invalid => {
                self.stats.gdb_invalid += 1;
                "IMS"
            }
            Event::Complete(bytes) => {
                self.stats.gdb_parts += 1;
                self.stats.gdb_complete += 1;
                let mut text = format!("Собрано {} Б · CRC-16 OK", bytes.len());
                let mut fields = json!({"bytes":bytes.len(),"crc16_ok":true,"complete":true});
                self.protocol_info = Some(fields.clone());
                if self.export_gdb {
                    use std::io::Write;
                    let filename = format!("gdb/{:06}.bin", self.stats.gdb_complete);
                    let write = std::fs::create_dir_all(self.dir.join("gdb"))
                        .and_then(|_| std::fs::File::create_new(self.dir.join(&filename)))
                        .and_then(|mut file| file.write_all(&bytes));
                    match write {
                        Ok(()) => {
                            text.push_str(&format!(" · {filename}"));
                            fields["file"] = json!(filename);
                        }
                        Err(err) => {
                            self.export_gdb = false;
                            self.shared.lock().unwrap().error = Some(format!("Файл GDB · {err}"))
                        }
                    }
                    self.body_preview(b, "GDB", &bytes, &mut text, &mut fields);
                } else {
                    text.push_str(" · экспорт GDB отключён");
                }
                let mut inbox = self.shared.lock().unwrap();
                if inbox.entries.len() >= 200 {
                    inbox.entries.pop_front();
                }
                inbox.entries.push_back(Entry {
                    ms: (b.time * 1000.).round() as u64,
                    hz: b.hz,
                    kind: "GDB",
                    text: text.clone(),
                });
                drop(inbox);
                self.record_event(b, "GDB", text, &fields);
                "GDB"
            }
        }
    }
}
