//! Sound for plugins: every sound the engine starts, which a plugin may play its own way in its
//! place, the listener of each frame, and a stream of its own the device mixes in.

/// Where a sound the engine starts comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundFrom {
    /// `svc_sound`.
    Server,
    /// `svc_spawnstaticsound`.
    Static,
    /// Client code: events (`EV_PlaySound`), temp entities, `pfnPlaySoundByIndex`.
    Client,
    /// The local player's predicted movement (`PM_PlaySound`: steps, jumps, landings).
    Movement,
    /// The view model's sound event (studio event 5004 on the view model).
    ViewModel,
    /// Another model's sound event (studio event 5004).
    Model,
    /// The HUD (`pfnPlaySoundByName`), on the view entity.
    Hud,
}

/// What the entity a sound starts on is, where the engine knows (`svc_sound`'s): what a plugin
/// chooses a sound of its own by.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SoundOn<'a> {
    /// The weapon model a player holds (`models/p_awp.mdl`).
    pub weapon: Option<&'a str>,
    /// The local player's field of view as the newest packet has it (they zoom in or out).
    pub fov: Option<f32>,
    /// The weapons the local player has as the newest packet has them (a bit for each `m_iId`):
    /// with what they just picked up, wherever the message of it is.
    pub carries: Option<u32>,
    /// The texture type (`PM_FindTextureType`'s `W`, `M`, …; `C` also where it knows none) of
    /// most of a brush entity's surface (a door's).
    pub material: Option<u8>,
    /// How far a brush entity is from where the level has it: the larger of its units and its
    /// degrees (a door's: 0 closed).
    pub moved: f32,
}

/// A sound the engine is about to start, change or stop.
#[derive(Debug, Clone, Copy)]
pub struct SoundCue<'a> {
    /// The sample as the engine names it (`weapons/ak47-1.wav`, `!HG_ALERT0`).
    pub sample: &'a str,
    pub entity: i32,
    pub channel: i32,
    pub origin: [f32; 3],
    pub volume: f32,
    pub attenuation: f32,
    pub pitch: i32,
    /// `SND_*`: a stop or a change of a playing sound when `SND_STOP` / `SND_CHANGE_*` is set.
    pub flags: i32,
    pub from: SoundFrom,
    pub on: SoundOn<'a>,
}

/// The listener of a frame's sound update (`S_Update`).
pub struct SoundFrame<'a> {
    /// The view's origin and axes (`r_origin`, `vpn`, `vright`, `vup`).
    pub origin: [f32; 3],
    pub forward: [f32; 3],
    pub right: [f32; 3],
    pub up: [f32; 3],
    /// `cl.viewentity`: sounds on it are the player's own.
    pub view_entity: i32,
    /// The latest packet's entity origins by index (brush models at their centre).
    pub entity_origins: &'a [Option<[f32; 3]>],
    /// The host's `realtime`, which only goes on: `cl.time` is pulled back by the server's
    /// clock (a fifth of a second and more on a busy one) and starts over on a new level.
    pub realtime: f64,
    pub paused: bool,
    /// The view is under water.
    pub underwater: bool,
    /// A cvar's value.
    pub cvar: &'a dyn Fn(&str) -> f32,
    /// How far a line from the first point to the second gets through the world (0–1).
    pub trace: &'a dyn Fn([f32; 3], [f32; 3]) -> f32,
}

/// A plugin's side of the sound system, which the engine's audio owns once the device opens.
pub trait PluginSounds {
    /// A sound the engine is about to start, change or stop; whether the plugin plays it its
    /// own way (the engine then leaves it out).
    fn cue(&mut self, cue: &SoundCue) -> bool;

    /// `svc_stopsound`: the sound on `entity`'s `channel` stops.
    fn stop(&mut self, _entity: i32, _channel: i32) {}

    /// `S_StopAllSounds`: every sound ends (`stopsound` does it in the middle of a level).
    fn stop_all(&mut self) {}

    /// The level is over, by a disconnect or for another, its sounds stopped
    /// ([`PluginSounds::stop_all`]): what is known of it goes too.
    fn level_over(&mut self) {}

    /// The frame's listener, after the frame's sounds started.
    fn update(&mut self, frame: &SoundFrame);
}

/// A plugin's sounds: what hears the engine's, and the stream it plays its own on.
pub struct PluginAudio {
    pub sounds: Box<dyn PluginSounds>,
    pub stream: Box<dyn gs_sound::device::Stream>,
}
