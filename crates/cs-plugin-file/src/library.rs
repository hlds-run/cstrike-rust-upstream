//! The system and processor a library is for, from the start of its file: PE (Windows), ELF
//! (Linux), Mach-O (macOS).

/// The system and processor as `std::env::consts` names them; `None` for what is no library.
pub fn system(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    let short = |at: usize| Some(u16::from_le_bytes(*bytes.get(at..)?.first_chunk()?));
    let long = |at: usize| Some(u32::from_le_bytes(*bytes.get(at..)?.first_chunk()?));
    if bytes.starts_with(b"MZ") {
        const LIBRARY: u16 = 0x2000;
        let at = long(0x3C)? as usize;
        let header = bytes.get(at..)?;
        if !header.starts_with(b"PE\0\0") || short(at.checked_add(22)?)? & LIBRARY == 0 {
            return None;
        }
        return Some(("windows", if short(at + 4)? == 0x8664 { "x86_64" } else if short(at + 4)? == 0xAA64 { "aarch64" } else { "another processor" }));
    }
    if bytes.starts_with(b"\x7fELF") {
        const SHARED: u16 = 3;
        // (Little-endian: 1 at byte 5.)
        return (*bytes.get(5)? == 1 && short(16)? == SHARED).then_some(("linux", match short(18)? {
            62 => "x86_64",
            183 => "aarch64",
            _ => "another processor",
        }));
    }
    const MACH_O: u32 = 0xFEED_FACF;
    const DYLIB: u32 = 6;
    const BUNDLE: u32 = 8;
    (long(0)? == MACH_O && matches!(long(12)?, DYLIB | BUNDLE)).then_some(("macos", match long(4)? {
        0x0100_0007 => "x86_64",
        0x0100_000C => "aarch64",
        _ => "another processor",
    }))
}

#[cfg(test)]
pub mod tests {
    use super::system;

    /// The start of a library for `os` on `arch`.
    pub fn header(os: &str, arch: &str) -> Vec<u8> {
        let mut b = vec![0u8; 256];
        let arm = arch == "aarch64";
        match os {
            "windows" => {
                b[..2].copy_from_slice(b"MZ");
                b[0x3C] = 0x80;
                b[0x80..0x84].copy_from_slice(b"PE\0\0");
                b[0x84..0x86].copy_from_slice(&(if arm { 0xAA64u16 } else { 0x8664 }).to_le_bytes());
                b[0x96..0x98].copy_from_slice(&0x2022u16.to_le_bytes());
            }
            "linux" => {
                b[..6].copy_from_slice(b"\x7fELF\x02\x01");
                b[16] = 3;
                b[18] = if arm { 183 } else { 62 };
            }
            _ => {
                b[..4].copy_from_slice(&0xFEED_FACFu32.to_le_bytes());
                b[4..8].copy_from_slice(&(if arm { 0x0100_000Cu32 } else { 0x0100_0007 }).to_le_bytes());
                b[12] = 6;
            }
        }
        b
    }

    #[test]
    fn a_library_is_told_from_a_program_and_from_anything_else() {
        for (os, arch) in [("windows", "x86_64"), ("windows", "aarch64"), ("linux", "x86_64"), ("linux", "aarch64"), ("macos", "x86_64"), ("macos", "aarch64")] {
            let whole = header(os, arch);
            assert_eq!(system(&whole), Some((os, arch)));
            // Cut anywhere, it says nothing or the same.
            for n in 0..whole.len() {
                assert!(system(&whole[..n]).is_none_or(|s| s == (os, arch)), "{os} cut at {n}");
            }
        }
        let mut program = header("windows", "x86_64");
        program[0x97] = 0;
        assert_eq!(system(&program), None, "an exe");
        let mut far = header("windows", "x86_64");
        far[0x3C..0x40].fill(0xFF);
        assert_eq!(system(&far), None, "its header past the end");
        let mut program = header("linux", "x86_64");
        program[16] = 2;
        assert_eq!(system(&program), None);
        assert_eq!(system(b"PK\x03\x04 a zip"), None);
    }
}
