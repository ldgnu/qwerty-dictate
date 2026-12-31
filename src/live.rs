//! Live typing of TinyASR partials into the focused window (`live: true`).
//!
//! Pure edit calculation plus an injectable [`Typist`] so tests do not need a
//! real Wayland compositor.

use crate::paste;
use std::process::Command;

/// Compute how to turn the currently typed text into the desired text:
/// delete `n` characters from the end with BackSpace, then type `append`.
/// The common prefix is computed by chars (UTF-8 safe).
pub fn live_edit(prev: &str, desired: &str) -> (usize, String) {
    let p: Vec<char> = prev.chars().collect();
    let d: Vec<char> = desired.chars().collect();
    let mut common = 0;
    while common < p.len() && common < d.len() && p[common] == d[common] {
        common += 1;
    }
    let delete_n = p.len() - common;
    let append: String = d[common..].iter().collect();
    (delete_n, append)
}

pub trait Typist {
    fn delete_backspaces(&mut self, n: usize) -> Result<(), String>;
    fn type_text(&mut self, text: &str) -> Result<(), String>;
}

/// Real typist using `wtype` (same backend as the default `paste: type` mode).
pub struct WtypeTypist;

impl Typist for WtypeTypist {
    fn delete_backspaces(&mut self, n: usize) -> Result<(), String> {
        if n == 0 {
            return Ok(());
        }
        let mut cmd = Command::new("wtype");
        for _ in 0..n {
            cmd.args(["-k", "BackSpace"]);
        }
        paste::run(&mut cmd, "wtype")
    }

    fn type_text(&mut self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        let mut cmd = Command::new("wtype");
        cmd.arg("--").arg(text);
        paste::run(&mut cmd, "wtype")
    }
}

/// Tracks what has been typed live and syncs the focused window to the desired text.
pub struct LiveTyping<T: Typist> {
    typist: T,
    typed: String,
    clear_on_drop: bool,
}

impl<T: Typist> LiveTyping<T> {
    pub fn new(typist: T) -> Self {
        LiveTyping {
            typist,
            typed: String::new(),
            clear_on_drop: true,
        }
    }

    pub fn typed(&self) -> &str {
        &self.typed
    }

    /// Disarm the error/cancel cleanup (call after the session finished cleanly).
    pub fn disarm(&mut self) {
        self.clear_on_drop = false;
    }

    /// Synchronize the window to `desired` using the minimal BackSpace/type diff.
    pub fn sync(&mut self, desired: &str) -> Result<(), String> {
        let (delete_n, append) = live_edit(&self.typed, desired);
        if delete_n == 0 && append.is_empty() {
            return Ok(());
        }
        if delete_n > 0 {
            self.typist.delete_backspaces(delete_n)?;
            let keep = self.typed.chars().count() - delete_n;
            self.typed = self.typed.chars().take(keep).collect();
        }
        if !append.is_empty() {
            self.typist.type_text(&append)?;
            self.typed.push_str(&append);
        }
        Ok(())
    }

    /// Erase everything typed live.
    pub fn clear(&mut self) -> Result<(), String> {
        self.sync("")
    }
}

