//! High level commands: worker, start/stop/toggle/cancel, status, transcribe.

use crate::audio::load_wav_16k_mono;
use crate::bt::{BtSaved, Pulse, SystemRunner, resolve_source, restore_bt};
use crate::capture::{AudioCapture, CHUNK_SAMPLES};
use crate::config::{Config, PasteMode, Paths, load_or_create};
use crate::events::{Transcript, join_words};
use crate::json::Value;
use crate::live::{LiveTyping, WtypeTypist};
use crate::models::{check_models, print_status};
use crate::notify::{
    SystemNotifier, cancelled_notification, done_notification, error_notification, send_if,
    start_notification,
};
use crate::paste::paste_text;
use crate::ptt;
use crate::state::{
    LockGuard, Recovery, SessionState, acquire_lock, check_and_recover, emergency_recover,
    pid_alive, read_session, session_is_active, write_atomic, write_session,
};
use std::fs::{self, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::thread;
use std::time::{Duration, Instant};
use tinyasr::{DEFAULT_BEAM, Models, Options, Session, Transcription};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const LIVE_MIN_INTERVAL: Duration = Duration::from_millis(100);

static STOP_FLAG: AtomicBool = AtomicBool::new(false);

const SIGHUP: i32 = 1;
const SIGINT: i32 = 2;
const SIGUSR1: i32 = 10;
const SIGTERM: i32 = 15;

extern "C" fn on_signal(_sig: i32) {
    STOP_FLAG.store(true, Ordering::SeqCst);
}

#[allow(unsafe_code)]
unsafe extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    fn kill(pid: i32, sig: i32) -> i32;
}

fn install_signal_handlers() {
    unsafe {
        signal(SIGHUP, on_signal);
        signal(SIGINT, on_signal);
        signal(SIGUSR1, on_signal);
        signal(SIGTERM, on_signal);
    }
}

fn send_signal(pid: u32, sig: i32) -> Result<(), String> {
    if pid == 0 || pid > i32::MAX as u32 {
        return Err(format!("invalid pid {pid}"));
    }
    let rc = unsafe { kill(pid as i32, sig) };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    // ESRCH: already gone
    if err.raw_os_error() == Some(3) {
        return Ok(());
    }
    Err(format!("kill({pid}, {sig}) failed: {err}"))
}

fn take_command(paths: &Paths) -> Option<String> {
    let file = paths.command_file();
    let content = fs::read_to_string(&file).ok()?;
    let _ = fs::remove_file(&file);
    let cmd = content.trim().to_string();
    if cmd.is_empty() { None } else { Some(cmd) }
}

fn lang_matches(code: &str, requested: &str) -> bool {
    code.eq_ignore_ascii_case(requested)
        || code
            .split(['-', '_'])
            .next()
            .is_some_and(|base| base.eq_ignore_ascii_case(requested))
}

fn fallback_lang(models: &Models, preferred: &str) -> String {
    let langs = models.langs();
    if langs.iter().any(|l| lang_matches(l, preferred)) {
        return preferred.to_string();
    }
    langs
        .first()
        .map(|s| (*s).to_string())
        .unwrap_or_else(|| preferred.to_string())
}

fn detect_language(models: &Models, models_dir: &Path, audio: &[f32], fallback: &str) -> String {
    let lid_path = models_dir.join("tinylid.bin");
    let vad_path = models_dir.join("silero_vad.onnx");
    let (Ok(lid_bytes), Ok(vad_bytes)) = (fs::read(&lid_path), fs::read(&vad_path)) else {
        return fallback_lang(models, fallback);
    };
    match tinyasr::lid::Model::from_bytes(&lid_bytes) {
        Ok(mut lid) => {
            let _ = lid.set_vad(&vad_bytes);
            match lid.detect(audio, &models.langs()) {
                Some((lang, p)) => {
                    eprintln!("qwerty-dictate: detected language {lang} ({p:.2})");
                    lang
                }
                None => fallback_lang(models, fallback),
            }
        }
        Err(e) => {
            eprintln!("qwerty-dictate: tinylid unavailable ({e}); using {fallback}");
            fallback_lang(models, fallback)
        }
    }
}

fn make_session<'m>(models: &'m Models, lang: &str, beam: usize) -> Result<Session<'m>, String> {
    Session::new(
        models,
        lang,
        Options {
            beam,
            ..Options::default()
        },
    )
    .map_err(|e| format!("cannot create TinyASR session ({lang}): {e}"))
}

