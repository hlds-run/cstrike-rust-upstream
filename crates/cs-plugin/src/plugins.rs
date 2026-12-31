//! The plugins that run, each hook asked of them in order. One that panics is asked no more and
//! the game goes on without it ([`Plugins::take_fallen`]).

use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gs_client::auth::Authenticator;

use super::*;
use crate::draw::Images;
use crate::events::Event;
use crate::game::{Own, Post};
use crate::watch::{Watched, WatchedResolve};

/// Files in place of the game's: their paths and bytes ([`Plugin::game_files`]).
pub type GameFiles = Vec<(String, Vec<u8>)>;

/// A plugin loaded.
pub struct Loaded {
    /// The name its file has for it, and the one the player knows it by.
    pub id: String,
    pub name: String,
    /// The folder of its own files.
    pub folder: std::path::PathBuf,
    /// The number of this copy among all the game has loaded: what the game has of it (its
    /// commands, its images, its sounds) is noted under it.
    pub copy: u32,
    pub plugin: Box<dyn Plugin>,
    pub watch: Watch,
}

/// A plugin that runs.
struct Slot {
    own: Own,
    copy: u32,
    plugin: Box<dyn Plugin>,
    watch: Watch,
    /// The time its hooks took, while it is measured ([`Plugins::measure`]).
    spent: Cell<Option<Duration>>,
    /// It drew into the last frame's pass.
    drew: bool,
    images: Images,
}

/// A command of a plugin's own that came ([`Setup::command`]).
struct Asked {
    copy: u32,
    name: String,
    args: Vec<String>,
}

impl Slot {
    /// `hook` of the plugin; nothing once it has fallen.
    fn ask<R>(&self, hook: impl FnOnce(&dyn Plugin) -> R) -> Option<R> {
        timed(&self.spent, || self.watch.run(|| hook(self.plugin.as_ref())))
    }

    fn ask_mut<R>(&mut self, hook: impl FnOnce(&mut dyn Plugin) -> R) -> Option<R> {
        let Self { plugin, watch, spent, .. } = self;
        timed(spent, || watch.run(|| hook(plugin.as_mut())))
    }

    /// A simple hook, with the game as the plugin has it.
    fn told<R>(&mut self, host: &Host, now: &Now, post: &Post, hook: impl FnOnce(&mut dyn Plugin, &Game) -> R) -> Option<R> {
        let Self { own, plugin, watch, spent, .. } = self;
        let game = Game { host, now, own, post };
        timed(spent, || watch.run(|| hook(plugin.as_mut(), &game)))
    }

    /// Its settings as a panel of the pause menu, when it has some.
    fn panel(&self, cvars: &Cvars) -> Option<PausePanel> {
        let field = |setting: &Setting| PanelField::Setting { setting: setting.clone(), value: cvars.string(&setting.cvar).to_owned() };
        let fields: Vec<PanelField> = self.own.settings.iter().map(field).collect();
        let section = PanelSection { title: String::new(), fields, buttons: Vec::new(), list: false };
        (!self.own.settings.is_empty()).then(|| PausePanel { title: self.own.name.clone(), sections: vec![section] })
    }

    /// A hook that draws in 2D: what it makes in the renderer and on the screen is the plugin's.
    fn draw<R>(&mut self, renderer: &mut Renderer, screen: &mut Screen, hook: impl FnOnce(&mut dyn Plugin, &mut Renderer, &mut Screen) -> R) -> Option<R> {
        renderer.drawn_by(Some(self.copy));
        screen.drawn_by(Some(self.copy));
        let result = self.ask_mut(|p| hook(p, renderer, screen));
        renderer.drawn_by(None);
        screen.drawn_by(None);
        result
    }
}

/// `hook`, its time added to `spent` while that is counted.
fn timed<R>(spent: &Cell<Option<Duration>>, hook: impl FnOnce() -> R) -> R {
    let Some(before) = spent.get() else { return hook() };
    let start = Instant::now();
    let result = hook();
    spent.set(Some(before + start.elapsed()));
    result
}

/// A plugin that panicked: which, and what it said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fallen {
    pub id: String,
    pub copy: u32,
    pub said: String,
}

/// The plugins that run, in order.
#[derive(Default)]
pub struct Plugins {
    list: Vec<Slot>,
    post: Post,
    asked: Vec<Asked>,
}

