//! The plugins while the game runs (not in the original; docs/deviations.md "Plugins"): one let
//! in, taken out, or a new copy put in its place. All the game has of a plugin is noted under its
//! copy's number — its commands and cvars, the files it has in place of the game's, its fonts,
//! its images, its sounds, the world's images it changed — and goes with it, whether the player
//! took it out or it panicked. One that comes gets what those found at the start got; when it
//! fails at that, the copy it was to replace goes on.

use std::rc::Rc;

use cs_plugin::{Link, Phase, Plugins, Seat, Team, VideoNeeds, WorldImage};
use gs_gameui::plugins::{Order, PluginRow};

use super::*;
use crate::loader::{Known, State, said};

/// How often the plugins' files are looked at.
const LOOK: Duration = Duration::from_millis(500);
/// Where dev mode says what became of a plugin (a `Con_NXPrintf` line), and for how long.
const NOTICE: (i32, f32) = (20, 6.0);

/// The client's own authenticator, which the plugins' wrap, kept apart from theirs: they come
/// and go around it.
#[derive(Clone)]
pub(super) struct OwnAuth(Rc<std::cell::RefCell<Box<dyn Authenticator>>>);

impl OwnAuth {
    pub(super) fn new(auth: Box<dyn Authenticator>) -> OwnAuth {
        OwnAuth(Rc::new(std::cell::RefCell::new(auth)))
    }

    /// With the plugins' around it.
    pub(super) fn wrapped(&self, plugins: &mut Plugins) -> Box<dyn Authenticator> {
        plugins.wrap_authenticator(|| Box::new(self.clone()))
    }
}

impl Authenticator for OwnAuth {
    fn ticket(&mut self, server_steam_id: u64, ip: std::net::Ipv4Addr, port: u16, secure: bool) -> Result<Vec<u8>, String> {
        self.0.borrow_mut().ticket(server_steam_id, ip, port, secure)
    }

    fn end_session(&mut self) {
        self.0.borrow_mut().end_session();
    }

    fn run_frame(&mut self) {
        self.0.borrow_mut().run_frame();
    }

    fn steam_user_ticket(&self) -> bool {
        self.0.borrow().steam_user_ticket()
    }
}

/// What the game keeps for the plugins while they run.
pub(super) struct Plugged {
    pub auth: OwnAuth,
    /// What the video was set up for.
    pub video: VideoNeeds,
    /// The copy whose skin draws the game UI.
    pub skin: Option<u32>,
    /// The world's images drawn in place of the level's own: which texture (none: the sky), and
    /// whose.
    pub images: Vec<(Option<usize>, u32)>,
    /// They are to be given once more: a plugin that draws the world came in after them.
    images_again: bool,
    /// The files the game UI is made of are others than it was made of.
    ui_stale: bool,
    /// What the player had set of the plugins that went since the game started, by id.
    left: std::collections::HashMap<String, Vec<(String, String)>>,
    /// When the files were last looked at, and what the player asked for in the window.
    looked: Instant,
    orders: Vec<(String, Order)>,
    /// What a frame costs of each plugin (milliseconds), while the window shows it: since when
    /// and over how many frames it is counted.
    costs: Vec<(String, f64)>,
    counted: Option<Instant>,
    frames: u32,
}

impl Plugged {
    pub(super) fn new(auth: OwnAuth, video: VideoNeeds, skin: Option<u32>) -> Plugged {
        Plugged { auth, video, skin, images: Vec::new(), images_again: false, ui_stale: false, left: Default::default(), looked: Instant::now(), orders: Vec::new(), costs: Vec::new(), counted: None, frames: 0 }
    }
}

