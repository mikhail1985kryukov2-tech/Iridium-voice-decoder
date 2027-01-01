use super::{Collector, Entry};
use crate::{
    acars::{self, assembly::State},
    demod::Burst,
};
use serde_json::json;
use std::fmt::Write as _;

fn header_char(c: u8) -> String {
    match c {
        0x15 => "NAK".into(),
        0x06 => "ACK".into(),
        33..=126 => char::from(c).to_string(),
        _ => format!("0x{c:02X}"),
    }
}

#[derive(Clone)]
pub struct Reading {
    pub id: u64,
    pub ms: u64,
    pub hz: u64,
    pub state: State,
    pub text: String,
    pub body: String,
    pub ru: String,
}

impl State {
    pub fn caption(self) -> &'static str {
        match self {
            Self::Single => "Отдельный блок",
            Self::Pending => "Ожидается продолжение",
            Self::Joined => "Собрано",
            Self::Duplicate => "Повтор",
            Self::Gap => "Пропуск в последовательности",
            Self::Conflict => "Конфликт блоков",
            Self::Unlinked => "Не удалось связать",
            Self::Incomplete => "Неполное сообщение",
        }
    }
}

impl Collector {
    pub(super) fn expire_acars(&mut self, now: f64) {
        self.acars.expire(now);
        self.stats.acars_pending = self.acars.pending() as u64;
        let ids = self.acars.retired();
        if ids.is_empty() {
            return;
        }
        self.stats.acars_incomplete += ids.len() as u64;
        let mut inbox = self.shared.lock().unwrap();
        for row in &mut inbox.acars_text {
            if ids.contains(&row.id) {
                row.state = State::Incomplete;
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
        } else if block.text_bytes == 0 {
            text.push_str(" · без текста");
        } else {
            self.stats.acars_text_blocks += 1;
            let ms = (b.time * 1000.).round() as u64;
            let id = self.stats.acars_text_blocks;
            let _ = write!(
                text,
                " · {} · {} Б",
                if block.continued { "ETB" } else { "ETX" },
                block.text_bytes
            );
            let mut row = Reading {
                id,
                ms,
                hz: b.hz,
                state: State::Single,
                text: String::new(),
                body: String::new(),
                ru: String::new(),
            };
            if self.export_sbd {
                let r = self.acars.accept(b.time, id, &block);
                self.expire_acars(b.time);
                match r.state {
                    State::Joined => self.stats.acars_assembled += 1,
                    State::Duplicate => self.stats.acars_duplicates += 1,
                    State::Conflict => self.stats.acars_conflicts += 1,
                    State::Gap => self.stats.acars_gaps += 1,
                    _ => {}
                }
                fields["text"] = json!(block.text);
                fields["reassembly"] = json!({"state":r.state,"id":r.id,"sequence":r.ids});
                row.id = r.id;
                row.state = r.state;
                if r.ids.len() > 1 {
                    let seq = r
                        .ids
                        .chars()
                        .map(|c| c.to_string())
                        .collect::<Vec<_>>()
                        .join(" → ");
                    let _ = write!(text, " · {seq}");
                }
                if r.state != State::Duplicate {
                    row.body = r.text;
                    let content = if r.state == State::Single {
                        acars::assembly::single_payload(&block)
                    } else {
                        &row.body
                    };
                    row.ru = acars::russian::explain(
                        content,
                        block.block_id.is_ascii_alphabetic()
                            && matches!(r.state, State::Joined | State::Single),
                    );
                    if !matches!(r.state, State::Joined | State::Single) {
                        row.ru
                            .insert_str(0, "Разбор фрагмента. Сообщение неполное.\n");
                    }
                    fields["interpretation_ru"] = json!(row.ru);
                    if r.state == State::Joined {
                        fields["assembled_text"] = json!(row.body);
                    }
                    let kind = match r.state {
                        State::Joined => "ACARS-MULTI",
                        _ if block.continued => "ACARS-ETB",
                        State::Gap | State::Conflict => "ACARS-PART",
                        _ => "ACARS",
                    };
                    self.save_message(&Entry {
                        ms,
                        hz: b.hz,
                        kind,
                        text: if r.state == State::Joined {
                            row.body.clone()
                        } else {
                            block.text
                        },
                    });
                }
            } else {
                text.push_str(" · показ текста отключён в «Настройки → Запись → SBD и ACARS»");
            }
            row.text = text.clone();
            if self.export_sbd {
                let _ = write!(text, " · {}", row.state.caption());
                if !row.body.is_empty() {
                    let _ = write!(text, "\n{}\nОригинал\n{}", row.ru, row.body);
                }
            }
            if row.state != State::Duplicate {
                let mut inbox = self.shared.lock().unwrap();
                inbox.acars_text.retain(|prev| prev.id != row.id);
                if inbox.acars_text.len() >= 200 {
                    inbox.acars_text.pop_front();
                }
                inbox.acars_text.push_back(row);
            }
        }
        self.record_event(b, "ACARS", text.clone(), &fields);
        text
    }
}