impl Plugins {
    /// Puts a plugin in at `at` (past the end, last).
    pub fn insert(&mut self, at: usize, Loaded { id, name, folder, copy, plugin, watch }: Loaded) {
        let own = Own { prefix: setup::prefix(&id), id, name, folder, ..Own::default() };
        self.list.insert(at.min(self.list.len()), Slot { own, copy, plugin, watch, spent: Cell::new(None), drew: false, images: Images::default() });
        self.note_running();
    }

    fn note_running(&mut self) {
        self.post.running = self.list.iter().map(|s| s.own.id.clone()).collect();
    }

    /// Takes plugin `id` out: where it was, and the plugin by itself, to be asked its last hooks.
    pub fn remove(&mut self, id: &str) -> Option<(usize, Plugins)> {
        let at = self.position(id)?;
        let alone = Plugins { list: vec![self.list.remove(at)], ..Plugins::default() };
        self.note_running();
        Some((at, alone))
    }

    /// Puts those of `other` in at `at`.
    pub fn absorb(&mut self, at: usize, other: Plugins) {
        let at = at.min(self.list.len());
        self.list.splice(at..at, other.list);
        self.note_running();
    }

    pub fn position(&self, id: &str) -> Option<usize> {
        self.list.iter().position(|s| s.own.id == id)
    }

    /// The number of plugin `id`'s copy.
    pub fn copy(&self, id: &str) -> Option<u32> {
        self.list.iter().find(|s| s.own.id == id).map(|s| s.copy)
    }

    /// Every plugin's id and copy, in order.
    pub fn copies(&self) -> impl Iterator<Item = (&str, u32)> {
        self.list.iter().map(|s| (s.own.id.as_str(), s.copy))
    }

    /// Every plugin's settings ([`Setup`]) with its id and copy.
    pub fn settings(&self) -> impl Iterator<Item = (&str, &[Setting])> {
        self.list.iter().map(|s| (s.own.id.as_str(), s.own.settings.as_slice()))
    }

    /// Plugin `id`'s commands ([`Setup::command`]).
    pub fn commands(&self, id: &str) -> &[String] {
        self.list.iter().find(|s| s.own.id == id).map_or(&[], |s| &s.own.commands)
    }

    /// What last went wrong with plugin `id` that it goes on after.
    pub fn trouble(&self, id: &str) -> Option<String> {
        self.list.iter().find(|s| s.own.id == id)?.watch.trouble()
    }

    /// The plugins that panicked since the last call, taken out. They stay in memory as the
    /// panic left them: nothing more of theirs is run.
    pub fn take_fallen(&mut self) -> Vec<Fallen> {
        let fallen: Vec<Fallen> = self
            .list
            .extract_if(.., |s| s.watch.fell().is_some())
            .map(|Slot { own, copy, plugin, watch, .. }| {
                std::mem::forget(plugin);
                Fallen { id: own.id, copy, said: watch.fell().unwrap_or_default().to_owned() }
            })
            .collect();
        if !fallen.is_empty() {
            self.note_running();
        }
        fallen
    }

    /// The GPU found the last frame wrong, by `said`: the plugin that drew into it, of several
    /// the one loaded last, is asked no more. `false` when none drew.
    pub fn blame(&self, said: &str) -> bool {
        let last = self.list.iter().filter(|s| s.drew).max_by_key(|s| s.copy);
        last.inspect(|s| s.watch.fall(said.to_owned())).is_some()
    }

    /// The plugins' last hook, and their end.
    pub fn end(self) {
        for Slot { mut plugin, watch, .. } in self.list {
            watch.run(|| plugin.on_unload());
            if watch.fell().is_some() {
                std::mem::forget(plugin);
            } else {
                watch.run(move || drop(plugin));
            }
        }
    }

    /// Whether what the hooks of each take is counted from now on.
    pub fn measure(&mut self, on: bool) {
        for s in &self.list {
            s.spent.set(on.then(|| s.spent.get().unwrap_or_default()));
        }
    }

    /// What the hooks of each took since the last call, while they are measured.
    pub fn take_spent(&mut self) -> Vec<(String, Duration)> {
        self.list.iter().filter_map(|s| Some((s.own.id.clone(), s.spent.replace(s.spent.get().map(|_| Duration::ZERO))?))).collect()
    }

    /// `hook` of every plugin in turn.
    fn each(&mut self, mut hook: impl FnMut(&mut dyn Plugin)) {
        for s in &mut self.list {
            s.ask_mut(|p| hook(p));
        }
    }

    /// What every plugin gives, one after another.
    fn all<R>(&mut self, mut hook: impl FnMut(&mut dyn Plugin) -> Vec<R>) -> Vec<R> {
        self.list.iter_mut().filter_map(|s| s.ask_mut(|p| hook(p))).flatten().collect()
    }

