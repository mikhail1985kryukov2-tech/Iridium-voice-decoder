//! SBD outputs belong to the current session. Payload retention is opt-in.
use super::{append, Collector, Entry};
use crate::{
    demod::Burst,
    sms::sbd::{Event, State},
};
use serde_json::Value;
use std::{fmt::Write as _, fs, io, io::Write as _, path::Path};

fn text_preview(body: &[u8]) -> Option<&str> {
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
                if let Some(s) = text_preview(body) {
                    text.push_str("\nUTF-8 · ");
                    text.extend(s.chars().take(500));
                    if s.chars().count() > 500 {
                        text.push('…');
                    }
                }
            }
            if let Some(block) = crate::acars::decode(body) {
                is_acars = block.parity_errors == 0;
                let summary = self.aircraft(burst, block);
                text.push_str(" · ");
                text.push_str(&summary);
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
