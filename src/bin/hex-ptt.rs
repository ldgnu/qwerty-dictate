//! hex-ptt: push-to-talk launcher for Hex.
//!
//! Hold `Alt+Space` (LeftAlt/RightAlt/Space); on release it runs
//! `hex dictation stop`. If Hex is already recording this invocation is a no-op
//! (key repeat / repeated binds exit 0), and if Hex stops recording by itself
//! (external stop/cancel, timeout) the process exits 0. Hex performs the live
//! typing during recording via its `labs.live_typing` setting.

#[allow(dead_code)]
#[path = "../json.rs"]
mod json;
#[path = "../ptt.rs"]
mod ptt;

use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

const USAGE: &str = "\
hex-ptt — push-to-talk para Hex (mantené Alt+Space y soltá para terminar)

USO:
  hex-ptt

Requiere Hex corriendo con labs.live_typing/labs.live_text activos y el usuario
en el grupo input (lectura de /dev/input/event*). Sale 0 si Hex ya está grabando
(key-repeat) o si la grabación termina externamente; 1 ante error; 128+señal si
se interrumpe con SIGINT/SIGTERM/SIGHUP (cancela la grabación).";

const POLL_INTERVAL: Duration = Duration::from_millis(100);
const START_GRACE: Duration = Duration::from_secs(2);
const MAX_PTT_DURATION: Duration = Duration::from_secs(600);

const SIGHUP: i32 = 1;
const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;

static STOP_SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_signal(sig: i32) {
    STOP_SIGNAL.store(sig, Ordering::SeqCst);
}

#[allow(unsafe_code)]
unsafe extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

fn install_signal_handlers() {
    unsafe {
        signal(SIGHUP, on_signal);
        signal(SIGINT, on_signal);
        signal(SIGTERM, on_signal);
    }
}

enum StatusError {
    NotRunning,
    Other(String),
}

fn query_hex_state() -> Result<String, StatusError> {
    let out = Command::new("hex")
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| StatusError::Other(format!("no se pudo ejecutar `hex status --json`: {e}")))?;
    if out.status.code() == Some(3) {
        return Err(StatusError::NotRunning);
    }
    if !out.status.success() {
        return Err(StatusError::Other(format!(
            "`hex status --json` falló ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let value = json::parse(&text)
        .map_err(|e| StatusError::Other(format!("`hex status --json` inválido: {e}")))?;
    let state = value
        .get("capture")
        .and_then(|c| c.get("state"))
        .and_then(|s| s.as_str())
        .ok_or_else(|| StatusError::Other("`hex status --json` sin capture.state".to_string()))?;
    Ok(state.to_string())
}

fn is_recording(state: &str) -> bool {
    state == "recording"
}

fn run_dictation(action: &str) -> Result<Output, String> {
    Command::new("hex")
        .args(["dictation", action])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("no se pudo ejecutar `hex dictation {action}`: {e}"))
}

fn print_dictation_failure(action: &str, out: &Output) -> i32 {
    let err = String::from_utf8_lossy(&out.stderr);
    eprintln!(
        "hex-ptt: `hex dictation {action}` falló ({}): {}",
        out.status,
        err.trim()
    );
    out.status.code().unwrap_or(1)
}

fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return 0;
    }
    if !args.is_empty() {
        eprintln!("hex-ptt: argumentos desconocidos: {}", args.join(" "));
        eprintln!("{USAGE}");
        return 2;
    }

    // 1. Hex must be running; if already recording, exit 0 without touching it.
    let state = match query_hex_state() {
        Ok(s) => s,
        Err(StatusError::NotRunning) => {
            eprintln!("hex-ptt: Hex no está corriendo (abrí Hex o ejecutá `hex start`)");
            return 1;
        }
        Err(StatusError::Other(e)) => {
            eprintln!("hex-ptt: {e}");
            return 1;
        }
    };
    if is_recording(&state) {
        return 0;
    }

    install_signal_handlers();
    STOP_SIGNAL.store(0, Ordering::SeqCst);

    // 2. Listen before starting so a fast release during startup isn't lost.
    let release_rx = match ptt::spawn_release_listeners_for(ptt::ALT_TRIGGER_CODES) {
        Ok(rx) => rx,
        Err(e) => {
            eprintln!("hex-ptt: {e}");
            return 1;
        }
    };

    // 3. Start recording.
    match run_dictation("start") {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            // Another process may have started recording in the meantime.
            if matches!(query_hex_state(), Ok(ref s) if is_recording(s)) {
                return 0;
            }
            return print_dictation_failure("start", &out);
        }
        Err(e) => {
            eprintln!("hex-ptt: {e}");
            return 1;
        }
    }

    // 4. Wait for release, an external end of the recording, signal or timeout.
    let started = Instant::now();
    let mut saw_recording = false;
    loop {
        let sig = STOP_SIGNAL.load(Ordering::SeqCst);
        if sig != 0 {
            let _ = run_dictation("cancel");
            eprintln!("hex-ptt: cancelado por señal {sig}");
            return 128 + sig;
        }
        match release_rx.recv_timeout(POLL_INTERVAL) {
            Ok(()) => match run_dictation("stop") {
                Ok(out) if out.status.success() => return 0,
                Ok(out) => return print_dictation_failure("stop", &out),
                Err(e) => {
                    eprintln!("hex-ptt: {e}");
                    return 1;
                }
            },
            Err(RecvTimeoutError::Timeout) => {
                if started.elapsed() >= MAX_PTT_DURATION {
                    let _ = run_dictation("stop");
                    eprintln!(
                        "hex-ptt: push-to-talk superó el máximo de {} s; grabación detenida",
                        MAX_PTT_DURATION.as_secs()
                    );
                    return 1;
                }
                match query_hex_state() {
                    Ok(s) if is_recording(&s) => saw_recording = true,
                    Ok(_) if saw_recording || started.elapsed() >= START_GRACE => return 0,
                    Ok(_) => {}
                    Err(_) if saw_recording || started.elapsed() >= START_GRACE => return 0,
                    Err(_) => {}
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                let _ = run_dictation("cancel");
                eprintln!("hex-ptt: se cerraron los listeners de /dev/input");
                return 1;
            }
        }
    }
}

fn main() {
    std::process::exit(run());
}
