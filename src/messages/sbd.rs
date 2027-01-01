//! SBD outputs belong to the current session. Payload retention is opt-in.
use super::{append, Collector, Entry};
use crate::{
    demod::Burst,
    sms::sbd::{Event, State},
};
use serde_json::Value;
use std::{fmt::Write as _, fs, io, io::Write as _, path::Path};

pub(super) fn text_preview(body: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(body).ok()?;
    if text.trim().is_empty()
        || text.chars().any(|c| {
            (c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
                || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{fffd}')
        })
    {
        return None;
    }
    Some(text)
}

fn save_body(dir: &Path, number: u64, body: &[u8]) -> io::Result<String> {
    let folder = dir.join("sbd");
    fs::create_dir_all(&folder)?;
    let name = format!("sbd/{number:06}.bin");
    let mut f = fs::File::create_new(dir.join(&name))?;
    f.write_all(body)?;
    f.flush()?;
    Ok(name)
}

fn write_event(dir: &Path, ms: u64, hz: u64, e: &Event, file: &str) -> io::Result<()> {
    let state = serde_json::to_value(e.state)?;
    let index = e.index.map(|x| x.to_string()).unwrap_or_default();
    let total = e.total.map(|x| x.to_string()).unwrap_or_default();
    let row = format!(
        "{ms},{hz},{},{index},{total},{},{},{file}\r\n",
        state.as_str().unwrap_or_default(),
        e.segment_bytes,
        e.complete_bytes
    );
    append(
        &dir.join("sbd.csv"),
        "\u{feff}offset_ms,frequency_hz,state,index,total,segment_bytes,complete_bytes,file\r\n",
        &row,
    )
}

impl Collector {
    pub fn replay_packet(&mut self, burst: &Burst, packet: &[u8]) {
        self.stats.sbd_replayed += 1;
        self.sbd_packet(burst, packet);
    }

    pub fn add_sbd_details(&mut self, details: &mut Value) {
        if let Some(info) = self.sbd_info.take() {
            details["sbd"] = info;
            if let Some(hex) = self.sbd_pdu.take() {
                details["sbd_pdu"] = Value::String(hex);
            }
        }
    }

    pub(super) fn sbd_packet(&mut self, burst: &Burst, packet: &[u8]) -> &'static str {
        let hz = burst.hz;
        let ms = (burst.time * 1000.).round() as u64;
        let e = self.receiver.receive(burst.time, hz, packet);
        let mut file = String::new();
        let mut is_acars = false;
        let mut acars_header = None;
        if let Some(body) = &e.body {
            let mut text = format!("{} Б · сегментов {}", body.len(), e.total.unwrap_or(1));
            if self.export_sbd {
                match save_body(&self.dir, self.receiver.stats.sbd_complete, body) {
                    Ok(path) => {
                        text.push_str(" · ");
                        text.push_str(&path);
                        file = path;
                    }
                    Err(err) => {
                        self.shared.lock().unwrap().error = Some(format!("Файл SBD · {err}"))
                    }
                }
            }
            if let Some(block) = crate::acars::decode(body) {
                is_acars = block.parity_errors == 0;
                let summary = self.aircraft(burst, block);
                acars_header = summary.lines().next().map(str::to_owned);
                text.push_str(" · ");
                text.push_str(&summary);
            } else {
                let mut fields =
                    serde_json::json!({"bytes":body.len(),"segments":e.total,"complete":true});
                if self.export_sbd {
                    if !file.is_empty() {
                        fields["file"] = Value::String(file.clone());
                    }
                    if body.starts_with(&[1]) && body.ends_with(&[127]) {
                        text.push_str(" · блок ACARS не подтверждён");
                    } else {
                        self.body_preview(burst, "SBD", body, &mut text, &mut fields);
                    }
                } else {
                    text.push_str(" · экспорт SBD отключён");
                }
                self.record_event(burst, "SBD", text.clone(), &fields);
            }
            let mut inbox = self.shared.lock().unwrap();
            if inbox.entries.len() >= 200 {
                inbox.entries.pop_front();
            }
            inbox.entries.push_back(Entry {
                ms,
                hz,
                kind: if is_acars { "ACARS" } else { "SBD" },
                text,
            });
        }
        if let Err(err) = write_event(&self.dir, ms, hz, &e, &file) {
            self.shared.lock().unwrap().error = Some(format!("Журнал SBD · {err}"));
        }
        let label = if is_acars { "ACARS" } else { e.label() };
        let mut detail = label.to_owned();
        if e.state == State::Complete && e.total == Some(1) {
            detail = format!("Принято {} Б", e.complete_bytes);
        } else if let Some(i) = e.index {
            let total = e
                .total
                .map(|x| x.to_string())
                .unwrap_or_else(|| "?".to_string());
            let _ = write!(detail, " · {i}/{total} · {} Б", e.segment_bytes);
        }
        if e.complete_bytes > 0 && e.total != Some(1) {
            let _ = write!(detail, " · собрано {} Б", e.complete_bytes);
        }
        if let Some(header) = acars_header {
            let _ = write!(detail, " · {header}");
        }
        self.sbd_info = serde_json::to_value(&e).ok();
        self.sbd_pdu = None;
        if self.export_sbd && e.index.is_some() && e.state != State::Invalid {
            let mut hex = String::with_capacity(packet.len() * 2);
            for b in packet {
                let _ = write!(hex, "{b:02X}");
            }
            self.sbd_pdu = Some(hex);
        }
        if matches!(e.state, State::Complete | State::Pending) {
            self.data(burst, "SBD", detail, format!(",,,,,{},,,", e.segment_bytes));
        } else {
            self.data(burst, "IDA", detail, ",,,,,,,,".into());
        }
        label
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::{read_sbd, Trace};
    use std::sync::atomic::AtomicBool;

    // Logical SBD envelope, optional Iridium header and ACARS BCS.
    fn acars_packet(chars: &[u8], bad_parity: bool) -> Vec<u8> {
        let mut body = vec![1, 3, 0, 0, 0, 0, 0, 0, 0];
        body.extend(
            chars
                .iter()
                .map(|&c| c | if c.count_ones() % 2 == 0 { 128 } else { 0 }),
        );
        if bad_parity {
            body[9] ^= 128;
        }
        body.extend(crate::acars::reflected(&body[9..], 0).to_le_bytes());
        body.push(127);
        let mut packet = vec![0x76, 8, 0x26, 0, 1, 1, 0, 0, 0, 16, body.len() as u8, 1];
        packet.extend(body);
        packet
    }

    #[test]
    fn acars_export_and_display_follow_consent_and_validation() {
        let base = std::env::temp_dir().join(format!("ivd-acars-test-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        for enabled in [false, true] {
            let dir = base.join(enabled.to_string());
            fs::create_dir(&dir).unwrap();
            let mut c = Collector::new(&dir, Default::default(), enabled);
            let mut bad = acars_packet(b"2..BAD015H1C\x02BAD-CRC\x03", false);
            bad[22] ^= 1;
            let packets = [
                acars_packet(b"2..TEST15_\x7fM\x03", false),
                acars_packet(b"2..TEST15H1B\x02=TEST,\"A\"\r\nMESSAGE\x03", false),
                acars_packet(b"2..TEST1\x15A9C\x02PARTIAL\x17", false),
                acars_packet(b"2..BAD015H1D\x02BAD-PARITY\x03", true),
                acars_packet(b"2..TEST15H1E\x03", false),
                bad,
            ];
            for (i, p) in packets.iter().enumerate() {
                let b = Burst {
                    time: i as f64,
                    hz: 1_623_000_000,
                    confidence: 99,
                    bits: String::new(),
                };
                c.replay_packet(&b, p);
                if let Some(info) = c.protocol_info.take() {
                    assert!(info.get("address").is_none() && info.get("text").is_none());
                }
            }
            c.publish(f64::INFINITY);
            let t = c.stats;
            assert_eq!(
                (
                    t.acars_blocks,
                    t.acars_text_blocks,
                    t.acars_pings,
                    t.acars_parity_failed
                ),
                (4, 2, 1, 1)
            );
            assert_eq!(t.complete(), 6); // ACARS blocks were already counted as SBD.
            let inbox = c.shared.lock().unwrap();
            assert!(inbox.error.is_none());
            assert_eq!(inbox.acars_text.len(), 2);
            assert!(inbox.events[0].text.contains("без текста"));
            assert!(inbox.events[0].text.contains("блок M · ACK 5"));
            assert!(inbox.acars_text[1].text.contains("ETB"));
            assert_eq!(inbox.acars_text[0].body.contains("MESSAGE"), enabled);
            assert_eq!(inbox.entries[1].text.contains("MESSAGE"), enabled);
            assert_eq!(inbox.sbd_events[0].text.contains("TEST1"), enabled);
            assert!(inbox.events.iter().all(|e| !e.text.contains("BAD-")));
            let log = fs::read_to_string(dir.join("protocols.jsonl")).unwrap();
            let records: Vec<Value> = log
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            assert_eq!(records.len(), 6);
            assert_eq!(records[5]["type"], "SBD");
            assert!(records[5]["fields"].get("hex_preview").is_none());
            assert_eq!(records[3]["type"], "ACARS?");
            for i in [0, 3, 4] {
                assert!(records[i]["fields"].get("text").is_none());
            }
            assert!(!log.contains("BAD-") && !log.contains("BAD01"));
            let txt = dir.join("messages.txt");
            let csv = dir.join("messages.csv");
            if enabled {
                assert_eq!(records[0]["fields"]["address"], "..TEST1");
                assert_eq!(records[1]["fields"]["text"], "=TEST,\"A\"\r\nMESSAGE");
                assert_eq!(records[2]["fields"]["text"], "PARTIAL");
                assert_eq!(records[2]["fields"]["continued"], true);
                let txt = fs::read_to_string(txt).unwrap();
                assert!(txt.contains("MESSAGE") && txt.contains("ACARS-ETB   PARTIAL"));
                assert!(!txt.contains("BAD-") && !txt.contains("_d"));
                let csv = fs::read_to_string(csv).unwrap();
                assert!(csv.contains(",ACARS,\"'=TEST,\"\"A\"\"\r\nMESSAGE\""));
                assert!(csv.contains(",ACARS-ETB,\"PARTIAL\""));
            } else {
                assert!(
                    !log.contains("TEST1") && !log.contains("MESSAGE") && !log.contains("PARTIAL")
                );
                assert!(!txt.exists() && !csv.exists() && !dir.join("sbd").exists());
                assert!(inbox.acars_text[0].text.contains("отключён"));
            }
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn acars_replay_updates_one_reading_and_preserves_every_raw_block() {
        use crate::acars::assembly::State;
        let base = std::env::temp_dir().join(format!("ivd-multipart-test-{}", std::process::id()));
        for enabled in [false, true] {
            let dir = base.join(enabled.to_string());
            fs::create_dir_all(&dir).unwrap();
            let mut c = Collector::new(&dir, Default::default(), enabled);
            let start = acars_packet(b"2..TEST15A9M\x02TEST ARR ATIS C 0900Z EXP I\x17", false);
            let end = acars_packet(b"2..TEST15A9N\x02LS APCH\x03", false);
            let bad = acars_packet(b"2..TEST15A9N\x02FALSE\x03", true);
            let partial = acars_packet(b"2..TEST15A9P\x02NEXT\x17", false);
            for (i, p) in [&start, &start, &bad, &end, &end, &partial]
                .iter()
                .enumerate()
            {
                let b = Burst {
                    time: i as f64,
                    hz: 1_622_000_000 + i as u64 * 41000,
                    confidence: 100,
                    bits: String::new(),
                };
                c.replay_packet(&b, p);
                c.publish(b.time);
                if i == 0 {
                    assert_eq!(c.stats.acars_pending, u64::from(enabled));
                }
            }
            c.publish(f64::INFINITY);
            let inbox = c.shared.lock().unwrap();
            let t = inbox.stats;
            assert_eq!(
                (t.acars_pending, t.acars_parity_failed, t.acars_text_blocks),
                (0, 1, 5)
            );
            let log = fs::read_to_string(dir.join("protocols.jsonl")).unwrap();
            assert!(!log.contains("FALSE"));
            let rows: Vec<Value> = log
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            if enabled {
                assert_eq!(
                    (t.acars_assembled, t.acars_duplicates, t.acars_incomplete),
                    (1, 2, 1)
                );
                assert_eq!(inbox.acars_text.len(), 2);
                let joined = &inbox.acars_text[0];
                assert_eq!(joined.state, State::Joined);
                assert_eq!(joined.body, "TEST ARR ATIS C 0900Z EXP ILS APCH");
                assert!(joined.ru.contains("курсо-глиссадной"));
                assert_eq!(inbox.acars_text[1].state, State::Incomplete);
                assert_eq!(rows[3]["fields"]["text"], "LS APCH");
                assert_eq!(rows[3]["fields"]["assembled_text"], joined.body);
                assert_eq!(rows[3]["fields"]["interpretation_ru"], joined.ru);
                assert_eq!(rows[3]["fields"]["reassembly"]["sequence"], "MN");
                let csv = fs::read_to_string(dir.join("messages.csv")).unwrap();
                assert_eq!(csv.matches("ACARS-MULTI").count(), 1);
                assert!(csv.contains(&joined.body));
            } else {
                assert_eq!(
                    (t.acars_assembled, t.acars_incomplete, t.acars_duplicates),
                    (0, 0, 0)
                );
                assert!(inbox
                    .acars_text
                    .iter()
                    .all(|e| e.body.is_empty() && e.ru.is_empty()));
                for s in [
                    "ATIS",
                    "TEST1",
                    "reassembly",
                    "interpretation_ru",
                    "assembled_text",
                ] {
                    assert!(!log.contains(s));
                }
            }
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn acars_text_survives_log_rotation_and_stays_bounded() {
        let b = Burst {
            time: 0.,
            hz: 1_623_000_000,
            confidence: 99,
            bits: String::new(),
        };
        let mut c = Collector::new(Path::new(""), Default::default(), false);
        c.save_events = false;
        let text = acars_packet(b"2..TEST15H1B\x02TEST\x03", false);
        let ping = acars_packet(b"2..TEST15_\x7fM\x03", false);
        for _ in 0..201 {
            c.aircraft(&b, crate::acars::decode(&text[12..]).unwrap());
        }
        for _ in 0..501 {
            c.aircraft(&b, crate::acars::decode(&ping[12..]).unwrap());
        }
        let inbox = c.shared.lock().unwrap();
        assert_eq!(inbox.acars_text.len(), 200);
        assert_eq!(inbox.events.len(), 500);
        assert!(inbox.events.iter().all(|e| e.text.contains("_d")));
        assert!(inbox.acars_text.iter().all(|e| e.text.contains("H1")));
    }

    #[test]
    fn byte_export_and_replay_are_opt_in() {
        let base = std::env::temp_dir().join(format!(
            "ivd-check-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for enabled in [false, true] {
            let dir = base.join(enabled.to_string());
            fs::create_dir_all(&dir).unwrap();
            let mut c = Collector::new(&dir, Default::default(), enabled);
            let mut t = Trace::new(&dir).unwrap();
            let packets = [
                vec![0x76, 8, 0x26, 0, 1, 2, 0, 0, 0, 16, 2, 1, 255, 1],
                vec![0x76, 9, 16, 1, 2, 2],
            ];
            for (i, p) in packets.iter().enumerate() {
                let b = Burst {
                    time: i as f64 * 0.81,
                    hz: 1_622_000_000,
                    confidence: 99,
                    bits: String::new(),
                };
                let label = c.sbd_packet(&b, p);
                let mut details =
                    serde_json::json!({"status":"verified","ida":{"more":false,"crc_ok":true}});
                c.add_sbd_details(&mut details);
                assert!(details["sbd"].get("body").is_none());
                assert_eq!(details.get("sbd_pdu").is_some(), enabled);
                t.record(b.time, b.hz, label, details).unwrap();
            }
            t.flush().unwrap();
            drop(t);
            c.publish(f64::INFINITY);
            assert_eq!(c.stats.complete(), 1);
            assert_eq!(c.stats.sbd.sbd_multi, 1);
            let mut got = Vec::new();
            let pc = dir.join("bursts.pcap");
            let result = read_sbd(&pc, &AtomicBool::new(false), |_, p| got.push(p.to_vec()));
            let bin = dir.join("sbd/000001.bin");
            if enabled {
                assert_eq!(result.unwrap(), (2, 810));
                assert_eq!(got, packets);
                assert_eq!(fs::read(bin).unwrap(), [255, 1, 2]);
                let mut data = fs::read(&pc).unwrap();
                data.pop();
                fs::write(&pc, data).unwrap();
                assert!(read_sbd(&pc, &AtomicBool::new(false), |_, _| {}).is_err());
            } else {
                assert!(result.is_err() && got.is_empty() && !bin.exists());
            }
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn binary_and_control_characters_have_no_text_preview() {
        assert_eq!(text_preview("Пример".as_bytes()), Some("Пример"));
        for b in [&[0xff, 0xff][..], b"\0", b"\r\n", "a\u{202e}b".as_bytes()] {
            assert_eq!(text_preview(b), None);
        }
    }
}