    /// What the first plugin that gives something gives.
    fn first<R>(&mut self, mut hook: impl FnMut(&mut dyn Plugin) -> Option<R>) -> Option<R> {
        self.list.iter_mut().find_map(|s| s.ask_mut(|p| hook(p)).flatten())
    }

    /// Whether a plugin says yes (those after it are not asked).
    fn any(&mut self, mut hook: impl FnMut(&mut dyn Plugin) -> bool) -> bool {
        self.list.iter_mut().any(|s| s.ask_mut(|p| hook(p)).unwrap_or(false))
    }

    /// The same of a hook that changes nothing.
    fn has(&self, hook: impl Fn(&dyn Plugin) -> bool) -> bool {
        self.list.iter().any(|s| s.ask(&hook).unwrap_or(false))
    }

    /// The plugin that replaces `element`.
    fn replacing(&mut self, element: HudElement) -> Option<&mut Slot> {
        self.list.iter_mut().find(|s| s.ask(|p| p.replaces(element)).unwrap_or(false))
    }

    /// What the plugins need of the video setup, together.
    pub fn video_needs(&self) -> VideoNeeds {
        let mut all = VideoNeeds::default();
        for needs in self.list.iter().filter_map(|s| s.ask(|p| p.video_needs())) {
            all.unsupported.extend(needs.unsupported);
            all.preferred.extend(needs.preferred);
            all.linear_blending |= needs.linear_blending;
            all.own_multisampling |= needs.own_multisampling;
        }
        all.preferred.retain(|b| !all.unsupported.contains(b));
        all
    }

    /// Every plugin's commands and cvars, those it declares among them ([`Plugin::setup`]).
    pub fn register(&mut self, console: &mut Console) {
        for s in &mut self.list {
            console.owned_by(s.copy, |console| {
                s.ask(|p| p.register(console));
                let mut setup = Setup::new(&s.own.id);
                s.ask(|p| p.setup(&mut setup));
                if let Some(wrong) = setup.register(console) {
                    s.watch.fall(wrong);
                }
                (s.own.settings, s.own.commands) = (setup.settings, setup.commands);
            });
        }
    }

    /// Every plugin's files in place of the game's, by its copy.
    pub fn game_files(&mut self, fs: &FileSystem) -> Vec<(u32, GameFiles)> {
        self.list.iter_mut().filter_map(|s| Some((s.copy, s.ask_mut(|p| p.game_files(fs))?))).collect()
    }

    /// Every plugin's font faces, by its copy.
    pub fn fonts(&mut self) -> Vec<(u32, Vec<Vec<u8>>)> {
        self.list.iter_mut().filter_map(|s| Some((s.copy, s.ask_mut(|p| p.fonts())?))).collect()
    }

    /// The first plugin's skin for the game UI, and its copy.
    pub fn vgui_skin(&mut self) -> Option<(u32, Box<dyn gs_vgui::skin::Skin>)> {
        self.list.iter_mut().find_map(|s| {
            let skin = s.ask_mut(|p| p.vgui_skin()).flatten()?;
            Some((s.copy, Box::new(Watched::new(&s.watch, skin)) as Box<dyn gs_vgui::skin::Skin>))
        })
    }

    pub fn start(&mut self, host: &Host, renderer: &Renderer) {
        self.each(|p| p.start(host, renderer));
    }

    /// They are in ([`Plugin::on_load`]).
    pub fn load(&mut self, host: &Host, now: &Now) {
        self.each_told(host, now, |p, game| p.on_load(game));
    }

    /// What there is in `news`, told to every plugin; then the commands that came for them, what
    /// they have for each other, and the frame.
    pub fn tell(&mut self, host: &Host, news: &mut News) {
        let events = news.take();
        let now = &news.now;
        for event in &events {
            self.each_told(host, now, |p, game| tell(p, game, event));
        }
        for Asked { copy, name, args } in std::mem::take(&mut self.asked) {
            if let Some(s) = self.list.iter_mut().find(|s| s.copy == copy) {
                s.told(host, now, &self.post, |p, game| p.on_command(game, &name, &args));
            }
        }
        for letter in self.post.letters.take() {
            for s in self.list.iter_mut().filter(|s| s.own.id != letter.from) {
                s.told(host, now, &self.post, |p, game| p.on_message(game, &letter));
            }
        }
        self.each_told(host, now, |p, game| p.on_frame(game));
    }

