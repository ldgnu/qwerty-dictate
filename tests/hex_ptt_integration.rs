//! Integration tests for `hex-ptt` using a fake `hex` executable (no real Hex).

use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_hex-ptt")
}

struct Temp {
    dir: PathBuf,
    hex_bin: PathBuf,
    state_file: PathBuf,
    log_file: PathBuf,
}

impl Temp {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("hex-ptt-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let hex_bin = dir.join("hex");
        let script = r#"#!/bin/sh
STATE_FILE="${FAKE_HEX_STATE:?}"
LOG_FILE="${FAKE_HEX_LOG:?}"
echo "$@" >> "$LOG_FILE"
if [ -n "${FAKE_HEX_DOWN:-}" ]; then
    exit 3
fi
case "$1" in
    status)
        printf '{"capture":{"state":"%s"}}\n' "$(cat "$STATE_FILE")"
        exit 0
        ;;
    dictation)
        case "$2" in
            start)
                printf 'recording\n' > "$STATE_FILE"
                exit 0
                ;;
            stop|cancel)
                printf 'idle\n' > "$STATE_FILE"
                exit 0
                ;;
        esac
        exit 0
        ;;
esac
exit 0
"#;
        fs::write(&hex_bin, script).unwrap();
        fs::set_permissions(&hex_bin, fs::Permissions::from_mode(0o755)).unwrap();
        let state_file = dir.join("state");
        let log_file = dir.join("log");
        fs::write(&state_file, "idle\n").unwrap();
        fs::write(&log_file, "").unwrap();
        Temp {
            dir,
            hex_bin,
            state_file,
            log_file,
        }
    }

    fn state(&self) -> String {
        fs::read_to_string(&self.state_file)
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    fn set_state(&self, s: &str) {
        fs::write(&self.state_file, format!("{s}\n")).unwrap();
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.log_file).unwrap_or_default()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(bin());
        let path = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{}:{path}", self.dir.display()))
            .env("FAKE_HEX_STATE", &self.state_file)
            .env("FAKE_HEX_LOG", &self.log_file)
            .args(args)
            .stdin(Stdio::null());
        cmd
    }

    fn fake_hex(&self, args: &[&str]) {
        let status = Command::new(&self.hex_bin)
            .args(args)
            .env("FAKE_HEX_STATE", &self.state_file)
            .env("FAKE_HEX_LOG", &self.log_file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn kill(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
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
fn errors_clearly_when_hex_is_not_running() {
    let temp = Temp::new("down");
    let out = temp
        .command(&[])
        .env("FAKE_HEX_DOWN", "1")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no está corriendo"), "{err}");
    assert!(!temp.log().contains("dictation"));
}

#[test]
fn exits_zero_without_touching_hex_when_already_recording() {
    let temp = Temp::new("recording");
    temp.set_state("recording");
    let out = temp.command(&[]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let log = temp.log();
    assert!(log.contains("status --json"), "{log}");
    assert!(!log.contains("dictation start"), "{log}");
    assert!(!log.contains("dictation stop"), "{log}");
    assert_eq!(temp.state(), "recording");
}

#[test]
fn starts_and_exits_when_recording_ends_externally() {
    if !any_readable_input_device() {
        eprintln!("skipping: no readable /dev/input/event*");
        return;
    }
    let temp = Temp::new("external-cancel");
    let mut ptt = ChildGuard(Some(
        temp.command(&[])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    ));
    let deadline = Instant::now() + Duration::from_secs(3);
    while temp.state() != "recording" {
        if Instant::now() > deadline {
            panic!("hex-ptt did not start recording");
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    // External `hex dictation cancel` while hex-ptt waits.
    temp.fake_hex(&["dictation", "cancel"]);
    let deadline = Instant::now() + Duration::from_secs(4);
    let status = loop {
        if let Some(child) = ptt.0.as_mut()
            && let Some(st) = child.try_wait().unwrap()
        {
            ptt.0 = None;
            break st;
        }
        if Instant::now() > deadline {
            temp.fake_hex(&["dictation", "cancel"]);
            panic!("hex-ptt did not exit after external cancel");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0));
    let log = temp.log();
    assert!(log.contains("dictation start"), "{log}");
    assert!(!log.contains("dictation stop"), "{log}");
    assert_eq!(temp.state(), "idle");
}

#[test]
fn signal_cancels_the_recording() {
    if !any_readable_input_device() {
        eprintln!("skipping: no readable /dev/input/event*");
        return;
    }
    let temp = Temp::new("signal");
    let mut ptt = ChildGuard(Some(
        temp.command(&[])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    ));
    let deadline = Instant::now() + Duration::from_secs(3);
    while temp.state() != "recording" {
        if Instant::now() > deadline {
            panic!("hex-ptt did not start recording");
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let pid = ptt.0.as_ref().unwrap().id();
    let st = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .unwrap();
    assert!(st.success());
    let deadline = Instant::now() + Duration::from_secs(4);
    let status = loop {
        if let Some(child) = ptt.0.as_mut()
            && let Some(st) = child.try_wait().unwrap()
        {
            ptt.0 = None;
            break st;
        }
        if Instant::now() > deadline {
            panic!("hex-ptt did not exit after SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(143));
    assert!(temp.log().contains("dictation cancel"));
    assert_eq!(temp.state(), "idle");
}

#[test]
fn help_flag_prints_usage() {
    let temp = Temp::new("help");
    let out = temp.command(&["--help"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("USO"));
}