impl Running {
    /// At a host frame's start, before anything is asked of the plugins: those that panicked are
    /// taken out, what the player asked for is done, and in dev mode the files written anew are
    /// let in.
    pub(super) fn tend_plugins(&mut self) {
        for wrong in cs_plugin::take_complaints() {
            if !self.plugins.blame(&wrong) {
                crate::crash::stop(&format!("The GPU refused a call:\n{wrong}"));
            }
        }
        let fallen = self.plugins.take_fallen();
        for f in &fallen {
            self.leave(&f.id, f.copy);
            self.loader.set_state(&f.id, State::Failed(f.said.clone()));
            self.tell(&format!("Plugin {} failed and is off: {}", f.id, f.said), false);
        }
        if !fallen.is_empty() {
            self.settle();
        }
        for (file, order) in std::mem::take(&mut self.plugged.orders) {
            self.carry_out(&file, order);
        }
        let shown = self.gameui.plugins_shown();
        if (shown || self.loader.dev()) && self.plugged.looked.elapsed() >= LOOK {
            self.plugged.looked = Instant::now();
            for file in self.loader.changed() {
                if self.loader.dev() {
                    self.let_in(&file);
                } else {
                    self.look_at(&file);
                }
            }
        }
        self.fill_window(shown);
    }

    /// What the player asked for in the plugins' window.
    fn carry_out(&mut self, file: &str, order: Order) {
        let on = match order {
            Order::Folder => return open_folder(self.loader.dir()),
            Order::Off => false,
            // (A file that has changed is let run as it is now.)
            Order::On | Order::Reload => true,
        };
        if let Err(e) = self.loader.allow(file, on) {
            self.tell(&format!("The plugins' list is not kept: {e}"), false);
        }
        if on {
            self.let_in(file);
        } else {
            self.take_out(file);
        }
    }

    /// A file new or changed while the game runs, outside dev mode: told of, not run.
    fn look_at(&mut self, file: &str) {
        let known = self.loader.look(file);
        if self.running(file).is_none() {
            // (Let run it may be; nothing runs by itself in the middle of a game.)
            let state = if known.state == State::Runs { State::Restart } else { known.state };
            self.loader.note(Known { state, ..known });
        } else if self.loader.known_file(file).is_some_and(|k| k.digest != known.digest) {
            self.loader.note_trouble(known, "The file has changed: Reload runs the new one".to_owned());
        }
    }

    /// The id and copy of `file`'s plugin that runs.
    fn running(&self, file: &str) -> Option<(String, u32)> {
        let id = self.loader.known_file(file)?.id().to_owned();
        let copy = self.plugins.copy(&id)?;
        Some((id, copy))
    }

    /// `file`'s plugin let in, in the place of its copy that runs when there is one: that one goes
    /// once the new one is set up, and goes on when it fails at it.
    fn let_in(&mut self, file: &str) {
        let start = Instant::now();
        let old = self.running(file);
        let was = old.as_ref().map(|(_, copy)| *copy);
        let (mut known, loaded) = self.loader.take(file);
        let Some(loaded) = loaded else { return self.stays_out(known, old.is_some()) };
        let (id, copy) = (loaded.id.clone(), loaded.copy);
        let mut new = Plugins::default();
        new.insert(0, loaded);
        if !self.fits_video(&new.video_needs()) {
            known.state = State::Restart;
            return self.stays_out(known, old.is_some());
        }
        // The two copies' commands and cvars have the same names: the old one's make way.
        let replaced = old.as_ref().and_then(|(was, _)| self.plugins.remove(was));
        let values = match was {
            Some(was) => self.console.set_of(was),
            None => self.plugged.left.remove(&id).unwrap_or_else(|| self.loader.settings(&id, &self.fs)),
        };
        if let Some(was) = was {
            self.console.disown(was);
        }
        self.set_up(&mut new, copy, &values);
        if let Some(fallen) = new.take_fallen().pop() {
            self.withdraw(copy);
            if let (Some((at, mut plugin)), Some(was)) = (replaced, was) {
                plugin.register(&mut self.console);
                self.console.give_back(was, &values);
                self.plugins.absorb(at, plugin);
            }
            known.state = State::Failed(fallen.said);
            self.stays_out(known, old.is_some());
            return self.settle();
        }
        let at = match (replaced, was) {
            (Some((at, mut plugin)), Some(was)) => {
                let kept = plugin.keep();
                plugin.end();
                self.withdraw(was);
                new.restore(&kept);
                known.reloads += 1;
                at
            }
            _ => self.loader.before(file, self.plugins.copies().map(|(id, _)| id)),
        };
        if let Some(audio) = &mut self.audio {
            for (copy, sounds) in new.sounds(audio.rate()) {
                audio.attach(copy, sounds);
            }
        }
        self.plugged.images_again |= new.draws_world() && !self.plugged.images.is_empty();
        self.plugins.absorb(at, new);
        self.settle();
        known.took = start.elapsed();
        let what = if old.is_some() { "reloaded" } else { "on" };
        self.tell(&format!("Plugin {} {what} ({:.0} ms)", known.id(), known.took.as_secs_f64() * 1000.0), true);
        self.loader.note(known);
    }

