//! Receiver-specific tuning. Selection must not change power, gain, capture
//! duration, saved packet types or opt-in payload exports.
use crate::config::Settings;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tuning {
    pub hz: u64,
    pub rate: u32,
    pub bandwidth: u32,
}
impl Tuning {
    pub fn from_settings(s: &Settings) -> Self {
        Self {
            hz: (s.freq * 1e6).round() as u64,
            rate: s.rate,
            bandwidth: s.bandwidth,
        }
    }
    fn valid(self, s: &Settings) -> bool {
        if !(1_616_000_000..=1_626_500_000).contains(&self.hz) || !s.rates().contains(&self.rate) {
            return false;
        }
        let mut candidate = s.clone();
        candidate.rate = self.rate;
        self.bandwidth == 0 || candidate.widths().any(|w| w == self.bandwidth)
    }
    pub fn favorite(s: &Settings) -> Option<Self> {
        s.favorites
            .get(s.driver)
            .copied()
            .flatten()
            .filter(|v| v.valid(s))
    }
    pub fn width(self, s: &Settings) -> u32 {
        if self.bandwidth != 0 {
            return self.bandwidth;
        }
        let mut next = s.clone();
        next.rate = self.rate;
        next.bandwidth = 0;
        next.width()
    }
    pub fn limits(self, s: &Settings) -> (u64, u64) {
        let half = self.width(s) as u64 / 2;
        (self.hz.saturating_sub(half), self.hz + half)
    }
    pub fn matches(self, s: &Settings) -> bool {
        let now = Self::from_settings(s);
        now.hz == self.hz && now.rate == self.rate && s.width() == self.width(s)
    }
    pub fn apply(self, s: &mut Settings) {
        if !self.valid(s) {
            return;
        }
        s.freq = self.hz as f64 / 1e6;
        s.rate = self.rate;
        s.bandwidth = self.bandwidth;
        s.zoom = 1;
    }
}

#[derive(Clone, Copy)]
pub struct Profile {
    pub label: &'static str,
    pub tuning: Tuning,
    pub data: bool,
    pub note: &'static str,
}

impl Profile {
    pub fn apply(self, s: &mut Settings) {
        self.tuning.apply(s);
        if self.data {
            s.messages = true;
        }
    }
    pub fn matches(self, s: &Settings) -> bool {
        self.tuning.matches(s)
    }
}

const fn p(
    label: &'static str,
    khz: u64,
    rate: u32,
    width: u32,
    data: bool,
    note: &'static str,
) -> Profile {
    Profile {
        label,
        tuning: Tuning {
            hz: khz * 1000,
            rate: rate * 1000,
            bandwidth: width * 1000,
        },
        data,
        note,
    }
}
const MIX: &str = "Обзор верхних каналов и основной полосы. Включает обработку данных.";
const VOICE: &str =
    "Участок с голосовыми кадрами в предыдущих записях. Частоту канала назначает сеть.";
