//! The game's plugin interface (not in the original; docs/deviations.md "Plugins"). A plugin is
//! a library of its own the game loads and hooks it where the game asks: nothing of the original
//! changes unless a plugin says so, and the game and the client know no plugin by name.
//!
//! The simple hooks, those whose names start with `on_`, are enough for most: they tell what
//! happened — a kill, a hit, a round, the bomb, a chat line — and let a plugin draw over the HUD
//! ([`Draw`]), with the game as one [`Game`] to ask and to have things done. What settings and
//! commands a plugin has it says in [`Plugin::setup`]. `addons/frags` is an example.
//!
//! The others go as deep as the engine does. Every one that runs with the game going gets the
//! engine as one [`Host`] (window, GPU, files, screen, cvars, the original's text, console text
//! to run):
//!
//! - setup: the backends a plugin can draw on, linear-light blending of the 2D overlay
//!   ([`Plugin::video_needs`]), its console commands and cvars, files read in place of the
//!   game's, font faces the schemes may name, a skin for the game UI's panels, its start once
//!   the renderer is made, each level's geometry and textures as it loads, the game's end;
//! - each host frame, after the client's packets: the game's connection ([`ClientFrame`]);
//! - the console: every command before the engine handles it;
//! - the HUD ([`cs_client::hud::HudEngine`]'s extension hooks): elements drawn in place of the
//!   original's, the user messages, the chat's lines, input on a replaced menu, the crosshair;
//!   the engine's net graph, which a plugin may draw its own way ([`NetGraphView`]);
//! - rendering ([`RenderFrame`]): the world's surfaces, the view model and the player models a
//!   plugin draws its own way (the engine leaves them out), and draws of its own at the stages
//!   of the frame's pass; then an overlay over the finished frame;
//! - input ([`InputContext`]): every window event before the engine reads it, with the cursor
//!   and the chat line being typed (which a plugin may edit its own way);
//! - the game UI ([`GameMenu`]): a main menu and pause menu of its own in place of GameUI's,
//!   under GameUI's dialogs, running the game menu's commands;
//! - sound: every sound the engine starts, which a plugin may play its own way in its place,
//!   the listener of each frame, and a stream of its own the device mixes in;
//! - the program: command lines of a plugin's own ([`Program`]); what it hands its next copy
//!   when a new one takes its place in a running game ([`Plugin::keep`]).

mod draw;
mod events;
mod game;
mod host;
mod input;
mod now;
mod plugins;
mod program;
mod render;
mod setup;
mod sound;
mod watch;

use std::net::SocketAddrV4;

use cs_client::hud::{ChatPrint, Hud, HudElement, HudEngine, HudLayer, MenuAction, MenuInput};
use gs_assets::{MapAssets, RgbaImage};
use gs_console::cvar::Cvars;
use gs_console::{Args, Console};
use gs_draw::Screen;
use gs_fs::FileSystem;
use gs_protocol::messages::Resource;
use gs_render::Renderer;
use winit::event::WindowEvent;

pub use cs_client::weapons::WeaponAction;
pub use cs_plugin_file::settings::{Kind as SettingKind, Setting};
pub use draw::{Color, Draw, Style};
pub use events::{Bomb, Chat, Hit, Kill, News, PlayerChange, Round, Say, Won};
pub use game::{Game, Message};
pub use gs_gameui::plugin_panels::{
    PanelButton, PanelField, PanelSection, PausePanel, command as panel_command,
    same_shape as panels_same_shape,
};
pub use gs_render::{LayerDraw, Stage};
pub use host::Host;
pub use input::{ChatEdit, InputContext};
pub use now::{Link, Now, Phase, Player, Seat, Team};
pub use plugins::{Fallen, GameFiles, Loaded, Plugins};
pub use program::{Program, ShotLayers, ShotRequest, ViewSpec, parse_fog};
pub use render::{
    Aim, Bleed, Claims, Detonation, Flash, Grenade, Happened, Impact, OverheadIcon, OverheadKind, PlayerModel, PlayerTint, RenderFrame, Scope, Shot, Smoke, Strike,
    StudioProp, TintMaterial, ViewModel, ViewMotion, WorldFlash,
};
pub use setup::Setup;
pub use sound::{PluginAudio, PluginSounds, SoundCue, SoundFrame, SoundFrom, SoundOn};
pub use watch::{Watch, complain, guard, note_panic, panic_text, take_complaints};