    /// A plugin's file that does not run as it is now, and why; `other` of its copies does.
    fn stays_out(&mut self, known: Known, other: bool) {
        let why = said(&known.state);
        // (A file a build is still at is looked at again and again: it is told of once.)
        let told = self.loader.known_file(&known.file).is_some_and(|k| if other { k.trouble.as_ref() == Some(&why) } else { k.state == known.state });
        if known.state != State::Off && !told {
            let still = if other { " (the one before goes on)" } else { "" };
            self.tell(&format!("Plugin {}: {why}{still}", known.id()), known.state == State::Restart);
        }
        if other {
            self.loader.note_trouble(known, why);
        } else {
            self.loader.note(known);
        }
    }

    /// `file`'s plugin taken out.
    fn take_out(&mut self, file: &str) {
        if let Some((id, copy)) = self.running(file) {
            if let Some((_, plugin)) = self.plugins.remove(&id) {
                plugin.end();
            }
            self.leave(&id, copy);
            self.settle();
            self.tell(&format!("Plugin {id} off"), true);
        }
        let known = self.loader.look(file);
        self.loader.note(known);
    }

    /// The video was set up for what a plugin needs of it.
    fn fits_video(&self, needs: &VideoNeeds) -> bool {
        let had = &self.plugged.video;
        !needs.unsupported.contains(&self.output.gpu.adapter.get_info().backend)
            && (!needs.linear_blending || had.linear_blending)
            && (!needs.own_multisampling || had.own_multisampling)
    }

    /// Plugin copy `copy`, alone in `new`, set up as those found at the start were: its files and
    /// fonts, its commands and cvars at the player's `values`, its start, the level.
    fn set_up(&mut self, new: &mut Plugins, copy: u32, values: &[(String, String)]) {
        for (copy, files) in new.game_files(&self.fs) {
            self.plugged.ui_stale |= !files.is_empty();
            for (path, data) in files {
                self.fs.put_overlay(copy, &path, data);
            }
        }
        for (copy, faces) in new.fonts() {
            self.screen.add_font_faces(copy, &faces);
        }
        new.register(&mut self.console);
        self.console.give_back(copy, values);
        let host = self.output.plugin_host(&self.fs, &self.console, &self.screen.localize, &self.plugin_commands);
        new.start(&host, &self.renderer);
        if let Some(map) = &self.map {
            new.level(&host, map, &self.renderer);
        }
        new.load(&host, &self.news.now);
        self.loader.declare(new.settings());
    }

