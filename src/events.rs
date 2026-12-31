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
                    if let Some(ref mut replaced) = self.replaced {
                        replaced.extend(words.iter().cloned());
                    } else {
                        self.committed.extend(words.iter().cloned());
                    }
                    self.clear_partial();
                }
                Event::Replace(words) => {
                    self.replaced = Some(words.clone());
                    self.clear_partial();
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

    /// Current partial display: committed (or replaced) words plus the open re-decode
    /// and streaming tail. Commit/Replace clear the partials, so no word is duplicated.
    pub fn partial_text(&self) -> String {
        let mut all = match &self.replaced {
            Some(words) => words.clone(),
            None => self.committed.clone(),
        };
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
    fn commit_and_replace_clear_partial() {
        let mut t = Transcript::new();
        t.feed(&[Event::Commit(vec![w("hola", false)])]);
        t.feed(&[Event::Partial {
            open: vec![w("como", false)],
            tail: vec![w("estas", false)],
        }]);
        assert_eq!(t.partial_text(), "hola como estas");
        t.feed(&[Event::Commit(vec![w("como", false), w("estas", false)])]);
        assert_eq!(t.partial_text(), "hola como estas");
        assert_eq!(t.final_text(), "hola como estas");
        // Replace supersedes commits and clears stale partials.
        t.feed(&[Event::Partial {
            open: vec![w("viejo", false)],
            tail: vec![],
        }]);
        t.feed(&[Event::Replace(vec![w("Hola", false), w("mundo.", false)])]);
        assert_eq!(t.final_text(), "Hola mundo.");
        assert_eq!(t.partial_text(), "Hola mundo.");
        // A later Commit continues the replaced text instead of being hidden.
        t.feed(&[Event::Commit(vec![w("fin", false)])]);
        assert_eq!(t.final_text(), "Hola mundo. fin");
        assert_eq!(t.partial_text(), "Hola mundo. fin");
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