/// What a plugin of the simple hooks needs.
pub mod prelude {
    pub use crate::draw::{BLACK, BLUE, Color, Draw, GREEN, RED, Style, WHITE, YELLOW};
    pub use crate::events::{Bomb, Chat, Hit, Kill, PlayerChange, Round, Say, Won};
    pub use crate::{Game, Link, Message, Phase, Player, Plugin, Setup, Team};
}

/// The build of the game: a plugin made for another does not load.
pub const ABI: &str = env!("CSTRIKE_ABI");

/// What a plugin needs of the video setup, asked before the device is made.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoNeeds {
    /// Backends it cannot draw on: the player's choice of one is passed over.
    pub unsupported: Vec<wgpu::Backend>,
    /// The backends to try first when the player chose none it can draw on.
    pub preferred: Vec<wgpu::Backend>,
    /// Its 2D images blend in linear light ([`gs_draw::Screen::draw_linear`]), where the
    /// adapter can.
    pub linear_blending: bool,
    /// It draws the view in high range at its own samples and resolves it
    /// ([`RenderFrame::draw_in_high_range`]): the engine's 4× multisampled target, which would
    /// then take only that resolve and the 2D drawn over it, is left out (a quarter of the
    /// bandwidth for those on a weak GPU, the same picture).
    pub own_multisampling: bool,
}

/// What the engine knows for a plugin's HUD besides the client HUD and the [`Host`].
pub struct HudInputs<'a> {
    /// The local player's weapon bits (the client data's).
    pub weapons: u32,
    /// The weapon the local player holds as client weapon prediction leaves it after their
    /// newest command (`m_iId`): a switch shows the frame it is chosen, before the HUD's
    /// `CurWeapon`. `None` before a prediction or without `m_iId` (`cl_lw 0`).
    pub weapon: Option<i32>,
    /// The name of the key bound to a command (`rebuy`), empty without one.
    pub key_for: &'a dyn Fn(&str) -> String,
    /// The message mode: to the team, and what is typed.
    pub chat: Option<(bool, String)>,
    /// The connected game server.
    pub server: Option<SocketAddrV4>,
    /// The local player's team (1 Terrorist, 2 CT, 0 unknown/spectator).
    pub team: i32,
    /// Whether the HUD has a live player in this entity slot.
    pub alive: &'a dyn Fn(usize) -> bool,
    /// The fight with the player in this entity slot so far.
    pub fight: &'a dyn Fn(usize) -> Fight,
    /// The players (entities) the plugins run ([`Plugin::own_players`]).
    pub ours: &'a [usize],
}

/// What the local player and another player did each other since the local player's last spawn
/// ([`HudInputs::fight`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Fight {
    /// What the local player did them: worked out, as the server does not tell it, from the
    /// pains it let be heard of their hits.
    pub given: Damage,
    /// What they did the local player, as the server told it.
    pub taken: Damage,
    /// Their health as the server last told it: of a player the local player watches, or of
    /// their killer once hit after it.
    pub health: Option<i32>,
}

/// The damage one player did another: in all, what of it took health there was, and in how many
/// hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Damage {
    pub total: i32,
    pub health: i32,
    pub hits: u32,
}

/// The game's own connection as a host frame leaves it ([`Plugin::frame`]).
pub struct ClientFrame<'a> {
    /// `realtime` and `host_frametime` (seconds).
    pub realtime: f64,
    pub frametime: f64,
    /// The game server the client is connected to (signing on or in the game).
    pub server: Option<SocketAddrV4>,
    /// The client's settings as this frame's cvars left them (`CL_Move`'s, the connection's,
    /// the netchan's; the userinfo), and `ex_interp` (seconds).
    pub config: &'a gs_client::ClientConfig,
    pub ex_interp: f64,
    /// The client's answer to a server's query of a cvar (`svc_sendcvarvalue`).
    pub cvar_reply: &'a dyn Fn(&str) -> String,
    /// The local player as the newest prediction leaves them, while in the game and not
    /// spectating.
    pub player: Option<PlayerMove>,
    /// Player entity `n` as the client has them, while the newest packet does
    /// ([`gs_client::Client::player_in_view`]).
    pub seen: &'a dyn Fn(usize) -> Option<PlayerSeen>,
}

