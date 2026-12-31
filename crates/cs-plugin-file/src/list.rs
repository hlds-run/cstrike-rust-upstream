//! The player's plugins, in the order they run: `plugins.txt` in the plugins' folder, which the
//! launcher keeps. A line for each: `on` or `off`, the file's SHA-256 as the player let it run,
//! its name.

use std::path::Path;

/// The list's file.
const FILE: &str = "plugins.txt";

/// A plugin's file the player knows of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub on: bool,
    pub digest: String,
    pub file: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct List(pub Vec<Entry>);

impl List {
    /// The list in the plugins' folder `dir`; empty without one.
    pub fn load(dir: &Path) -> List {
        std::fs::read_to_string(dir.join(FILE)).map_or_else(|_| List::default(), |text| List::parse(&text))
    }

    /// Writes the list anew, whole or not at all.
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let part = dir.join(format!("{FILE}.part"));
        std::fs::write(&part, self.text()).and_then(|()| std::fs::rename(&part, dir.join(FILE)))
    }

    /// The lines that make sense: a file's plain name, once each.
    pub fn parse(text: &str) -> List {
        let mut list = List::default();
        for line in text.lines() {
            let mut words = line.trim().splitn(3, ' ');
            let (Some(state @ ("on" | "off")), Some(digest), Some(file)) = (words.next(), words.next(), words.next()) else { continue };
            let plain = !file.contains(['/', '\\', ':']) && !file.starts_with('.');
            if plain && digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()) && list.get(file).is_none() {
                list.0.push(Entry { on: state == "on", digest: digest.to_ascii_lowercase(), file: file.to_owned() });
            }
        }
        list
    }

    pub fn text(&self) -> String {
        self.0.iter().map(|e| format!("{} {} {}\n", if e.on { "on" } else { "off" }, e.digest, e.file)).collect()
    }

    pub fn get(&self, file: &str) -> Option<&Entry> {
        self.0.iter().find(|e| e.file.eq_ignore_ascii_case(file))
    }

    /// Whether the player lets `file` run as it is now.
    pub fn allows(&self, file: &str, digest: &str) -> bool {
        self.get(file).is_some_and(|e| e.on && e.digest == digest)
    }

    /// The player's word on `file` as it is now; a new one runs after the others.
    pub fn set(&mut self, file: &str, digest: &str, on: bool) {
        match self.0.iter_mut().find(|e| e.file.eq_ignore_ascii_case(file)) {
            Some(e) => (e.on, e.digest) = (on, digest.to_owned()),
            None => self.0.push(Entry { on, digest: digest.to_owned(), file: file.to_owned() }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_file_the_player_let_run_as_it_is_runs() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let mut list = List::parse(&format!("on {a} cs2.dll\noff {b} netgraph.dll\non {b} ../evil.dll\non {b} c:evil.dll\non short x.dll\nyes {b} y.dll\non {b} CS2.dll\n"));
        assert_eq!(list.0.len(), 2, "{list:?}");
        assert!(list.allows("cs2.dll", &a));
        assert!(!list.allows("cs2.dll", &b), "it is not the same any more");
        assert!(!list.allows("netgraph.dll", &b), "off");
        assert!(!list.allows("new.dll", &a), "new");
        list.set("netgraph.dll", &a, true);
        list.set("my own.dll", &b, true);
        assert!(list.allows("netgraph.dll", &a) && list.allows("my own.dll", &b));
        assert_eq!(List::parse(&list.text()), list);
        assert_eq!(list.0.iter().map(|e| e.file.as_str()).collect::<Vec<_>>(), ["cs2.dll", "netgraph.dll", "my own.dll"], "the order stays");
    }
}
