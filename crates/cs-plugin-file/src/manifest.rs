//! What a plugin says of itself, as text in its file: found there without the file being
//! loaded.

/// What the text starts with.
const START: &str = "cstrike-plugin 1\n";
/// The longest text.
const MAX: usize = 4096;
/// How many times one may start before the file is given up: a plugin's has it once, and one full
/// of beginnings would be read for minutes.
const STARTS: usize = 16;

/// A plugin's own words (`cstrike_engine::plugin!` writes them into its file).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    /// The build of the game it is made for: only with the same one does it understand the
    /// game's types as the game does.
    pub abi: String,
    /// The name its crate has, which its settings, its folder and its file go by.
    pub id: String,
    /// What the player knows it by, its version, a line on what it does.
    pub name: String,
    pub version: String,
    pub about: String,
}

impl Manifest {
    /// The first whole one in a file's bytes.
    pub fn find(bytes: &[u8]) -> Option<Manifest> {
        let mut rest = bytes;
        for _ in 0..STARTS {
            let at = position(rest, START)? + START.len();
            rest = &rest[at..];
            let text = &rest[..rest.len().min(MAX)];
            if let Some(found) = text.iter().position(|&b| b == 0).and_then(|end| Manifest::parse(std::str::from_utf8(&text[..end]).ok()?)) {
                return Some(found);
            }
        }
        None
    }

    /// `key value` lines; the build, the id and the name have to be there.
    fn parse(text: &str) -> Option<Manifest> {
        let get = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(' ')).map(str::trim).filter(|v| !v.contains(char::is_control));
        let said = |key: &str| get(key).filter(|v| !v.is_empty()).map(str::to_owned);
        let id = said("id").filter(|id| id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))?;
        Some(Manifest { abi: said("abi")?, id, name: said("name")?, version: said("version").unwrap_or_default(), about: said("about").unwrap_or_default() })
    }
}

/// Where `text` first is in `bytes`.
fn position(bytes: &[u8], text: &str) -> Option<usize> {
    let (first, rest) = text.as_bytes().split_first()?;
    let mut at = 0;
    loop {
        at += bytes.get(at..)?.iter().position(|b| b == first)?;
        if bytes.get(at + 1..)?.starts_with(rest) {
            return Some(at);
        }
        at += 1;
    }
}

/// The text's parts.
const fn parts<'a>(abi: &'a str, id: &'a str, name: &'a str, version: &'a str, about: &'a str) -> [&'a str; 12] {
    [START, "abi ", abi, "\nid ", id, "\nname ", name, "\nversion ", version, "\nabout ", about, "\n\0"]
}

/// What the text in the engine's own library starts with.
const ENGINE: &str = "cstrike-engine 1\nabi ";

/// The build an engine's library says it is ([`engine_text`]).
pub fn engine_build(bytes: &[u8]) -> Option<String> {
    let at = position(bytes, ENGINE)? + ENGINE.len();
    let text = &bytes[at..bytes.len().min(at + 64)];
    let end = text.iter().position(|&b| b == 0)?;
    std::str::from_utf8(&text[..end]).ok().filter(|abi| !abi.is_empty() && !abi.contains(char::is_whitespace)).map(str::to_owned)
}

/// How long the engine's text is, of the build `abi`.
pub const fn engine_len(abi: &str) -> usize {
    ENGINE.len() + abi.len() + 1
}

/// The engine's text as its library has it.
pub const fn engine_text<const N: usize>(abi: &str) -> [u8; N] {
    let (mut out, mut n) = ([0; N], 0);
    while n < ENGINE.len() + abi.len() {
        out[n] = if n < ENGINE.len() { ENGINE.as_bytes()[n] } else { abi.as_bytes()[n - ENGINE.len()] };
        n += 1;
    }
    out
}

/// How long the text of these is ([`join`]).
pub const fn len(abi: &str, id: &str, name: &str, version: &str, about: &str) -> usize {
    let parts = parts(abi, id, name, version, about);
    let (mut n, mut i) = (0, 0);
    while i < parts.len() {
        n += parts[i].len();
        i += 1;
    }
    assert!(n < MAX, "a plugin's name and description are too long");
    n
}

/// The text of these as a plugin's file has it.
pub const fn join<const N: usize>(abi: &str, id: &str, name: &str, version: &str, about: &str) -> [u8; N] {
    let parts = parts(abi, id, name, version, about);
    let mut out = [0; N];
    let (mut n, mut i) = (0, 0);
    while i < parts.len() {
        let part = parts[i].as_bytes();
        let mut k = 0;
        while k < part.len() {
            out[n] = part[k];
            n += 1;
            k += 1;
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_are_found_whole_or_not_at_all() {
        let words = |text: &str| Manifest::find(format!("junk{START}{text}").as_bytes());
        assert_eq!(words("abi 1\nid a\nname A b\n\0").map(|m| m.name), Some("A b".to_owned()));
        assert_eq!(words("abi 1\nid a\nname A\n"), None, "no end");
        assert_eq!(words("abi 1\nid a\n\0"), None, "no name");
        assert_eq!(words("abi 1\nid ../a\nname A\n\0"), None, "an id is a folder's name too");
        assert_eq!(words("abi 1\nid a\nname A\u{1b}[2J\n\0"), None, "it is shown in a console");
        assert_eq!(words(&format!("abi 1\nid a\nname A\nabout {}\n\0", "x".repeat(MAX))), None);
        // Broken words before the real ones.
        let both = format!("{START}abi\0{START}abi 2\nid b\nname B\n\0");
        assert_eq!(Manifest::find(both.as_bytes()).map(|m| m.id), Some("b".to_owned()));
        let begun = |times: usize| Manifest::find(format!("{}{both}", START.repeat(times)).as_bytes()).is_some();
        assert!(begun(STARTS - 2) && !begun(STARTS), "one beginning after another is given up");
        assert_eq!(Manifest::find(START.as_bytes()), None);
        assert_eq!(Manifest::find(b""), None);
    }

    #[test]
    fn the_engines_library_says_its_build() {
        let text = engine_text::<{ engine_len("774e") }>("774e");
        let library = [b"code \0", &text[..], b"more"].concat();
        assert_eq!(engine_build(&library).as_deref(), Some("774e"));
        assert_eq!(engine_build(&library[..library.len() - 6]), None, "cut");
        assert_eq!(engine_build(ENGINE.as_bytes()), None);
    }
}