/// The local player as the newest prediction leaves them, for a plugin to drive
/// ([`Plugin::drive`], [`Plugin::steer`]): the frame's time, the level, where they are and how
/// fast, where they look, on the ground, ducked, in water or on a ladder, how fast their weapon
/// lets them run, the `sv_airaccelerate` they move with, how many of their commands the server
/// has not acknowledged yet (the newest part of the prediction is the client's own guess), the
/// jump stamina they have left (CS's `fuser2`, ms), the server's address (none: no connection,
/// a demo played); whether a box (`usehull`: 0 standing, 1 ducked, 2 a point) goes from one
/// place to another through the world and its solid entities.
#[derive(Clone, Copy)]
pub struct DriveIn<'a> {
    pub realtime: f64,
    pub frametime: f64,
    pub map: &'a str,
    pub origin: [f32; 3],
    pub velocity: [f32; 3],
    pub angles: [f32; 3],
    pub on_ground: bool,
    pub ducked: bool,
    pub free: bool,
    pub maxspeed: f32,
    pub airaccelerate: f32,
    pub in_flight: u32,
    pub stamina: f32,
    pub server: Option<SocketAddrV4>,
    pub clear: &'a dyn Fn([f32; 3], [f32; 3], i32) -> bool,
}

/// A plugin driving the local player this frame: the view, and the command made now (none:
/// no command this frame).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drive {
    pub angles: [f32; 3],
    pub command: Option<DriveCommand>,
}

/// A command a plugin makes for the local player: its moves, buttons, and the seconds it
/// covers (its `msec`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DriveCommand {
    pub forwardmove: f32,
    pub sidemove: f32,
    pub buttons: u16,
    pub seconds: f64,
}

/// Another player as the client sees them ([`ClientFrame::seen`]): when the packet came, where
/// they are, where they look (pitch, yaw), ducked.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerSeen {
    pub time: f64,
    pub origin: [f32; 3],
    pub pitch: f32,
    pub yaw: f32,
    pub ducked: bool,
}

impl PlayerSeen {
    /// A player entity as the client has it: where it is drawn, its view (the state's pitch is
    /// the view's over −3, as the client keeps a player's).
    pub fn of(e: &gs_client::ClEntity) -> PlayerSeen {
        let angles = e.curstate.angles();
        PlayerSeen {
            time: f64::from(e.curstate.msg_time()),
            origin: e.origin,
            pitch: angles[0] * -3.0,
            yaw: angles[1],
            ducked: e.curstate.usehull() == 1,
        }
    }
}

/// The local player's movement in a frame ([`ClientFrame::player`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerMove {
    /// Their entity on the server (`playernum + 1`).
    pub entity: usize,
    /// Where they are and how fast they move (the predicted `origin`, `velocity`).
    pub origin: [f32; 3],
    pub velocity: [f32; 3],
    /// The view's angles, and this frame's command's buttons (`IN_*`) and moves.
    pub angles: [f32; 3],
    pub buttons: u16,
    pub forwardmove: f32,
    pub sidemove: f32,
    /// On the ground; ducked (the duck hull).
    pub on_ground: bool,
    pub ducked: bool,
}

/// A plugin's scene behind the main menu ([`Plugin::menu_scene`]): its view and its draws, each
/// at its stage, with their high-range resolve when it draws them so.
pub struct MenuScene {
    pub view: gs_render::View,
    pub layers: Vec<(Stage, std::sync::Arc<dyn LayerDraw>)>,
    pub hdr: Option<std::sync::Arc<dyn gs_render::HdrResolve>>,
}

/// GameUI as a plugin's game menu sees it ([`Plugin::game_menu`]).
pub struct GameMenu<'a> {
    /// A level is loaded: the pause menu, else the main menu.
    pub in_game: bool,
    /// A GameUI dialog shows (the options, the server browser, the console, a message box): it
    /// has the mouse and the keys.
    pub dialog: bool,
    /// Game menu commands the plugin runs, as GameUI's menu items run them
    /// (`OpenCreateMultiplayerGameDialog`, `ResumeGame`, `Disconnect`, `Quit`).
    pub commands: Vec<String>,
    /// What a key number is bound to (`Key_BindingForKey`, "" unbound), for its settings.
    pub binding: &'a dyn Fn(u8) -> String,
    /// The video modes and backends its settings offer (GameUI's `IGameUIFuncs` view); a change
    /// runs as the original's video options run it (`_setvideomode`, `_setrenderer`,
    /// `_restart`).
    pub video: &'a VideoSettings,
    /// A level loading: the loading dialog's progress, which the plugin may show its own way.
    pub loading: Option<&'a Loading>,
    /// The plugin shows its loading screen: GameUI's loading dialog then does not paint (it
    /// paints again for an error).
    pub loading_shown: bool,
    /// The plugins' panels on the pause menu ([`Plugin::pause_panels`]); GameUI draws them
    /// under its own pause menu where no plugin shows its game menu.
    pub panels: Vec<PausePanel>,
}