const SBD: &str = "Участок с ранее принятыми блоками ACARS через SBD. Включает обработку данных.";
const IRA: &str = "Верхние каналы IRA, ITL и пейджинга. Включает обработку данных.";
const PAIR: &str = "Узкое окно вокруг 1624,23 и 1624,60 МГц.";
const SECTION: &str = "Часть диапазона. Сохраняет выбранный режим обработки.";
const HACKRF: [Profile; 9] = [
    p("Обзор", 1621800, 12000, 10000, true, MIX),
    p(
        "Весь диапазон",
        1621250,
        12000,
        12000,
        true,
        "Охватывает 1616–1626,5 МГц. Включает обработку данных.",
    ),
    p("Голос · 1624", 1624000, 4000, 3500, false, VOICE),
    p("ACARS · SBD", 1623500, 8000, 3500, true, SBD),
    p("Пейджинг · IRA", 1625500, 4000, 3500, true, IRA),
    p("Узкая полоса", 1624415, 8000, 1750, false, PAIR),
    p("Нижняя часть", 1618500, 8000, 5000, false, SECTION),
    p("Середина", 1621000, 8000, 5000, false, SECTION),
    p("Верхняя часть", 1624000, 8000, 5000, false, SECTION),
];
const RTL: [Profile; 7] = [
    p("Голос · 1624", 1624000, 2400, 2000, false, VOICE),
    p("ACARS · SBD", 1623500, 2400, 2000, true, SBD),
    p("Пейджинг · IRA", 1625500, 2400, 2000, true, IRA),
    p("Узкая полоса", 1624415, 2048, 1500, false, PAIR),
    p("Нижняя часть", 1617000, 2400, 2000, false, SECTION),
    p("Середина", 1621000, 2400, 2000, false, SECTION),
    p("Верхняя часть", 1625000, 2400, 2000, false, SECTION),
];
const AIRSPY: [Profile; 8] = [
    p("Обзор", 1621800, 10000, 0, true, MIX),
    p("Голос · 1624", 1624000, 2500, 2000, false, VOICE),
    p("ACARS · SBD", 1623500, 2500, 2000, true, SBD),
    p("Пейджинг · IRA", 1625500, 2500, 2000, true, IRA),
    p("Узкая полоса", 1624415, 2500, 1500, false, PAIR),
    p("Нижняя часть", 1617000, 2500, 2000, false, SECTION),
    p("Середина", 1621000, 2500, 2000, false, SECTION),
    p("Верхняя часть", 1625000, 2500, 2000, false, SECTION),
];
// Keep a selected 3/6 MS/s Airspy in that rate family. The driver
// checks the actual sample-rate list reported by the radio on open.
const fn airspy_six() -> [Profile; 8] {
    let mut list = AIRSPY;
    let mut i = 0;
    while i < list.len() {
        list[i].tuning.rate = if i == 0 { 6_000_000 } else { 3_000_000 };
        i += 1;
    }
    list[0].tuning.hz = 1_624_000_000;
    list
}
const AIRSPY_SIX: [Profile; 8] = airspy_six();
pub fn list(driver: usize, rate: u32) -> &'static [Profile] {
    match driver {
        1 => &RTL,
        2 if matches!(rate, 3_000_000 | 6_000_000) => &AIRSPY_SIX,
        2 => &AIRSPY,
        _ => &HACKRF,
    }
}
pub fn name(s: &Settings) -> &'static str {
    if Tuning::favorite(s) == Some(Tuning::from_settings(s)) {
        return "Мой профиль";
    }
    list(s.driver, s.rate)
        .iter()
        .find(|p| p.matches(s))
        .map(|p| p.label)
        .unwrap_or("Вручную")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn valid_unique_profiles_for_each_driver() {
        for (driver, rate) in [
            (0, 8_000_000),
            (1, 2_400_000),
            (2, 2_500_000),
            (2, 3_000_000),
        ] {
            let mut s = Settings::default();
            s.select(driver);
            s.rate = rate;
            s.bias = driver == 0;
            s.lna = 16;
            s.vga = 24;
            s.packets = false;
            for (n, p) in list(driver, rate).iter().enumerate() {
                s.zoom = 8;
                s.messages = false;
                assert!(p.tuning.valid(&s));
                p.apply(&mut s);
                assert_eq!(name(&s), p.label);
                assert_eq!(list(driver, rate).len(), list(driver, s.rate).len());
                if rate == 3_000_000 {
                    assert!(matches!(s.rate, 3_000_000 | 6_000_000))
                }
                assert_eq!(
                    (s.driver, s.bias, s.lna, s.vga, s.zoom, s.messages),
                    (driver, driver == 0, 16, 24, 1, p.data)
                );
                assert!(!s.packets && !s.export_sbd && !s.export_network && !s.export_gdb);
                assert!(list(driver, rate)[..n]
                    .iter()
                    .all(|other| !other.tuning.matches(&s)));
                let (lo, hi) = p.tuning.limits(&s);
                if p.label == "Пейджинг · IRA" || p.label == "Весь диапазон" || p.label == "Обзор"
                {
                    assert!(lo <= 1_626_000_000 && hi >= 1_626_500_000)
                }
                if p.label == "Весь диапазон" {
                    assert!(lo <= 1_616_000_000)
                }
            }
        }
    }
    #[test]
    fn favorites_persist_and_validate() {
        let mut s: Settings = serde_json::from_str("{}").unwrap();
        s.freq = 1624.123456;
        s.rate = 8_000_000;
        s.bandwidth = 0;
        let fav = Tuning::from_settings(&s);
        s.favorites[0] = Some(fav);
        let mut other: Settings =
            serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        other.select(1);
        assert!(Tuning::favorite(&other).is_none());
        other.select(0);
        Tuning::favorite(&other).unwrap().apply(&mut other);
        assert_eq!(Tuning::from_settings(&other), fav);
        other.favorites[0] = Some(Tuning { rate: 0, ..fav });
        assert!(Tuning::favorite(&other).is_none());
    }
}
