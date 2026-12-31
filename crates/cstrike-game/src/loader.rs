//! The plugins' files (docs/deviations.md "Plugins"): those in the `plugins` folder beside the
//! game that the player's list lets run, in its order, each checked before any of its code runs
//! ([`cs_plugin_file`]) and loaded. Nothing a server sends gets there: the game writes no
//! libraries ([`gs_fs::FileSystem::write_path`]), and the folder is not the game's files'.
//!
//! In dev mode every file there runs that the player did not switch off, whatever its digest,
//! and those of the folder the plugins being written are built in, in the place of theirs by the
//! same names; from copies: a build may write the file itself anew, and the game takes it in as
//! it is written ([`Loader::changed`]).

use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use cs_plugin::{Loaded, Plugins, Setting, Watch};
use cs_plugin_file::settings;
use cs_plugin_file::{List, Manifest, PluginFile, Refusal};
use gs_common::bytestr;
use gs_console::Console;
use gs_fs::FileSystem;

/// The variable naming a plugins' folder in place of the one beside the game.
const FOLDER: &str = "CSTRIKE_GAME_PLUGINS";
/// The copies' folder, in the plugins'.
const COPIES: &str = ".loaded";
/// How long a file has to stay as it is before it is taken for whole.
const SETTLED: Duration = Duration::from_millis(300);

/// The libraries loaded, by where the system has them, and their plugins' watches: whose code a
/// thread runs that no hook does.
static LIBRARIES: Mutex<Vec<(usize, Watch)>> = Mutex::new(Vec::new());

/// How it is with a plugin's file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Runs,
    /// The player switched it off.
    Off,
    /// New, or not the file any more that the player let run: theirs to let run.
    Waits,
    /// It is let run, and does once the game starts anew: the video was not set up for it.
    Restart,
    /// Not a plugin that can run here.
    Refused(Refusal),
    /// It did not load, or panicked: what was said.
    Failed(String),
}

/// A plugin's file, and how it is with it.
#[derive(Debug, Clone)]
pub struct Known {
    pub file: String,
    pub manifest: Option<Manifest>,
    pub digest: String,
    pub state: State,
    /// What is wrong with it while it runs: its file as it is now does not.
    pub trouble: Option<String>,
    pub size: u64,
    pub written: Option<SystemTime>,
    /// How long it took to load, and how many times it was let in anew.
    pub took: Duration,
    pub reloads: u32,
    /// It is where the plugins being written are built.
    pub built: bool,
}

impl Known {
    /// What the plugin goes by: its crate's name, its file's while it has not said one.
    pub fn id(&self) -> &str {
        self.manifest.as_ref().map_or(&self.file, |m| &m.id)
    }

    /// What the player knows it by.
    pub fn name(&self) -> &str {
        self.manifest.as_ref().map_or(&self.file, |m| &m.name)
    }

    /// Something else a build makes than a plugin.
    fn by_product(&self) -> bool {
        self.built && matches!(self.state, State::Refused(Refusal::NotAPlugin | Refusal::NotALibrary))
    }
}

pub struct Loader {
    dir: PathBuf,
    dev: bool,
    /// Where the plugins being written are built (dev mode).
    builds: Option<PathBuf>,
    list: List,
    known: Vec<Known>,
    /// The copies loaded so far.
    copies: u32,
}