/// A level loading as GameUI's loading dialog shows it ([`GameMenu::loading`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Loading {
    /// The level's map (`de_dust2`), empty until the server names it.
    pub map: String,
    /// The progress bar's fraction and the status line.
    pub fraction: f32,
    pub status: String,
    /// The secondary bar's fraction and line, while it shows (a download).
    pub secondary: Option<(f32, String)>,
}

/// The video setup as the game UI's options see it ([`GameMenu::video`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoSettings {
    /// The modes (width, height) and the one running.
    pub modes: Vec<(i32, i32)>,
    pub mode: (i32, i32),
    pub windowed: bool,
    /// The running backend's settings name (`dx12`), and every one offered with its label.
    pub renderer: String,
    pub renderers: Vec<(String, String)>,
}

/// What the engine's net graph (`SCR_NetGraph`) reads, for a plugin drawing it.
pub struct NetGraphView<'a> {
    /// The client's frame and command rings, sequences, flow rates and interpolation.
    pub stats: &'a gs_client::NetStats<'a>,
    /// `+graph` is held.
    pub graph_held: bool,
    /// `host_frametime` and `realtime`, seconds.
    pub frametime: f64,
    pub realtime: f64,
    pub link: NetLink,
}

/// What the client is connected to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetLink {
    /// A demo plays.
    Demo,
    /// Connected, not yet in the game.
    Loading,
    /// In the game on a server.
    Online,
}

/// An image a plugin has the world drawn with in place of the level's own
/// ([`Plugin::world_images`]), of any size, in the image's own colours (before the gamma).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorldImage {
    /// The level's `index`th texture ([`MapAssets::textures`]): a clear texel alpha 0, the rest
    /// 255; with its relief when the plugin made one, for one lighting the world per texel (the
    /// engine does not): per texel the unit normal, X right and Y down the texture, each
    /// `·0.5 + 0.5` as a byte (RGB), of the image's size.
    Texture { index: usize, image: RgbaImage, relief: Option<RgbaImage> },
    /// The sky's six faces (`rt bk lf ft up dn`, [`gs_assets::SkyBox::faces`]), all of one size.
    Sky(Box<[RgbaImage; 6]>),
}

/// What of the engine's drawing a plugin can do its own way ([`Plugin::takes`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Takeover {
    /// The muzzle flashes of the view model it stands in for: the engine leaves out its
    /// sprites (events 5001–5031), and [`ViewModel::flashes`] says which of its attachments
    /// flashed each frame.
    ViewModelFlashes,
    /// The shells of the view model it stands in for: the engine spawns none of the local
    /// player's, and [`ViewModel::shells`] counts them each frame.
    ViewModelShells,
    /// The map's weather ([`RenderFrame::weather`] says what the map has): the engine spawns
    /// no raindrops or snowflakes.
    Weather,
    /// The muzzle flashes of the world's models (the players' guns): the engine leaves out
    /// their sprites, and [`RenderFrame::flashes`] lists them.
    WorldFlashes,
    /// Grenades' detonations and the bomb's: [`Happened::detonations`] lists them (a
    /// flashbang's; an HE grenade's or the bomb's it took, [`Plugin::explosion`]).
    GrenadeExplosions,
    /// A flashbang's blinding of the view ([`RenderFrame::flash`]): the engine leaves out its
    /// white fade.
    ScreenFlash,
    /// The decals of the bullets' impacts on the world: the engine leaves out their decals,
    /// and [`Happened::impacts`] lists the impacts.
    ImpactDecals,
    /// What the bullets' impacts throw up: the engine leaves out their sparks, wall puffs and
    /// particles, and [`Happened::strikes`] lists the impacts, the brush entities' and those
    /// where a bullet comes out among them.
    ImpactEffects,
    /// The bullets' tracers, which the engine has none of: [`Happened::shots`] lists the
    /// shots.
    Tracers,
    /// The electric sparks of the map's (`TE_SPARKS`) and the models' (events 5002): the engine
    /// leaves out its own, and [`Happened::sparks`] lists where they fly.
    Sparks,
    /// The icons over the players talking and speaking on the radio: the engine leaves out its
    /// sprites, and [`RenderFrame::icons`] lists them.
    OverheadIcons,
    /// The blood of hits: the engine draws none of its blood sprites and streams, nor, while
    /// the plugin places the world's decals ([`Takeover::ImpactDecals`]), the blood decals;
    /// [`Happened::bleeds`] lists the hits.
    Blood,
    /// Something of the player the view looks out of (their legs, their shadow), whom the
    /// engine does not draw: the engine poses their model and the gun in their hands all the
    /// same and shows them in [`RenderFrame::players`] and its props, marked unseen.
    UnseenBody,
}

