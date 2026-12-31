//! State directory: session.json, lock file, stale-session recovery.

use crate::bt::{BtSaved, Pulse, Runner, SystemRunner, restore_bt};
use crate::config::Paths;
use crate::json::{self, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, PartialEq)]
pub struct SessionState {
    pub pid: u32,
    pub state: String,
    pub started_at: u64,
    pub source: Option<String>,
    pub lang: Option<String>,
    pub model: String,
    pub partial_file: Option<String>,
    pub bt: Option<BtSaved>,
    pub last_error: Option<String>,
}

impl SessionState {
    pub fn new(pid: u32, model: &str, state: &str) -> Self {
        SessionState {
            pid,
            state: state.to_string(),
            started_at: now_unix(),
            source: None,
            lang: None,
            model: model.to_string(),
            partial_file: None,
            bt: None,
            last_error: None,
        }
    }

    pub fn to_json(&self) -> Value {
        let opt = |v: &Option<String>| match v {
            Some(s) => Value::String(s.clone()),
            None => Value::Null,
        };
        Value::object(vec![
            ("pid", Value::Number(self.pid as f64)),
            ("state", Value::String(self.state.clone())),
            ("started_at", Value::Number(self.started_at as f64)),
            ("source", opt(&self.source)),
            ("lang", opt(&self.lang)),
            ("model", Value::String(self.model.clone())),
            ("partial_file", opt(&self.partial_file)),
            (
                "bt",
                match &self.bt {
                    Some(bt) => bt.to_json(),
                    None => Value::Null,
                },
            ),
            ("last_error", opt(&self.last_error)),
        ])
    }

    pub fn from_json(v: &Value) -> Result<Self, String> {
        let pid = v
            .get("pid")
            .and_then(Value::as_u64)
            .ok_or("session: pid missing")? as u32;
        let state = v
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("running")
            .to_string();
        let started_at = v.get("started_at").and_then(Value::as_u64).unwrap_or(0);
        let opt_str = |key: &str| v.get(key).and_then(Value::as_str).map(|s| s.to_string());
        let model = v
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("en-es-it-pt")
            .to_string();
        let bt = match v.get("bt") {
            Some(b) if !b.is_null() => Some(BtSaved::from_json(b)?),
            _ => None,
        };
        Ok(SessionState {
            pid,
            state,
            started_at,
            source: opt_str("source"),
            lang: opt_str("lang"),
            model,
            partial_file: opt_str("partial_file"),
            bt,
            last_error: opt_str("last_error"),
        })
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether a process with this pid exists (`/proc/<pid>`).
pub fn pid_alive(pid: u32) -> bool {
    pid > 1 && Path::new(&format!("/proc/{pid}")).exists()
}

pub fn session_is_active(session: &SessionState) -> bool {
    pid_alive(session.pid)
}

pub fn read_session(paths: &Paths) -> Result<Option<SessionState>, String> {
    let file = paths.session_file();
    if !file.exists() {
        return Ok(None);
    }
    let text =
        fs::read_to_string(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let value = json::parse(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    SessionState::from_json(&value)
        .map(Some)
        .map_err(|e| format!("{}: {e}", file.display()))
}

pub fn write_session(paths: &Paths, session: &SessionState) -> Result<(), String> {
    fs::create_dir_all(&paths.state_dir)
        .map_err(|e| format!("cannot create {}: {e}", paths.state_dir.display()))?;
    write_atomic(&paths.session_file(), &session.to_json().to_json_pretty())
}

pub fn write_atomic(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("tmp")
    ));
    fs::write(&tmp, contents).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("cannot rename {}: {e}", path.display()))?;
    Ok(())
}

#[derive(Debug)]
pub struct LockGuard {
    path: std::path::PathBuf,
    pid: u32,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        if let Ok(text) = fs::read_to_string(&self.path)
            && text.trim() == self.pid.to_string()
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Acquire the exclusive session lock (O_EXCL lock file with pid). Cleans stale locks.
pub fn acquire_lock(paths: &Paths) -> Result<LockGuard, String> {
    fs::create_dir_all(&paths.state_dir)
        .map_err(|e| format!("cannot create {}: {e}", paths.state_dir.display()))?;
    let path = paths.lock_file();
    let pid = std::process::id();
    for attempt in 0..2 {
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                let _ = writeln!(f, "{pid}");
                return Ok(LockGuard { path, pid });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let existing = fs::read_to_string(&path).unwrap_or_default();
                let old_pid: Option<u32> = existing.trim().parse().ok();
                if let Some(old_pid) = old_pid
                    && pid_alive(old_pid)
                {
                    return Err(format!(
                        "another dictation session is active (pid {old_pid})"
                    ));
                }
                if attempt == 0 {
                    let _ = fs::remove_file(&path);
                    continue;
                }
                return Err(format!("cannot acquire lock {}", path.display()));
            }
            Err(e) => return Err(format!("cannot create lock {}: {e}", path.display())),
        }
    }
    Err(format!("cannot acquire lock {}", path.display()))
}

