//! What servers may put on the player's disk, and what the game may write at all (requested
//! change, docs/deviations.md "Security"). One rule for both ways: a file a server may not have
//! written into the downloads folder is not read from there either, whoever put it (the original
//! client's filter lets more through, into the same folder).

use crate::is_device_name;

/// Longest name of a server's file (`MAX_PATH` with its NUL).
const MAX_NAME: usize = 259;

/// The formats of the servers' files the game reads. An allowlist: a blocklist misses types
/// Windows acts on by itself (`.url`, `.scf` and `.library-ms` make Explorer authenticate to the
/// server's SMB share just by showing the folder) or on a click (`.lnk`, `.hta`, `.ps1`, …).
const SERVER_FORMATS: [&str; 11] = ["bsp", "mdl", "spr", "wav", "mp3", "wad", "tga", "bmp", "txt", "res", "sc"];

/// The formats the game writes elsewhere: settings, logs, demos and their parts, pictures,
/// sounds, logos. Nothing Windows runs or acts on.
const WRITTEN_FORMATS: [&str; 13] = ["cfg", "txt", "log", "dem", "dm2", "dmf", "bmp", "tga", "wav", "wad", "hpk", "vdf", "dt"];

/// The files of other formats: GameUI's own settings, whose extension Windows takes for a
/// screen saver's, and the message of the day's page.
const WRITTEN_FILES: [&str; 3] = ["user.scr", "settings.scr", "motd_temp.html"];

/// The engine's own files (`IsSafeFileToDownload`), and the menus whose entries run as the
/// player's commands.
const OWN_FILES: [&str; 6] = ["halflife.wad", "pak0.pak", "xeno.wad", "commandmenu.txt", "spectatormenu.txt", "spectcammenu.txt"];

/// Whether `part` is one plain file or folder name, the same to Windows as it is written: no
/// device, stream, wildcard, short (`resour~1`) or trailing-dot name, and nothing that ends a
/// quoted console argument or a command.
fn plain(part: &str) -> bool {
    !part.is_empty() && !part.ends_with([' ', '.']) && !part.contains(|c: char| c.is_control() || matches!(c, '"' | '*' | ':' | ';' | '<' | '>' | '?' | '|' | '~')) && !is_device_name(part)
}

/// The extension of the last of `parts`, in lower case.
fn extension(parts: &[&str]) -> Option<String> {
    parts.last()?.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase())
}

/// Whether a server's file `name` may be written into the downloads folder, by the whole name it
/// would be written under (`IsSafeFileToDownload`, docs/re/engine-core.md §1.8, with an
/// allowlist for its blocklist). Nothing goes into `resource/`: the downloads outrank `valve`,
/// and a GameUI layout from there could put an `engine <command>` button, run as the player's,
/// into a dialog.
pub fn downloadable(name: &str) -> bool {
    if name.len() > MAX_NAME || name.starts_with(['/', '\\']) || name.ends_with(['/', '\\']) {
        return false;
    }
    let parts: Vec<&str> = name.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    from_a_server(&parts)
}

fn from_a_server(parts: &[&str]) -> bool {
    let single_dot = parts.iter().map(|p| p.matches('.').count()).sum::<usize>() == 1;
    let own = |file: &str| OWN_FILES.iter().any(|own| file.contains(own));
    single_dot
        && parts.iter().all(|p| plain(p))
        && extension(parts).is_some_and(|ext| SERVER_FORMATS.contains(&ext.as_str()))
        && !(parts.len() > 1 && is_resource(parts[0]))
        && !parts.last().is_some_and(|file| own(&file.to_ascii_lowercase()))
}

/// Whether the folder `part` is GameUI's `resource`. A letter outside ASCII that a file system
/// might fold into one of its own is not worth telling apart.
fn is_resource(part: &str) -> bool {
    let letters = part.chars().map(|c| if c.is_ascii() { Some(c.to_ascii_lowercase()) } else { None });
    part.chars().count() == "resource".len() && letters.zip("resource".chars()).all(|(c, r)| c.is_none_or(|c| c == r))
}

/// Whether the game reads (and its own code writes) the file at `parts` of the downloads folder:
/// one a server may put there, or a demo of the player's or a route made of some (`.route`,
/// whatever goes before it in the extension).
pub(crate) fn in_downloads(parts: &[&str]) -> bool {
    from_a_server(parts) || parts.iter().all(|p| plain(p)) && extension(parts).is_some_and(|ext| ext == "dem" || ext.ends_with("route"))
}