fn pump_live(
    typer: &mut Option<LiveTyping<WtypeTypist>>,
    transcript: &Transcript,
    last_sync: &mut Option<Instant>,
) {
    let Some(typer) = typer.as_mut() else {
        return;
    };
    let desired = transcript.partial_text();
    if desired == typer.typed() {
        return;
    }
    let now = Instant::now();
    let due = last_sync.is_none_or(|t| now.duration_since(t) >= LIVE_MIN_INTERVAL);
    if !due {
        return;
    }
    if let Err(e) = typer.sync(&desired) {
        eprintln!("qwerty-dictate: live typing error: {e}");
    }
    *last_sync = Some(now);
}

fn ensure_models(config: &Config, paths: &Paths) -> Result<(Models, std::path::PathBuf), String> {
    let models_dir = config.models_dir(paths);
    let (_, ok) = check_models(&config.model, &models_dir);
    if !ok {
        return Err(format!(
            "models missing or incomplete in {}; run `qwerty-dictate model download`",
            models_dir.display()
        ));
    }
    let asr_path = models_dir.join(format!("{}.tzf", config.model));
    let vad_path = models_dir.join("silero_vad.onnx");
    let mut models =
        Models::load_file(&asr_path, &vad_path).map_err(|e| format!("cannot load models: {e}"))?;
    if let Some(t) = config.threads {
        models.set_threads(t);
    }
    let para_path = models_dir.join("tinypar.tpar");
    if para_path.exists()
        && let Err(e) = models.set_para_file(Some(&para_path))
    {
        eprintln!("qwerty-dictate: tinypar disabled: {e}");
    }
    Ok((models, models_dir))
}

/// Worker entry point (invoked as `qwerty-dictate __worker`).
/// The session lock is acquired before any state is touched; if it cannot be acquired,
/// the worker exits without running emergency recovery (never disturb an active session).
pub fn cmd_worker(paths: &Paths) -> Result<(), String> {
    install_signal_handlers();
    STOP_FLAG.store(false, Ordering::SeqCst);
    let lock = match acquire_lock(paths) {
        Ok(lock) => lock,
        Err(e) => {
            eprintln!("qwerty-dictate worker error: {e}");
            return Err(e);
        }
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        worker_run(paths, lock)
    }));
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => {
            eprintln!("qwerty-dictate worker error: {e}");
            if let Err(re) = emergency_recover(paths) {
                eprintln!("qwerty-dictate: recovery failed: {re}");
            }
            notify_error_best_effort(paths, &e);
            Err(e)
        }
        Err(_) => {
            eprintln!("qwerty-dictate worker panicked; restoring audio state");
            if let Err(re) = emergency_recover(paths) {
                eprintln!("qwerty-dictate: recovery failed: {re}");
            }
            notify_error_best_effort(paths, "worker panicked");
            Err("worker panicked".to_string())
        }
    }
}

fn notify_error_best_effort(paths: &Paths, message: &str) {
    let enabled = load_or_create(paths).map(|c| c.notify).unwrap_or(true);
    let mut notifier = SystemNotifier;
    send_if(&mut notifier, enabled, error_notification(message));
}

