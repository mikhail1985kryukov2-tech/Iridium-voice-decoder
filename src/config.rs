use crate::{presets::HACKRF_VOICE, sdr};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
pub const DRIVERS: [&str; 3] = ["hackrf", "rtlsdr", "airspy"];
pub const LABELS: [&str; 3] = ["HackRF One", "RTL-SDR", "Airspy"];
fn envpath(key: &str) -> PathBuf {
    std::env::var_os(key).map(PathBuf::from).unwrap_or_default()
}
pub fn root() -> PathBuf {
    envpath("LOCALAPPDATA").join("IridiumVoiceDecoder")
}
fn settings_path() -> PathBuf {
    root().join("settings-021.json")
}

// Keep rollback profiles intact. When both releases were used, migrate the
// most recently saved profile, including its explicit export choices.
fn read_settings(dir: &Path) -> Option<Vec<u8>> {
    let current = dir.join("settings-021.json");
    if current.exists() {
        return std::fs::read(current).ok();
    }
    let previous = [
        "settings.json",
        "settings-live-bands.json",
        "settings-live-doppler.json",
        "settings-dev.json",
    ];
    let file = previous
        .iter()
        .map(|name| dir.join(name))
        .filter_map(|path| Some((path.metadata().ok()?.modified().ok()?, path)))
        .max_by_key(|(time, _)| *time)?
        .1;
    std::fs::read(file).ok()
}
fn directory() -> PathBuf {
    let places = [
        envpath("ProgramFiles").join("SatDump"),
        envpath("ProgramFiles").join("SatDump/bin"),
    ];
    places
        .iter()
        .find(|p| p.is_absolute() && p.join("hackrf.dll").is_file())
        .cloned()
        .unwrap_or_else(|| places[0].clone())
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// One user tuning per receiver family, independent of gain and power.
    pub favorites: [Option<crate::presets::Tuning>; 3],
    pub driver: usize,
    pub index: u32,
    pub freq: f64,
    pub rate: u32,
    /// Zero selects a suitable width for the chosen sample rate.
    pub bandwidth: u32,
    pub zoom: u32,
    pub lna: u32,
    pub vga: u32,
    pub bias: bool,
    pub drivers: String,
    pub codec: String,
    pub output: String,
    pub minutes: u32,
    pub packets: bool,
    pub messages: bool,
    pub doppler: bool,
    pub export_positions: bool,
    pub export_sbd: bool,
    pub export_network: bool,
    pub export_gdb: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            favorites: [None; 3],
            driver: 0,
            index: 0,
            freq: HACKRF_VOICE.tuning.hz as f64 / 1e6,
            rate: HACKRF_VOICE.tuning.rate,
            bandwidth: HACKRF_VOICE.tuning.bandwidth,
            zoom: 1,
            lna: 32,
            vga: 28,
            bias: false,
            minutes: 60,
            packets: true,
            messages: false,
            doppler: true,
            export_positions: false,
            export_sbd: false,
            export_network: false,
            export_gdb: false,
            drivers: directory().display().to_string(),
            codec: envpath("LOCALAPPDATA")
                .join("OnAir/codecs/onair-codec-iridium.dll")
                .display()
                .to_string(),
            output: envpath("USERPROFILE")
                .join("Documents/Iridium voice decoder")
                .display()
                .to_string(),
        }
    }
}
impl Settings {
    pub fn load() -> Self {
        let mut s: Self = read_settings(&root())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        s.driver = s.driver.min(2);
        s.minutes = s.minutes.clamp(1, 720);
        if !s.rates().contains(&s.rate) {
            s.rate = s.rates()[0];
        }
        s.normalize_width();
        if ![1, 2, 4, 8].contains(&s.zoom) {
            s.zoom = 1;
        }
        if s.driver != 0 {
            s.bias = false;
        }
        s.freq = s.freq.clamp(1616., 1626.5);
        s
    }
    pub fn save(&self) -> Result<(), String> {
        std::fs::create_dir_all(root()).map_err(|e| e.to_string())?;
        let temp = settings_path().with_extension("tmp");
        std::fs::write(
            &temp,
            serde_json::to_vec_pretty(&self).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        std::fs::rename(temp, settings_path()).map_err(|e| e.to_string())
    }
    pub fn rates(&self) -> &'static [u32] {
        match self.driver {
            1 => &[
                2_400_000, 1_024_000, 1_536_000, 1_800_000, 2_048_000, 2_560_000, 2_880_000,
                3_200_000,
            ],
            2 => &[2_500_000, 3_000_000, 6_000_000, 10_000_000],
            _ => &[
                4_000_000, 2_000_000, 2_048_000, 2_500_000, 3_000_000, 5_000_000, 6_000_000,
                8_000_000, 10_000_000, 12_000_000, 16_000_000, 20_000_000,
            ],
        }
    }
    pub fn widths(&self) -> impl Iterator<Item = u32> {
        let choices: &[u32] = if self.driver == 0 {
            &[
                1_750_000, 2_500_000, 3_500_000, 5_000_000, 5_500_000, 6_000_000, 7_000_000,
                8_000_000, 9_000_000, 10_000_000, 12_000_000, 14_000_000, 15_000_000, 20_000_000,
            ]
        } else {
            &[
                250_000, 500_000, 1_000_000, 1_500_000, 2_000_000, 2_500_000, 3_000_000, 4_000_000,
                5_000_000, 6_000_000, 8_000_000,
            ]
        };
        let limit = self.rate;
        choices.iter().copied().filter(move |&w| w <= limit)
    }
    pub fn normalize_width(&mut self) {
        if !self.widths().any(|w| w == self.bandwidth) {
            self.bandwidth = 0;
        }
    }
    pub fn width(&self) -> u32 {
        if self.bandwidth != 0 {
            return self.bandwidth;
        }
        if self.driver == 0 {
            self.widths()
                .filter(|w| *w < self.rate)
                .last()
                .unwrap_or(1_750_000)
        } else {
            self.rate
        }
    }
    pub fn select(&mut self, driver: usize) {
        self.driver = driver;
        self.rate = self.rates()[0];
        self.bandwidth = 0;
        crate::presets::list(driver, self.rate)[0].apply(self);
        self.index = 0;
        self.lna = 32;
        self.vga = 28;
        self.bias = false;
    }
    pub fn hardware(&self) -> sdr::Config {
        let driver = DRIVERS[self.driver];
        let dir = Path::new(self.drivers.trim());
        let mut dll = dir.join(format!("{driver}.dll"));
        let alt = dir.join(format!("lib{driver}.dll"));
        if !dll.is_file() && alt.is_file() {
            dll = alt;
        }
        sdr::Config {
            driver: driver.into(),
            dll,
            index: self.index,
            freq: (self.freq * 1_000_000.).round() as u64,
            rate: self.rate,
            bandwidth: self.width(),
            lna: self.lna,
            vga: self.vga,
            bias: self.bias,
        }
    }
}
pub fn session_path(dir: &Path) -> Result<PathBuf, String> {
    if !dir.is_absolute() {
        return Err("Укажите полный путь к папке записей.".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Папка записей недоступна. {e}"))?;
    let time = timestamp();
    for i in 0..1000 {
        let name = if i == 0 {
            time.clone()
        } else {
            format!("{time}-{i:03}")
        };
        let path = dir.join(name);
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("Не удалось создать папку сеанса.".into())
}
#[cfg(windows)]
fn timestamp() -> String {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(out: *mut u16);
    }
    let mut t = [0u16; 8];
    unsafe { GetLocalTime(t.as_mut_ptr()) };
    format!(
        "{:04}-{:02}-{:02} {:02}-{:02}-{:02}",
        t[0], t[1], t[3], t[4], t[5], t[6]
    )
}
#[cfg(not(windows))]
fn timestamp() -> String {
    format!(
        "{:?}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_migrates_the_last_saved_profile_without_overwriting_it() {
        let dir = std::env::temp_dir().join(format!("ivd-profiles-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        assert!(read_settings(&dir).is_none());
        let stable = dir.join("settings.json");
        let live = dir.join("settings-live-bands.json");
        std::fs::write(&stable, br#"{"messages":false}"#).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&stable)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60))
            .unwrap();
        std::fs::write(&live, br#"{"messages":true,"export_sbd":true}"#).unwrap();
        let cfg: Settings = serde_json::from_slice(&read_settings(&dir).unwrap()).unwrap();
        assert!(cfg.messages && cfg.export_sbd && !cfg.export_network);
        std::fs::write(dir.join("settings-021.json"), b"{}").unwrap();
        assert_eq!(read_settings(&dir).unwrap(), b"{}");
        assert_eq!(std::fs::read(stable).unwrap(), br#"{"messages":false}"#);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn legacy_settings_keep_tuning_and_require_opt_in_for_data() {
        let cfg: Settings = serde_json::from_str(
            r#"{"freq":1621.0,"rate":12000000,"bandwidth":10000000,"packets":true}"#,
        )
        .unwrap();
        assert_eq!(
            (cfg.freq, cfg.rate, cfg.bandwidth),
            (1621., 12_000_000, 10_000_000)
        );
        assert!(cfg.packets);
        assert!(cfg.doppler);
        assert!(!cfg.messages);
        assert!(!cfg.export_positions && !cfg.export_sbd && !cfg.export_network && !cfg.export_gdb);
    }
    #[test]
    fn doppler_opt_out_survives_reload() {
        let cfg: Settings = serde_json::from_str(r#"{"doppler":false}"#).unwrap();
        let round_trip: Settings =
            serde_json::from_slice(&serde_json::to_vec(&cfg).unwrap()).unwrap();
        assert!(!round_trip.doppler);
    }
    #[test]
    fn supported_widths_and_tuning() {
        let mut s = Settings::default();
        assert_eq!(s.width(), 9_000_000);
        s.freq = 1624.415;
        assert_eq!(s.hardware().freq, 1_624_415_000);
        for d in 0..3 {
            s.select(d);
            for &r in s.rates() {
                s.rate = r;
                s.bandwidth = 0;
                assert!((1..=r).contains(&s.width()));
                for w in s.widths() {
                    s.bandwidth = w;
                    assert_eq!(s.hardware().bandwidth, w);
                    assert!(w <= r);
                }
            }
        }
    }
    #[test]
    fn changing_device_or_speed_resets_incompatible_options() {
        let mut s = Settings {
            bias: true,
            bandwidth: 12_000_000,
            ..Settings::default()
        };
        s.normalize_width();
        assert_eq!(s.bandwidth, 0);
        s.select(1);
        assert!(!s.bias);
        assert_eq!(s.width(), 2_000_000);
    }
}
