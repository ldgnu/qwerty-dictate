//! Text insertion into the focused Wayland window.

use crate::config::PasteMode;
use std::io::Write;
use std::process::{Command, Stdio};

pub fn paste_text(mode: PasteMode, text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Ok(());
    }
    match mode {
        PasteMode::None => Ok(()),
        PasteMode::Type => run(Command::new("wtype").arg("--").arg(text), "wtype"),
        PasteMode::Clipboard => wl_copy(text),
        PasteMode::CtrlV => {
            wl_copy(text)?;
            // wtype -M ctrl v -m ctrl: hold ctrl, type v, release ctrl.
            run(
                Command::new("wtype").args(["-M", "ctrl", "-k", "v", "-m", "ctrl"]),
                "wtype",
            )
        }
    }
}

fn wl_copy(text: &str) -> Result<(), String> {
    let mut child = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run wl-copy: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| format!("wl-copy stdin: {e}"))?;
    }
    check_status(child, "wl-copy")
}

pub(crate) fn run(cmd: &mut Command, name: &str) -> Result<(), String> {
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {name}: {e}"))?;
    check_status(child, name)
}

fn check_status(child: std::process::Child, name: &str) -> Result<(), String> {
    let out = child
        .wait_with_output()
        .map_err(|e| format!("{name} failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{name} exited with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_text_is_noop_for_every_mode() {
        for mode in [
            PasteMode::Type,
            PasteMode::CtrlV,
            PasteMode::Clipboard,
            PasteMode::None,
        ] {
            assert!(paste_text(mode, "   ").is_ok());
        }
    }
}