    /// The frame's packets are in: the plugins are told what they brought and what else is new
    /// ([`cs_plugin::News`]).
    pub(super) fn tell_plugins(&mut self) {
        let (client, hud) = (&self.client, &self.hud);
        let link = match client.state() {
            gs_client::State::Disconnected => Link::Menu,
            gs_client::State::Active if client.demo_playing() => Link::Demo,
            gs_client::State::Active => Link::Playing,
            _ => Link::Loading,
        };
        let me = self.local_player();
        let watches = client.spectator() || hud.state.user1 != 0;
        let players = &client.level().players;
        let seat = |number: usize| {
            let (player, score) = (players.get(number.checked_sub(1)?)?, hud.players.get(number)?);
            let team = Team::of(score.teamnumber);
            let alive = team != Team::None && !score.dead;
            (!player.name.is_empty()).then_some(Seat { name: &player.name, info: &player.info, team, alive, frags: score.frags, deaths: score.deaths, ping: player.ping })
        };
        let now = &mut self.news.now;
        (now.time, now.frametime, now.link) = (self.clock.realtime, self.clock.frametime, link);
        let map = client.server_info().filter(|_| link != Link::Menu).map_or("", |info| info.map_model.as_str());
        let map = map.strip_prefix("maps/").unwrap_or(map);
        let map = map.strip_suffix(".bsp").unwrap_or(map);
        if now.map != map {
            map.clone_into(&mut now.map);
        }
        now.server = client.server_addr().filter(|_| matches!(link, Link::Loading | Link::Playing));
        now.recording = client.demo_recording();
        if matches!(link, Link::Playing | Link::Demo) {
            now.alive = !watches && seat(me).is_some_and(|s| s.alive);
            (now.health, now.armor, now.money) = (hud.health(), hud.armor(), hud.money());
            (now.score_t, now.score_ct) = hud.team_scores();
            now.time_left = (hud.show_timer && now.phase != Phase::None).then(|| (hud.round_time_end() - hud.time).max(0.0));
            let sim = client.sim();
            // (The weapon as predicted: a switch shows at once.)
            let held = hud.weapon(Some(sim.weapon).filter(|&id| sim.valid && id > 0)).filter(|_| now.alive);
            let (weapon, clip, ammo) = held.unwrap_or(("", -1, 0));
            let weapon = weapon.strip_prefix("weapon_").unwrap_or(weapon);
            if now.weapon != weapon {
                weapon.clone_into(&mut now.weapon);
            }
            (now.clip, now.ammo) = (clip, ammo);
            if sim.valid {
                (now.origin, now.velocity, now.on_ground, now.ducked) = (sim.origin, sim.velocity, sim.onground != -1, sim.usehull == 1);
            }
            now.angles = self.angles.to_array();
        }
        // (With `cl_lw 0` the server sends nothing of the weapons, the freeze time's flag among it.)
        let freeze = (now.alive && self.console.cvars.value("cl_lw") != 0.0).then_some(hud.state.user3 & 2 != 0);
        for hit in self.fights.take_hits() {
            self.news.hit(hit);
        }
        self.news.settle(me, freeze, seat);
        let host = self.output.plugin_host(&self.fs, &self.console, &self.screen.localize, &self.plugin_commands);
        self.plugins.tell(&host, &mut self.news);
    }

    /// Plugin `id`'s copy `copy` is gone: what the player set of it stays for its next, and the
    /// rest the game has of it goes.
    fn leave(&mut self, id: &str, copy: u32) {
        self.keep_settings(id, copy);
        self.plugged.left.insert(id.to_owned(), self.console.set_of(copy));
        self.withdraw(copy);
    }

    /// All the game has of plugin copy `copy` taken back.
    fn withdraw(&mut self, copy: u32) {
        self.console.disown(copy);
        self.renderer.disown(copy);
        self.screen.disown(copy);
        self.plugged.ui_stale |= self.fs.drop_overlay(copy);
        if let Some(audio) = &mut self.audio {
            audio.detach(copy);
        }
        let gone: Vec<Option<usize>> = self.plugged.images.extract_if(.., |(_, whose)| *whose == copy).map(|(which, _)| which).collect();
        if let Some(map) = &self.map {
            let own = |which: Option<usize>| match which {
                Some(index) => map.texture_image(index).map(|image| WorldImage::Texture { index, image, relief: None }),
                None => map.sky_images().map(|faces| WorldImage::Sky(Box::new(faces))),
            };
            let images: Vec<WorldImage> = gone.into_iter().filter_map(own).collect();
            self.show_world_images(&images);
        }
    }

