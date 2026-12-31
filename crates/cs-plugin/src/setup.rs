//! What a plugin says it has, once as it loads ([`Plugin::setup`](crate::Plugin::setup)): its
//! settings and its commands.

use std::ops::RangeInclusive;

use cs_plugin_file::settings::{Kind, Setting, number};
use gs_console::Console;
use gs_console::cmd_flags;
use gs_console::cvar::flags;

/// A slider moves by whole numbers where its ends are such and this far apart, else in as many
/// steps.
const STEPS: f32 = 100.0;
const WHOLE: f32 = 5.0;

/// Where a plugin declares its settings and commands. A name is a short word, its own: in the
/// console it goes with the plugin's id before it (`size` of `frags` is `frags_size`).
///
/// A setting is kept for the player, no server sees or sets it, and the pause menu and the
/// launcher show it by its label. [`Game`](crate::Game) reads it by its name.
#[derive(Debug, Default)]
pub struct Setup {
    prefix: String,
    pub(crate) settings: Vec<Setting>,
    pub(crate) commands: Vec<String>,
    /// A name that is no word.
    wrong: Option<String>,
}

impl Setup {
    pub(crate) fn new(id: &str) -> Setup {
        Setup { prefix: prefix(id), ..Setup::default() }
    }

    fn name(&mut self, name: &str) -> String {
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            self.wrong.get_or_insert_with(|| format!("{name:?} cannot be a setting's or a command's name: latin letters, digits and _"));
        }
        format!("{}{name}", self.prefix)
    }

    fn setting(&mut self, name: &str, label: &str, kind: Kind, default: String) {
        let cvar = self.name(name);
        self.settings.push(Setting { cvar, label: label.to_owned(), kind, default });
    }

    /// On or off ([`Game::is_on`](crate::Game::is_on)).
    pub fn switch(&mut self, name: &str, label: &str, on: bool) {
        self.setting(name, label, Kind::Switch, u8::from(on).to_string());
    }

    /// A number ([`Game::number`](crate::Game::number), [`Game::whole`](crate::Game::whole)).
    pub fn slider(&mut self, name: &str, label: &str, range: RangeInclusive<f32>, value: f32) {
        let (from, to) = range.into_inner();
        if from >= to || !from.is_finite() || !to.is_finite() {
            self.wrong.get_or_insert_with(|| format!("{name}: no slider goes from {from} to {to}"));
        }
        let whole = from.fract() == 0.0 && to.fract() == 0.0 && to - from >= WHOLE;
        let step = if whole { 1.0 } else { (to - from) / STEPS };
        self.setting(name, label, Kind::Slider { from, to, step }, number(value));
    }

    /// One of `options`, by its place among them ([`Game::whole`](crate::Game::whole)).
    pub fn choice(&mut self, name: &str, label: &str, options: &[&str], picked: usize) {
        self.setting(name, label, Kind::Choice(options.iter().map(|o| (*o).to_owned()).collect()), picked.to_string());
    }

    /// A line of text ([`Game::string`](crate::Game::string)).
    pub fn text(&mut self, name: &str, label: &str, value: &str) {
        self.setting(name, label, Kind::Text, value.to_owned());
    }

    /// A console command, which comes to [`Plugin::on_command`](crate::Plugin::on_command).
    pub fn command(&mut self, name: &str) {
        let name = self.name(name);
        self.commands.push(name);
    }

    /// Puts them into the console; what is wrong with them, if anything.
    pub(crate) fn register(&self, console: &mut Console) -> Option<String> {
        if self.wrong.is_none() {
            for s in &self.settings {
                console.register_cvar(&s.cvar, &s.default, flags::ARCHIVE | flags::HIDDEN | flags::PRIVILEGED);
            }
            for name in &self.commands {
                console.register_command(name, cmd_flags::HIDDEN | cmd_flags::PRIVILEGED);
            }
        }
        self.wrong.clone()
    }
}

/// What plugin `id`'s names begin with in the console.
pub(crate) fn prefix(id: &str) -> String {
    format!("{}_", id.replace('-', "_"))
}
