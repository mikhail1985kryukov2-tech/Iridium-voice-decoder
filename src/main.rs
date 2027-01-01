#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod acars;
mod audio_fx;
mod brand;
mod broadcast;
mod checksum;
mod config;
mod demod;
mod diagnostics;
mod engine;
mod gdb;
mod markers;
mod messages;
mod monitor;
mod packet;
mod pager;
mod peaks;
mod ppp;
mod presets;
mod sdr;
mod sms;
mod spectrum;
mod terminal;
mod trace;
mod traffic;
mod ui;
mod voice;
use config::Settings;
use std::path::PathBuf;
fn main() {
    if let Err(message) = launch() {
        let dir = config::root();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("error.log"), &message);
        eprintln!("{message}");
        if std::env::args_os().len() == 1 {
            ui::alert(&message);
        }
        std::process::exit(1)
    }
}
fn launch() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let mut cfg = Settings::load();
    let mode = args.next().unwrap_or_default();
    let mode = mode.to_string_lossy();
    if mode == "--process-wav" {
        let path = PathBuf::from(args.next().ok_or("Укажите WAV")?);
        let profile = match args.next().and_then(|v| v.into_string().ok()).as_deref() {
            Some("speech") => audio_fx::Profile::Speech,
            Some("voice") => audio_fx::Profile::VoiceOnly,
            Some("noise") => audio_fx::Profile::Noise,
            _ => return Err("Выберите профиль speech, noise или voice".into()),
        };
        if !path.is_absolute() || args.next().is_some() {
            return Err("Укажите полный путь к WAV и профиль".into());
        }
        ui::studio::process_file(&path, profile)?;
        return Ok(());
    }
    if matches!(
        &*mode,
        "--capture"
            | "--receive-messages"
            | "--probe"
            | "--decode"
            | "--sbd-replay"
            | "--pcap-replay"
    ) {
        let out = PathBuf::from(args.next().ok_or("Укажите папку результата")?);
        if !out.is_absolute() {
            return Err("Укажите абсолютный путь".into());
        }
        std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
        cfg.output = out.display().to_string();
        let job = (|| -> Result<serde_json::Value, String> {
            let source = match &*mode {
                "--probe" => {
                    let c = cfg.hardware();
                    return Ok(serde_json::json!({"devices":sdr::devices(&c.driver,&c.dll)?}));
                }
                "--decode" => engine::Source::Replay(args.next().ok_or("Укажите файл RDV")?.into()),
                "--sbd-replay" | "--pcap-replay" => {
                    let path = PathBuf::from(args.next().ok_or("Укажите bursts.pcap")?);
                    if !path.is_absolute() {
                        return Err("Укажите полный путь к PCAP".into());
                    }
                    cfg.export_network = false;
                    cfg.export_sbd = false;
                    cfg.export_positions = false;
                    let only_sbd = mode == "--sbd-replay";
                    for opt in args.by_ref() {
                        if opt == "--export-sbd" && !cfg.export_sbd {
                            cfg.export_sbd = true
                        } else if !only_sbd && opt == "--export-positions" && !cfg.export_positions
                        {
                            cfg.export_positions = true
                        } else if !only_sbd && opt == "--export-network" && !cfg.export_network {
                            cfg.export_network = true
                        } else {
                            return Err("Неизвестный параметр повтора PCAP".into());
                        }
                    }
                    engine::Source::Pcap(path, only_sbd)
                }
                _ => {
                    if mode == "--receive-messages" {
                        cfg.messages = true;
                    }
                    let seconds = args
                        .next()
                        .and_then(|v| v.to_string_lossy().parse::<u32>().ok())
                        .filter(|s| (1..=43200).contains(s))
                        .ok_or("Укажите время приёма в секундах")?;
                    if let Some(raw) = args.next() {
                        let center = raw
                            .to_string_lossy()
                            .parse::<u64>()
                            .ok()
                            .filter(|f| (1_616_000_000..=1_626_500_000).contains(f))
                            .ok_or("Укажите частоту Iridium в Гц")?;
                        let rate = args
                            .next()
                            .and_then(|s| s.to_string_lossy().parse().ok())
                            .filter(|r| cfg.rates().contains(r))
                            .ok_or("Недопустимая скорость SDR")?;
                        cfg.freq = center as f64 / 1e6;
                        cfg.rate = rate;
                        let width = args
                            .next()
                            .and_then(|s| s.to_string_lossy().parse::<u32>().ok())
                            .filter(|v| *v == 0 || cfg.widths().any(|w| w == *v))
                            .ok_or("Недопустимая ширина полосы")?;
                        cfg.bandwidth = width;
                        if args.next().is_some() {
                            return Err("Лишний параметр приёма".into());
                        }
                    }
                    engine::Source::Radio(seconds)
                }
            };
            let j = engine::start(cfg, source, None);
            let session = j.task.join().map_err(|_| "Сбой обработки")??;
            Ok(serde_json::json!({"dir":session.dir,"summary":session}))
        })();
        let result = match &job {
            Ok(v) => v.clone(),
            Err(e) => serde_json::json!({"error":e}),
        };
        let path = out.join("iridium-result.json");
        std::fs::write(path, serde_json::to_vec_pretty(&result).unwrap())
            .map_err(|e| e.to_string())?;
        job?;
        return Ok(());
    }
    if matches!(&*mode, "--preview-pcap" | "--preview-map") {
        let path = PathBuf::from(args.next().ok_or("Укажите PNG")?);
        let source = PathBuf::from(args.next().ok_or("Укажите bursts.pcap")?);
        if !path.is_absolute()
            || path
                .extension()
                .is_none_or(|x| !x.eq_ignore_ascii_case("png"))
            || !source.is_absolute()
            || !source.is_file()
            || path.exists()
            || args.next().is_some()
        {
            return Err("Для снимка нужен новый PNG и абсолютный путь к PCAP".into());
        }
        cfg.export_network = false;
        cfg.export_sbd = false;
        cfg.export_positions = false;
        return ui::open(cfg, Some(path), Some((source, mode == "--preview-map")));
    }
    let preview = if mode == "--preview" {
        args.next().map(PathBuf::from)
    } else {
        None
    };
    if !mode.is_empty() && preview.as_ref().is_none_or(|p| !p.is_absolute()) {
        return Err("Неизвестный параметр запуска или отсутствует полный путь для снимка".into());
    }
    ui::open(cfg, preview, None)
}