fn worker_run(paths: &Paths, _lock: LockGuard) -> Result<(), String> {
    fs::create_dir_all(&paths.state_dir)
        .map_err(|e| format!("cannot create {}: {e}", paths.state_dir.display()))?;
    let config = load_or_create(paths)?;

    // Recover any dead previous session first (restores BT before starting).
    {
        let mut pulse = Pulse::new(SystemRunner);
        match check_and_recover(paths, &mut pulse)? {
            Recovery::Active(s) => {
                return Err(format!(
                    "another dictation session is active (pid {})",
                    s.pid
                ));
            }
            Recovery::StaleRecovered(s) => {
                eprintln!(
                    "qwerty-dictate: recovered stale session (pid {}) and restored audio state",
                    s.pid
                );
            }
            Recovery::None => {}
        }
    }

    let partial_file = config.partial_file(paths);
    let mut session = SessionState::new(std::process::id(), &config.model, "starting");
    session.partial_file = Some(partial_file.to_string_lossy().into_owned());
    session.lang = Some(config.lang.clone());
    write_session(paths, &session)?;
    let _ = fs::remove_file(paths.command_file());
    let _ = fs::remove_file(paths.last_file());
    let _ = write_atomic(&partial_file, "");

    let (models, models_dir) = ensure_models(&config, paths)?;

    let mut pulse = Pulse::new(SystemRunner);
    let plan = {
        let mut on_saved = |bt: &BtSaved| -> Result<(), String> {
            session.bt = Some(bt.clone());
            write_session(paths, &session)
        };
        resolve_source(&mut pulse, config.source, &mut on_saved)?
    };
    session.source = Some(plan.source.clone());
    session.bt = plan.bt.clone();
    write_session(paths, &session)?;

    let mut capture = AudioCapture::spawn(&plan.source)?;
    eprintln!(
        "qwerty-dictate: capturing from {} via {}",
        plan.source, capture.backend
    );
    session.state = "running".to_string();
    write_session(paths, &session)?;
    let mut notifier = SystemNotifier;
    send_if(&mut notifier, config.notify, start_notification());

    let beam = config.beam.unwrap_or(DEFAULT_BEAM);
    let auto = config.lang.eq_ignore_ascii_case("auto");
    let max_samples = (config.max_seconds as usize).saturating_mul(16_000);
    let mut transcript = Transcript::new();
    let mut asr_session: Option<Session<'_>> = None;
    let mut accumulated: usize = 0;
    let mut initial: Vec<f32> = Vec::new();
    let mut pending_lang = auto;
    let mut last_partial = String::new();
    let mut cancel = false;
    let live_active = config.live && config.paste == PasteMode::Type;
    if config.live && config.paste != PasteMode::Type {
        eprintln!("qwerty-dictate: live=true ignored because paste != type");
    }
    let mut live_typer: Option<LiveTyping<WtypeTypist>> =
        live_active.then(|| LiveTyping::new(WtypeTypist));
    let mut last_live_sync: Option<Instant> = None;

    if !auto {
        asr_session = Some(make_session(&models, &config.lang, beam)?);
    }

    let started = Instant::now();
    loop {
        if let Some(cmd) = take_command(paths) {
            if cmd == "cancel" {
                cancel = true;
            }
            break;
        }
        if STOP_FLAG.load(Ordering::SeqCst) {
            if let Some(cmd) = take_command(paths)
                && cmd == "cancel"
            {
                cancel = true;
            }
            break;
        }
        if accumulated >= max_samples || started.elapsed().as_secs() >= config.max_seconds {
            eprintln!("qwerty-dictate: max_seconds reached");
            break;
        }
        match capture.receiver().recv_timeout(Duration::from_millis(50)) {
            Ok(chunk) => {
                accumulated += chunk.len();
                if pending_lang {
                    initial.extend_from_slice(&chunk);
                    if initial.len() >= 32_000 {
                        let lang = detect_language(&models, &models_dir, &initial, "es");
                        let mut s = make_session(&models, &lang, beam)?;
                        let events = s.push(&initial);
                        transcript.feed(&events);
                        asr_session = Some(s);
                        pending_lang = false;
                        initial.clear();
                        session.lang = Some(lang);
                        let _ = write_session(paths, &session);
                        let p = transcript.partial_text();
                        if p != last_partial {
                            let _ = write_atomic(&partial_file, &p);
                            last_partial = p;
                        }
                    }
                } else if let Some(ref mut s) = asr_session {
                    let events = s.push(&chunk);
                    transcript.feed(&events);
                    let p = transcript.partial_text();
                    if p != last_partial {
                        let _ = write_atomic(&partial_file, &p);
                        last_partial = p;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                eprintln!("qwerty-dictate: audio capture ended");
                break;
            }
        }
        pump_live(&mut live_typer, &transcript, &mut last_live_sync);
    }

    capture.stop();

    if cancel
        && let Some(typer) = live_typer.as_mut()
        && let Err(e) = typer.clear()
    {
        eprintln!("qwerty-dictate: live clear error: {e}");
    }

    let mut final_text = String::new();
    let mut live_final_error: Option<String> = None;
    if !cancel {
        if asr_session.is_none() {
            let lang = detect_language(&models, &models_dir, &initial, "es");
            let mut s = make_session(&models, &lang, beam)?;
            let events = s.push(&initial);
            transcript.feed(&events);
            asr_session = Some(s);
            session.lang = Some(lang);
            let _ = write_session(paths, &session);
        }
        if let Some(ref mut s) = asr_session {
            let events = s.finish();
            transcript.feed(&events);
        }
        final_text = transcript.final_text();
        transcript.clear_partial();
        let _ = write_atomic(&partial_file, &final_text);
        let _ = write_atomic(&paths.last_file(), &final_text);
        if let Some(typer) = live_typer.as_mut()
            && let Err(e) = typer.sync(&final_text)
        {
            live_final_error = Some(e);
        }
    }

    // Always restore the Bluetooth profile/defaults, before pasting.
    let mut restore_error: Option<String> = None;
    if let Some(ref mut bt) = session.bt
        && !bt.restored
    {
        if let Err(e) = restore_bt(&mut pulse, bt) {
            restore_error = Some(e);
        }
        let _ = write_session(paths, &session);
    }
    if let Some(e) = restore_error {
        return Err(format!("failed to restore Bluetooth profile: {e}"));
    }

    let mut paste_error: Option<String> =
        live_final_error.map(|e| format!("live sync failed: {e}"));
    if !live_active
        && paste_error.is_none()
        && !cancel
        && !final_text.trim().is_empty()
        && let Err(e) = paste_text(config.paste, &final_text)
    {
        paste_error = Some(e);
    }

    // Cleanup on success.
    let _ = fs::remove_file(paths.session_file());
    let _ = fs::remove_file(paths.command_file());
    if cancel {
        let _ = fs::remove_file(&partial_file);
        let _ = fs::remove_file(paths.last_file());
    }

    if let Some(e) = paste_error {
        return Err(format!("paste failed: {e}"));
    }
    if cancel {
        send_if(&mut notifier, config.notify, cancelled_notification());
    } else {
        send_if(&mut notifier, config.notify, done_notification(&final_text));
    }
    if let Some(typer) = live_typer.as_mut() {
        typer.disarm();
    }
    Ok(())
}

/// Spawn the detached worker and wait until it has written session.json.
pub fn cmd_start(paths: &Paths) -> Result<String, String> {
    let _ = load_or_create(paths)?;
    let mut pulse = Pulse::new(SystemRunner);
    match check_and_recover(paths, &mut pulse)? {
        Recovery::Active(s) => {
            return Err(format!(
                "a dictation session is already active (pid {})",
                s.pid
            ));
        }
        Recovery::StaleRecovered(s) => {
            println!(
                "qwerty-dictate: recovered stale session (pid {}) and restored audio state",
                s.pid
            );
        }
        Recovery::None => {}
    }
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot find current executable: {e}"))?;
    fs::create_dir_all(&paths.state_dir)
        .map_err(|e| format!("cannot create {}: {e}", paths.state_dir.display()))?;
    let log = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(paths.worker_log())
        .map_err(|e| format!("cannot open {}: {e}", paths.worker_log().display()))?;
    let log_err = log
        .try_clone()
        .map_err(|e| format!("cannot duplicate log handle: {e}"))?;
    let mut cmd = Command::new(exe);
    cmd.arg("--config")
        .arg(&paths.config_file)
        .arg("__worker")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot spawn worker: {e}"))?;
    let child_pid = child.id();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(Some(s)) = read_session(paths)
            && s.pid == child_pid
        {
            return Ok(format!("dictation started (pid {child_pid})"));
        }
        if let Ok(Some(status)) = child.try_wait() {
            let log_text = fs::read_to_string(paths.worker_log()).unwrap_or_default();
            let detail = log_text
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("worker exited before starting");
            return Err(format!("worker exited early ({status}): {detail}"));
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return match emergency_recover(paths) {
                Ok(()) => Err(
                    "timed out waiting for worker to start; worker killed and pending state cleaned"
                        .to_string(),
                ),
                Err(e) => Err(format!(
                    "timed out waiting for worker to start; worker killed; recovery failed: {e}"
                )),
            };
        }
        thread::sleep(Duration::from_millis(40));
    }
}

fn wait_pid_gone(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while pid_alive(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    !pid_alive(pid)
}

/// Stop (finalize + paste) or cancel (discard) the active session.
pub fn cmd_stop(paths: &Paths, cancel: bool) -> Result<String, String> {
    let mut pulse = Pulse::new(SystemRunner);
    let session = match check_and_recover(paths, &mut pulse)? {
        Recovery::None => {
            return Ok("no active dictation session".to_string());
        }
        Recovery::StaleRecovered(s) => {
            return Ok(format!(
                "recovered stale session (pid {}) and restored audio state",
                s.pid
            ));
        }
        Recovery::Active(s) => s,
    };
    write_atomic(
        &paths.command_file(),
        if cancel { "cancel" } else { "stop" },
    )?;
    send_signal(session.pid, SIGTERM)?;
    if !wait_pid_gone(session.pid, Duration::from_secs(15)) {
        // Kill first and wait; never race a restore against a live worker.
        let _ = send_signal(session.pid, 9);
        if !wait_pid_gone(session.pid, Duration::from_secs(5)) {
            return Err(format!(
                "worker pid {} did not exit even after SIGKILL; audio state left untouched; retry `qwerty-dictate stop` to recover",
                session.pid
            ));
        }
        if paths.session_file().exists() {
            return match emergency_recover(paths) {
                Ok(()) => Err(format!(
                    "worker pid {} did not exit in time and was killed; audio state restored",
                    session.pid
                )),
                Err(e) => Err(format!(
                    "worker pid {} did not exit in time and was killed; audio state restoration FAILED: {e}; session state kept in {} for retry",
                    session.pid,
                    paths.session_file().display()
                )),
            };
        }
        return Err(format!(
            "worker pid {} did not exit in time and was killed; no pending audio state to restore",
            session.pid
        ));
    }
    // If the worker left session.json (e.g. its restore failed), recover it now.
    if paths.session_file().exists() {
        return match emergency_recover(paths) {
            Ok(()) => Ok(format!(
                "worker exited; pending audio state recovered (pid {})",
                session.pid
            )),
            Err(e) => Err(format!(
                "worker exited (pid {}) but pending state recovery failed: {e}; session state kept in {} for retry",
                session.pid,
                paths.session_file().display()
            )),
        };
    }
    if cancel {
        Ok(format!("dictation cancelled (pid {})", session.pid))
    } else {
        let text = fs::read_to_string(paths.last_file()).unwrap_or_default();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            Ok(format!("dictation stopped (pid {})", session.pid))
        } else {
            Ok(trimmed.to_string())
        }
    }
}

pub fn cmd_toggle(paths: &Paths) -> Result<String, String> {
    if let Ok(Some(s)) = read_session(paths)
        && pid_alive(s.pid)
    {
        return cmd_stop(paths, false);
    }
    cmd_start(paths)
}

/// Push-to-talk: start a session (no-op if one is already active), wait for the
/// release of Meta/Space on raw evdev, then finish with `stop`.
pub fn cmd_ptt(paths: &Paths) -> Result<String, String> {
    if let Ok(Some(s)) = read_session(paths)
        && pid_alive(s.pid)
    {
        return Ok(String::new());
    }
    install_signal_handlers();
    STOP_FLAG.store(false, Ordering::SeqCst);
    // Listen before starting so a quick release during model load is not missed.
    let release_rx = match ptt::spawn_release_listeners() {
        Ok(rx) => rx,
        Err(e) => {
            notify_error_best_effort(paths, &e);
            return Err(e);
        }
    };
    if let Err(e) = cmd_start(paths) {
        notify_error_best_effort(paths, &e);
        return Err(e);
    }
    loop {
        if STOP_FLAG.load(Ordering::SeqCst) {
            let _ = cmd_stop(paths, true);
            return Ok("dictado cancelado (ptt interrumpido)".to_string());
        }
        match release_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(()) => return cmd_stop(paths, false),
            Err(RecvTimeoutError::Timeout) => {
                let active = matches!(read_session(paths), Ok(Some(ref s)) if pid_alive(s.pid));
                if active {
                    continue;
                }
                if paths.session_file().exists() {
                    let _ = cmd_stop(paths, true);
                }
                return Ok(String::new());
            }
            Err(RecvTimeoutError::Disconnected) => {
                let _ = cmd_stop(paths, true);
                return Err("ptt: se cerraron los listeners de /dev/input".to_string());
            }
        }
    }
}