/// Whether the game may write the file at `parts` of its other folders, whoever chose its name:
/// data only, so that no slip elsewhere (a name cut short, a server's map name in a screenshot's)
/// puts a program or a shortcut on the disk.
pub(crate) fn writable(parts: &[&str]) -> bool {
    let Some(file) = parts.last() else { return false };
    parts.iter().all(|p| plain(p)) && (extension(parts).is_some_and(|ext| WRITTEN_FORMATS.contains(&ext.as_str())) || parts.len() == 1 && WRITTEN_FILES.iter().any(|own| own.eq_ignore_ascii_case(file)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(name: &str) -> Vec<&str> {
        name.split('/').collect()
    }

    #[test]
    fn servers_files_are_what_the_game_reads() {
        for ok in ["maps/de_custom.bsp", "sound\\misc\\x.wav", "events/ak47.sc", "sound/console.wav", "models/comx.mdl", "maps/de_custom.res", "sprites/hud.txt", "models//x.mdl", "sound/Schöne Grüße.wav", "sound/100%.wav"] {
            assert!(downloadable(ok), "{ok}");
        }
        for bad in ["../x.wav", "c:/x.wav", "/x.wav", "a.b.wav", "maps/x.cfg", "x.dll.bsp", "models/a~b.mdl", "halflife.wad", "README", "", ".wav/", "sound/.", "x.wav/y"] {
            assert!(!downloadable(bad), "{bad}");
        }
    }

    #[test]
    fn nothing_windows_runs_or_explorer_resolves_is_a_servers() {
        for ext in ["url", "scf", "library-ms", "lnk", "hta", "ps1", "cmd", "bat", "scr", "msi", "reg", "js", "dll", "exe", "asi", "cfg", "wav ", "wav."] {
            assert!(!downloadable(&format!("sound/x.{ext}")), "{ext}");
        }
        for device in ["sound/con.wav", "NUL", "maps/com1.bsp", "aux/x.wav", "sound\\LPT9.wav", "gfx/conout$.tga", "sound/com\u{b9}.wav"] {
            assert!(!downloadable(device), "{device}");
        }
    }

    #[test]
    fn menus_that_run_commands_are_the_players_alone() {
        for ui in ["resource/GameMenu.res", "Resource\\UI\\x.res", "resource /x.res", "resource./x.txt", "re\u{17f}ource/x.res", "commandmenu.txt", "SpectatorMenu.txt", "x/spectcammenu.txt"] {
            assert!(!downloadable(ui), "{ui}");
            assert!(!in_downloads(&ui.split(['/', '\\']).collect::<Vec<_>>()), "{ui} left there by another client");
        }
        assert!(downloadable("sound/resource/x.wav"), "only the top folder is GameUI's");
    }

    #[test]
    fn a_name_is_judged_whole_however_long() {
        // Cut at 259 bytes this one is a fine `a/////…/b.txt`.
        let long = format!("a{}b.txt/evil.dll", "/".repeat(MAX_NAME - 6));
        assert!(long.starts_with("a/") && long[..MAX_NAME].ends_with("/b.txt"));
        assert!(!downloadable(&long));
        assert!(!downloadable(&format!("sound/{}.wav", "x".repeat(MAX_NAME))));
    }

    #[test]
    fn separators_and_quotes_do_not_get_into_names_menus_put_in_commands() {
        for bad in ["maps/x;quit.bsp", "logos/a\"b.bmp", "maps/a\nb.bsp"] {
            assert!(!downloadable(bad), "{bad:?}");
            assert!(!writable(&parts(bad)), "{bad:?}");
        }
    }

    #[test]
    fn the_game_writes_data_only() {
        for ok in ["config.cfg", "maps/run.dem", "logs/L0101000.log", "user.scr", "custom.hpk", "voice_ban.dt", "motd_temp.html"] {
            assert!(writable(&parts(ok)), "{ok}");
        }
        for bad in ["x.dll", "plugins/x.exe", "x", "x.scr", "maps/user.scr", "x.html", "long_map_name.url", "x.cfg.lnk", "x.txt ", "x.txt."] {
            assert!(!writable(&parts(bad)), "{bad}");
        }
        for (name, kept) in [("routes/jumps/a.dem", true), ("routes/a.route", true), ("routes/a.exe", false), ("routes/a.routes", false)] {
            assert_eq!(in_downloads(&parts(name)), kept, "{name}");
        }
    }
}
