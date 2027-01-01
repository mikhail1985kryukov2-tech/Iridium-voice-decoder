use super::{number, utc};

pub(super) fn wind(s: &str) -> Option<String> {
    let (main, unit) = if let Some(v) = s.strip_suffix("KT") {
        (v, "уз")
    } else {
        (s.strip_suffix("MPS")?, "м/с")
    };
    let (dir, speed) = main.split_at_checked(3)?;
    let (mean, gust) = speed
        .split_once('G')
        .map_or((speed, None), |(a, b)| (a, Some(b)));
    let speed = |s: &str| number(s, 2).or_else(|| number(s, 3));
    let mean = speed(mean)?;
    if dir == "000" && mean == 0 && gust.is_none() {
        return Some("Штиль".into());
    }
    let dir = if dir == "VRB" {
        "переменного направления".into()
    } else {
        if !(1..=360).contains(&number(dir, 3)?) {
            return None;
        }
        format!("от {dir}°")
    };
    let mut line = format!("Ветер {dir}, {mean} {unit}");
    if let Some(value) = gust {
        line.push_str(&format!(", порывы до {} {unit}", speed(value)?));
    }
    Some(line)
}

fn temp(s: &str) -> Option<i16> {
    if let Some(v) = s.strip_prefix('M') {
        Some(-(number(v, 2)? as i16))
    } else {
        Some(number(s, 2)? as i16)
    }
}

fn clouds(s: &str) -> Option<String> {
    let (kind, rest) = s.split_at_checked(3)?;
    let name = match kind {
        "FEW" => "отдельные облака (1–2/8)",
        "SCT" => "рассеянная (3–4/8)",
        "BKN" => "значительная (5–7/8)",
        "OVC" => "сплошная (8/8)",
        _ => return None,
    };
    let (feet, ty) = rest.split_at_checked(3)?;
    let suffix = match ty {
        "" => "",
        "CB" => " · кучево-дождевые",
        "TCU" => " · мощные кучевые",
        _ => return None,
    };
    Some(format!(
        "Облачность · {name} · нижняя граница {} футов{suffix}",
        u32::from(number(feet, 3)?) * 100
    ))
}

fn ddhh(s: &str) -> Option<String> {
    let (day, hour) = s.split_at_checked(2)?;
    if !(1..=31).contains(&number(day, 2)?) || number(hour, 2)? > 24 {
        return None;
    }
    Some(format!("{day}-го в {hour}:00"))
}

fn miles(token: &str) -> Option<String> {
    let s = token.strip_suffix("SM")?;
    let (prefix, n) = match s.as_bytes().first()? {
        b'P' => ("более ", &s[1..]),
        b'M' => ("менее ", &s[1..]),
        _ => ("", s),
    };
    if let Some((a, b)) = n.split_once('/') {
        let denom = number(b, 1).or_else(|| number(b, 2))?;
        let num = number(a, 1).or_else(|| number(a, 2))?;
        if num == 0 || num >= denom {
            return None;
        }
    } else {
        number(n, 1).or_else(|| number(n, 2))?;
    }
    Some(format!("{prefix}{n}"))
}

fn phenomena(w: &str) -> Option<String> {
    let (intensity, w) = match w.as_bytes().first()? {
        b'+' => ("сильная", &w[1..]),
        b'-' => ("слабая", &w[1..]),
        _ => ("", w),
    };
    let term = match w {
        "RA" => "дождь",
        "SN" => "снег",
        "RASN" | "SNRA" => "дождь со снегом",
        "DZ" => "морось",
        "FZRA" => "переохлаждённый дождь",
        "FZDZ" => "переохлаждённая морось",
        "SHRA" => "ливневый дождь",
        "SHSN" => "ливневый снег",
        "TSRA" => "гроза с дождём",
        "TS" => "гроза",
        "BR" => "дымка",
        "FG" => "туман",
        "HZ" => "мгла",
        "FU" => "дым",
        "VCTS" => "гроза в окрестностях",
        "VCSH" => "ливни в окрестностях",
        "FZFG" => "переохлаждённый туман",
        "BLSN" => "метель",
        "GR" => "град",
        _ => return None,
    };
    let mut s = format!("Погода · {term}");
    if !intensity.is_empty() {
        s.push_str(&format!(" · интенсивность {intensity}"));
    }
    Some(s)
}

pub(super) fn field(t: &[&str], visibility: &mut bool) -> Option<(usize, String)> {
    let w = t[0];
    if let Some(v) = wind(w) {
        *visibility = true;
        return Some((1, v));
    }
    if w == "QNH" {
        let value = number(t.get(1)?, 4)?;
        return (800..=1100)
            .contains(&value)
            .then(|| (2, format!("Давление QNH · {value} гПа")));
    }
    if let Some(value) = w.strip_prefix('Q').and_then(|v| number(v, 4)) {
        return (800..=1100)
            .contains(&value)
            .then(|| (1, format!("Давление QNH · {value} гПа")));
    }
    if let Some(value) = w.strip_prefix('A').and_then(|v| number(v, 4)) {
        return (2500..=3300).contains(&value).then(|| {
            (
                1,
                format!(
                    "Высотомер · {},{:02} дюйма рт. ст.",
                    value / 100,
                    value % 100
                ),
            )
        });
    }
    if let Some((a, b)) = w.split_once('/') {
        if let (Some(a), Some(b)) = (temp(a), temp(b)) {
            return Some((1, format!("Температура {a} °C · точка росы {b} °C")));
        }
        if let (Some(a), Some(b)) = (ddhh(a), ddhh(b)) {
            return Some((1, format!("Период с {a} до {b} UTC")));
        }
    }
    if let Some(v) = clouds(w).or_else(|| phenomena(w)) {
        *visibility = false;
        return Some((1, v));
    }
    if let Some(x) = w.strip_prefix("FM").filter(|s| s.len() == 6) {
        *visibility = true;
        return Some((1, format!("Новые условия с {}", utc(&format!("{x}Z"))?)));
    }
    if *visibility {
        if let Some(n) = number(w, 4) {
            *visibility = false;
            return Some((
                1,
                match n {
                    9999 => "Видимость 10 км или более".into(),
                    0 => "Видимость менее 50 м".into(),
                    _ => format!("Видимость {n} м"),
                },
            ));
        }
        if let Some(v) = miles(w) {
            *visibility = false;
            return Some((1, format!("Видимость {v} стат. миль")));
        }
        if number(w, 1).is_some() {
            if let Some(frac) = t
                .get(1)
                .filter(|v| v.contains('/') && v.as_bytes()[0].is_ascii_digit())
                .and_then(|v| miles(v))
            {
                *visibility = false;
                return Some((2, format!("Видимость {w} {frac} стат. миль")));
            }
        }
    }
    let literal = match w {
        "CAVOK" => {
            *visibility = false;
            "Видимость от 10 км, без значимой для полётов облачности и явлений погоды"
        }
        "NSC" => "Значимой облачности нет",
        "SKC" => "Ясно",
        "NOSIG" => "Существенных изменений не ожидается",
        "NSW" => "Значимые явления погоды прекращаются",
        "TEMPO" => {
            *visibility = true;
            "Временные изменения"
        }
        "BECMG" => {
            *visibility = true;
            "Переход к условиям"
        }
        "PROB30" => "Вероятность 30 %",
        "PROB40" => "Вероятность 40 %",
        "AUTO" => "Автоматическое наблюдение",
        _ => return None,
    };
    Some((1, literal.into()))
}