impl Loader {
    /// `dev`: dev mode, and the folder the plugins being written are built in when there is one
    /// besides the plugins'.
    pub fn new(dev: Option<Option<PathBuf>>) -> Loader {
        let beside = || std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join(cs_plugin_file::DIR))).unwrap_or_default();
        let dir = std::env::var_os(FOLDER).map_or_else(beside, PathBuf::from);
        let dir = std::path::absolute(&dir).unwrap_or(dir);
        // (Those another game still has loaded stay.)
        let _ = std::fs::remove_dir_all(dir.join(COPIES));
        Loader { list: List::load(&dir), dir, dev: dev.is_some(), builds: dev.flatten(), known: Vec::new(), copies: 0 }
    }

    pub fn known(&self) -> impl Iterator<Item = &Known> {
        self.known.iter().filter(|k| !k.by_product())
    }

    /// Where `file` is, and whether that is where it was built.
    fn path(&self, file: &str) -> (PathBuf, bool) {
        let built = self.builds.as_ref().map(|dir| dir.join(file)).filter(|path| path.is_file());
        built.map_or_else(|| (self.dir.join(file), false), |path| (path, true))
    }

    /// The files that may be plugins, by name.
    fn files(&self) -> Vec<String> {
        let mut files: Vec<String> = std::iter::once(&self.dir).chain(&self.builds).flat_map(|dir| cs_plugin_file::files(dir)).map(|path| file_name(&path)).collect();
        files.sort();
        files.dedup();
        files
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn dev(&self) -> bool {
        self.dev
    }

    /// The folder's plugins that may run, loaded, in the list's order (a file it does not have,
    /// last).
    pub fn load_all(&mut self) -> Plugins {
        let mut files = self.files();
        files.sort_by_key(|file| self.place(file));
        let mut plugins = Plugins::default();
        for file in files {
            let (known, loaded) = self.read(&file, self.dev, true);
            match &known.state {
                _ if known.by_product() => {}
                State::Runs => log::info!("plugin: {} {} ({:.1} ms)", known.id(), known.manifest.as_ref().map_or("", |m| &m.version), known.took.as_secs_f64() * 1000.0),
                state => log::info!("plugin: {}: {}", known.file, said(state)),
            }
            if let Some(loaded) = loaded {
                plugins.insert(usize::MAX, loaded);
            }
            self.known.push(known);
        }
        plugins
    }

    /// Where `file` is in the player's list; past its end when it is not.
    fn place(&self, file: &str) -> usize {
        self.list.0.iter().position(|e| e.file.eq_ignore_ascii_case(file)).unwrap_or(usize::MAX)
    }

    /// How many of `running` (plugins' ids) come before `file`'s in the list's order.
    pub fn before<'a>(&self, file: &str, running: impl Iterator<Item = &'a str>) -> usize {
        let at = self.place(file);
        let place = |id: &str| self.known.iter().find(|k| k.id() == id).map_or(usize::MAX, |k| self.place(&k.file));
        running.take_while(|id| place(id) <= at).count()
    }

    /// `file` as it is now: what is to know of it ([`Loader::note`] keeps it) and, when it may
    /// run, its plugin, loaded.
    pub fn take(&mut self, file: &str) -> (Known, Option<Loaded>) {
        self.read(file, true, true)
    }

    /// What is to know of `file` as it is now, nothing of it loaded.
    pub fn look(&mut self, file: &str) -> Known {
        self.read(file, false, false).0
    }

    /// `file` read, checked and, with `load` and when it may run, loaded (from a `copy`).
    fn read(&mut self, file: &str, copy: bool, load: bool) -> (Known, Option<Loaded>) {
        let (path, built) = self.path(file);
        let meta = std::fs::metadata(&path).ok();
        let mut known = Known {
            file: file.to_owned(),
            manifest: None,
            digest: String::new(),
            state: State::Off,
            trouble: None,
            size: meta.as_ref().map_or(0, std::fs::Metadata::len),
            written: meta.and_then(|m| m.modified().ok()),
            took: Duration::ZERO,
            reloads: self.known_file(file).map_or(0, |k| k.reloads),
            built,
        };
        let plugin = if copy || !load { PluginFile::read(&path, cs_plugin::ABI) } else { PluginFile::hold(&path, cs_plugin::ABI) };
        let plugin = match plugin {
            Ok(plugin) => plugin,
            // (A build may still be at it: it is looked at again.)
            Err(e @ Refusal::Unreadable(_)) => {
                (known.state, known.written) = (State::Refused(e), None);
                return (known, None);
            }
            Err(e) => {
                known.state = State::Refused(e);
                return (known, None);
            }
        };
        known.manifest = Some(plugin.manifest.clone());
        known.digest.clone_from(&plugin.digest);
        known.state = match self.list.get(file) {
            Some(e) if !e.on => State::Off,
            Some(e) if e.digest == plugin.digest => State::Runs,
            _ if self.dev => State::Runs,
            _ => State::Waits,
        };
        if known.state != State::Runs || !load {
            return (known, None);
        }
        if self.known.iter().any(|k| k.id() == plugin.manifest.id && k.file != file && k.state == State::Runs) {
            known.state = State::Failed(format!("another file has a plugin named {} too", plugin.manifest.id));
            return (known, None);
        }
        let start = Instant::now();
        let loaded = self.load(&plugin, copy);
        known.took = start.elapsed();
        match loaded {
            Ok(loaded) => (known, Some(loaded)),
            Err(e) => {
                known.state = State::Failed(e);
                (known, None)
            }
        }
    }

    /// The checked `file`'s plugin. The library stays loaded for good: code of it may be in use
    /// past its plugin (a thread, a frame on its way), and a new version comes as another file.
    fn load(&mut self, file: &PluginFile, copy: bool) -> Result<Loaded, String> {
        self.copies += 1;
        let path = if copy {
            let dir = self.dir.join(COPIES).join(format!("{}-{}", std::process::id(), self.copies));
            let path = dir.join(file.name());
            std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, &file.bytes)).map_err(|e| format!("a copy of it: {e}"))?;
            path
        } else {
            file.path.clone()
        };
        let watch = Watch::default();
        let (load, library) = crate::ffi::load_plugin(&path)?;
        {
            let mut libraries = LIBRARIES.lock().unwrap_or_else(PoisonError::into_inner);
            libraries.retain(|(at, _)| *at != library);
            libraries.push((library, watch.clone()));
        }
        let plugin = watch.run(load).unwrap_or_else(|| Err(watch.fell().unwrap_or_default().to_owned()))?;
        let Manifest { id, name, .. } = &file.manifest;
        Ok(Loaded { id: id.clone(), name: name.clone(), folder: self.folder(id), copy: self.copies, plugin, watch })
    }

    /// The files that are new or were written since they were last looked at, whole by now.
    pub fn changed(&self) -> Vec<String> {
        let mut files = self.files();
        files.retain(|file| {
            let written = std::fs::metadata(self.path(file).0).and_then(|m| m.modified()).ok();
            let settled = written.and_then(|at| at.elapsed().ok()).is_some_and(|age| age >= SETTLED);
            settled && self.known_file(file).is_none_or(|k| k.written != written)
        });
        files
    }

    /// What is known of `file`.
    pub fn known_file(&self, file: &str) -> Option<&Known> {
        self.known.iter().find(|k| k.file.eq_ignore_ascii_case(file))
    }

    /// What is to know of a file from now on.
    pub fn note(&mut self, known: Known) {
        match self.known.iter_mut().find(|k| k.file.eq_ignore_ascii_case(&known.file)) {
            Some(k) => *k = known,
            None => self.known.push(known),
        }
    }

    /// `file` as it is now does not run, by `why`; what was known of it goes on running.
    pub fn note_trouble(&mut self, new: Known, why: String) {
        if let Some(k) = self.known.iter_mut().find(|k| k.file.eq_ignore_ascii_case(&new.file)) {
            (k.trouble, k.size, k.written) = (Some(why), new.size, new.written);
        }
    }

    /// How it is with the plugin `id` now.
    pub fn set_state(&mut self, id: &str, state: State) {
        if let Some(k) = self.known.iter_mut().find(|k| k.id() == id) {
            k.state = state;
        }
    }

    /// The player's word on `file` as it is now, kept in their list.
    pub fn allow(&mut self, file: &str, on: bool) -> std::io::Result<()> {
        // (Read now: it may not be the file it was when it was last looked at.)
        let digest = PluginFile::read(&self.path(file).0, cs_plugin::ABI).map(|f| f.digest).ok().or_else(|| Some(self.known_file(file)?.digest.clone()));
        self.list.set(file, &digest.unwrap_or_default(), on);
        self.list.save(&self.dir)
    }

    /// Where plugin `id` keeps files of its own: a folder of its name beside its file.
    pub fn folder(&self, id: &str) -> PathBuf {
        self.dir.join(id)
    }

    /// The player's settings of plugin `id`, as kept with it; of one that has none there yet,
    /// those the game's own config had (where they were kept before).
    pub fn settings(&self, id: &str, fs: &FileSystem) -> Vec<(String, String)> {
        let kept = std::fs::read(self.folder(id).join(settings::VALUES)).ok();
        let text = kept.or_else(|| fs.read("config.cfg").ok()).unwrap_or_default();
        Console::parse_settings(&bytestr::decode(&text))
    }

    /// What the settings of the plugins are, for the launcher to show them.
    pub fn declare<'a>(&self, plugins: impl Iterator<Item = (&'a str, &'a [Setting])>) {
        for (id, declared) in plugins {
            let had = || self.folder(id).join(settings::LIST).exists();
            if (!declared.is_empty() || had())
                && let Err(e) = settings::declare(&self.folder(id), declared)
            {
                log::warn!("plugin {id}: {e}");
            }
        }
    }

    /// Keeps plugin `id`'s settings `text` with it.
    pub fn keep_settings(&self, id: &str, text: &str) {
        let path = self.folder(id).join(settings::VALUES);
        let (text, kept) = (bytestr::encode(text), std::fs::read(&path).ok());
        if kept.as_deref().unwrap_or_default() == &text[..] {
            return;
        }
        if let Err(e) = std::fs::create_dir_all(self.folder(id)).and_then(|()| std::fs::write(&path, &text)) {
            log::warn!("plugin {id}: its settings are not kept: {e}");
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// A state in words.
pub fn said(state: &State) -> String {
    match state {
        State::Runs => "runs".to_owned(),
        State::Off => "off".to_owned(),
        State::Waits => "new or changed: let it run in the launcher or in the game (F6)".to_owned(),
        State::Restart => "runs once the game is started anew".to_owned(),
        State::Refused(e) => e.to_string(),
        State::Failed(e) => e.clone(),
    }
}

/// For the program's panic hook: whether the panic is on a thread a plugin runs itself (what
/// panicked is in its library), which is then the plugin's end and not the game's.
pub fn note_panic(info: &PanicHookInfo) -> bool {
    let Some(library) = info.location().and_then(|at| crate::ffi::library_of(at.file().as_ptr().cast())) else { return false };
    let libraries = LIBRARIES.lock().unwrap_or_else(PoisonError::into_inner);
    libraries.iter().find(|(at, _)| *at == library).inspect(|(_, watch)| watch.fall(cs_plugin::panic_text(info))).is_some()
}
