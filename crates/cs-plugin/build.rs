//! The game's build as a plugin made for it knows it ([`cs_plugin::ABI`]): a hash of the crates
//! a plugin may use of the engine, of the compiler and of how it compiles. What those crates
//! take from elsewhere (their versions, their features) is in the names the plugin's library
//! asks the engine's for: one made with others does not load.

use std::hash::Hasher;
use std::path::{Path, PathBuf};

/// The crates no plugin sees: the game over the engine, and the program.
const UNSEEN: [&str; 3] = ["cstrike-game", "cstrike-engine", "client"];

fn main() -> std::io::Result<()> {
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    let crates = PathBuf::from(var("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&crates)?.flatten() {
        if !UNSEEN.iter().any(|u| entry.file_name() == *u) {
            println!("cargo:rerun-if-changed={}", entry.path().display());
            walk(&entry.path(), &mut files)?;
        }
    }
    files.sort();
    let mut hash = Fnv(0xCBF2_9CE4_8422_2325);
    for file in &files {
        hash.write(file.strip_prefix(&crates).unwrap_or(file).to_string_lossy().replace('\\', "/").as_bytes());
        // (A checkout may have either line ends.)
        hash.write(&std::fs::read(file)?.into_iter().filter(|&b| b != b'\r').collect::<Vec<u8>>());
    }
    let compiler = std::process::Command::new(var("RUSTC")).arg("-vV").output()?;
    hash.write(&compiler.stdout);
    for name in ["TARGET", "PROFILE", "OPT_LEVEL", "DEBUG"] {
        hash.write(var(name).as_bytes());
    }
    println!("cargo:rustc-env=CSTRIKE_ABI={:016x}", hash.finish());
    Ok(())
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if dir.is_file() {
        out.push(dir.to_owned());
        return Ok(());
    }
    for entry in std::fs::read_dir(dir)?.flatten() {
        walk(&entry.path(), out)?;
    }
    Ok(())
}

/// FNV-1a: the same with every compiler.
struct Fnv(u64);

impl Hasher for Fnv {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x100_0000_01B3);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}