/// An extension of the game. Every hook defaults to leaving the original as it is.
pub trait Plugin {
    /// Its settings and console commands, asked once as it loads.
    fn setup(&self, _my: &mut Setup) {}

    /// It is in: the game starts, or it came into one that runs (`game.map` is the level then).
    fn on_load(&mut self, _game: &Game) {}

    /// Each host frame, once all that happened in it was told.
    fn on_frame(&mut self, _game: &Game) {}

    /// Draws over the HUD, each frame of a level while no menu is up.
    fn on_draw(&mut self, _draw: &mut Draw) {}

    /// Somebody died.
    fn on_kill(&mut self, _game: &Game, _kill: &Kill) {}

    /// The player hit somebody, or was hit.
    fn on_hit(&mut self, _game: &Game, _hit: &Hit) {}

    /// The round started, went live, ended.
    fn on_round(&mut self, _game: &Game, _round: Round) {}

    /// The bomb was dropped, planted, defused.
    fn on_bomb(&mut self, _game: &Game, _bomb: Bomb) {}

    /// The player took another weapon (`game.weapon`) in place of `was`.
    fn on_weapon(&mut self, _game: &Game, _was: &str) {}

    /// Player `number` came, went, changed sides or their name, or is alive again. One who left
    /// is not there to be asked of any more.
    fn on_player(&mut self, _game: &Game, _number: usize, _change: &PlayerChange) {}

    /// The chat shows a new line.
    fn on_chat(&mut self, _game: &Game, _chat: &Chat) {}

    /// The player says something: whether it is sent, as this leaves it.
    fn on_say(&mut self, _game: &Game, _say: &mut Say) -> bool {
        true
    }

    /// The game went from the menu to a server, a map ended, a demo began: `game.link` is what
    /// it is at now, `was` what it was at.
    fn on_connection(&mut self, _game: &Game, _was: Link) {}

    /// A demo starts or stops being recorded.
    fn on_recording(&mut self, _game: &Game, _on: bool) {}

    /// Its console command `name` ([`Setup::command`]) was run with `args`.
    fn on_command(&mut self, _game: &Game, _name: &str, _args: &[String]) {}

    /// Another plugin tells something ([`Game::send`]).
    fn on_message(&mut self, _game: &Game, _message: &Message) {}

    /// The player pressed or let go of a key, as `bind` names it (`w`, `F5`, `MOUSE1`), in the
    /// game: no menu is up and nothing is being typed. Whether it is taken: the game does not
    /// see it then.
    fn on_key(&mut self, _game: &Game, _key: &str, _down: bool) -> bool {
        false
    }

    /// What it needs of the video setup.
    fn video_needs(&self) -> VideoNeeds {
        VideoNeeds::default()
    }

    /// Adds its commands and cvars to the console.
    fn register(&self, _console: &mut Console) {}

    /// Files the engine reads in place of the game's (`(game path, bytes)`: a scheme, images),
    /// asked once before the screen and the game UI are made, or when the plugin comes into a
    /// running game: the UI's scheme and images are read again then, anything else when the
    /// game next reads it (a level's with the next level).
    fn game_files(&mut self, _fs: &FileSystem) -> GameFiles {
        Vec::new()
    }

    /// TrueType faces (a file's bytes each) the schemes may name besides the installed fonts.
    fn fonts(&mut self) -> Vec<Vec<u8>> {
        Vec::new()
    }

    /// A skin for the game UI's panels ([`gs_vgui::skin`]): their look drawn in place of their
    /// own (the first plugin's).
    fn vgui_skin(&mut self) -> Option<Box<dyn gs_vgui::skin::Skin>> {
        None
    }

    /// Starts it, once the renderer is made (whose formats and samples the frame's pass has).
    fn start(&mut self, _host: &Host, _renderer: &Renderer) {}

    /// A level loaded: its geometry and textures, and the renderer that loaded it (its
    /// [`Renderer::world_surfaces`]), for a plugin that draws the world its own way.
    fn level(&mut self, _host: &Host, _map: &MapAssets, _renderer: &Renderer) {}

