use super::{Collector, Entry};
use crate::{
    demod::Burst,
    terminal::{Observation, Position, RADIUS_KM},
};
use serde_json::json;

impl Collector {
    // Keep high-volume fragment diagnostics out of the general journal.
    pub(super) fn ida_row(&self, b: &Burst, text: String) {
        let mut inbox = self.shared.lock().unwrap();
        let rows = inbox.by_protocol.entry("IDA").or_default();
        if rows.len() >= 200 {
            rows.pop_front();
        }
        rows.push_back(Entry {
            ms: (b.time * 1000.).round() as u64,
            hz: b.hz,
            kind: "IDA",
            text,
        });
    }

    pub fn replay_fragment(&mut self, b: &Burst, text: String) {
        self.stats.ida_replayed += 1;
        self.ida_row(b, text);
    }

    pub fn replay_position(&mut self, b: &Burst, pos: Position, source: &'static str) {
        self.stats.ida_replayed += 1;
        self.position_event(b, pos, source);
    }

    pub(super) fn position_event(&mut self, b: &Burst, pos: Position, source: &'static str) {
        self.stats.ida_positions += 1;
        let mut inbox = self.shared.lock().unwrap();
        if inbox.terminals.len() >= 512 {
            inbox.terminals.pop_front();
        }
        inbox.terminals.push_back(Observation {
            ordinal: self.stats.ida_positions,
            ms: (b.time * 1000.).round() as u64,
            hz: b.hz,
            pos,
            source,
        });
        drop(inbox);
        let text = format!(
            "{} · {} · WGS-84  {:.4}°, {:.4}° · R ≈ {RADIUS_KM} км по шагу XYZ",
            source,
            pos.raw.msg_type.code(),
            pos.lat,
            pos.lon
        );
        let mut fields = json!({"kind":"mt-position","source":source,"msg_type":pos.raw.msg_type});
        if self.export_positions {
            fields["ecef_4km"] = json!([pos.raw.x, pos.raw.y, pos.raw.z]);
            fields["wgs84"] =
                json!({"lat":pos.lat,"lon":pos.lon,"quantization_radius_km":RADIUS_KM});
            if source == "IDA" {
                self.ida_position = Some(pos.raw);
            }
        }
        self.record_event(b, "IDA", text, &fields);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{markers, monitor, trace};
    // Synthetic downlink slots. 0605 in three parts, 7605, invalid CRC,
    // 063A and a competing first fragment. No RF or user data.
    const BITS:[&str;7]=[
"0011000000110000111100110000000000000000000000000010001100000001000000000001001110010001010000000000101010100000000000001110000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001000100100001001100010000000000000001000000000000001000010000",
"0011000000110000111100110000000000000000000000000010001100000001000000100001001000000011000100000000001000100000001000000010000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000011001100000010000100110000001100100001000000000000000000001101111111010000101001010000001011110111100001010001001101010000",
"0011000000110000111100110000000000000000000000000010001100000001000000000011100101110000110101000000100111000100000000011100000010000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001001100010000000100000000000000100011001100100000000000110001",
"0011000000110000111100110000000000000000000000000010001100000001000000110011111001111100010001000000100010010000000000001100100011000011001110111110111001001000101011111000001100001001000011000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000010001100010010001100010000001000100010000000000001000000100001",
"0011000000110000111100110000000000000000000000000010001100000001000000100001001000000011000100000000001000100000001000000010000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000011001100000010000100110000001100100001000000000000000000001101110011100000101001000000000011110111100001010001001101010000",
"0011000000110000111100110000000000000000000000000010001100000001000000011100101010101001000101000000000101001100010000001100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001001000010011001000010000000000000010001100010010001000110001",
"0011000000110000111100110000000000000000000000000010001100000001000000000001001110010001010000000000101010100000000000001110000000100000001000010000001100000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000011001000100000001100000000001000000011000100000000000000100001",
];

    fn slot(i: usize, time: f64) -> Burst {
        Burst {
            time,
            hz: 1_622_000_000 + i as u64 * 24,
            confidence: 100,
            bits: BITS[i].into(),
        }
    }

    #[test]
    fn radio_to_map_and_opt_in_pcap_roundtrip() {
        for export in [false, true] {
            let dir = std::env::temp_dir().join(format!(
                "ivd-ida-{}-{export}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&dir).unwrap();
            let shared = super::super::Shared::default();
            let mut c = Collector::new(&dir, shared.clone(), !export);
            c.export_positions = export;
            let mut log = monitor::Log::new(&dir, shared.clone());
            for (i, t) in [(0, 0.), (1, 0.09), (2, 0.18), (3, 0.27), (5, 0.36)] {
                let b = slot(i, t);
                let label = c.push(&b, false);
                assert!(label.is_some(), "slot {i}");
                log.burst(&b, false, label, &mut c);
                assert!(c.push(&b, false).is_none());
                if i < 2 {
                    assert!(shared.lock().unwrap().terminals.is_empty());
                }
            }
            log.publish(&mut markers::Batch::default());
            drop(log);
            c.publish(f64::INFINITY);
            let inbox = shared.lock().unwrap();
            assert_eq!((inbox.stats.ida_frames, inbox.stats.ida_positions), (5, 2));
            assert_eq!(inbox.stats.sbd.sbd_access, 1);
            assert!(inbox.error.is_none());
            assert_eq!(inbox.stats.complete(), 0);
            assert_eq!(inbox.terminals[0].pos.lon, -45.);
            assert_eq!(inbox.terminals[1].pos.lon, 135.);
            assert!(inbox.by_protocol["IDA"]
                .back()
                .unwrap()
                .text
                .contains("063A"));
            drop(inbox);
            let json = std::fs::read_to_string(dir.join("protocols.jsonl")).unwrap();
            for key in ["wgs84", "ecef_4km", "44.903"] {
                assert_eq!(json.contains(key), export);
            }
            let mut replayed = Vec::new();
            let mut rr_reject = false;
            let (count, _) = trace::read_pcap(
                &dir.join("bursts.pcap"),
                &std::sync::atomic::AtomicBool::new(false),
                false,
                |_, r| {
                    if let trace::Record::Fragment(ref text) = r {
                        rr_reject |= text.contains("063A");
                    }
                    if let trace::Record::Ida(p, _) = r {
                        replayed.push(p.lon);
                    }
                },
            )
            .unwrap();
            assert_eq!(count, 5);
            assert!(rr_reject);
            if export {
                assert_eq!(replayed, [-45., 135.]);
            } else {
                assert!(replayed.is_empty());
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn rejects_broken_chains_and_cross_channel_continuations() {
        for seq in [
            vec![(0, 0.), (2, 0.18)],
            vec![(0, 0.), (4, 0.09), (2, 0.18)],
            vec![(0, 0.), (1, 0.4), (2, 0.49)],
            vec![(0, 0.), (2, 0.09), (1, 0.18)],
            vec![(0, 0.), (6, 0.04), (1, 0.09), (2, 0.18)],
        ] {
            let mut phone = crate::sms::Sms::default();
            for (i, t) in seq {
                phone.ingest(&slot(i, t));
                assert!(phone.position.is_none());
            }
        }
        let mut phone = crate::sms::Sms::default();
        phone.ingest(&slot(0, 0.));
        let mut b = slot(1, 0.09);
        b.hz += 4000;
        phone.ingest(&b);
        phone.ingest(&slot(2, 0.18));
        assert!(phone.position.is_none());
    }
}
