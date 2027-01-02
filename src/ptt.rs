//! Push-to-talk (PTT) release detection via raw Linux evdev events.
//!
//! Reads `/dev/input/event*` without EVIOCGRAB (read-only, no exclusive grab) and
//! waits for the release (`value == 0`) of the configured trigger keys
//! (LeftMeta/RightMeta/Space for qwerty-dictate, Alt/Space for hex-ptt).

#![allow(dead_code)]

use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::thread;

pub const EV_KEY: u16 = 1;
pub const KEY_LEFTALT: u16 = 56;
pub const KEY_SPACE: u16 = 57;
pub const KEY_RIGHTALT: u16 = 100;
pub const KEY_LEFTMETA: u16 = 125;
pub const KEY_RIGHTMETA: u16 = 126;

/// Default trigger codes for `qwerty-dictate ptt`: LeftMeta, RightMeta, Space.
pub const PTT_TRIGGER_CODES: &[u16] = &[KEY_LEFTMETA, KEY_RIGHTMETA, KEY_SPACE];

/// Trigger codes for `hex-ptt`: LeftAlt, RightAlt, Space.
pub const ALT_TRIGGER_CODES: &[u16] = &[KEY_LEFTALT, KEY_RIGHTALT, KEY_SPACE];

/// 64-bit Linux `struct input_event`: timeval (16 bytes) + type u16 + code u16 + value i32.
pub const INPUT_EVENT_SIZE: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputEvent {
    pub type_: u16,
    pub code: u16,
    pub value: i32,
}

/// Parse one 24-byte `struct input_event` (native endianness, 64-bit Linux).
pub fn parse_input_event(bytes: &[u8]) -> Option<InputEvent> {
    if bytes.len() != INPUT_EVENT_SIZE {
        return None;
    }
    let type_ = u16::from_ne_bytes([bytes[16], bytes[17]]);
    let code = u16::from_ne_bytes([bytes[18], bytes[19]]);
    let value = i32::from_ne_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some(InputEvent { type_, code, value })
}

/// Whether this event is the release of one of the given trigger key codes.
pub fn is_release_for(ev: &InputEvent, codes: &[u16]) -> bool {
    ev.type_ == EV_KEY && ev.value == 0 && codes.contains(&ev.code)
}

/// Whether this event is the release of a default PTT trigger key
/// (LeftMeta, RightMeta or Space).
pub fn is_ptt_release(ev: &InputEvent) -> bool {
    is_release_for(ev, PTT_TRIGGER_CODES)
}

pub fn is_release_bytes_for(bytes: &[u8], codes: &[u16]) -> bool {
    parse_input_event(bytes).is_some_and(|ev| is_release_for(&ev, codes))
}

pub fn is_ptt_release_bytes(bytes: &[u8]) -> bool {
    is_release_bytes_for(bytes, PTT_TRIGGER_CODES)
}

/// Encode an `input_event` (used by tests and helpers).
#[cfg(test)]
fn encode_input_event(ev: &InputEvent) -> [u8; INPUT_EVENT_SIZE] {
    let mut buf = [0u8; INPUT_EVENT_SIZE];
    buf[16..18].copy_from_slice(&ev.type_.to_ne_bytes());
    buf[18..20].copy_from_slice(&ev.code.to_ne_bytes());
    buf[20..24].copy_from_slice(&ev.value.to_ne_bytes());
    buf
}

fn list_event_devices() -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir("/dev/input") else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            name.to_string_lossy()
                .starts_with("event")
                .then(|| entry.path())
        })
        .collect();
    paths.sort();
    paths
}

/// Spawn one blocking reader thread per readable `/dev/input/event*`.
/// Sends `()` once when a release of any of `codes` is seen on any device.
/// Returns an error if no input device could be opened.
pub fn spawn_release_listeners_for(codes: &[u16]) -> Result<Receiver<()>, String> {
    let (tx, rx) = channel::<()>();
    let codes = codes.to_vec();
    let mut opened = 0usize;
    for path in list_event_devices() {
        let Ok(mut file) = File::open(&path) else {
            continue;
        };
        opened += 1;
        let tx = tx.clone();
        let codes = codes.clone();
        thread::spawn(move || {
            let mut buf = [0u8; INPUT_EVENT_SIZE];
            loop {
                let mut filled = 0;
                while filled < buf.len() {
                    match file.read(&mut buf[filled..]) {
                        Ok(0) => return,
                        Ok(n) => filled += n,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => return,
                    }
                }
                if is_release_bytes_for(&buf, &codes) {
                    let _ = tx.send(());
                    return;
                }
            }
        });
    }
    if opened == 0 {
        return Err(
            "no se pudo abrir ningún /dev/input/event* legible (¿el usuario está en el grupo input?)"
                .to_string(),
        );
    }
    Ok(rx)
}

