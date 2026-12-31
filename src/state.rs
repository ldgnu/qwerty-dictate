//! State directory: session.json, lock file, stale-session recovery.

use crate::bt::{BtSaved, Pulse, Runner, SystemRunner, restore_bt};
use crate::config::Paths;
use crate::json::{self, Value};
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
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

const LOCK_EX: i32 = 2;
const LOCK_NB: i32 = 4;
const LOCK_UN: i32 = 8;

#[allow(unsafe_code)]
unsafe extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

/// Exclusive session lock held by an open file descriptor with `flock(LOCK_EX|LOCK_NB)`.
/// The kernel releases the lock automatically when the owning process dies, so stale
/// locks from crashed workers never block the next session. The lock file is intentionally
/// not unlinked (unlinking a flock file creates races between two lockers on different
/// inodes).
#[derive(Debug)]
pub struct LockGuard {
    file: std::fs::File,
    #[allow(dead_code)]
    pid: u32,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = unsafe { flock(self.file.as_raw_fd(), LOCK_UN) };
    }
}

/// Acquire the exclusive session lock with a non-blocking `flock`.
pub fn acquire_lock(paths: &Paths) -> Result<LockGuard, String> {
    fs::create_dir_all(&paths.state_dir)
        .map_err(|e| format!("cannot create {}: {e}", paths.state_dir.display()))?;
    let path = paths.lock_file();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("cannot open lock {}: {e}", path.display()))?;
    let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(11) || err.kind() == std::io::ErrorKind::WouldBlock {
            let holder = fs::read_to_string(&path).unwrap_or_default();
            let holder = holder.trim();
            if let Ok(pid) = holder.parse::<u32>()
                && pid_alive(pid)
            {
                return Err(format!("another dictation session is active (pid {pid})"));
            }
            return Err("another dictation session is active (lock held)".to_string());
        }
        return Err(format!("cannot lock {}: {err}", path.display()));
    }
    let pid = std::process::id();
    let _ = file.set_len(0);
    let _ = file.seek(SeekFrom::Start(0));
    let _ = writeln!(file, "{pid}");
    let _ = file.flush();
    Ok(LockGuard { file, pid })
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
            let _ = fs::remove_file(paths.command_file());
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
    cleanup_state_files(paths, session.partial_file.as_deref());
    Ok(Recovery::StaleRecovered(session))
}

/// Remove session-scoped state files. The flock lock file is left in place (harmless
/// without a held lock); the configured partial file is removed only when provided,
/// avoiding duplicate removal of the default path.
pub fn cleanup_state_files(paths: &Paths, partial_file: Option<&str>) {
    let _ = fs::remove_file(paths.session_file());
    let _ = fs::remove_file(paths.command_file());
    match partial_file {
        Some(p) => {
            let _ = fs::remove_file(p);
        }
        None => {
            let _ = fs::remove_file(paths.default_partial_file());
        }
    }
}

/// Emergency cleanup used by the worker on error/panic, or by a CLI fallback when the
/// worker is gone. Safe by construction: it must acquire the session lock itself and
/// refuses to touch anything while a session is active. If the Bluetooth restore fails,
/// session.json is kept so a later start/stop can retry.
pub fn emergency_recover(paths: &Paths) -> Result<(), String> {
    let mut pulse = Pulse::new(SystemRunner);
    emergency_recover_with(paths, &mut pulse)
}