    /// Each host frame, after the client sent its command and read the server's packets.
    fn frame(&mut self, _host: &Host, _client: &ClientFrame) {}

    /// The world's images it draws its own way from now on, since the last call (once a host
    /// frame); all of the level's once more when `again`: a plugin that draws the world came in
    /// after they were given.
    fn world_images(&mut self, _cvars: &Cvars, _again: bool) -> Vec<WorldImage> {
        Vec::new()
    }

    /// Whether it draws the level's world its own way, with the images it is told of
    /// ([`Plugin::world_images_shown`]).
    fn draws_world(&self) -> bool {
        false
    }

    /// The world's images a plugin's [`Plugin::world_images`] gave this frame, which the game
    /// draws now: for one drawing the world its own way.
    fn world_images_shown(&mut self, _host: &Host, _images: &[WorldImage]) {}

    /// The plugin's last word: the game quits (`Host_Shutdown`, after the client disconnected),
    /// or takes the plugin out, for good or for its next copy. For what the game knows nothing
    /// of: its threads, its connections, its files. All it has of the game (commands, cvars,
    /// sounds, files read in place of the game's, what it draws) the game takes back itself.
    fn on_unload(&mut self) {}

    /// What its next copy goes on from ([`Plugin::restore`]), when a new one takes its place in
    /// a running game: its own bytes, as the copies share no types.
    fn keep(&mut self) -> Vec<u8> {
        Vec::new()
    }

    /// What the copy before it kept, once this one started.
    fn restore(&mut self, _kept: &[u8]) {}

    /// The program's command line, the first argument its name (`cs2-shot`): run here and now
    /// when it is one of the plugin's own, in place of the game.
    fn command_line(&mut self, _program: &dyn Program, _args: &[String]) -> Option<anyhow::Result<()>> {
        None
    }

    /// A console command, before the engine handles it — the player's that would go to the
    /// server too (`say`) — whether the plugin took it (it goes no further).
    fn command(&mut self, _args: &Args) -> bool {
        false
    }

    /// Text the server has the client run (`svc_stufftext`), before it is checked and queued:
    /// what is run in its place (`None`: as it is; empty: nothing). `entered`: seconds since
    /// the client entered the level's game, `None` while it still connects or loads.
    fn server_text(
        &mut self,
        _cvars: &Cvars,
        _text: &str,
        _entered: Option<f32>,
    ) -> Option<String> {
        None
    }

    /// It draws its own `element` in place of the original's ([`HudEngine::replaces`]).
    fn replaces(&self, _element: HudElement) -> bool {
        false
    }

    /// It leaves `element` out for now ([`HudEngine::suppresses`]).
    fn suppresses(&self, _element: HudElement) -> bool {
        false
    }

    /// Where the engine's MOTD browser shows its page (screen pixels) over the plugin's own
    /// text window ([`HudElement::TextWindow`]), while it shows the MOTD.
    fn motd_page_rect(&self) -> Option<(i32, i32, i32, i32)> {
        None
    }

    /// A user message as the server sent it, before the HUD reads it
    /// ([`HudEngine::user_message`]).
    fn user_message(&mut self, _hud: &Hud, _eng: &dyn HudEngine, _name: &str, _data: &[u8]) {}

    /// A chat line the client printed ([`HudEngine::chat_line`]).
    fn chat_line(&mut self, _print: &ChatPrint) {}

    /// Input on a menu it draws in place of the original's ([`HudEngine::menu_input`]); the
    /// commands it sends go to [`Host::command`]. What the menu does.
    fn menu_input(&mut self, _host: &Host, _element: HudElement, _input: &MenuInput) -> MenuAction {
        MenuAction::Stay
    }

    /// The HUD is about to draw (at the first of [`HudEngine::draw_extensions`]' layers in a
    /// frame): what it shows, read from the client HUD and the engine.
    fn update_hud(&mut self, _host: &Host, _hud: &Hud, _eng: &dyn HudEngine, _inputs: &HudInputs) {}

    /// Draws its HUD elements at `layer` among the original's, after [`Plugin::update_hud`].
    fn draw_hud(&mut self, _renderer: &mut Renderer, _screen: &mut Screen, _layer: HudLayer) {}

    /// The players (1-based) whose voice the player muted (`true`) or let be heard again on the
    /// HUD it draws, since the last call (once a frame, after the HUD): done as the original's
    /// player list does it, and remembered in the same list.
    fn voice_mutes(&mut self) -> Vec<(i32, bool)> {
        Vec::new()
    }