    /// Simple hook `hook` of every plugin in turn.
    fn each_told(&mut self, host: &Host, now: &Now, mut hook: impl FnMut(&mut dyn Plugin, &Game)) {
        for s in &mut self.list {
            s.told(host, now, &self.post, |p, game| hook(p, game));
        }
    }

    /// The plugins draw over the HUD ([`Plugin::on_draw`]) of a frame that shows `view`.
    pub fn draw(&mut self, host: &Host, now: &Now, renderer: &mut Renderer, screen: &mut Screen, view: &[f32; 16]) {
        for Slot { own, copy, plugin, watch, spent, images, .. } in &mut self.list {
            renderer.drawn_by(Some(*copy));
            screen.drawn_by(Some(*copy));
            let game = Game { host, now, own, post: &self.post };
            let mut draw = Draw { game, screen, renderer, images, view };
            timed(spent, || watch.run(|| plugin.on_draw(&mut draw)));
        }
        renderer.drawn_by(None);
        screen.drawn_by(None);
    }

    /// What the player says, as the plugins leave it; whether it is sent.
    pub fn say(&mut self, host: &Host, now: &Now, say: &mut Say) -> bool {
        self.list.iter_mut().all(|s| s.told(host, now, &self.post, |p, game| p.on_say(game, say)).unwrap_or(true))
    }

    /// Whether a plugin took the key ([`Plugin::on_key`]).
    pub fn key(&mut self, host: &Host, now: &Now, key: &str, down: bool) -> bool {
        self.list.iter_mut().any(|s| s.told(host, now, &self.post, |p, game| p.on_key(game, key, down)).unwrap_or(false))
    }

    pub fn level(&mut self, host: &Host, map: &MapAssets, renderer: &Renderer) {
        self.each(|p| p.level(host, map, renderer));
    }

    pub fn frame(&mut self, host: &Host, client: &ClientFrame) {
        self.each(|p| p.frame(host, client));
    }

    /// Every plugin's [`Plugin::world_images`], a later plugin's after an earlier's, and the
    /// copies that gave some.
    pub fn world_images(&mut self, cvars: &Cvars, again: bool) -> (Vec<WorldImage>, Vec<(u32, usize)>) {
        let (mut images, mut givers) = (Vec::new(), Vec::new());
        for s in &mut self.list {
            let given = s.ask_mut(|p| p.world_images(cvars, again)).unwrap_or_default();
            if !given.is_empty() {
                givers.push((s.copy, given.len()));
                images.extend(given);
            }
        }
        (images, givers)
    }

    pub fn world_images_shown(&mut self, host: &Host, images: &[WorldImage]) {
        self.each(|p| p.world_images_shown(host, images));
    }

    pub fn draws_world(&self) -> bool {
        self.has(|p| p.draws_world())
    }

    /// What the plugins keep for their next copies ([`Plugin::keep`]), one after another.
    pub fn keep(&mut self) -> Vec<u8> {
        self.all(|p| p.keep())
    }

    pub fn restore(&mut self, kept: &[u8]) {
        self.each(|p| p.restore(kept));
    }

    /// The program's command line, when it is one of a plugin's own.
    pub fn command_line(&mut self, program: &dyn Program, args: &[String]) -> Option<anyhow::Result<()>> {
        self.first(|p| p.command_line(program, args))
    }

    /// Whether a plugin took the command; one it declared comes to it with the frame's news.
    pub fn command(&mut self, args: &Args) -> bool {
        if self.any(|p| p.command(args)) {
            return true;
        }
        let asked = self.list.iter().find_map(|s| {
            let name = s.own.commands.iter().find(|name| name.eq_ignore_ascii_case(args.arg(0)))?;
            Some(Asked { copy: s.copy, name: name[s.own.prefix.len()..].to_owned(), args: (1..args.argc()).map(|k| args.arg(k).to_owned()).collect() })
        });
        let taken = asked.is_some();
        self.asked.extend(asked);
        taken
    }

    pub fn replaces(&self, element: HudElement) -> bool {
        self.has(|p| p.replaces(element))
    }

    pub fn suppresses(&self, element: HudElement) -> bool {
        self.has(|p| p.suppresses(element))
    }

    pub fn motd_page_rect(&self) -> Option<(i32, i32, i32, i32)> {
        self.list.iter().find_map(|s| s.ask(|p| p.motd_page_rect()).flatten())
    }

