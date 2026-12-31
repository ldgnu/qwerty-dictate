//! qwerty-dictate CLI.

mod audio;
mod bt;
mod capture;
mod config;
mod dictate;
mod events;
mod json;
mod live;
mod models;
mod notify;
mod paste;
mod ptt;
mod state;

use config::Paths;
use std::path::PathBuf;

const HELP: &str = "\
qwerty-dictate — dictado offline con TinyASR (Wayland) y cambio automático HFP/A2DP

USO:
  qwerty-dictate [--config <archivo>] <comando> [opciones]

COMANDOS:
  start                 Inicia una sesión de dictado en segundo plano
  stop                  Finaliza la sesión, pega el texto final y restaura el audio BT
  toggle                start si no hay sesión activa; stop si la hay
  ptt                   Push-to-talk: inicia sesión y espera soltar Super+Space
                        (o Meta); si ya hay sesión activa sale 0 sin hacer nada
  cancel                Cancela la sesión, descarta el texto y restaura el audio BT
  status [--json]       Muestra estado (pid, modelo, fuente, card/perfil BT, idioma)
  transcribe <wav> [--paste]
                        Transcribe un WAV 16 kHz mono (PCM 16-bit o float32) y
                        imprime el texto; --paste lo inserta además
  model status          Verifica los modelos en ~/.local/share/qwerty-dictate/models
  model download [--force]
                        Descarga y descomprime los modelos (HuggingFace / GitHub)
  help                  Muestra esta ayuda
  version               Muestra la versión

OPCIONES GLOBALES:
  --config <archivo>    Config JSON (default ~/.config/qwerty-dictate/config.json)
  -h, --help            Ayuda
  -V, --version         Versión

ARCHIVOS:
  config:   ~/.config/qwerty-dictate/config.json
  estado:   ~/.local/state/qwerty-dictate/ (session.json, partial.txt, lock)
  modelos:  ~/.local/share/qwerty-dictate/models/
";

#[derive(Debug, PartialEq, Eq)]
pub enum Cli {
    Help,
    Version,
    Start,
    Stop,
    Toggle,
    Ptt,
    Cancel,
    Status { json: bool },
    Transcribe { wav: String, paste: bool },
    ModelStatus,
    ModelDownload { force: bool },
    Worker,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Parsed {
    pub cli: Cli,
    pub config: Option<PathBuf>,
}

pub fn parse_cli(args: &[String]) -> Result<Parsed, String> {
    let mut config: Option<PathBuf> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--config" {
            let Some(v) = args.get(i + 1) else {
                return Err("--config requires a path".to_string());
            };
            config = Some(PathBuf::from(v));
            i += 2;
            continue;
        }
        if let Some(v) = a.strip_prefix("--config=") {
            if v.is_empty() {
                return Err("--config requires a path".to_string());
            }
            config = Some(PathBuf::from(v));
            i += 1;
            continue;
        }
        rest.push(a.clone());
        i += 1;
    }
    if rest.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(Parsed {
            cli: Cli::Help,
            config,
        });
    }
    if rest.iter().any(|a| a == "-V" || a == "--version") {
        return Ok(Parsed {
            cli: Cli::Version,
            config,
        });
    }
    if rest.is_empty() {
        return Ok(Parsed {
            cli: Cli::Help,
            config,
        });
    }
    let cmd = rest[0].as_str();
    let tail = &rest[1..];
    let cli = match cmd {
        "help" => Cli::Help,
        "version" => Cli::Version,
        "start" => no_extra(tail, cmd)?,
        "stop" => no_extra(tail, cmd)?,
        "toggle" => no_extra(tail, cmd)?,
        "ptt" => no_extra(tail, cmd)?,
        "cancel" => no_extra(tail, cmd)?,
        "status" => {
            let mut json = false;
            for a in tail {
                match a.as_str() {
                    "--json" => json = true,
                    other => return Err(format!("status: unknown argument {other:?}")),
                }
            }
            Cli::Status { json }
        }
        "transcribe" => {
            let mut wav: Option<String> = None;
            let mut paste = false;
            for a in tail {
                match a.as_str() {
                    "--paste" => paste = true,
                    other if other.starts_with('-') => {
                        return Err(format!("transcribe: unknown option {other:?}"));
                    }
                    other => {
                        if wav.is_some() {
                            return Err("transcribe: expected exactly one WAV file".to_string());
                        }
                        wav = Some(other.to_string());
                    }
                }
            }
            let wav = wav.ok_or("transcribe: missing WAV file")?;
            Cli::Transcribe { wav, paste }
        }
        "model" => match tail.first().map(|s| s.as_str()) {
            Some("status") => {
                if tail.len() > 1 {
                    return Err("model status: unexpected arguments".to_string());
                }
                Cli::ModelStatus
            }
            Some("download") => {
                let mut force = false;
                for a in &tail[1..] {
                    match a.as_str() {
                        "--force" => force = true,
                        other => return Err(format!("model download: unknown option {other:?}")),
                    }
                }
                Cli::ModelDownload { force }
            }
            Some(other) => return Err(format!("model: unknown subcommand {other:?}")),
            None => return Err("model: expected `status` or `download`".to_string()),
        },
        "__worker" => {
            if !tail.is_empty() {
                return Err("__worker: unexpected arguments".to_string());
            }
            Cli::Worker
        }
        other => return Err(format!("unknown command {other:?}")),
    };
    Ok(Parsed { cli, config })
}

