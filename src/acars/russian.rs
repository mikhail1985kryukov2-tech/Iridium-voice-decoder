//! Offline field interpretations. Never infer a missing clearance or runway.
mod arinc;
mod weather;

fn number(s: &str, n: usize) -> Option<u16> {
    (s.len() == n && s.bytes().all(|c| c.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

fn utc(token: &str) -> Option<String> {
    let s = token.strip_suffix('Z')?;
    if !s.is_ascii() || !matches!(s.len(), 4 | 6) {
        return None;
    }
    let (day, t) = s.split_at(s.len() - 4);
    if number(&t[..2], 2)? > 23 || number(&t[2..], 2)? > 59 {
        return None;
    }
    let prefix = if day.is_empty() {
        String::new()
    } else {
        if !(1..=31).contains(&number(day, 2)?) {
            return None;
        }
        format!("{day}-го числа, ")
    };
    Some(format!("{prefix}{}:{} UTC", &t[..2], &t[2..]))
}

fn station(s: &str) -> Option<String> {
    let code = s.rsplit('/').next()?;
    if code.len() != 4 || !code.bytes().all(|c| c.is_ascii_uppercase()) {
        return None;
    }
    Some(match code {
        "RCTP" => "RCTP · Тайвань-Таоюань, Тайбэй".into(),
        _ => code.into(),
    })
}

fn runway(s: &str) -> Option<String> {
    let (digits, side) = s.strip_prefix("RWY").unwrap_or(s).split_at_checked(2)?;
    if !(1..=36).contains(&number(digits, 2)?) {
        return None;
    }
    let name = match side {
        "L" => "левая",
        "R" => "правая",
        "C" => "центральная",
        "" => return Some(format!("ВПП {digits}")),
        _ => return None,
    };
    Some(format!("ВПП {digits}{side} ({name})"))
}

fn thirds(s: &str, mut convert: impl FnMut(&str) -> Option<String>) -> Option<String> {
    let mut parts = s.split('/');
    let a = convert(parts.next()?)?;
    let b = convert(parts.next()?)?;
    let c = convert(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(if a == b && b == c {
        format!("{a} на всех трёх участках")
    } else {
        format!("{a} / {b} / {c}")
    })
}

fn surface(t: &[&str]) -> Option<(usize, String)> {
    let mut i = usize::from(t.first() == Some(&"RWY"));
    let rwy = runway(t.get(i)?)?;
    i += 1;
    if t.get(i..i + 2)? != ["SFC", "COND"] {
        return None;
    }
    i += 2;
    let codes = *t.get(i)?;
    let grip = thirds(codes, |v| {
        Some(
            match v {
                "6" => "сухо",
                "5" => "хорошее",
                "4" => "между хорошим и средним",
                "3" => "среднее",
                "2" => "между средним и плохим",
                "1" => "плохое",
                "0" => "ниже плохого",
                "NR" => "нет оценки",
                _ => return None,
            }
            .to_owned(),
        )
    })?;
    i += 1;
    let mut line = rwy;
    if t.get(i..i + 2) == Some(&["ISSUED", "AT"]) {
        if let Some(time) = t.get(i + 2).and_then(|v| utc(v)) {
            line.push_str(&format!(" · выпущено в {time}"));
            i += 3;
        }
    }
    line.push_str(&format!("\n  Состояние / торможение ({codes}) — {grip}."));
    if let Some(area) = t.get(i).and_then(|s| {
        thirds(s, |v| {
            Some(
                match v {
                    "100" => "76–100 %",
                    "75" => "51–75 %",
                    "50" => "26–50 %",
                    "25" => "10–25 %",
                    "NR" => "нет данных",
                    _ => return None,
                }
                .into(),
            )
        })
    }) {
        line.push_str(&format!("\n  Доля покрытия — {area}."));
        i += 1;
        if let Some(depth) = t.get(i).and_then(|s| {
            thirds(s, |v| {
                if v == "NR" {
                    Some("не указана".into())
                } else {
                    Some(format!("{} мм", number(v, 2)?))
                }
            })
        }) {
            line.push_str(&format!("\n  Глубина — {depth}."));
            i += 1;
        }
    }
    if let Some(condition) = t.get(i).and_then(|s| {
        thirds(s, |v| {
            Some(
                match v {
                    "WET" => "мокро",
                    "DRY" => "сухо",
                    "SLUSH" => "слякоть",
                    "ICE" => "лёд",
                    "FROST" => "иней",
                    "NR" => "нет данных",
                    _ => return None,
                }
                .into(),
            )
        })
    }) {
        line.push_str(&format!("\n  Поверхность — {condition}."));
        i += 1;
    }
    Some((i, line))
}

pub fn explain(text: &str, uplink: bool) -> String {
    let upper = text.replace('\\', " ").to_ascii_uppercase();
    if let Some(s) = arinc::explain(text, uplink) {
        return s;
    }
    let tokens: Vec<_> = upper
        .split_ascii_whitespace()
        .map(|w| w.trim_matches(['.', ',', ';', ':', '=']))
        .filter(|s| !s.is_empty())
        .take(1400)
        .collect();
    let mut lines = Vec::new();
    let mut i = 0;
    let mut met = false;
    let mut visibility = false;
    while i < tokens.len() && lines.len() < 100 {
        let t = &tokens[i..];
        let w = t[0];
        if w == "ATIS" || w == "D-ATIS" {
            let prev = i.checked_sub(1).map(|p| tokens[p]);
            let (purpose, back) = match prev {
                Some("ARR" | "ARRIVAL") => ("для прилёта", 2),
                Some("DEP" | "DEPARTURE") => ("для вылета", 2),
                _ => ("аэродрома", 1),
            };
            let name = i.checked_sub(back).and_then(|p| station(tokens[p]));
            let mut s = format!("ATIS · информация {purpose}");
            if let Some(name) = name {
                s.push_str(&format!(" · {name}"));
            }
            i += 1;
            if let Some(letter) = tokens
                .get(i)
                .filter(|v| v.len() == 1 && v.as_bytes()[0].is_ascii_uppercase())
            {
                s.push_str(&format!(" · выпуск {letter}"));
                i += 1;
            }
            if let Some(time) = tokens.get(i).and_then(|v| utc(v)) {
                s.push_str(&format!(" · {time}"));
                i += 1;
            }
            lines.push(s);
            met = true;
            continue;
        }
        if matches!(w, "METAR" | "SPECI" | "TAF") {
            let kind = match w {
                "METAR" => "фактическая погода",
                "SPECI" => "специальная метеосводка",
                _ => "прогноз по аэродрому",
            };
            let mut title = format!("{w} · {kind}");
            i += 1;
            if matches!(tokens.get(i), Some(&"AMD" | &"COR")) {
                title.push_str(" · уточнение");
                i += 1;
            }
            if let Some(code) = tokens.get(i).and_then(|v| station(v)) {
                title.push_str(&format!(" · {code}"));
                i += 1;
            }
            if let Some(time) = tokens.get(i).and_then(|v| utc(v)) {
                title.push_str(&format!(" · {time}"));
                i += 1;
            }
            lines.push(title);
            met = true;
            visibility = true;
            continue;
        }
        if !met && t.len() >= 3 && t[1].len() == 7 && weather::wind(t[2]).is_some() {
            if let (Some(st), Some(time)) = (station(w), utc(t[1])) {
                lines.push(format!("Метеосводка · {st} · {time}"));
                met = true;
                visibility = true;
                i += 2;
                continue;
            }
        }
        if let ["EXP" | "EXPECT", kind, "APCH" | "APPROACH", ..] = t {
            if matches!(*kind, "ILS" | "RNAV" | "RNP" | "VOR" | "VISUAL") {
                lines.push(match *kind {
                    "ILS" => {
                        "Ожидается заход на посадку по курсо-глиссадной системе ILS.".to_owned()
                    }
                    "VISUAL" => "Ожидается визуальный заход на посадку.".to_owned(),
                    _ => format!("Ожидается заход на посадку по {kind}."),
                });
                i += 3;
                continue;
            }
        }
        if let Some((count, line)) = surface(t) {
            lines.push(line);
            i += count;
            continue;
        }
        if let [op, "RWY", r, ..] = t {
            if let Some(rwy) = runway(r) {
                if matches!(*op, "LDG" | "ARR" | "DEP" | "TKOF") {
                    let use_for = if matches!(*op, "LDG" | "ARR") {
                        "Посадка"
                    } else {
                        "Взлёт"
                    };
                    lines.push(format!("{use_for} · {rwy}"));
                    i += 3;
                    continue;
                }
            }
        }
        if let Some(label) = match w {
            "ETA" => Some("Расчётное время прибытия"),
            "ETD" => Some("Расчётное время отправления"),
            "ATA" => Some("Фактическое время прибытия"),
            "ATD" => Some("Фактическое время отправления"),
            _ => None,
        } {
            if let Some(time) = t.get(1).and_then(|v| utc(v)) {
                lines.push(format!("{label} · {time}"));
                i += 2;
                continue;
            }
        }
        if met {
            if let Some((n, line)) = weather::field(t, &mut visibility) {
                lines.push(line);
                i += n;
                continue;
            }
        }
        i += 1;
    }
    if lines.is_empty() {
        "Стандартные поля не распознаны. Доступен исходный текст.".into()
    } else {
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests;