/// Default listeners for qwerty-dictate: Meta/Space releases.
pub fn spawn_release_listeners() -> Result<Receiver<()>, String> {
    spawn_release_listeners_for(PTT_TRIGGER_CODES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_24_byte_input_event() {
        let ev = InputEvent {
            type_: EV_KEY,
            code: KEY_LEFTMETA,
            value: 0,
        };
        let bytes = encode_input_event(&ev);
        assert_eq!(parse_input_event(&bytes), Some(ev));
        assert!(parse_input_event(&bytes[..20]).is_none());
        assert!(parse_input_event(&[0u8; 25]).is_none());
    }

    #[test]
    fn detects_meta_and_space_releases() {
        for code in [KEY_LEFTMETA, KEY_RIGHTMETA, KEY_SPACE] {
            let release = InputEvent {
                type_: EV_KEY,
                code,
                value: 0,
            };
            assert!(is_ptt_release_bytes(&encode_input_event(&release)));
            assert!(is_ptt_release(&release));
        }
    }

    #[test]
    fn ignores_press_repeat_other_keys_and_other_types() {
        // press (value 1) ignored
        let press = InputEvent {
            type_: EV_KEY,
            code: KEY_LEFTMETA,
            value: 1,
        };
        assert!(!is_ptt_release(&press));
        // key repeat (value 2) ignored
        let repeat = InputEvent {
            type_: EV_KEY,
            code: KEY_SPACE,
            value: 2,
        };
        assert!(!is_ptt_release(&repeat));
        // other keys ignored
        for code in [30, 31, 42, 58, 127] {
            let ev = InputEvent {
                type_: EV_KEY,
                code,
                value: 0,
            };
            assert!(!is_ptt_release(&ev), "code {code}");
        }
        // other event types ignored (EV_SYN=0, EV_REL=2)
        for type_ in [0, 2, 3, 4] {
            let ev = InputEvent {
                type_,
                code: KEY_SPACE,
                value: 0,
            };
            assert!(!is_ptt_release(&ev), "type {type_}");
        }
    }

    #[test]
    fn detects_alt_releases_for_hex_ptt() {
        for code in [KEY_LEFTALT, KEY_RIGHTALT, KEY_SPACE] {
            let release = InputEvent {
                type_: EV_KEY,
                code,
                value: 0,
            };
            assert!(is_release_for(&release, ALT_TRIGGER_CODES));
            assert!(is_release_bytes_for(
                &encode_input_event(&release),
                ALT_TRIGGER_CODES
            ));
        }
        // Meta is not part of the Alt trigger set (and vice versa).
        let meta = InputEvent {
            type_: EV_KEY,
            code: KEY_LEFTMETA,
            value: 0,
        };
        assert!(!is_release_for(&meta, ALT_TRIGGER_CODES));
        let alt = InputEvent {
            type_: EV_KEY,
            code: KEY_LEFTALT,
            value: 0,
        };
        assert!(!is_release_for(&alt, PTT_TRIGGER_CODES));
        // Press/repeat and other keys ignored for Alt triggers too.
        for value in [1, 2] {
            let ev = InputEvent {
                type_: EV_KEY,
                code: KEY_LEFTALT,
                value,
            };
            assert!(!is_release_for(&ev, ALT_TRIGGER_CODES));
        }
        let other = InputEvent {
            type_: EV_KEY,
            code: 42,
            value: 0,
        };
        assert!(!is_release_for(&other, ALT_TRIGGER_CODES));
        // Default Meta/Space wrapper still works.
        for code in [KEY_LEFTMETA, KEY_RIGHTMETA, KEY_SPACE] {
            let release = InputEvent {
                type_: EV_KEY,
                code,
                value: 0,
            };
            assert!(is_ptt_release(&release));
            assert!(is_ptt_release_bytes(&encode_input_event(&release)));
        }
    }
}
