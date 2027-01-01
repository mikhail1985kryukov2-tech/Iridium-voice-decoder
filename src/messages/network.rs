//! Decode only the LCP, IPCP and IPv4 records validated by the PPP parser.
//! Other protocols, including PPP authentication, remain metadata only.
use super::{content::hex_preview, Collector};
use crate::{demod::Burst, ppp::Frame};
use serde_json::{json, Value};
use std::{fmt::Write as _, net::Ipv4Addr};

fn control_name(code: u8, lcp: bool) -> &'static str {
    match code {
        1 => "Configure-Request",
        2 => "Configure-Ack",
        3 => "Configure-Nak",
        4 => "Configure-Reject",
        5 => "Terminate-Request",
        6 => "Terminate-Ack",
        7 => "Code-Reject",
        8 if lcp => "Protocol-Reject",
        9 if lcp => "Echo-Request",
        10 if lcp => "Echo-Reply",
        11 if lcp => "Discard-Request",
        _ => "Control",
    }
}

fn ip_details(ip: &[u8], transport: &str, text: &mut String, fields: &mut Value, export: bool) {
    // Called after ipv4() checked the IP length, checksum, fragmentation
    // and minimum length of each recognized transport header.
    let data = &ip[usize::from(ip[0] & 15) * 4..];
    fields["ttl"] = json!(ip[8]);
    fields["ip_protocol"] = json!(ip[9]);
    if export {
        let src = Ipv4Addr::new(ip[12], ip[13], ip[14], ip[15]);
        let dst = Ipv4Addr::new(ip[16], ip[17], ip[18], ip[19]);
        fields["src"] = json!(src);
        fields["dst"] = json!(dst);
        if matches!(transport, "TCP" | "UDP") {
            let sport = u16::from_be_bytes([data[0], data[1]]);
            let dport = u16::from_be_bytes([data[2], data[3]]);
            fields["src_port"] = json!(sport);
            fields["dst_port"] = json!(dport);
            let _ = write!(text, " · {src}:{sport} → {dst}:{dport}");
        } else {
            let _ = write!(text, " · {src} → {dst}");
        }
    }
    let payload = match transport {
        "TCP" => {
            let flags = ["FIN", "SYN", "RST", "PSH", "ACK", "URG", "ECE", "CWR"]
                .into_iter()
                .enumerate()
                .filter_map(|(i, f)| (data[13] & (1 << i) != 0).then_some(f))
                .collect::<Vec<_>>();
            fields["tcp_flags"] = json!(flags);
            if !flags.is_empty() {
                let _ = write!(text, " · {}", flags.join(" "));
            }
            &data[usize::from(data[12] >> 4) * 4..]
        }
        "UDP" => &data[8..],
        "ICMP" => {
            fields["icmp_type"] = json!(data[0]);
            fields["icmp_code"] = json!(data[1]);
            let _ = write!(text, " · тип {} · код {}", data[0], data[1]);
            return;
        }
        _ => {
            let _ = write!(text, " · IP-протокол {} · TTL {}", ip[9], ip[8]);
            return;
        }
    };
    fields["payload_bytes"] = json!(payload.len());
    if payload.is_empty() {
        text.push_str(" · без данных");
    } else {
        let _ = write!(text, " · данные {} Б", payload.len());
        if export {
            hex_preview(payload, text, fields);
        } else {
            text.push_str(" · экспорт PPP отключён");
        }
    }
}

impl Collector {
    pub fn replay_ppp(&mut self, b: &Burst, f: Frame, stamp: u64) {
        self.stats.ppp_replayed += 1;
        self.ppp_event(b, f, stamp, true);
    }