#[derive(Debug)]
pub enum Recovery {
    None,
    Active(SessionState),
    StaleRecovered(SessionState),
}

/// Inspect session.json: if the worker is dead, restore Bluetooth state and clean up.
/// If it is alive, report it as active.
pub fn check_and_recover<R: Runner>(
    paths: &Paths,
    pulse: &mut Pulse<R>,
) -> Result<Recovery, String> {
    let mut session = match read_session(paths) {
        Ok(Some(s)) => s,
        Ok(None) => return Ok(Recovery::None),
        Err(e) => {
            // Corrupt session file: clean it up so we are not stuck forever.
            let _ = fs::remove_file(paths.session_file());
            let _ = fs::remove_file(paths.lock_file());
            return Err(e);
        }
    };
    if pid_alive(session.pid) {
        return Ok(Recovery::Active(session));
    }
    if let Some(ref mut bt) = session.bt
        && !bt.restored
    {
        restore_bt(pulse, bt)?;
        let _ = write_session(paths, &session);
    }
    cleanup_state_files(paths);
    Ok(Recovery::StaleRecovered(session))
}

pub fn cleanup_state_files(paths: &Paths) {
    let _ = fs::remove_file(paths.session_file());
    let _ = fs::remove_file(paths.lock_file());
    let _ = fs::remove_file(paths.command_file());
    let _ = fs::remove_file(paths.default_partial_file());
    // also remove configured partial if it differs
    let _ = fs::remove_file(paths.state_dir.join("partial.txt"));
}