    /// The world drawn with `images` from now on, and the plugins told.
    fn show_world_images(&mut self, images: &[WorldImage]) {
        if images.is_empty() {
            return;
        }
        for image in images {
            match image {
                WorldImage::Texture { index, image, .. } => self.renderer.replace_world_texture(*index, image),
                WorldImage::Sky(faces) => self.renderer.replace_sky(faces),
            }
        }
        let host = self.output.plugin_host(&self.fs, &self.console, &self.screen.localize, &self.plugin_commands);
        self.plugins.world_images_shown(&host, images);
    }

    /// The images plugins have the world drawn with instead, since the last frame.
    pub(super) fn plugin_world_images(&mut self) {
        let again = std::mem::take(&mut self.plugged.images_again);
        let (images, givers) = self.plugins.world_images(&self.console.cvars, again);
        let whose = givers.into_iter().flat_map(|(copy, n)| std::iter::repeat_n(copy, n));
        for (image, copy) in images.iter().zip(whose) {
            let which = match image {
                WorldImage::Texture { index, .. } => Some(*index),
                WorldImage::Sky(_) => None,
            };
            match self.plugged.images.iter_mut().find(|(w, _)| *w == which) {
                Some((_, by)) => *by = copy,
                None => self.plugged.images.push((which, copy)),
            }
        }
        self.show_world_images(&images);
    }

    /// After the plugins changed: what one of them alone gives is asked of those there are now,
    /// and the game UI made anew when its files are others.
    fn settle(&mut self) {
        let skinned = self.plugged.skin.is_some_and(|skin| self.plugins.copies().any(|(_, copy)| copy == skin));
        if !skinned {
            let skin = self.plugins.vgui_skin();
            self.plugged.skin = skin.as_ref().map(|(copy, _)| *copy);
            self.gameui.ui.set_skin(skin.map(|(_, skin)| skin));
            self.vgui.forget_skin(&mut self.renderer);
        }
        self.client.set_authenticator(self.plugged.auth.wrapped(&mut self.plugins));
        if std::mem::take(&mut self.plugged.ui_stale) {
            let mut loader = hud_host::Loader { renderer: &mut self.renderer, fs: &self.fs };
            self.screen.set_scheme(hud_host::engine_scheme(&self.fs));
            self.vgui.reload(&mut self.screen, &mut loader);
            self.gameui.ui.reload_scheme(gameui_host::tracker_scheme(&self.fs));
        }
        self.sync_menu_cursor();
    }

    /// Plugin `id`'s settings kept with it (not by the windowless harness, whose are its test's).
    fn keep_settings(&self, id: &str, copy: u32) {
        if !self.output.hidden {
            self.loader.keep_settings(id, &self.console.settings_text(copy));
        }
    }

    /// The game quits: every plugin's settings kept, then its last hook.
    pub(super) fn end_plugins(&mut self) {
        let copies: Vec<(String, u32)> = self.plugins.copies().map(|(id, copy)| (id.to_owned(), copy)).collect();
        for (id, copy) in copies {
            self.keep_settings(&id, copy);
        }
        std::mem::take(&mut self.plugins).end();
    }

    /// What became of a plugin: in the console, and in dev mode on the screen.
    fn tell(&mut self, text: &str, good: bool) {
        notify::con_printf(&format!("{text}\n"));
        if self.loader.dev() {
            let color = if good { [0.55, 1.0, 0.55] } else { [1.0, 0.45, 0.35] };
            self.nprint.nxprintf(NOTICE.0, NOTICE.1, color, text, self.clock.realtime);
        }
    }

    /// An order of the plugins' window, done at the next frame's start.
    pub(super) fn order_plugin(&mut self, file: String, order: Order) {
        self.plugged.orders.push((file, order));
    }