    /// The boxes (`x y w h`, screen pixels) of the HUD elements it draws in place of the
    /// original's that the original's text (the server's messages, the status bar) keeps clear
    /// of ([`HudEngine::text_boxes`]).
    fn hud_boxes(&self) -> Vec<[i32; 4]> {
        Vec::new()
    }

    /// The boxes of those it shows for a few seconds, to be read, that the original's text
    /// steps aside of meanwhile ([`HudEngine::passing_boxes`]).
    fn passing_hud_boxes(&self) -> Vec<[i32; 4]> {
        Vec::new()
    }

    /// Draws the crosshair it replaces ([`HudEngine::draw_crosshair`]) on `screen`, after the
    /// frame's [`Plugin::render`].
    fn draw_crosshair(&mut self, _renderer: &mut Renderer, _screen: &mut Screen, _cvars: &Cvars) {}

    /// Each frame the game UI shows: whether the plugin shows its own main menu (the pause menu
    /// in a level) in place of GameUI's game menu and background, which GameUI then leaves out;
    /// its commands go in `menu`.
    fn game_menu(&mut self, _host: &Host, _menu: &mut GameMenu<'_>) -> bool {
        false
    }

    /// Draws its game menu, after [`Plugin::game_menu`] said it shows: under GameUI's dialogs.
    fn draw_game_menu(&mut self, _renderer: &mut Renderer, _screen: &mut Screen) {}

    /// The players (entities) it runs on the player's server, which the HUD marks.
    fn own_players(&self) -> Vec<usize> {
        Vec::new()
    }

    /// Where its own player `entity` is drawn instead of where the packets interpolate them (a
    /// moment back): where its client has them now; none leaves them as the engine has them.
    fn shown_at(&self, _entity: usize) -> Option<[f32; 3]> {
        None
    }

    /// In-memory custom resources to declare to the server and upload on request.
    fn custom_resources(&mut self) -> Vec<(Resource, Vec<u8>)> {
        Vec::new()
    }

    /// The connect packet's authenticator, wrapped in one of its own (the client's is `inner`):
    /// a plugin may give its own ticket. `inner` as it is by default.
    fn wrap_authenticator(&mut self, inner: Box<dyn gs_client::auth::Authenticator>) -> Box<dyn gs_client::auth::Authenticator> {
        inner
    }

    /// The local player's command this frame taken over (a run played for them), after the
    /// player's own input made it and before it is sent; none leaves it the player's.
    fn drive(&mut self, _host: &Host, _player: &DriveIn) -> Option<Drive> {
        None
    }

    /// The yaw the local player's own command `own` (none taken over: [`Plugin::drive`]) goes
    /// out with in place of their view's (the view stays theirs); none leaves it.
    fn steer(&mut self, _host: &Host, _player: &DriveIn, _own: &DriveCommand) -> Option<f32> {
        None
    }

    /// Adjust the local player's own command before it is sent, preserving the original input
    /// unless fields are explicitly changed. Called for every plugin when no `drive` took over.
    fn adjust_move(&mut self, _host: &Host, _player: &DriveIn, _own: &mut DriveCommand) {}

    /// How many user commands the client holds back before sending them in one packet: `0` sends
    /// them as `cl_cmdrate` and the channel's rate allow. The client holds back at most what one
    /// `clc_move` carries.
    fn choke(&mut self, _cvars: &Cvars) -> u32 {
        0
    }

    /// Whether this plugin explicitly sends zero-duration user commands. Ordinary zeroes produced
    /// by high frame rates remain unsent.
    fn zero_msec(&mut self, _cvars: &Cvars) -> bool {
        false
    }

    /// Override for the number of new user commands in the next `clc_move`; `None` keeps the
    /// client's normal sequence-based count. Backups and the outgoing sequence are unchanged.
    fn move_new_commands(&mut self, _cvars: &Cvars) -> Option<usize> {
        None
    }

    /// Target sequence for the next movement command, selected from its normal sequence and
    /// buttons; `None` leaves transport unchanged. The client applies it only to a ready move.
    fn move_sequence(&mut self, _next_sequence: u32, _buttons: u16) -> Option<u32> {
        None
    }

    /// Called after the client actually transmits a movement packet, not when one is merely queued.
    fn move_sent(&mut self) {}

    /// Fake latency in seconds requested for the next movement packet; `None` acknowledges the
    /// latest server frame normally. The client chooses a frame alias from measured frame times.
    fn move_ack_latency(&mut self) -> Option<f64> {
        None
    }

