//! Lightweight integration tests for `qwerty-dictate ptt` (no hardware key presses needed).

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_qwerty-dictate")
}

struct TempHome {
    root: PathBuf,
}

impl TempHome {
    fn new(tag: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("qwerty-dictate-ptt-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("config/qwerty-dictate")).unwrap();
        fs::create_dir_all(root.join("state/qwerty-dictate")).unwrap();
        TempHome { root }
    }

    fn config_path(&self) -> PathBuf {
        self.root.join("config/qwerty-dictate/config.json")
    }

    fn state_dir(&self) -> PathBuf {
        self.root.join("state/qwerty-dictate")
    }

    fn write_config(&self, models_dir: Option<&Path>) {
        let models = match models_dir {
            Some(p) => format!("\"{}\"", p.display()),
            None => "null".to_string(),
        };
        let json = format!(
            "{{\n  \"lang\": \"es\",\n  \"source\": \"default\",\n  \"paste\": \"none\",\n  \"live\": false,\n  \"notify\": false,\n  \"max_seconds\": 20,\n  \"models_dir\": {models}\n}}\n"
        );
        fs::write(self.config_path(), json).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(bin());
        cmd.env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .arg("--config")
            .arg(self.config_path())
            .args(args);
        cmd
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        ChildGuard(Some(child))
    }
    fn kill(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

fn any_readable_input_device() -> bool {
    let Ok(entries) = fs::read_dir("/dev/input") else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name().to_string_lossy().starts_with("event") && File::open(e.path()).is_ok()
    })
}

#[test]
fn ptt_exits_zero_when_session_already_active() {
    let home = TempHome::new("active");
    home.write_config(None);

    // A live dummy process stands in for the active worker.
    let mut dummy = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let session = format!(
        "{{\"pid\": {}, \"state\": \"running\", \"started_at\": 0, \"model\": \"en-es-it-pt\"}}",
        dummy.id()
    );
    fs::write(home.state_dir().join("session.json"), session).unwrap();

    let out = home.command(&["ptt"]).output().unwrap();
    assert!(out.status.success(), "ptt exit: {:?}", out.status);
    assert!(
        out.stdout.is_empty(),
        "ptt should be silent when active: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    // Must not disturb the active session state.
    assert!(home.state_dir().join("session.json").exists());
    let _ = dummy.kill();
    let _ = dummy.wait();
}

#[test]
fn ptt_starts_and_external_cancel_ends_it_cleanly() {
    let real_home = std::env::var("HOME").unwrap_or_default();
    let models = PathBuf::from(&real_home).join(".local/share/qwerty-dictate/models");
    if !models.join("en-es-it-pt.tzf").exists() || !models.join("silero_vad.onnx").exists() {
        eprintln!(
            "skipping ptt integration test: models not present at {}",
            models.display()
        );
        return;
    }
    if !any_readable_input_device() {
        eprintln!("skipping ptt integration test: no readable /dev/input/event*");
        return;
    }

    let home = TempHome::new("cancel");
    home.write_config(Some(&models));

    let mut ptt = ChildGuard::new(
        home.command(&["ptt"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );

    // Wait until the worker wrote session.json in state "running".
    let session_file = home.state_dir().join("session.json");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(text) = fs::read_to_string(&session_file)
            && text.contains("\"running\"")
        {
            break;
        }
        if let Some(child) = ptt.0.as_mut()
            && let Ok(Some(status)) = child.try_wait()
        {
            // Could fail only if models/audio setup failed; surface it.
            panic!("ptt exited before session became running: {status}");
        }
        if Instant::now() > deadline {
            let _ = home.command(&["cancel"]).status();
            panic!("timed out waiting for session.json state=running");
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    // External cancel from another process must terminate ptt and clean state.
    let cancel = home.command(&["cancel"]).output().unwrap();
    assert!(
        cancel.status.success(),
        "cancel failed: {:?} {}",
        cancel.status,
        String::from_utf8_lossy(&cancel.stderr)
    );

    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(child) = ptt.0.as_mut()
            && let Some(status) = child.try_wait().unwrap()
        {
            ptt.0 = None;
            break Some(status);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let status = status.unwrap_or_else(|| {
        let _ = home.command(&["cancel"]).status();
        panic!("ptt did not exit after external cancel");
    });
    assert!(status.success(), "ptt exit after cancel: {status}");
    assert!(!session_file.exists(), "session.json should be removed");
}
