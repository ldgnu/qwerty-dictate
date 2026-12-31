//! Best-effort desktop notifications via `notify-send`.
//!
//! Messages are built as pure values and delivery is abstracted behind [`Notifier`]
//! so the logic can be tested without a running notification daemon.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const APP_NAME: &str = "qwerty-dictate";
pub const MAX_SUMMARY_CHARS: usize = 80;
const NOTIFY_TIMEOUT_MS: u64 = 2500;
const SEND_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Urgency {
    Normal,
    Critical,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub summary: String,
    pub body: String,
    pub urgency: Urgency,
}

pub trait Notifier {
    fn send(&mut self, notification: &Notification);
}

/// Real best-effort sender: spawns `notify-send`, silences all streams, never fails
/// and kills it if it hangs longer than ~1 s.
pub struct SystemNotifier;

impl Notifier for SystemNotifier {
    fn send(&mut self, notification: &Notification) {
        let mut cmd = Command::new("notify-send");
        cmd.args(["-a", APP_NAME, "-t", &NOTIFY_TIMEOUT_MS.to_string()]);
        if notification.urgency == Urgency::Critical {
            cmd.args(["-u", "critical"]);
        }
        cmd.arg(&notification.summary);
        if !notification.body.is_empty() {
            cmd.arg(&notification.body);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let Ok(mut child) = cmd.spawn() else {
            return;
        };
        let deadline = Instant::now() + SEND_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
            }
        }
    }
}

/// Test/no-op notifier.
#[allow(dead_code)]
pub struct NoopNotifier;

impl Notifier for NoopNotifier {
    fn send(&mut self, _notification: &Notification) {}
}

/// Send only when notifications are enabled in config.
pub fn send_if<N: Notifier>(notifier: &mut N, enabled: bool, notification: Notification) {
    if enabled {
        notifier.send(&notification);
    }
}

/// Short one-line summary of the final text (first 80 chars), or a placeholder.
pub fn summarize_text(text: &str) -> String {
    let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        return "Sin texto reconocido.".to_string();
    }
    if cleaned.chars().count() <= MAX_SUMMARY_CHARS {
        cleaned
    } else {
        let mut out: String = cleaned.chars().take(MAX_SUMMARY_CHARS).collect();
        out.push('…');
        out
    }
}

pub fn start_notification() -> Notification {
    Notification {
        summary: "Dictando".to_string(),
        body: "Hablá ahora. Alt+V termina, Alt+Shift+V cancela.".to_string(),
        urgency: Urgency::Normal,
    }
}

pub fn done_notification(final_text: &str) -> Notification {
    Notification {
        summary: "Dictado listo".to_string(),
        body: summarize_text(final_text),
        urgency: Urgency::Normal,
    }
}

pub fn cancelled_notification() -> Notification {
    Notification {
        summary: "Dictado cancelado.".to_string(),
        body: String::new(),
        urgency: Urgency::Normal,
    }
}

pub fn error_notification(message: &str) -> Notification {
    let body = summarize_text(message);
    Notification {
        summary: "Error de dictado".to_string(),
        body,
        urgency: Urgency::Critical,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RecordingNotifier {
        sent: Vec<Notification>,
    }

    impl Notifier for RecordingNotifier {
        fn send(&mut self, notification: &Notification) {
            self.sent.push(notification.clone());
        }
    }

    #[test]
    fn start_message_has_shortcuts() {
        let n = start_notification();
        assert_eq!(n.summary, "Dictando");
        assert!(n.body.contains("Alt+V"));
        assert!(n.body.contains("Alt+Shift+V"));
        assert_eq!(n.urgency, Urgency::Normal);
    }

    #[test]
    fn done_message_truncates_and_handles_empty() {
        let short = done_notification("Hola mundo.");
        assert_eq!(short.summary, "Dictado listo");
        assert_eq!(short.body, "Hola mundo.");

        let empty = done_notification("   \n\t ");
        assert_eq!(empty.body, "Sin texto reconocido.");

        let long = "a".repeat(120);
        let truncated = done_notification(&long);
        assert_eq!(truncated.body.chars().count(), MAX_SUMMARY_CHARS + 1);
        assert!(truncated.body.ends_with('…'));
        assert_eq!(
            truncated
                .body
                .chars()
                .take(MAX_SUMMARY_CHARS)
                .collect::<String>(),
            "a".repeat(MAX_SUMMARY_CHARS)
        );

        // Whitespace is collapsed before truncating.
        let messy = format!("  hola   mundo \n {}", "b".repeat(100));
        let n = done_notification(&messy);
        assert!(n.body.starts_with("hola mundo b"));
        assert!(n.body.ends_with('…'));
    }

    #[test]
    fn cancel_and_error_messages() {
        let cancel = cancelled_notification();
        assert_eq!(cancel.summary, "Dictado cancelado.");
        assert!(cancel.body.is_empty());
        assert_eq!(cancel.urgency, Urgency::Normal);

        let err = error_notification("models missing in /tmp/models");
        assert_eq!(err.summary, "Error de dictado");
        assert_eq!(err.body, "models missing in /tmp/models");
        assert_eq!(err.urgency, Urgency::Critical);

        let long_err = error_notification(&"x".repeat(200));
        assert!(long_err.body.ends_with('…'));
        assert_eq!(long_err.body.chars().count(), MAX_SUMMARY_CHARS + 1);
    }

    #[test]
    fn send_if_respects_enabled_flag() {
        let mut rec = RecordingNotifier { sent: Vec::new() };
        send_if(&mut rec, true, done_notification("texto"));
        send_if(&mut rec, false, cancelled_notification());
        send_if(&mut rec, true, start_notification());
        assert_eq!(rec.sent.len(), 2);
        assert_eq!(rec.sent[0].summary, "Dictado listo");
        assert_eq!(rec.sent[1].summary, "Dictando");
    }
}