fn no_extra(tail: &[String], cmd: &str) -> Result<Cli, String> {
    if !tail.is_empty() {
        return Err(format!("{cmd}: unexpected arguments"));
    }
    Ok(match cmd {
        "start" => Cli::Start,
        "stop" => Cli::Stop,
        "toggle" => Cli::Toggle,
        "ptt" => Cli::Ptt,
        "cancel" => Cli::Cancel,
        _ => unreachable!(),
    })
}

fn main() {
    let code = run();
    std::process::exit(code);
}

fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let parsed = match parse_cli(&args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("qwerty-dictate: {e}");
            eprintln!("Probá `qwerty-dictate --help`.");
            return 2;
        }
    };
    let mut paths = Paths::from_env();
    if let Some(cfg) = parsed.config {
        paths = paths.with_config_file(cfg);
    }
    match parsed.cli {
        Cli::Help => {
            print!("{HELP}");
            0
        }
        Cli::Version => {
            println!("qwerty-dictate {}", dictate::VERSION);
            0
        }
        Cli::Worker => match dictate::cmd_worker(&paths) {
            Ok(()) => 0,
            Err(_) => 1,
        },
        Cli::Start => report(dictate::cmd_start(&paths)),
        Cli::Stop => report(dictate::cmd_stop(&paths, false)),
        Cli::Cancel => report(dictate::cmd_stop(&paths, true)),
        Cli::Toggle => report(dictate::cmd_toggle(&paths)),
        Cli::Ptt => report(dictate::cmd_ptt(&paths)),
        Cli::Status { json } => report(dictate::cmd_status(&paths, json)),
        Cli::Transcribe { wav, paste } => report(dictate::cmd_transcribe(
            &paths,
            PathBuf::from(&wav).as_path(),
            paste,
        )),
        Cli::ModelStatus => match dictate::cmd_model_status(&paths) {
            Ok(true) => 0,
            Ok(false) => {
                eprintln!("qwerty-dictate: faltan modelos; corré `qwerty-dictate model download`");
                1
            }
            Err(e) => {
                eprintln!("qwerty-dictate: {e}");
                1
            }
        },
        Cli::ModelDownload { force } => match dictate::cmd_model_download(&paths, force) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("qwerty-dictate: {e}");
                1
            }
        },
    }
}

fn report(res: Result<String, String>) -> i32 {
    match res {
        Ok(s) => {
            if !s.is_empty() {
                println!("{s}");
            }
            0
        }
        Err(e) => {
            eprintln!("qwerty-dictate: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Parsed, String> {
        let v: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        parse_cli(&v)
    }

    #[test]
    fn parses_basic_commands() {
        assert_eq!(parse(&["start"]).unwrap().cli, Cli::Start);
        assert_eq!(parse(&["stop"]).unwrap().cli, Cli::Stop);
        assert_eq!(parse(&["toggle"]).unwrap().cli, Cli::Toggle);
        assert_eq!(parse(&["ptt"]).unwrap().cli, Cli::Ptt);
        assert_eq!(parse(&["cancel"]).unwrap().cli, Cli::Cancel);
        assert_eq!(parse(&["__worker"]).unwrap().cli, Cli::Worker);
        assert_eq!(parse(&["--help"]).unwrap().cli, Cli::Help);
        assert_eq!(parse(&["-h"]).unwrap().cli, Cli::Help);
        assert_eq!(parse(&["--version"]).unwrap().cli, Cli::Version);
        assert_eq!(parse(&["help"]).unwrap().cli, Cli::Help);
    }

    #[test]
    fn parses_options_and_config() {
        assert_eq!(
            parse(&["status", "--json"]).unwrap().cli,
            Cli::Status { json: true }
        );
        assert_eq!(parse(&["status"]).unwrap().cli, Cli::Status { json: false });
        assert_eq!(
            parse(&["transcribe", "/tmp/a.wav"]).unwrap().cli,
            Cli::Transcribe {
                wav: "/tmp/a.wav".into(),
                paste: false
            }
        );
        assert_eq!(
            parse(&["transcribe", "--paste", "/tmp/a.wav"]).unwrap().cli,
            Cli::Transcribe {
                wav: "/tmp/a.wav".into(),
                paste: true
            }
        );
        assert_eq!(parse(&["model", "status"]).unwrap().cli, Cli::ModelStatus);
        assert_eq!(
            parse(&["model", "download", "--force"]).unwrap().cli,
            Cli::ModelDownload { force: true }
        );
        let parsed = parse(&["--config", "/tmp/cfg.json", "start"]).unwrap();
        assert_eq!(parsed.config, Some(PathBuf::from("/tmp/cfg.json")));
        assert_eq!(parsed.cli, Cli::Start);
        let parsed = parse(&["start", "--config=/tmp/cfg2.json"]).unwrap();
        assert_eq!(parsed.config, Some(PathBuf::from("/tmp/cfg2.json")));
        assert_eq!(parsed.cli, Cli::Start);
    }

    #[test]
    fn rejects_bad_args() {
        assert!(parse(&["bogus"]).is_err());
        assert!(parse(&["start", "extra"]).is_err());
        assert!(parse(&["status", "--bogus"]).is_err());
        assert!(parse(&["transcribe"]).is_err());
        assert!(parse(&["transcribe", "a.wav", "b.wav"]).is_err());
        assert!(parse(&["model"]).is_err());
        assert!(parse(&["model", "foo"]).is_err());
        assert!(parse(&["--config"]).is_err());
        assert!(parse(&["__worker", "x"]).is_err());
    }
}