    pub fn user_message(&mut self, hud: &Hud, eng: &dyn HudEngine, name: &str, data: &[u8]) {
        self.each(|p| p.user_message(hud, eng, name, data));
    }

    pub fn chat_line(&mut self, print: &ChatPrint) {
        self.each(|p| p.chat_line(print));
    }

    /// The server's text as the plugins leave it, each given what those before it left.
    pub fn server_text(&mut self, cvars: &Cvars, text: String, entered: Option<f32>) -> String {
        self.list.iter_mut().fold(text, |text, s| s.ask_mut(|p| p.server_text(cvars, &text, entered)).flatten().unwrap_or(text))
    }

    /// The input goes to the plugin that replaces `element`; what its menu does.
    pub fn menu_input(&mut self, host: &Host, element: HudElement, input: &MenuInput) -> MenuAction {
        self.replacing(element).and_then(|s| s.ask_mut(|p| p.menu_input(host, element, input))).unwrap_or_default()
    }

    pub fn update_hud(&mut self, host: &Host, hud: &Hud, eng: &dyn HudEngine, inputs: &HudInputs) {
        self.each(|p| p.update_hud(host, hud, eng, inputs));
    }

    pub fn draw_hud(&mut self, renderer: &mut Renderer, screen: &mut Screen, layer: HudLayer) {
        for s in &mut self.list {
            s.draw(renderer, screen, |p, renderer, screen| p.draw_hud(renderer, screen, layer));
        }
    }

    pub fn voice_mutes(&mut self) -> Vec<(i32, bool)> {
        self.all(|p| p.voice_mutes())
    }

    /// The plugins' HUD boxes ([`Plugin::hud_boxes`]), which the original's text keeps clear of.
    pub fn hud_boxes(&self) -> Vec<[i32; 4]> {
        self.list.iter().filter_map(|s| s.ask(|p| p.hud_boxes())).flatten().collect()
    }

    /// Those that show for a few seconds ([`Plugin::passing_hud_boxes`]).
    pub fn passing_hud_boxes(&self) -> Vec<[i32; 4]> {
        self.list.iter().filter_map(|s| s.ask(|p| p.passing_hud_boxes())).flatten().collect()
    }

    /// The first plugin showing a game menu, with the plugins' panels and their settings: whether
    /// one does.
    pub fn game_menu(&mut self, host: &Host, menu: &mut GameMenu<'_>) -> bool {
        menu.panels = self.all(|p| p.pause_panels(host.cvars));
        menu.panels.extend(self.list.iter().filter_map(|s| s.panel(host.cvars)));
        self.any(|p| p.game_menu(host, menu))
    }

    pub fn draw_game_menu(&mut self, renderer: &mut Renderer, screen: &mut Screen) {
        for s in &mut self.list {
            s.draw(renderer, screen, |p, renderer, screen| p.draw_game_menu(renderer, screen));
        }
    }

    pub fn draw_crosshair(&mut self, renderer: &mut Renderer, screen: &mut Screen, cvars: &Cvars) {
        if let Some(s) = self.replacing(HudElement::Crosshair) {
            s.draw(renderer, screen, |p, renderer, screen| p.draw_crosshair(renderer, screen, cvars));
        }
    }

    /// Whether a plugin drew the net graph (the first that does).
    pub fn net_graph(&mut self, view: &NetGraphView, cvars: &Cvars, screen: &mut Screen) -> bool {
        let drawn = self.list.iter_mut().any(|s| {
            screen.drawn_by(Some(s.copy));
            s.ask_mut(|p| p.net_graph(view, cvars, screen)).unwrap_or(false)
        });
        screen.drawn_by(None);
        drawn
    }

    /// The punch the view shows: the engine's through every plugin's [`Plugin::view_punch`].
    pub fn view_punch(&mut self, cvars: &Cvars, punch: [f32; 3], frametime: f32) -> [f32; 3] {
        self.list.iter_mut().fold(punch, |punch, s| s.ask_mut(|p| p.view_punch(cvars, punch, frametime)).unwrap_or(punch))
    }

    /// The first plugin's stand-in for the view model, and which plugin it is.
    pub fn view_model_stand_in(&self, path: &str, weapon: Option<i32>) -> Option<(usize, String)> {
        self.list.iter().enumerate().find_map(|(k, s)| Some((k, s.ask(|p| p.view_model_stand_in(path, weapon)).flatten()?)))
    }

    /// A plugin does `what` its own way.
    pub fn takes(&self, what: Takeover) -> bool {
        self.has(|p| p.takes(what))
    }