pub fn cmd_status(paths: &Paths, json: bool) -> Result<String, String> {
    let config = load_or_create(paths)?;
    let session = read_session(paths).ok().flatten();
    let active = session.as_ref().is_some_and(session_is_active);
    let mut pulse = Pulse::new(SystemRunner);
    let bt_current = pulse.list_cards().ok().and_then(|cards| {
        cards
            .into_iter()
            .find(|c| c.is_bluetooth())
            .map(|c| (c.name, c.active_profile))
    });
    let card = bt_current.as_ref().map(|(n, _)| n.clone()).or_else(|| {
        session
            .as_ref()
            .and_then(|s| s.bt.as_ref().map(|b| b.card.clone()))
    });
    let current_profile = bt_current.as_ref().and_then(|(_, p)| p.clone());
    let state = if active {
        "running"
    } else if session.is_some() {
        "stale"
    } else {
        "idle"
    };
    let pid = if active {
        session.as_ref().map(|s| s.pid)
    } else {
        None
    };
    let source = session
        .as_ref()
        .filter(|_| active)
        .and_then(|s| s.source.clone());
    let lang = session
        .as_ref()
        .filter(|_| active)
        .and_then(|s| s.lang.clone())
        .unwrap_or_else(|| config.lang.clone());
    let original_profile = session
        .as_ref()
        .and_then(|s| s.bt.as_ref())
        .map(|b| b.original_profile.clone());
    let partial_file = config.partial_file(paths);
    let started_at = session.as_ref().filter(|_| active).map(|s| s.started_at);

    if json {
        let opt = |v: Option<String>| v.map(Value::String).unwrap_or(Value::Null);
        let value = Value::object(vec![
            ("state", Value::String(state.to_string())),
            (
                "pid",
                pid.map(|p| Value::Number(p as f64)).unwrap_or(Value::Null),
            ),
            ("model", Value::String(config.model.clone())),
            (
                "source_mode",
                Value::String(config.source.as_str().to_string()),
            ),
            ("source", opt(source.clone())),
            ("lang", Value::String(lang.clone())),
            ("card", opt(card.clone())),
            ("current_profile", opt(current_profile.clone())),
            ("original_profile", opt(original_profile.clone())),
            (
                "partial_file",
                Value::String(partial_file.to_string_lossy().into_owned()),
            ),
            (
                "started_at",
                started_at
                    .map(|t| Value::Number(t as f64))
                    .unwrap_or(Value::Null),
            ),
        ]);
        Ok(value.to_json_pretty())
    } else {
        let mut out = String::new();
        out.push_str(&format!("estado: {state}\n"));
        match pid {
            Some(p) => out.push_str(&format!("pid: {p}\n")),
            None => out.push_str("pid: -\n"),
        }
        out.push_str(&format!("modelo: {}\n", config.model));
        out.push_str(&format!(
            "fuente: {}\n",
            source.unwrap_or_else(|| config.source.as_str().to_string())
        ));
        out.push_str(&format!(
            "bluetooth: card={} perfil={} original={}\n",
            card.unwrap_or_else(|| "-".to_string()),
            current_profile.unwrap_or_else(|| "-".to_string()),
            original_profile.unwrap_or_else(|| "-".to_string()),
        ));
        out.push_str(&format!("idioma: {lang}\n"));
        out.push_str(&format!("partial: {}\n", partial_file.display()));
        Ok(out.trim_end().to_string())
    }
}