/// Emergency cleanup used by the worker on error/panic while it still owns the session.
/// Restores BT from session.json if needed; keeps session.json if restore fails so a
/// later `start`/`stop` can retry.
pub fn emergency_recover(paths: &Paths) -> Result<(), String> {
    let Some(session) = read_session(paths)? else {
        let _ = fs::remove_file(paths.lock_file());
        let _ = fs::remove_file(paths.command_file());
        return Ok(());
    };
    let mut pulse = Pulse::new(SystemRunner);
    let mut session = session;
    if let Some(ref mut bt) = session.bt
        && !bt.restored
    {
        restore_bt(&mut pulse, bt)?;
        let _ = write_session(paths, &session);
    }
    cleanup_state_files(paths);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bt::{BtSaved, Pulse, Runner};
    use std::time::Duration;

    fn temp_paths(tag: &str) -> Paths {
        let dir =
            std::env::temp_dir().join(format!("qwerty-dictate-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Paths {
            home: dir.clone(),
            config_file: dir.join("config.json"),
            state_dir: dir.join("state"),
            models_dir: dir.join("models"),
        }
    }

    struct RestoreFake {
        calls: Vec<String>,
        hfp: bool,
        input_moved: bool,
    }

    impl Runner for RestoreFake {
        fn run(&mut self, _program: &str, args: &[&str]) -> Result<String, String> {
            self.calls.push(args.join(" "));
            match args {
                ["list", "short", "sinks"] => Ok(if self.hfp {
                    "26977\tbluez_output.00_A4_1C_50_E9_99.1\tPipeWire\ts16le\n".to_string()
                } else {
                    "12800\tbluez_output.00_A4_1C_50_E9_99.1\tPipeWire\ts16le\n".to_string()
                }),
                ["list", "short", "sink-inputs"] => Ok(if self.input_moved {
                    "24374\t12800\t926\tPipeWire\tfloat32le\n".to_string()
                } else {
                    "24374\t58\t926\tPipeWire\tfloat32le\n".to_string()
                }),
                ["set-card-profile", _, profile] => {
                    self.hfp = profile.starts_with("headset");
                    Ok(String::new())
                }
                ["move-sink-input", _, _] => {
                    self.input_moved = true;
                    Ok(String::new())
                }
                ["set-default-sink", _] | ["set-default-source", _] => Ok(String::new()),
                other => Err(format!("unexpected fake call {other:?}")),
            }
        }
    }

    fn saved_bt() -> BtSaved {
        BtSaved {
            card: "bluez_card.00_A4_1C_50_E9_99".into(),
            address: Some("00:A4:1C:50:E9:99".into()),
            original_profile: "a2dp-sink".into(),
            target_profile: "headset-head-unit".into(),
            original_default_sink: Some("bluez_output.00_A4_1C_50_E9_99.1".into()),
            original_default_source: Some("alsa_input.usb-DODO.pro-input-0".into()),
            moved_sink_inputs: vec![("24374".into(), "bluez_output.00_A4_1C_50_E9_99.1".into())],
            restored: false,
        }
    }

    #[test]
    fn session_json_roundtrip() {
        let mut s = SessionState::new(1234, "en-es-it-pt", "running");
        s.source = Some("bluez_input.00:A4:1C:50:E9:99".into());
        s.lang = Some("es".into());
        s.bt = Some(saved_bt());
        let v = s.to_json();
        let parsed = SessionState::from_json(&json::parse(&v.to_json()).unwrap()).unwrap();
        assert_eq!(parsed, s);
    }

    #[test]
    fn lock_prevents_double_session_and_cleans_stale() {
        let paths = temp_paths("lock");
        let guard = acquire_lock(&paths).unwrap();
        let err = acquire_lock(&paths).unwrap_err();
        assert!(err.contains("active"));
        drop(guard);
        assert!(!paths.lock_file().exists());

        // stale lock from dead pid
        fs::create_dir_all(&paths.state_dir).unwrap();
        fs::write(paths.lock_file(), "999999999\n").unwrap();
        let guard2 = acquire_lock(&paths).unwrap();
        drop(guard2);
        let _ = fs::remove_dir_all(&paths.home);
    }

    #[test]
    fn recovers_orphan_session_and_restores_bt() {
        let paths = temp_paths("orphan");
        fs::create_dir_all(&paths.state_dir).unwrap();
        let mut s = SessionState::new(999_999_999, "en-es-it-pt", "running");
        s.bt = Some(saved_bt());
        write_session(&paths, &s).unwrap();
        fs::write(paths.lock_file(), "999999999\n").unwrap();
        fs::write(paths.default_partial_file(), "hola").unwrap();

        let mut pulse = Pulse::new(RestoreFake {
            calls: vec![],
            hfp: true,
            input_moved: false,
        });
        pulse.poll_interval = Duration::ZERO;
        let rec = check_and_recover(&paths, &mut pulse).unwrap();
        assert!(matches!(rec, Recovery::StaleRecovered(_)));
        assert!(
            pulse
                .runner
                .calls
                .contains(&"set-card-profile bluez_card.00_A4_1C_50_E9_99 a2dp-sink".to_string())
        );
        assert!(
            pulse
                .runner
                .calls
                .contains(&"set-default-sink bluez_output.00_A4_1C_50_E9_99.1".to_string())
        );
        assert!(
            pulse
                .runner
                .calls
                .contains(&"move-sink-input 24374 bluez_output.00_A4_1C_50_E9_99.1".to_string())
        );
        assert!(!paths.session_file().exists());
        assert!(!paths.lock_file().exists());
        assert!(!paths.default_partial_file().exists());
        let _ = fs::remove_dir_all(&paths.home);
    }

    #[test]
    fn active_session_is_not_recovered() {
        let paths = temp_paths("active");
        fs::create_dir_all(&paths.state_dir).unwrap();
        let mut s = SessionState::new(std::process::id(), "en-es-it-pt", "running");
        s.bt = Some(saved_bt());
        write_session(&paths, &s).unwrap();
        let mut pulse = Pulse::new(RestoreFake {
            calls: vec![],
            hfp: true,
            input_moved: false,
        });
        pulse.poll_interval = Duration::ZERO;
        let rec = check_and_recover(&paths, &mut pulse).unwrap();
        assert!(matches!(rec, Recovery::Active(_)));
        assert!(pulse.runner.calls.is_empty());
        assert!(paths.session_file().exists());
        let _ = fs::remove_dir_all(&paths.home);
    }

    #[test]
    fn no_session_returns_none() {
        let paths = temp_paths("none");
        let mut pulse = Pulse::new(RestoreFake {
            calls: vec![],
            hfp: false,
            input_moved: true,
        });
        let rec = check_and_recover(&paths, &mut pulse).unwrap();
        assert!(matches!(rec, Recovery::None));
        let _ = fs::remove_dir_all(&paths.home);
    }
}