    /// The plugin standing in for the view model at `path` does `what` of it its own way
    /// ([`Takeover::ViewModelFlashes`], [`Takeover::ViewModelShells`]).
    pub fn view_model_takes(&self, path: &str, weapon: Option<i32>, what: Takeover) -> bool {
        self.view_model_stand_in(path, weapon).and_then(|(k, _)| self.list.get(k)?.ask(|p| p.takes(what))).unwrap_or(false)
    }

    /// A plugin draws the explosion `d` (an HE grenade's, the bomb's).
    pub fn explosion(&self, d: &Detonation) -> bool {
        self.has(|p| p.takes(Takeover::GrenadeExplosions) && p.explosion(d))
    }

    /// How far from the eye a plugin shows what the bullets' impacts throw up; `None` when none
    /// does.
    pub fn impact_reach(&self) -> Option<f32> {
        self.list.iter().filter_map(|s| s.ask(|p| p.takes(Takeover::ImpactEffects).then(|| p.impact_reach())).flatten()).reduce(f32::max)
    }

    /// The scene behind the main menu, of the first plugin that draws one.
    pub fn menu_scene(&mut self, host: &Host, size: (u32, u32)) -> Option<MenuScene> {
        self.list.iter_mut().find_map(|s| {
            let mut scene = s.ask_mut(|p| p.menu_scene(host, size)).flatten()?;
            s.drew = true;
            watch_layers(&s.watch, &mut scene.layers);
            scene.hdr = scene.hdr.and_then(|hdr| watch_resolve(&s.watch, hdr));
            Some(scene)
        })
    }

    /// The frame to every plugin in turn.
    pub fn render(&mut self, host: &Host, frame: &mut RenderFrame) {
        for (k, s) in self.list.iter_mut().enumerate() {
            frame.plugin = k;
            let (before, resolved) = (frame.layers(), frame.resolve());
            s.ask_mut(|p| p.render(host, frame));
            let own = frame.layers_from(before);
            s.drew = !own.is_empty();
            watch_layers(&s.watch, own);
            let own = frame.resolve().filter(|new| resolved.as_ref().is_none_or(|old| !Arc::ptr_eq(old, new)));
            if let Some(own) = own {
                frame.set_resolve(watch_resolve(&s.watch, own).or(resolved));
            }
        }
    }

    pub fn overlay(&mut self, host: &Host, target: &wgpu::TextureView, size: (u32, u32)) {
        self.each(|p| p.overlay(host, target, size));
    }

    /// Whether a plugin took the event.
    pub fn input(&mut self, host: &Host, event: &WindowEvent, cx: &mut InputContext) -> bool {
        self.any(|p| p.input(host, event, cx))
    }

    pub fn own_players(&self) -> Vec<usize> {
        self.list.iter().filter_map(|s| s.ask(|p| p.own_players())).flatten().collect()
    }

    /// The first plugin's place to draw player `entity` at ([`Plugin::shown_at`]).
    pub fn shown_at(&self, entity: usize) -> Option<[f32; 3]> {
        self.list.iter().find_map(|s| s.ask(|p| p.shown_at(entity)).flatten())
    }

    /// Custom resources supplied by all plugins for this connection frame.
    pub fn custom_resources(&mut self) -> Vec<(Resource, Vec<u8>)> {
        self.all(|p| p.custom_resources())
    }

    /// The first plugin's taking over the local player's command ([`Plugin::drive`]).
    pub fn drive(&mut self, host: &Host, player: &DriveIn) -> Option<Drive> {
        self.first(|p| p.drive(host, player))
    }

    /// Every plugin's adjustment to the local player's own command ([`Plugin::adjust_move`]).
    pub fn adjust_move(&mut self, host: &Host, player: &DriveIn, own: &mut DriveCommand) {
        self.each(|p| p.adjust_move(host, player, own));
    }

    /// The first plugin's yaw for the local player's own command ([`Plugin::steer`]).
    pub fn steer(&mut self, host: &Host, player: &DriveIn, own: &DriveCommand) -> Option<f32> {
        self.first(|p| p.steer(host, player, own))
    }

    /// The commands the client holds back before sending: the most any plugin asks for
    /// ([`Plugin::choke`]).
    pub fn choke(&mut self, cvars: &Cvars) -> u32 {
        self.list.iter_mut().filter_map(|s| s.ask_mut(|p| p.choke(cvars))).max().unwrap_or(0)
    }