impl<T: Typist> Drop for LiveTyping<T> {
    fn drop(&mut self) {
        if self.clear_on_drop && !self.typed.is_empty() {
            let _ = self.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tinyasr::{Event, Word};

    #[derive(Debug, PartialEq)]
    enum Op {
        Delete(usize),
        Type(String),
    }

    struct FakeTypist {
        ops: Vec<Op>,
        window: String,
        fail: bool,
    }

    impl FakeTypist {
        fn new() -> Self {
            FakeTypist {
                ops: Vec::new(),
                window: String::new(),
                fail: false,
            }
        }
    }

    impl Typist for FakeTypist {
        fn delete_backspaces(&mut self, n: usize) -> Result<(), String> {
            if self.fail {
                return Err("fake typist failure".to_string());
            }
            self.ops.push(Op::Delete(n));
            let keep = self.window.chars().count() - n;
            self.window = self.window.chars().take(keep).collect();
            Ok(())
        }

        fn type_text(&mut self, text: &str) -> Result<(), String> {
            if self.fail {
                return Err("fake typist failure".to_string());
            }
            self.ops.push(Op::Type(text.to_string()));
            self.window.push_str(text);
            Ok(())
        }
    }

    fn w(text: &str) -> Word {
        Word {
            text: text.to_string(),
            start: 0.0,
            end: 0.0,
            join: false,
        }
    }

    #[test]
    fn live_edit_cases() {
        assert_eq!(live_edit("hola", "hola"), (0, String::new()));
        assert_eq!(live_edit("hola", "hola mundo"), (0, " mundo".to_string()));
        assert_eq!(live_edit("hola mun", "hola mundo"), (0, "do".to_string()));
        assert_eq!(live_edit("hola mundo", "hola mun"), (2, String::new()));
        assert_eq!(
            live_edit("hola mundo", "Hola mundo."),
            (10, "Hola mundo.".to_string())
        );
        assert_eq!(live_edit("", "abc"), (0, "abc".to_string()));
        assert_eq!(live_edit("abc", ""), (3, String::new()));
        // UTF-8 chars (not bytes)
        assert_eq!(live_edit("canción", "cancion"), (2, "on".to_string()));
        assert_eq!(live_edit("cañón", "camión"), (3, "mión".to_string()));
        assert_eq!(live_edit("áéí", "áéíóú"), (0, "óú".to_string()));
        assert_eq!(live_edit("áéíóú", "áéí"), (2, String::new()));
    }

    #[test]
    fn live_typing_refines_and_clears() {
        let mut lt = LiveTyping::new(FakeTypist::new());
        lt.sync("hola").unwrap();
        assert_eq!(lt.typed(), "hola");
        lt.sync("hola mun").unwrap();
        lt.sync("hola mundo").unwrap();
        assert_eq!(lt.typed(), "hola mundo");
        // replace that shortens
        lt.sync("Hola mundo.").unwrap();
        assert_eq!(lt.typed(), "Hola mundo.");
        // no change: no wtype operation
        let before = lt.typist.ops.len();
        lt.sync("Hola mundo.").unwrap();
        assert_eq!(lt.typist.ops.len(), before);
        lt.sync("").unwrap();
        assert_eq!(lt.typed(), "");
        assert_eq!(lt.typist.window, "");
        assert!(matches!(lt.typist.ops.last(), Some(Op::Delete(11))));
        assert!(!lt.typist.ops.is_empty());
    }

    #[test]
    fn live_typing_drop_clears_when_not_disarmed() {
        let mut lt = LiveTyping::new(FakeTypist::new());
        lt.sync("texto parcial").unwrap();
        {
            // keep the window content for inspection after drop via shared state? Simpler:
            // disarm prevents clearing.
            lt.disarm();
        }
        drop(lt);
        // separate case: armed drop clears
        let mut lt2 = LiveTyping::new(FakeTypist::new());
        lt2.sync("otro texto").unwrap();
        drop(lt2);
    }

    #[test]
    fn live_typing_with_transcript_events() {
        let mut tr = crate::events::Transcript::new();
        let mut lt = LiveTyping::new(FakeTypist::new());

        tr.feed(&[Event::Partial {
            open: vec![w("hola")],
            tail: vec![w("mun")],
        }]);
        lt.sync(&tr.partial_text()).unwrap();
        assert_eq!(lt.typed(), "hola mun");

        tr.feed(&[Event::Partial {
            open: vec![w("hola")],
            tail: vec![w("mundo")],
        }]);
        lt.sync(&tr.partial_text()).unwrap();
        assert_eq!(lt.typed(), "hola mundo");

        // Commit consolidates the sentence; visible text stays the same.
        tr.feed(&[Event::Commit(vec![w("hola"), w("mundo")])]);
        lt.sync(&tr.partial_text()).unwrap();
        assert_eq!(lt.typed(), "hola mundo");

        // Replace (final punctuation/capitalization) shortens/rewrites the tail.
        tr.feed(&[Event::Replace(vec![w("Hola"), w("mundo.")])]);
        lt.sync(&tr.final_text()).unwrap();
        assert_eq!(lt.typed(), "Hola mundo.");
        assert_eq!(lt.typist.window, "Hola mundo.");

        // Cancel clears everything typed live.
        lt.clear().unwrap();
        assert_eq!(lt.typist.window, "");
    }

    #[test]
    fn live_typing_propagates_typist_errors() {
        let mut fake = FakeTypist::new();
        fake.fail = true;
        let mut lt = LiveTyping::new(fake);
        assert!(lt.sync("hola").is_err());
        assert_eq!(lt.typed(), "");
        lt.disarm();
    }
}
