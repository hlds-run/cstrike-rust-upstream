//! A plugin's file before it is loaded (not in the original; docs/deviations.md "Plugins"). A
//! library runs its code as it is loaded, so whatever is asked of one is asked of its bytes
//! ([`PluginFile::read`]): that it is a library of this system and processor, that it says it
//! is a plugin ([`Manifest`]) and of which build of the game. Then the player's say: only what
//! they let run does, as it was when they did ([`List`]) — a file that is new or not the same
//! any more waits for them. The game and the launcher ask the same questions here.

mod library;
mod list;
mod manifest;
pub mod settings;

use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub use list::{Entry, List};
pub use manifest::{Manifest, engine_len, engine_text, join, len};

/// The plugins' folder, beside the game.
pub const DIR: &str = "plugins";
/// The largest file taken.
const MAX_SIZE: u64 = 512 << 20;

/// Why a file is not a plugin that can run here.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("cannot be read: {0}")]
    Unreadable(String),
    #[error("is too large for a plugin")]
    TooLarge,
    #[error("is not a library")]
    NotALibrary,
    #[error("is a library for {0}")]
    OtherSystem(String),
    #[error("is not a plugin")]
    NotAPlugin,
    #[error("is made for another build of the game")]
    OtherBuild,
}

/// A plugin's file, read whole and checked.
pub struct PluginFile {
    pub path: PathBuf,
    pub manifest: Manifest,
    /// The SHA-256 of the file, in hexadecimal.
    pub digest: String,
    pub bytes: Vec<u8>,
    _held: Option<File>,
}

impl PluginFile {
    /// The plugin at `path` for the build of the game `abi` names ([`Manifest::abi`]).
    pub fn read(path: &Path, abi: &str) -> Result<PluginFile, Refusal> {
        PluginFile::open(path, abi, File::open(path)).map(|(file, _)| file)
    }

    /// The same, and while it lives nothing else writes to the file or puts another in its place
    /// (on Windows): what was checked is what gets loaded.
    pub fn hold(path: &Path, abi: &str) -> Result<PluginFile, Refusal> {
        let (file, open) = PluginFile::open(path, abi, hold(path))?;
        Ok(PluginFile { _held: Some(open), ..file })
    }

    fn open(path: &Path, abi: &str, open: std::io::Result<File>) -> Result<(PluginFile, File), Refusal> {
        let mut open = open.map_err(|e| Refusal::Unreadable(e.to_string()))?;
        let bytes = whole(&mut open, MAX_SIZE)?;
        let manifest = check(&bytes, abi)?;
        let digest = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        Ok((PluginFile { path: path.to_owned(), manifest, digest, bytes, _held: None }, open))
    }

    /// Its file's name, which the player's list has it by.
    pub fn name(&self) -> String {
        self.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }
}

/// All of `file`, of `most` bytes: more is no plugin's, and what of it was not looked at would
/// be loaded with the rest.
fn whole(file: &mut impl Read, most: u64) -> Result<Vec<u8>, Refusal> {
    let mut bytes = Vec::new();
    file.take(most + 1).read_to_end(&mut bytes).map_err(|e| Refusal::Unreadable(e.to_string()))?;
    if bytes.len() as u64 > most { Err(Refusal::TooLarge) } else { Ok(bytes) }
}

/// What `bytes` say of themselves, when they are a plugin of the build `abi` for this system.
fn check(bytes: &[u8], abi: &str) -> Result<Manifest, Refusal> {
    let system = library::system(bytes).ok_or(Refusal::NotALibrary)?;
    if system != (std::env::consts::OS, std::env::consts::ARCH) {
        return Err(Refusal::OtherSystem(format!("{} {}", system.0, system.1)));
    }
    let manifest = Manifest::find(bytes).ok_or(Refusal::NotAPlugin)?;
    if manifest.abi == abi { Ok(manifest) } else { Err(Refusal::OtherBuild) }
}

/// `path` for reading, others let read it alone.
fn hold(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 1);
    options.open(path)
}

/// The build of the game its library at `path` is ([`Manifest::abi`]).
pub fn engine_abi(path: &Path) -> Option<String> {
    manifest::engine_build(&std::fs::read(path).ok()?)
}

/// The files of `dir` a plugin's name may be on, in the names' order.
pub fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case(std::env::consts::DLL_EXTENSION)))
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A library of this system with `text` in it.
    fn plugin(text: &str) -> Vec<u8> {
        let mut bytes = library::tests::header(std::env::consts::OS, std::env::consts::ARCH);
        bytes.extend(b"code and data ");
        bytes.extend(text.as_bytes());
        bytes.extend(b"\0more");
        bytes
    }

    #[test]
    fn a_plugin_is_a_library_of_this_system_and_build_that_says_it_is_one() {
        let text = String::from_utf8(join::<{ len("7", "frags", "Frags", "1.0", "Counts them") }>("7", "frags", "Frags", "1.0", "Counts them").to_vec()).unwrap();
        let ours = plugin(text.trim_end_matches('\0'));
        let found = check(&ours, "7").unwrap();
        assert_eq!((found.id.as_str(), found.name.as_str(), found.version.as_str(), found.about.as_str()), ("frags", "Frags", "1.0", "Counts them"));
        assert_eq!(check(&ours, "8"), Err(Refusal::OtherBuild));
        assert_eq!(check(&plugin("anything"), "7"), Err(Refusal::NotAPlugin));
        assert_eq!(check(text.as_bytes(), "7"), Err(Refusal::NotALibrary), "the words alone");
        let (os, arch) = if cfg!(target_os = "linux") { ("windows", "x86_64") } else { ("linux", "x86_64") };
        let mut other = library::tests::header(os, arch);
        other.extend(text.as_bytes());
        assert_eq!(check(&other, "7"), Err(Refusal::OtherSystem(format!("{os} {arch}"))));
    }

    #[test]
    fn a_file_is_looked_at_whole_or_not_taken() {
        assert_eq!(whole(&mut &b"12345"[..], 5), Ok(b"12345".to_vec()));
        assert_eq!(whole(&mut &b"123456"[..], 5), Err(Refusal::TooLarge), "its end would run unseen");
    }

    #[test]
    fn a_file_being_checked_stays_as_it_is() {
        let dir = std::env::temp_dir().join(format!("cs-plugin-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("frags.{}", std::env::consts::DLL_EXTENSION));
        let text = join::<{ len("7", "frags", "Frags", "1.0", "") }>("7", "frags", "Frags", "1.0", "");
        std::fs::write(&path, plugin(std::str::from_utf8(&text).unwrap())).unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        assert_eq!(files(&dir), std::slice::from_ref(&path));
        let file = PluginFile::hold(&path, "7").unwrap();
        assert_eq!((file.name(), file.digest.len()), (format!("frags.{}", std::env::consts::DLL_EXTENSION), 64));
        assert_eq!(PluginFile::read(&path, "7").unwrap().digest, file.digest, "others may read it");
        #[cfg(windows)]
        assert!(std::fs::write(&path, "another").is_err() && std::fs::remove_file(&path).is_err(), "swapped after the check");
        drop(file);
        std::fs::write(&path, "another").unwrap();
        assert_eq!(PluginFile::read(&path, "7").err(), Some(Refusal::NotALibrary));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(PluginFile::read(&path, "7").err(), Some(Refusal::Unreadable(_))));
    }
}