    /// The client's authenticator (`own` gives it) wrapped by each plugin in turn
    /// ([`Plugin::wrap_authenticator`]).
    pub fn wrap_authenticator(&mut self, own: impl Fn() -> Box<dyn Authenticator>) -> Box<dyn Authenticator> {
        'anew: loop {
            let mut auth = own();
            for s in self.list.iter_mut().filter(|s| s.watch.fell().is_none()) {
                match s.ask_mut(|p| p.wrap_authenticator(auth)) {
                    Some(wrapped) => auth = Box::new(Watched::new(&s.watch, wrapped)),
                    // (It fell, and what it was given went with it.)
                    None => continue 'anew,
                }
            }
            return auth;
        }
    }

    /// Whether any plugin explicitly sends zero-duration commands ([`Plugin::zero_msec`]).
    pub fn zero_msec(&mut self, cvars: &Cvars) -> bool {
        self.any(|p| p.zero_msec(cvars))
    }

    /// The first plugin override for the next packet's new-command count.
    pub fn move_new_commands(&mut self, cvars: &Cvars) -> Option<usize> {
        self.first(|p| p.move_new_commands(cvars))
    }

    /// The first plugin's target for the next movement command's sequence.
    pub fn move_sequence(&mut self, next_sequence: u32, buttons: u16) -> Option<u32> {
        self.first(|p| p.move_sequence(next_sequence, buttons))
    }

    pub fn move_sent(&mut self) {
        self.each(|p| p.move_sent());
    }

    /// The first plugin's fake latency for the next movement packet.
    pub fn move_ack_latency(&mut self) -> Option<f64> {
        self.first(|p| p.move_ack_latency())
    }

    pub fn pause(&mut self, paused: bool) {
        self.each(|p| p.pause(paused));
    }

    pub fn voice_data(&mut self, sender: usize, data: &[u8]) {
        self.each(|p| p.voice_data(sender, data));
    }

    /// The first plugin's voice this move ([`Plugin::voice_out`]).
    pub fn voice_out(&mut self, out: &mut [u8]) -> usize {
        self.first(|p| Some(p.voice_out(out)).filter(|&n| n > 0)).unwrap_or(0)
    }

    pub fn wants_cursor(&self, chat_open: bool) -> bool {
        self.has(|p| p.wants_cursor(chat_open))
    }

    /// Every plugin's sounds for a device at `rate`, by its copy.
    pub fn sounds(&mut self, rate: u32) -> Vec<(u32, PluginAudio)> {
        let mut out = Vec::new();
        for s in &mut self.list {
            if let Some(PluginAudio { sounds, stream }) = s.ask_mut(|p| p.sounds(rate)).flatten() {
                out.push((s.copy, PluginAudio { sounds: Box::new(Watched::new(&s.watch, sounds)), stream: Box::new(Watched::new(&s.watch, stream)) }));
            }
        }
        out
    }
}

/// `event` told by the hook that is for it.
fn tell(p: &mut dyn Plugin, game: &Game, event: &Event) {
    match event {
        Event::Connection(was) => p.on_connection(game, *was),
        Event::Player(number, change) => p.on_player(game, *number, change),
        Event::Kill(kill) => p.on_kill(game, kill),
        Event::Hit(hit) => p.on_hit(game, hit),
        Event::Round(round) => p.on_round(game, *round),
        Event::Bomb(bomb) => p.on_bomb(game, *bomb),
        Event::Weapon(was) => p.on_weapon(game, was),
        Event::Chat(chat) => p.on_chat(game, chat),
        Event::Recording(on) => p.on_recording(game, *on),
    }
}

/// A plugin's draws, run under its watch.
#[allow(clippy::arc_with_non_send_sync, reason = "a frame's draws stay on the thread that draws it")]
fn watch_layers(watch: &Watch, layers: &mut [(Stage, Arc<dyn LayerDraw>)]) {
    for (_, layer) in layers {
        *layer = Arc::new(Watched::new(watch, Arc::clone(layer)));
    }
}