    /// `plugins <what> <plugin>` in the console, the plugin by its id, its name or its file.
    pub(super) fn plugin_command(&mut self, what: &str, name: &str) {
        let order = match what {
            "on" => Order::On,
            "off" => Order::Off,
            "reload" => Order::Reload,
            _ => {
                for k in self.loader.known() {
                    notify::con_printf(&format!("{} ({}): {}\n", k.id(), k.file, k.trouble.clone().unwrap_or_else(|| said(&k.state))));
                }
                return notify::con_printf("plugins [on|off|reload <plugin>]\n");
            }
        };
        let named = |k: &&Known| [k.id(), k.name(), &k.file].iter().any(|n| n.eq_ignore_ascii_case(name));
        let file = self.loader.known().find(named).map(|k| k.file.clone());
        match file {
            Some(file) => self.order_plugin(file, order),
            None => notify::con_printf(&format!("There is no plugin {name}\n")),
        }
    }

    /// The plugins as their window shows them, while it is `shown`: what each takes of a frame is
    /// measured then, and worked out every [`LOOK`].
    fn fill_window(&mut self, shown: bool) {
        if !shown {
            if self.plugged.counted.take().is_some() {
                self.plugins.measure(false);
                self.plugged.costs.clear();
            }
            return;
        }
        self.plugins.measure(true);
        let since = *self.plugged.counted.get_or_insert_with(Instant::now);
        self.plugged.frames += 1;
        if since.elapsed() >= LOOK {
            let frames = f64::from(std::mem::take(&mut self.plugged.frames));
            self.plugged.costs = self.plugins.take_spent().into_iter().map(|(id, spent)| (id, spent.as_secs_f64() * 1000.0 / frames)).collect();
            self.plugged.counted = Some(Instant::now());
        }
        let rows = self.loader.known().map(|k| self.row(k)).collect();
        self.gameui.show_plugins(rows, self.loader.dev());
    }

    fn row(&self, k: &Known) -> PluginRow {
        let runs = self.plugins.copy(k.id()).is_some() && k.state == State::Runs;
        let trouble = self.plugins.trouble(k.id()).filter(|_| runs).or_else(|| k.trouble.clone());
        PluginRow {
            file: k.file.clone(),
            name: k.name().to_owned(),
            version: k.manifest.as_ref().map(|m| m.version.clone()).unwrap_or_default(),
            about: k.manifest.as_ref().map(|m| m.about.clone()).unwrap_or_default(),
            state: match &k.state {
                State::Runs if trouble.is_some() => "On, with trouble",
                State::Runs => "On",
                State::Off => "Off",
                State::Waits => "New",
                State::Restart => "Next start",
                State::Refused(_) => "Cannot run",
                State::Failed(_) => "Failed",
            },
            note: trouble.unwrap_or_else(|| if matches!(k.state, State::Runs | State::Off) { String::new() } else { said(&k.state) }),
            runs,
            can_run: !matches!(k.state, State::Refused(_)),
            changed: k.written.map(|at| chrono::DateTime::<chrono::Local>::from(at).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default(),
            details: details(k, self.plugins.commands(k.id())),
            cost: self.plugged.costs.iter().find(|(id, _)| id == k.id()).map(|(_, ms)| *ms).filter(|_| runs),
        }
    }
}

/// A plugin's file, how large it is, how it loaded, and the commands it declared.
fn details(k: &Known, commands: &[String]) -> String {
    let place = if k.built { " (as built)" } else { "" };
    let mut out = format!("{}{place}, {:.2} MB", k.file, k.size as f64 / f64::from(1 << 20));
    if k.took > Duration::ZERO {
        out += &format!(", loaded in {:.0} ms", (k.took.as_secs_f64() * 1000.0).max(1.0));
    }
    match k.reloads {
        0 => {}
        1 => out += ", reloaded once",
        n => out += &format!(", reloaded {n} times"),
    }
    if !commands.is_empty() {
        out += &format!("; commands: {}", commands.join(", "));
    }
    out
}

/// `dir` in the system's file manager.
fn open_folder(dir: &std::path::Path) {
    let opener = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    if let Err(e) = std::fs::create_dir_all(dir).and_then(|()| std::process::Command::new(opener).arg(dir).spawn()) {
        notify::con_printf(&format!("{}: {e}\n", dir.display()));
    }
}
