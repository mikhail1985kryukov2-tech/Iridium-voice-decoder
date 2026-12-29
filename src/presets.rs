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
// Keep the full set of observed carriers away from both edges. At 8 MHz
// bandwidth the extreme carriers were only 32 and 90 kHz from the edges.
pub const HACKRF_VOICE: Profile = p(
    "Голос",
    1622000,
    10000,
    9000,
    false,
    "Основной режим HackRF. Охватывает и нижнюю часть голосового диапазона.",
);
const VOICE: &str = "Каналы назначает сеть. Для других частот измените центр и полосу вручную.";
const IRA: &str = "Верхние каналы IRA, ITL и пейджинга. Включает обработку данных.";
const MIX: &str = "Обзор голосовых каналов и верхней части диапазона. Включает обработку данных.";
const HACKRF: [Profile; 3] = [
    HACKRF_VOICE,
    p(
        "Голос · 1624",
        1624000,
        4000,
        3500,
        false,
        "Прежний узкий режим с меньшей нагрузкой. Для HackRF рекомендовано от 8 Мвыб/с.",
    ),
    p(
        "Весь диапазон",
        1621250,
        12000,
        12000,
        true,
        "Охватывает 1616–1626,5 МГц. Включает обработку данных.",
    ),
];
const RTL: [Profile; 3] = [
    p("Голос · 1624", 1624000, 2400, 2000, false, VOICE),
    p("Голос · 1622", 1622000, 2400, 2000, false, VOICE),
    p("Пейджинг · IRA", 1625500, 2400, 2000, true, IRA),
];
// Specify each Airspy rate family explicitly. Moving an entry in the menu
// must never change its sample rate or center.
const fn airspy(narrow: u32, wide: u32, center: u64) -> [Profile; 3] {
    [
        p("Голос · 1624", 1624000, narrow, 2000, false, VOICE),
        p("Обзор", center, wide, 0, true, MIX),
        p("Пейджинг · IRA", 1625500, narrow, 2000, true, IRA),
    ]
}
const AIRSPY: [Profile; 3] = airspy(2500, 10000, 1621800);
const AIRSPY_SIX: [Profile; 3] = airspy(3000, 6000, 1624000);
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
            (2, 6_000_000),
            (2, 10_000_000),
        ] {
            let mut s = Settings::default();
            s.select(driver);
            s.rate = rate;
            s.bias = driver == 0;
            s.lna = 16;
            s.vga = 24;
            s.packets = false;
            assert_eq!(list(driver, rate).len(), 3);
            for (n, p) in list(driver, rate).iter().enumerate() {
                s.zoom = 8;
                s.messages = false;
                assert!(p.tuning.valid(&s));
                p.apply(&mut s);
                assert_eq!(name(&s), p.label);
                assert_eq!(list(driver, rate).len(), list(driver, s.rate).len());
                if matches!(rate, 3_000_000 | 6_000_000) {
                    assert!(matches!(s.rate, 3_000_000 | 6_000_000))
                } else if driver == 2 {
                    assert!(matches!(s.rate, 2_500_000 | 10_000_000))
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
                if p.data {
                    assert!(lo <= 1_626_000_000 && hi >= 1_626_500_000)
                }
                if driver == 0 && p.data {
                    assert!(lo <= 1_616_000_000)
                }
            }
        }
    }
    #[test]
    fn default_voice_and_full_band_reach_the_driver() {
        let mut s = Settings::default();
        for pass in 0..2 {
            if pass == 1 {
                s.select(1);
                s.select(0);
            }
            assert_eq!(name(&s), "Голос");
            let hw = s.hardware();
            assert_eq!(
                (hw.freq, hw.rate, hw.bandwidth),
                (1_622_000_000, 10_000_000, 9_000_000)
            );
            assert_eq!(
                Tuning::from_settings(&s).limits(&s),
                (1_617_500_000, 1_626_500_000)
            );
            assert!(!s.messages);
        }
        let full = list(0, s.rate).iter().find(|p| p.data).unwrap();
        full.apply(&mut s);
        assert!(s.messages);
        assert_eq!(
            Tuning::from_settings(&s).limits(&s),
            (1_615_250_000, 1_627_250_000)
        );
    }

    #[test]
    fn voice_keeps_recording_options_and_remembers_legacy_tuning() {
        let mut s: Settings = serde_json::from_str(
            r#"{"freq":1624.0,"rate":4000000,"bandwidth":0,"messages":true,"minutes":90,"bias":true,"doppler":false,"export_sbd":true}"#
        ).unwrap();
        assert_eq!(name(&s), "Голос · 1624");
        let old = Tuning::from_settings(&s);
        s.favorites[0] = Some(old);
        HACKRF_VOICE.apply(&mut s);
        assert!(s.bias && s.messages && !s.doppler && s.export_sbd);
        assert_eq!(s.minutes, 90);
        Tuning::favorite(&s).unwrap().apply(&mut s);
        assert_eq!(Tuning::from_settings(&s), old);
        assert_eq!(name(&s), "Мой профиль");
        let manual: Settings =
            serde_json::from_str(r#"{"freq":1624.415,"rate":8000000,"bandwidth":1750000}"#)
                .unwrap();
        assert_eq!(name(&manual), "Вручную");
        assert_eq!(manual.hardware().freq, 1_624_415_000);
        assert_eq!(manual.width(), 1_750_000);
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