pub fn cmd_transcribe(paths: &Paths, wav: &Path, do_paste: bool) -> Result<String, String> {
    let config = load_or_create(paths)?;
    let samples = load_wav_16k_mono(wav)?;
    let (models, models_dir) = ensure_models(&config, paths)?;
    let lang = if config.lang.eq_ignore_ascii_case("auto") {
        detect_language(&models, &models_dir, &samples, "es")
    } else {
        config.lang.clone()
    };
    let beam = config.beam.unwrap_or(DEFAULT_BEAM);
    let mut tr = Transcription::new(&models, &lang, beam)?;
    for chunk in samples.chunks(CHUNK_SAMPLES) {
        tr.push(chunk);
    }
    tr.finish();
    let mut words: Vec<tinyasr::Word> = Vec::new();
    for piece in tr {
        words.extend(piece);
    }
    let text = join_words(&words);
    if do_paste {
        paste_text(config.paste, &text)?;
    }
    Ok(text)
}

pub fn cmd_model_status(paths: &Paths) -> Result<bool, String> {
    let config = load_or_create(paths)?;
    let dir = config.models_dir(paths);
    Ok(print_status(&config.model, &dir))
}

pub fn cmd_model_download(paths: &Paths, force: bool) -> Result<(), String> {
    let config = load_or_create(paths)?;
    let dir = config.models_dir(paths);
    crate::models::download_models(&config.model, &dir, force)
}