pub fn emergency_recover_with<R: Runner>(
    paths: &Paths,
    pulse: &mut Pulse<R>,
) -> Result<(), String> {
    let _lock = match acquire_lock(paths) {
        Ok(lock) => lock,
        Err(e) => {
            return Err(format!(
                "cannot recover state: {e} (skipped to avoid touching an active session)"
            ));
        }
    };
    let mut session = match read_session(paths)? {
        Some(s) => s,
        None => {
            let _ = fs::remove_file(paths.command_file());
            return Ok(());
        }
    };
    if session.pid != std::process::id() && pid_alive(session.pid) {
        return Err(format!(
            "session pid {} is still alive; refusing emergency recovery",
            session.pid
        ));
    }
    if let Some(ref mut bt) = session.bt
        && !bt.restored
    {
        restore_bt(pulse, bt)?;
        let _ = write_session(paths, &session);
    }
    cleanup_state_files(paths, session.partial_file.as_deref());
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
        fail_restore: bool,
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
                    if self.fail_restore && profile.starts_with("a2dp") {
                        return Err("fake restore failure".to_string());
                    }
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
    fn flock_lock_prevents_double_session_and_releases_on_drop() {
        let paths = temp_paths("lock");
        let guard = acquire_lock(&paths).unwrap();
        let err = acquire_lock(&paths).unwrap_err();
        assert!(err.contains("active"), "{err}");
        drop(guard);
        // Lock released; the persistent file can be locked again.
        let guard2 = acquire_lock(&paths).unwrap();
        drop(guard2);

        // A leftover file with a dead pid but no held flock is not a blocker.
        fs::write(paths.lock_file(), "999999999\n").unwrap();
        let guard3 = acquire_lock(&paths).unwrap();
        drop(guard3);
        let _ = fs::remove_dir_all(&paths.home);
    }

    #[test]
    fn flock_is_released_when_owner_process_dies() {
        use std::process::{Command, Stdio};
        let paths = temp_paths("lockdeath");
        fs::create_dir_all(&paths.state_dir).unwrap();
        let lock_path = paths.lock_file();
        // Child holds an flock on fd 9 and execs sleep, so killing it releases the lock.
        let mut child = Command::new("sh")
            .args([
                "-c",
                "exec 9>\"$1\"; flock -x 9 || exit 1; exec sleep 30",
                "sh",
            ])
            .arg(&lock_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while acquire_lock(&paths).is_ok() {
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("child never acquired the flock");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // While child lives, lock acquisition fails.
        assert!(acquire_lock(&paths).is_err());
        let _ = child.kill();
        let _ = child.wait();
        // After the owner dies, the kernel released the flock.
        let guard = acquire_lock(&paths).unwrap();
        drop(guard);
        let _ = fs::remove_dir_all(&paths.home);
    }

    #[test]
    fn recovers_orphan_session_and_restores_bt() {
        let paths = temp_paths("orphan");
        fs::create_dir_all(&paths.state_dir).unwrap();
        let custom_partial = paths.home.join("custom-partial.txt");
        fs::write(&custom_partial, "hola").unwrap();
        let mut s = SessionState::new(999_999_999, "en-es-it-pt", "running");
        s.bt = Some(saved_bt());
        s.partial_file = Some(custom_partial.to_string_lossy().into_owned());
        write_session(&paths, &s).unwrap();

        let mut pulse = Pulse::new(RestoreFake {
            calls: vec![],
            hfp: true,
            input_moved: false,
            fail_restore: false,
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
        assert!(!custom_partial.exists());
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
            fail_restore: false,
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
            fail_restore: false,
        });
        let rec = check_and_recover(&paths, &mut pulse).unwrap();
        assert!(matches!(rec, Recovery::None));
        let _ = fs::remove_dir_all(&paths.home);
    }

    #[test]
    fn emergency_recover_refuses_while_lock_is_held() {
        let paths = temp_paths("er-active");
        fs::create_dir_all(&paths.state_dir).unwrap();
        let custom_partial = paths.home.join("custom-partial.txt");
        fs::write(&custom_partial, "texto").unwrap();
        let mut s = SessionState::new(999_999_999, "en-es-it-pt", "running");
        s.bt = Some(saved_bt());
        s.partial_file = Some(custom_partial.to_string_lossy().into_owned());
        write_session(&paths, &s).unwrap();

        // Simulate an active session holding the lock.
        let guard = acquire_lock(&paths).unwrap();
        let mut pulse = Pulse::new(RestoreFake {
            calls: vec![],
            hfp: true,
            input_moved: false,
            fail_restore: false,
        });
        pulse.poll_interval = Duration::ZERO;
        let err = emergency_recover_with(&paths, &mut pulse).unwrap_err();
        assert!(err.contains("cannot recover state"), "{err}");
        assert!(pulse.runner.calls.is_empty());
        assert!(paths.session_file().exists());
        assert!(custom_partial.exists());
        drop(guard);

        // Once the lock is free the orphan is recovered.
        emergency_recover_with(&paths, &mut pulse).unwrap();
        assert!(
            pulse
                .runner
                .calls
                .contains(&"set-card-profile bluez_card.00_A4_1C_50_E9_99 a2dp-sink".to_string())
        );
        assert!(!paths.session_file().exists());
        assert!(!custom_partial.exists());
        let _ = fs::remove_dir_all(&paths.home);
    }

    #[test]
    fn emergency_recover_refuses_live_session_pid() {
        let paths = temp_paths("er-live");
        fs::create_dir_all(&paths.state_dir).unwrap();
        // A live helper process with a pid different from the test process.
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut s = SessionState::new(child.id(), "en-es-it-pt", "running");
        s.bt = Some(saved_bt());
        write_session(&paths, &s).unwrap();
        let mut pulse = Pulse::new(RestoreFake {
            calls: vec![],
            hfp: true,
            input_moved: false,
            fail_restore: false,
        });
        pulse.poll_interval = Duration::ZERO;
        let err = emergency_recover_with(&paths, &mut pulse).unwrap_err();
        assert!(err.contains("still alive"), "{err}");
        assert!(pulse.runner.calls.is_empty());
        assert!(paths.session_file().exists());
        let _ = child.kill();
        let _ = child.wait();
        let _ = fs::remove_dir_all(&paths.home);
    }

    #[test]
    fn emergency_recover_keeps_state_when_restore_fails() {
        let paths = temp_paths("er-fail");
        fs::create_dir_all(&paths.state_dir).unwrap();
        let mut s = SessionState::new(999_999_999, "en-es-it-pt", "running");
        s.bt = Some(saved_bt());
        write_session(&paths, &s).unwrap();
        let mut pulse = Pulse::new(RestoreFake {
            calls: vec![],
            hfp: true,
            input_moved: false,
            fail_restore: true,
        });
        pulse.poll_interval = Duration::ZERO;
        let err = emergency_recover_with(&paths, &mut pulse).unwrap_err();
        assert!(err.contains("fake restore failure"), "{err}");
        // State kept for retry; restored flag still false.
        let kept = read_session(&paths).unwrap().unwrap();
        assert!(!kept.bt.as_ref().unwrap().restored);
        let _ = fs::remove_dir_all(&paths.home);
    }
}