/// A plugin's resolve, run under its watch; none when it falls at once.
fn watch_resolve(watch: &Watch, resolve: Arc<dyn gs_render::HdrResolve>) -> Option<Arc<dyn gs_render::HdrResolve>> {
    Some(Arc::new(WatchedResolve::new(watch, resolve)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Holds back `1` command, or panics.
    struct Choker {
        falls: bool,
    }

    impl Plugin for Choker {
        fn setup(&self, my: &mut Setup) {
            my.slider("most", "The most held back", 0.0..=8.0, 1.0);
            my.command("now");
            if self.falls {
                my.switch("on it", "", true);
            }
        }

        fn choke(&mut self, _cvars: &Cvars) -> u32 {
            assert!(!self.falls, "out of my depth");
            1
        }
    }

    fn loaded(id: &str, copy: u32, falls: bool) -> Loaded {
        Loaded { id: id.to_owned(), name: id.to_uppercase(), folder: Default::default(), copy, plugin: Box::new(Choker { falls }), watch: Watch::default() }
    }

    /// What a plugin declares is a cvar and a command under its id, the cvar on a panel; a name
    /// that is none takes it out.
    #[test]
    fn a_plugin_s_settings_and_commands_go_by_its_id() {
        let mut console = Console::new(true);
        let mut plugins = Plugins::default();
        plugins.insert(0, loaded("hold-back", 1, false));
        plugins.insert(1, loaded("ill", 2, true));
        plugins.register(&mut console);
        assert_eq!(console.cvars.value("hold_back_most"), 1.0);
        let panel = plugins.list[0].panel(&console.cvars).unwrap();
        assert_eq!((panel.title.as_str(), panel.sections[0].fields.len()), ("HOLD-BACK", 1));
        assert!(plugins.command(&gs_common::token::tokenize("HOLD_BACK_NOW 5 \"a b\"")));
        assert!(!plugins.command(&gs_common::token::tokenize("hold_back_later")));
        assert_eq!(plugins.asked.iter().map(|a| (a.copy, a.name.as_str(), a.args.join("|"))).collect::<Vec<_>>(), [(1, "now", "5|a b".to_owned())]);
        let fallen = plugins.take_fallen();
        assert!(fallen.len() == 1 && fallen[0].id == "ill" && fallen[0].said.contains("\"on it\""), "{fallen:?}");
        assert_eq!(plugins.post.running, ["hold-back"]);
    }

    #[test]
    fn a_plugin_that_panics_goes_and_the_others_stay() {
        let mut plugins = Plugins::default();
        plugins.insert(0, loaded("well", 1, false));
        plugins.insert(0, loaded("ill", 2, true));
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| if !note_panic(info) { hook(info) }));
        assert_eq!(plugins.choke(&Cvars::default()), 1, "the other's word stands");
        assert_eq!(plugins.choke(&Cvars::default()), 1, "it is not asked again");
        let fallen = plugins.take_fallen();
        assert_eq!(fallen.len(), 1);
        assert_eq!((fallen[0].id.as_str(), fallen[0].copy), ("ill", 2));
        assert!(fallen[0].said.starts_with("out of my depth (") && fallen[0].said.contains("plugins.rs:"), "{}", fallen[0].said);
        assert_eq!((plugins.position("well"), plugins.position("ill"), plugins.take_fallen()), (Some(0), None, Vec::new()));
    }

    #[test]
    fn a_new_copy_takes_the_old_ones_place() {
        let mut plugins = Plugins::default();
        for (copy, id) in (1..).zip(["a", "b", "c"]) {
            plugins.insert(usize::MAX, loaded(id, copy, false));
        }
        let (at, old) = plugins.remove("b").unwrap();
        old.end();
        let mut new = Plugins::default();
        new.insert(0, loaded("b", 4, false));
        plugins.absorb(at, new);
        assert_eq!(plugins.copies().collect::<Vec<_>>(), [("a", 1), ("b", 4), ("c", 3)]);
        plugins.measure(true);
        plugins.choke(&Cvars::default());
        assert_eq!(plugins.take_spent().into_iter().map(|(id, _)| id).collect::<Vec<_>>(), ["a", "b", "c"]);
        plugins.measure(false);
        plugins.choke(&Cvars::default());
        assert_eq!(plugins.take_spent(), Vec::new());
    }

    /// Of a frame the GPU found wrong it is known that plugins drew in it, not which: the last
    /// one loaded is the likeliest, a copy just built.
    #[test]
    fn a_wrong_frame_is_the_last_plugins_that_drew_in_it() {
        let mut plugins = Plugins::default();
        for (copy, id) in [(5, "world"), (9, "built"), (7, "hud")] {
            plugins.insert(usize::MAX, loaded(id, copy, false));
        }
        assert!(!plugins.blame("a pipeline of another format"), "none drew");
        plugins.list[0].drew = true;
        plugins.list[1].drew = true;
        assert!(plugins.blame("a pipeline of another format"));
        assert_eq!(plugins.take_fallen(), [Fallen { id: "built".to_owned(), copy: 9, said: "a pipeline of another format".to_owned() }]);
    }
}
