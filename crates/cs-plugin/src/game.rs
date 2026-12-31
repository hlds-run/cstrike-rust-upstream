//! The game as the plugins' simple hooks get it ([`Plugin::on_kill`] and all that start with
//! `on_`): one [`Game`] to read what goes on and to have something done.
//!
//! [`Plugin::on_kill`]: crate::Plugin::on_kill

use std::cell::RefCell;
use std::fmt::Display;
use std::ops::Deref;
use std::path::{Path, PathBuf};

use cs_plugin_file::settings::Setting;
use gs_common::token::quoted;

use crate::Host;
use crate::now::Now;

/// Something one plugin tells the others ([`Game::send`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// The plugin's id.
    pub from: String,
    pub topic: String,
    pub data: Vec<u8>,
}

/// What the game has of a plugin for its simple hooks.
#[derive(Debug, Default)]
pub(crate) struct Own {
    /// Its crate's name, the name the player knows it by, what its console names begin with.
    pub id: String,
    pub name: String,
    pub prefix: String,
    /// The folder of its files.
    pub folder: PathBuf,
    pub settings: Vec<Setting>,
    pub commands: Vec<String>,
}

/// What the plugins have for each other, and who they are.
#[derive(Debug, Default)]
pub(crate) struct Post {
    pub letters: RefCell<Vec<Message>>,
    pub running: Vec<String>,
}

/// The game, for one plugin. It reads as [`Now`]: `game.map`, `game.health`,
/// `game.player(kill.victim)`.
#[derive(Clone, Copy)]
pub struct Game<'a> {
    /// The engine itself, for what is not here.
    pub host: &'a Host<'a>,
    pub(crate) now: &'a Now,
    pub(crate) own: &'a Own,
    pub(crate) post: &'a Post,
}

impl Deref for Game<'_> {
    type Target = Now;

    fn deref(&self) -> &Now {
        self.now
    }
}

impl<'a> Game<'a> {
    /// The cvar `name` is: the plugin's own setting of that name, or one of the game's.
    fn cvar<'n>(&'n self, name: &'n str) -> &'n str {
        let own = |cvar: &&str| cvar.strip_prefix(self.own.prefix.as_str()) == Some(name);
        self.own.settings.iter().map(|s| s.cvar.as_str()).find(own).unwrap_or(name)
    }

    /// Whether setting `name` is on. These four read the plugin's own settings by their short
    /// names, and any other cvar by its own.
    pub fn is_on(&self, name: &str) -> bool {
        self.number(name) != 0.0
    }

    pub fn number(&self, name: &str) -> f32 {
        self.host.cvars.value(self.cvar(name))
    }

    /// The number without its fraction: a slider's by whole steps, a choice's place.
    pub fn whole(&self, name: &str) -> i32 {
        self.number(name) as i32
    }

    pub fn string(&self, name: &str) -> &'a str {
        self.host.cvars.string(self.cvar(name))
    }

    /// Sets the plugin's setting `name`, or a cvar, before the next frame.
    pub fn set(&self, name: &str, value: impl Display) {
        self.command(&format!("{} {}", self.cvar(name), quoted(&value.to_string())));
    }

    /// Runs console text as if the player typed it, before the next frame.
    pub fn command(&self, text: &str) {
        self.host.command(text);
    }

    /// Says `text` in the chat, to everyone.
    pub fn say(&self, text: &str) {
        self.command(&format!("say {}", quoted(text)));
    }

    /// The same to the player's side.
    pub fn say_team(&self, text: &str) {
        self.command(&format!("say_team {}", quoted(text)));
    }

    /// Prints a line to the console.
    pub fn print(&self, text: impl Display) {
        for line in text.to_string().lines() {
            self.command(&format!("echo {}", quoted(line)));
        }
    }

    /// Plays a sound of the game's, `weapons/ak47-1.wav`.
    pub fn play(&self, sound: &str) {
        self.command(&format!("play {}", quoted(sound)));
    }

    /// The plugin's own folder: files it comes with and those it keeps. It is there once
    /// something is saved in it.
    pub fn folder(&self) -> &Path {
        &self.own.folder
    }

    /// File `name` of the plugin's folder, else of the game's files.
    pub fn load(&self, name: &str) -> Option<Vec<u8>> {
        std::fs::read(self.own.folder.join(name)).ok().or_else(|| self.host.fs.read(name).ok())
    }

    /// Keeps `data` as file `name` of the plugin's folder: whole, or as it was.
    pub fn save(&self, name: &str, data: impl AsRef<[u8]>) -> std::io::Result<()> {
        let path = self.own.folder.join(name);
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let mut part = path.clone().into_os_string();
        part.push(".part");
        std::fs::write(&part, data).and_then(|()| std::fs::rename(&part, &path))
    }

    /// Tells the other plugins something ([`Plugin::on_message`](crate::Plugin::on_message)), in
    /// the next frame at the latest.
    pub fn send(&self, topic: &str, data: impl Into<Vec<u8>>) {
        self.post.letters.borrow_mut().push(Message { from: self.own.id.clone(), topic: topic.to_owned(), data: data.into() });
    }

    /// Whether plugin `id` (its crate's name) runs.
    pub fn has_plugin(&self, id: &str) -> bool {
        self.post.running.iter().any(|running| running == id)
    }
}
