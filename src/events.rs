//! Accumulate TinyASR streaming events into final and partial text.

use tinyasr::{Event, Word};

/// Join words the way TinyASR expects: a space before each word except when `join` is true,
/// then trim.
pub fn join_words(words: &[Word]) -> String {
    let mut out = String::new();
    for w in words {
        if w.text.is_empty() {
            continue;
        }
        if !out.is_empty() && !w.join {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
    out.trim().to_string()
}

#[derive(Default, Debug)]
pub struct Transcript {
    committed: Vec<Word>,
    replaced: Option<Vec<Word>>,
    partial_open: Vec<Word>,
    partial_tail: Vec<Word>,
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed events returned by `Session::push` or `Session::finish`.
    pub fn feed(&mut self, events: &[Event]) {
        for ev in events {
            match ev {
                Event::Commit(words) => {
                    self.committed.extend(words.iter().cloned());
                }
                Event::Replace(words) => {
                    self.replaced = Some(words.clone());
                }
                Event::Partial { open, tail } => {
                    self.partial_open = open.clone();
                    self.partial_tail = tail.clone();
                }
                Event::Eou { .. } => {}
            }
        }
    }

    /// Final text: `Replace` supersedes every `Commit`; otherwise all commits joined.
    pub fn final_text(&self) -> String {
        match &self.replaced {
            Some(words) => join_words(words),
            None => join_words(&self.committed),
        }
    }

    /// Current partial display: committed words plus the open re-decode and streaming tail.
    pub fn partial_text(&self) -> String {
        let mut all = self.committed.clone();
        all.extend(self.partial_open.iter().cloned());
        all.extend(self.partial_tail.iter().cloned());
        join_words(&all)
    }

    pub fn clear_partial(&mut self) {
        self.partial_open.clear();
        self.partial_tail.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(text: &str, join: bool) -> Word {
        Word {
            text: text.to_string(),
            start: 0.0,
            end: 0.0,
            join,
        }
    }

    #[test]
    fn joins_with_spaces_unless_join_flag() {
        let words = vec![
            w("hola", false),
            w("mundo", false),
            w(",", true),
            w("que", false),
            w("tal", false),
        ];
        assert_eq!(join_words(&words), "hola mundo, que tal");
        assert_eq!(join_words(&[]), "");
        assert_eq!(join_words(&[w("  solo  ", false)]), "solo");
    }

    #[test]
    fn commits_partials_and_replace() {
        let mut t = Transcript::new();
        t.feed(&[
            Event::Partial {
                open: vec![w("hola", false)],
                tail: vec![w("mun", false), w("do", true)],
            },
            Event::Eou { at: 1.0, p: 0.9 },
        ]);
        assert_eq!(t.partial_text(), "hola mundo");
        assert_eq!(t.final_text(), "");

        t.feed(&[Event::Commit(vec![w("hola", false), w("mundo", false)])]);
        t.feed(&[Event::Partial {
            open: vec![w("como", false)],
            tail: vec![w("estas", false)],
        }]);
        assert_eq!(t.partial_text(), "hola mundo como estas");
        assert_eq!(t.final_text(), "hola mundo");

        t.feed(&[Event::Commit(vec![w("como", false), w("estas", false)])]);
        assert_eq!(t.final_text(), "hola mundo como estas");

        t.feed(&[Event::Replace(vec![w("Hola", false), w("mundo.", false)])]);
        assert_eq!(t.final_text(), "Hola mundo.");
    }

    #[test]
    fn join_flag_on_first_ignored() {
        let mut t = Transcript::new();
        t.feed(&[Event::Commit(vec![
            w("a", true),
            w("b", true),
            w("c", false),
        ])]);
        assert_eq!(t.final_text(), "ab c");
        t.feed(&[Event::Commit(vec![w("d", true)])]);
        assert_eq!(t.final_text(), "ab cd");
    }
}