    /// Server pause state changed (`svc_setpause`).
    fn pause(&mut self, _paused: bool) {}

    /// A player's voice as the server relays it (`svc_voicedata`: the talker's entity and their
    /// packet, in the codec's wire format), but the local player's own.
    fn voice_data(&mut self, _sender: usize, _data: &[u8]) {}

    /// Voice the plugin speaks this move in place of the microphone: a packet in the codec's
    /// wire format (`gs-voicecodec`'s) into `out`, its length; 0 leaves the microphone's.
    fn voice_out(&mut self, _out: &mut [u8]) -> usize {
        0
    }

    /// Its panels on the pause menu (the game menu's plugin shows them, else GameUI's pause
    /// menu: [`GameMenu::panels`]), none without any.
    fn pause_panels(&mut self, _cvars: &Cvars) -> Vec<PausePanel> {
        Vec::new()
    }

    /// The engine's net graph, each frame it would draw it (after the VGUI2 tree, while
    /// connected): whether the plugin drew its own (the engine's is then left out).
    fn net_graph(&mut self, _view: &NetGraphView, _cvars: &Cvars, _screen: &mut Screen) -> bool {
        false
    }

    /// The punch the view shows this frame (`V_CalcRefdef`'s `punchangle`), given the one the
    /// engine has (predicted or the server's) and the frame's time: only the view turns by it,
    /// whatever aims or is sent keeps the engine's.
    fn view_punch(&mut self, _cvars: &Cvars, punch: [f32; 3], _frametime: f32) -> [f32; 3] {
        punch
    }

    /// The model it draws in place of the engine's view model at `path`
    /// (`models/v_ak47.mdl`): `path` itself, or another whose sequences name the engine model's
    /// by index. `weapon` is the weapon held (`m_iId`) when the view model is the local
    /// player's own. The frame's view model goes to the first plugin that names one
    /// ([`RenderFrame::view_model`]).
    fn view_model_stand_in(&self, _path: &str, _weapon: Option<i32>) -> Option<String> {
        None
    }

    /// It does `what` of the engine's its own way: the engine leaves it out and tells of it in
    /// the frame ([`RenderFrame`]). Asked every frame: the answer may change.
    fn takes(&self, _what: Takeover) -> bool {
        false
    }

    /// It draws the explosion `d` (an HE grenade's, the bomb's) its own way (asked of a plugin
    /// that takes [`Takeover::GrenadeExplosions`]): the engine leaves out its explosion
    /// sprites and particles, its smoke puffs and its scorch (their dynamic lights, their sounds
    /// and the screen's shake stay).
    fn explosion(&self, _d: &Detonation) -> bool {
        false
    }

    /// How far from the eye it shows what the bullets' impacts throw up (asked of a plugin that
    /// takes [`Takeover::ImpactEffects`]): the engine's own stay beyond.
    fn impact_reach(&self) -> f32 {
        f32::INFINITY
    }

    /// The frame about to be drawn: what the plugin draws its own way it takes (the engine
    /// leaves it out), and its draws go in at the stages of the frame's pass.
    fn render(&mut self, _host: &Host, _frame: &mut RenderFrame) {}

    /// A scene drawn in place of the frame's (not in the original): behind the main menu while
    /// no level is loaded, whose main menu is over a picture, and over a level's while the
    /// plugin shows something over the whole screen (an item inspected). Asked for each frame
    /// with no level loaded or loading, after the frame's [`Plugin::game_menu`], and each
    /// level's frame after its [`Plugin::render`].
    fn menu_scene(&mut self, _host: &Host, _size: (u32, u32)) -> Option<MenuScene> {
        None
    }

    /// Draws over the finished frame: `target`, `size` pixels (the window's).
    fn overlay(&mut self, _host: &Host, _target: &wgpu::TextureView, _size: (u32, u32)) {}

    /// A window event, before the engine reads it; whether the plugin took it (the engine and
    /// the plugins after it see nothing of it).
    fn input(&mut self, _host: &Host, _event: &WindowEvent, _cx: &mut InputContext) -> bool {
        false
    }

    /// It takes the mouse (the cursor shows); `chat_open` while a chat line is being typed.
    fn wants_cursor(&self, _chat_open: bool) -> bool {
        false
    }

    /// Its sounds, asked once the audio device is open, for the device's `rate`.
    fn sounds(&mut self, _rate: u32) -> Option<PluginAudio> {
        None
    }
}
