//! Bounded previews for complete, opted-in records only.
use super::{Collector, Entry};
use crate::demod::Burst;
use serde_json::{json, Value};
use std::fmt::Write as _;

pub(super) fn hex_preview(bytes: &[u8], text: &mut String, fields: &mut Value) {
    if bytes.is_empty() {
        return;
    }
    let mut hex = String::new();
    for (i, b) in bytes.iter().take(48).enumerate() {
        if i > 0 {
            hex.push(' ');
        }
        let _ = write!(hex, "{b:02X}");
    }
    let _ = write!(text, "\nHEX · {hex}");
    if bytes.len() > 48 {
        text.push_str(" …");
    }
    fields["hex_preview"] = json!(hex);
    fields["preview_truncated"] = json!(bytes.len() > 48);
}

impl Collector {
    pub(super) fn body_preview(
        &mut self,
        b: &Burst,
        kind: &'static str,
        bytes: &[u8],
        text: &mut String,
        fields: &mut Value,
    ) {
        if let Some(s) = super::sbd::text_preview(bytes) {
            text.push_str("\nUTF-8 · ");
            let mut chars = s.chars();
            text.extend(chars.by_ref().take(500));
            if chars.next().is_some() {
                text.push('…');
            }
            fields["text"] = json!(s);
            self.save_message(&Entry {
                ms: (b.time * 1000.).round() as u64,
                hz: b.hz,
                kind,
                text: s.into(),
            });
        } else {
            hex_preview(bytes, text, fields);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gdb::Event;
    use std::fs;

    #[test]
    fn binary_sbd_and_complete_gdb_follow_independent_settings() {
        let root = std::env::temp_dir().join(format!("ivd-content-test-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let b = Burst {
            time: 0.,
            hz: 1_622_000_000,
            confidence: 100,
            bits: String::new(),
        };
        for sbd in [false, true] {
            let dir = root.join(sbd.to_string());
            fs::create_dir(&dir).unwrap();
            let mut c = Collector::new(&dir, Default::default(), sbd);
            c.export_gdb = !sbd;
            c.replay_packet(&b, &[0x76, 8, 0x26, 0, 1, 1, 0, 0, 0, 16, 3, 1, 0, 255, 1]);
            c.replay_packet(&b, &[0x76, 8, 0x26, 0, 1, 1, 0, 0, 0, 16, 3, 1, 65, 66, 67]);
            c.global(
                &b,
                Event::Part {
                    index: 2,
                    total: 3,
                    received: 1,
                    bytes: 38,
                },
            );
            c.global(&b, Event::Complete(b"WEATHER".to_vec()));
            c.global(&b, Event::Complete(vec![0x80, 0x01]));
            let data = fs::read_to_string(dir.join("protocols.jsonl")).unwrap();
            let log = fs::read_to_string(dir.join("messages.txt")).unwrap();
            let inbox = c.shared.lock().unwrap();
            assert_eq!(inbox.by_protocol["SBD"].len(), 2);
            assert_eq!(inbox.by_protocol["GDB"].len(), 3);
            assert!(inbox.by_protocol["GDB"][0].text.contains("2/3"));
            assert_eq!(data.contains("00 FF 01"), sbd);
            assert_eq!(data.contains("80 01"), !sbd);
            assert_eq!(log.contains("ABC"), sbd);
            assert_eq!(log.contains("WEATHER"), !sbd);
            assert_eq!(dir.join("gdb/000001.bin").exists(), !sbd);
            assert_eq!(dir.join("sbd/000001.bin").exists(), sbd);
            assert!(c
                .protocol_info
                .as_ref()
                .unwrap()
                .get("hex_preview")
                .is_none());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