    pub(super) fn ppp_event(
        &mut self,
        b: &Burst,
        f: Frame,
        stamp: u64,
        replay: bool,
    ) -> (String, Value) {
        self.stats.ppp_frames += 1;
        match f.kind {
            "IPv4" => self.stats.ipv4 += 1,
            "LCP" => self.stats.ppp_lcp += 1,
            "IPCP" => self.stats.ppp_ipcp += 1,
            _ => {}
        }
        let mut title = f.kind.to_string();
        if let Some(proto) = f.transport {
            let _ = write!(title, " {proto}");
        }
        let _ = write!(
            title,
            " · {} Б · {}",
            f.size,
            if replay { "PCAP без FCS" } else { "FCS OK" }
        );
        let summary = json!({"protocol":f.kind,"protocol_id":f.protocol,"transport":f.transport,
            "bytes":f.size,"fcs_ok":(!replay).then_some(true)});
        let mut fields = summary.clone();
        if replay {
            fields["capture_us"] = json!(stamp);
        }
        if let Some(raw) = f.packet.as_deref() {
            let body = &raw[4..];
            if let Some(transport) = f.transport {
                ip_details(
                    body,
                    transport,
                    &mut title,
                    &mut fields,
                    self.export_network,
                );
            } else {
                let name = control_name(body[0], f.kind == "LCP");
                fields["code"] = json!(body[0]);
                fields["id"] = json!(body[1]);
                fields["operation"] = json!(name);
                let _ = write!(
                    title,
                    " · {name} ({}) · ID {} · служебный пакет",
                    body[0], body[1]
                );
            }
            if self.export_network {
                if let Err(err) = crate::ppp::export(&self.dir, stamp, raw) {
                    self.export_network = false;
                    self.shared.lock().unwrap().error =
                        Some(format!("Запись network.pcap · {err}"));
                }
            }
        } else {
            let _ = write!(
                title,
                " · протокол 0x{:04X} · только метаданные",
                f.protocol
            );
        }
        self.record_event(b, f.kind, title.clone(), &fields);
        (title, summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::atomic::AtomicBool};

    fn tcp(payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![255, 3, 0, 33];
        let mut ip = [
            0x45u8, 0, 0, 0, 0, 0, 0, 0, 64, 6, 0, 0, 192, 0, 2, 1, 192, 0, 2, 2,
        ];
        ip[2..4].copy_from_slice(&((40 + payload.len()) as u16).to_be_bytes());
        let sum: u32 = ip
            .as_chunks::<2>()
            .0
            .iter()
            .map(|w| u32::from(u16::from_be_bytes(*w)))
            .sum();
        let check = !(((sum & 65535) + (sum >> 16)) as u16);
        ip[10..12].copy_from_slice(&check.to_be_bytes());
        frame.extend(ip);
        let mut tcp = [0; 20];
        tcp[..4].copy_from_slice(&[4, 0, 0, 80]);
        tcp[12] = 0x50;
        tcp[13] = 0x10;
        frame.extend(tcp);
        frame.extend(payload);
        frame
    }

    #[test]
    fn network_capture_replays_details_without_claiming_radio_or_fcs() {
        let root = std::env::temp_dir().join(format!("ivd-ppp-test-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let control = vec![255, 3, 0x80, 0x21, 2, 11, 0, 4];
        for (i, p) in [control, tcp(&[]), tcp(&[0xBA; 60])].iter().enumerate() {
            crate::ppp::export(&root, 3_000_000 + i as u64 * 1_000, p).unwrap();
        }
        let file = root.join("network.pcap");
        let stop = AtomicBool::new(false);
        for enabled in [false, true] {
            let dir = root.join(enabled.to_string());
            fs::create_dir(&dir).unwrap();
            let mut c = Collector::new(&dir, Default::default(), false);
            c.export_network = enabled;
            let result = crate::trace::read_pcap(&file, &stop, false, |b, record| {
                let crate::trace::Record::Ppp(frame, stamp) = record else {
                    panic!()
                };
                assert_eq!(b.hz, 0);
                c.replay_ppp(b, frame, stamp);
            })
            .unwrap();
            assert_eq!(result, (3, 2));
            assert_eq!(
                (
                    c.stats.ipv4,
                    c.stats.ppp_ipcp,
                    c.stats.ppp_replayed,
                    c.stats.data()
                ),
                (2, 1, 3, 3)
            );
            let data = fs::read_to_string(dir.join("protocols.jsonl")).unwrap();
            let rows: Vec<Value> = data
                .lines()
                .map(|s| serde_json::from_str(s).unwrap())
                .collect();
            assert!(rows
                .iter()
                .all(|r| r["frequency_hz"].is_null() && r["fields"]["fcs_ok"].is_null()));
            assert_eq!(rows[0]["fields"]["operation"], "Configure-Ack");
            assert_eq!(rows[1]["fields"]["payload_bytes"], 0);
            assert!(rows[1]["fields"].get("hex_preview").is_none());
            let f = &rows[2]["fields"];
            assert_eq!(f["tcp_flags"], json!(["ACK"]));
            assert_eq!(f["payload_bytes"], 60);
            assert_eq!(dir.join("network.pcap").exists(), enabled);
            assert_eq!(data.contains("192.0.2.1"), enabled);
            if enabled {
                assert_eq!(f["dst_port"], 80);
                assert_eq!(
                    f["hex_preview"]
                        .as_str()
                        .unwrap()
                        .split_whitespace()
                        .count(),
                    48
                );
                assert_eq!(f["preview_truncated"], true);
                assert_eq!(
                    fs::read(&file).unwrap(),
                    fs::read(dir.join("network.pcap")).unwrap()
                );
            } else {
                for key in ["src", "dst", "src_port", "dst_port", "hex_preview"] {
                    assert!(f.get(key).is_none());
                }
            }
        }
        assert!(crate::trace::read_pcap(&file, &stop, true, |_, _| panic!()).is_err());
        let mut data = fs::read(&file).unwrap();
        data.pop();
        fs::write(&file, data).unwrap();
        assert!(crate::trace::read_pcap(&file, &stop, false, |_, _| {}).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn malformed_ip_and_authentication_are_excluded() {
        let mut pkt = tcp(&[]);
        pkt[15] ^= 1;
        assert!(crate::ppp::from_capture(&pkt).is_none());
        assert!(crate::ppp::from_capture(&[255, 3, 0xc0, 0x23, 1, 1, 0, 4]).is_none());
        assert!(crate::ppp::from_capture(&[255, 3, 0xc0, 0x21, 1, 1, 0, 5]).is_none());
    }
}
