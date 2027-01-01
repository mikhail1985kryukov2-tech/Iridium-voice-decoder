//! Header evidence and validated service events, ordered by receive time.
//! Unconfirmed observations never increment a decoded packet counter.
use crate::{
    demod::{pulse::Match, Burst},
    markers::Batch,
    messages::{Collector, Shared},
    trace::Trace,
    traffic,
};
use serde_json::{json, Value};
use std::path::Path;

struct Row {
    time: f64,
    hz: u64,
    class: &'static str,
    details: Value,
    delivery: Option<Vec<u8>>,
}

pub struct Log {
    writer: Option<Trace>,
    inbox: Shared,
    rows: Vec<Row>,
}

impl Log {
    pub fn new(dir: &Path, inbox: Shared) -> Self {
        let writer = Trace::new(dir)
            .map_err(|e| {
                inbox.lock().unwrap().error = Some(format!("Запись PCAP · {e}"));
            })
            .ok();
        Self {
            writer,
            inbox,
            rows: Vec::new(),
        }
    }

    pub fn pulse(&mut self, time: f64, hz: u64, evidence: Option<Match>) {
        let (class, details) = if let Some(m) = evidence {
            (
                "GSM · TSC",
                json!({"status":"training_match","tsc":m.tsc,"matched":m.count,
                "min_correlation_pct":m.min_pct,"train_len":5,"period_us":4615.38}),
            )
        } else {
            (
                "Имп. 4,62 мс",
                json!({"status":"timing_only","train_len":5,"period_us":4615.38}),
            )
        };
        self.rows.push(Row {
            time,
            hz,
            class,
            details,
            delivery: None,
        });
    }

    pub fn burst(
        &mut self,
        b: &Burst,
        page: bool,
        verified: Option<&'static str>,
        inbox: &mut Collector,
    ) {
        let ibc_header = verified.is_none() && !page && crate::broadcast::header_only(b);
        let lcw = if page || matches!(verified, Some("IBC" | "IRA")) || ibc_header {
            None
        } else {
            traffic::header(b)
        };
        let (class, status) = match (verified, lcw) {
            (Some(label), _) => (label, "verified"),
            _ if ibc_header => ("Заг. IBC", "header_only"),
            (None, Some(0)) => ("LCW · 0", "header_only"),
            (None, Some(1)) => ("LCW · 1", "header_only"),
            (None, Some(2)) => ("LCW · 2", "header_only"),
            (None, Some(3)) => ("LCW · 3", "header_only"),
            (None, Some(7)) => ("LCW · 7", "header_only"),
            (None, Some(_)) => ("LCW", "header_only"),
            _ if page => ("Синхр. IMS", "sync_only"),
            _ => ("Синхр. DL", "sync_only"),
        };
        let mut details =
            json!({"status":status,"demod_bits":b.bits.len(),"confidence_pct":b.confidence});
        if let Some(ft) = lcw {
            details["lcw_type"] = json!(ft);
        }
        if let Some(info) = inbox.protocol_info.take() {
            details["protocol"] = info;
        }
        if class == "IRA" {
            details["system_bits"] = json!(&b.bits[..120]);
        }
        if class == "ITL" {
            details["system_bits"] = json!(b.bits);
        }
        let mut delivery = None;
        if verified.is_some() && !page && !matches!(class, "IBC" | "IRA" | "Голос" | "IIP" | "ISY")
        {
            if let Some((seq, more, len)) = inbox.fragment() {
                details["ida"] = json!({"service":inbox.service(),"seq":seq,"more":more,"bytes":len,"crc_ok":true});
                if let Some(code) = inbox.rr_type() {
                    details["ida"]["rr_type"] = json!(code);
                }
                if let Some(raw) = inbox.ida_position.take() {
                    details["ida"]["position"] = json!(raw);
                }
                inbox.add_sbd_details(&mut details);
                delivery = inbox.take_delivery();
                if delivery.is_some() {
                    details["delivery"] = json!("SMS-DELIVER");
                }
            }
        }
        self.rows.push(Row {
            time: b.time,
            hz: b.hz,
            class,
            details,
            delivery,
        });
    }

    pub fn publish(&mut self, marks: &mut Batch) {
        self.rows.sort_by(|a, b| a.time.total_cmp(&b.time));
        // A second pass on an overlapping buffer may validate a previously
        // incomplete slot. Keep just its best result, including the SMS PDU.
        let mut keep: Vec<Row> = Vec::with_capacity(self.rows.len());
        for r in self.rows.drain(..) {
            let radio = |x: &Row| !matches!(x.class, "GSM · TSC" | "Имп. 4,62 мс");
            if radio(&r) {
                if let Some(old) = keep
                    .iter_mut()
                    .rev()
                    .take_while(|x| r.time - x.time < 0.00028)
                    .find(|x| radio(x) && r.hz.abs_diff(x.hz) < 1800)
                {
                    if priority(&r) > priority(old) {
                        *old = r;
                    }
                    continue;
                }
            }
            keep.push(r);
        }
        keep.sort_by(|a, b| a.time.total_cmp(&b.time));
        for row in keep {
            marks.push(row.time, row.hz, row.class);
            self.write(|w| {
                w.record(row.time, row.hz, row.class, row.details)?;
                if let Some(cp) = row.delivery {
                    w.sms(row.time, row.hz, &cp)?;
                }
                Ok(())
            });
        }
        self.write(Trace::flush);
    }

    fn write(&mut self, f: impl FnOnce(&mut Trace) -> std::io::Result<()>) {
        if let Some(writer) = self.writer.as_mut() {
            if let Err(e) = f(writer) {
                self.writer = None;
                self.inbox.lock().unwrap().error = Some(format!("Запись PCAP · {e}"));
            }
        }
    }
}

fn priority(r: &Row) -> u8 {
    if r.delivery.is_some() {
        return 4;
    }
    match r.details["status"].as_str() {
        Some("verified") => 3,
        Some("header_only") => 2,
        _ => 1,
    }
}
