//! A plugin's failure kept its own: whatever of it the game runs — its hooks, and what they gave
//! the game to ask later (its draws, its sounds, its skin, its authenticator) — runs under its
//! [`Watch`]. Once any of it panics nothing more of the plugin is run, and the game goes on
//! without it ([`crate::Plugins::take_fallen`]).

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::net::Ipv4Addr;
use std::panic::{AssertUnwindSafe, PanicHookInfo, catch_unwind};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use gs_client::auth::Authenticator;
use gs_render::{HdrResolve, LIGHT_LEVELS, LayerDraw, View};
use gs_vgui::skin::{Skin, SkinPanel, Step};

use crate::{PluginSounds, SoundCue, SoundFrame};

thread_local! {
    /// The thread runs a plugin's code ([`guard`]); what it last panicked with there, and what
    /// the GPU last found wrong with a call of it ([`complain`]).
    static INSIDE: Cell<bool> = const { Cell::new(false) };
    static SAID: RefCell<Option<String>> = const { RefCell::new(None) };
    static COMPLAINED: Cell<bool> = const { Cell::new(false) };
    static COMPLAINT: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// What the GPU found wrong outside the plugins' own code: with a frame they draw in, or on a
/// thread of theirs.
static COMPLAINTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Runs `code`, a plugin's; `Err` with what it panicked with.
pub fn guard<R>(code: impl FnOnce() -> R) -> Result<R, String> {
    let outer = INSIDE.replace(true);
    let result = catch_unwind(AssertUnwindSafe(code));
    INSIDE.set(outer);
    result.map_err(|payload| SAID.take().unwrap_or_else(|| words(payload.as_ref())))
}

/// For the program's panic hook: whether the panic is in a plugin's code the game runs, which
/// goes on after it (what it says and where is kept for [`guard`]).
pub fn note_panic(info: &PanicHookInfo) -> bool {
    if !INSIDE.get() {
        return false;
    }
    SAID.set(Some(panic_text(info)));
    true
}

/// What a panic says, and where it was.
pub fn panic_text(info: &PanicHookInfo) -> String {
    let at = info.location().map(|l| format!(" ({}:{})", l.file(), l.line())).unwrap_or_default();
    format!("{}{at}", words(info.payload()))
}

fn words(payload: &(dyn Any + Send)) -> String {
    payload.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| payload.downcast_ref::<String>().cloned()).unwrap_or_else(|| "it panicked".to_owned())
}

/// For the GPU's error handler: a call was wrong. A plugin's own call is noted as its trouble
/// ([`Watch::trouble`]); anything else is kept for the game to find whose it was
/// ([`take_complaints`]).
pub fn complain(text: String) {
    if INSIDE.get() {
        COMPLAINT.set(Some(text));
        COMPLAINED.set(true);
    } else {
        COMPLAINTS.lock().unwrap_or_else(PoisonError::into_inner).push(text);
    }
}

/// What the GPU found wrong since the last call that was no plugin's own call.
pub fn take_complaints() -> Vec<String> {
    std::mem::take(&mut *COMPLAINTS.lock().unwrap_or_else(PoisonError::into_inner))
}

/// How a plugin does, shared by all the game has of it, on whatever thread that runs.
#[derive(Debug, Clone, Default)]
pub struct Watch(Arc<Seen>);

#[derive(Debug, Default)]
struct Seen {
    fell: OnceLock<String>,
    trouble: Mutex<Option<String>>,
}

impl Watch {
    /// `code` of the plugin's run; `None` when it panics, and ever after.
    pub fn run<R>(&self, code: impl FnOnce() -> R) -> Option<R> {
        if self.fell().is_some() {
            return None;
        }
        let result = guard(code);
        if COMPLAINED.replace(false) {
            *self.0.trouble.lock().unwrap_or_else(PoisonError::into_inner) = COMPLAINT.take();
        }
        result.map_err(|said| self.fall(said)).ok()
    }

    /// What the plugin panicked with.
    pub fn fell(&self) -> Option<&str> {
        self.0.fell.get().map(String::as_str)
    }

    /// Nothing more of the plugin is run, for the reason `said`.
    pub fn fall(&self, said: String) {
        let _ = self.0.fell.set(said);
    }

    /// What last went wrong with it that it goes on after.
    pub fn trouble(&self) -> Option<String> {
        self.0.trouble.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// What a plugin gave the game, run under its watch.
#[derive(Debug)]
pub(crate) struct Watched<T> {
    watch: Watch,
    inner: T,
}

impl<T> Watched<T> {
    pub(crate) fn new(watch: &Watch, inner: T) -> Self {
        Watched { watch: watch.clone(), inner }
    }
}

impl LayerDraw for Watched<Arc<dyn LayerDraw>> {
    fn upload(&self, write: &mut dyn FnMut(&wgpu::Buffer, u64, &[u8])) {
        self.watch.run(|| self.inner.upload(write));
    }

    fn prepare(&self, encoder: &mut wgpu::CommandEncoder) {
        self.watch.run(|| self.inner.prepare(encoder));
    }

    fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.watch.run(|| self.inner.draw(pass));
    }

    fn reads_frame(&self) -> bool {
        self.watch.run(|| self.inner.reads_frame()).unwrap_or(false)
    }

    fn reads_depth(&self) -> bool {
        self.watch.run(|| self.inner.reads_depth()).unwrap_or(false)
    }

    fn depth(&self, depth: &wgpu::TextureView) {
        self.watch.run(|| self.inner.depth(depth));
    }

    fn passes(&self, encoder: &mut wgpu::CommandEncoder, depth: &wgpu::TextureView) {
        self.watch.run(|| self.inner.passes(encoder, depth));
    }
}

/// (Its target's format and samples are asked once and kept: a frame it falls in the middle of is
/// ended in the target it was begun in.)
#[derive(Debug)]
pub(crate) struct WatchedResolve {
    resolve: Watched<Arc<dyn HdrResolve>>,
    format: wgpu::TextureFormat,
    samples: u32,
    scale: f32,
}

impl WatchedResolve {
    /// `None` when it falls as it is asked.
    pub(crate) fn new(watch: &Watch, inner: Arc<dyn HdrResolve>) -> Option<Self> {
        let (format, samples, scale) = watch.run(|| (inner.format(), inner.samples(), inner.scale()))?;
        Some(WatchedResolve { resolve: Watched::new(watch, inner), format, samples, scale })
    }

    fn run<R>(&self, code: impl FnOnce(&dyn HdrResolve) -> R) -> Option<R> {
        self.resolve.watch.run(|| code(self.resolve.inner.as_ref()))
    }
}

impl HdrResolve for WatchedResolve {
    fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    fn samples(&self) -> u32 {
        self.samples
    }

    fn scale(&self) -> f32 {
        self.scale
    }

    fn prepare(&self, encoder: &mut wgpu::CommandEncoder, view: &View, size: (u32, u32)) {
        self.run(|r| r.prepare(encoder, view, size));
    }

    fn display_levels(&self) -> [f32; LIGHT_LEVELS] {
        self.run(|r| r.display_levels()).unwrap_or([0.0; LIGHT_LEVELS])
    }

    fn resolve(&self, encoder: &mut wgpu::CommandEncoder, source: &wgpu::TextureView, target: &wgpu::TextureView, size: (u32, u32), samples: u32) {
        self.run(|r| r.resolve(encoder, source, target, size, samples));
    }

    fn copy_frame(&self, encoder: &mut wgpu::CommandEncoder, light: &wgpu::TextureView) {
        self.run(|r| r.copy_frame(encoder, light));
    }

    fn prepass(&self) -> Option<wgpu::TextureView> {
        self.run(|r| r.prepass()).flatten()
    }
}

impl PluginSounds for Watched<Box<dyn PluginSounds>> {
    fn cue(&mut self, cue: &SoundCue) -> bool {
        self.watch.run(|| self.inner.cue(cue)).unwrap_or(false)
    }

    fn stop(&mut self, entity: i32, channel: i32) {
        self.watch.run(|| self.inner.stop(entity, channel));
    }

    fn stop_all(&mut self) {
        self.watch.run(|| self.inner.stop_all());
    }

    fn level_over(&mut self) {
        self.watch.run(|| self.inner.level_over());
    }

    fn update(&mut self, frame: &SoundFrame) {
        self.watch.run(|| self.inner.update(frame));
    }
}

impl gs_sound::device::Stream for Watched<Box<dyn gs_sound::device::Stream>> {
    fn fill(&mut self, out: &mut [[f32; 2]]) {
        if self.watch.run(|| self.inner.fill(out)).is_none() {
            out.fill([0.0; 2]);
        }
    }
}

impl Skin for Watched<Box<dyn Skin>> {
    fn before(&mut self, step: Step, panel: &SkinPanel, s: &mut dyn gs_vgui::Surface) -> bool {
        self.watch.run(|| self.inner.before(step, panel, s)).unwrap_or(false)
    }

    fn after(&mut self, step: Step, panel: &SkinPanel, s: &mut dyn gs_vgui::Surface) {
        self.watch.run(|| self.inner.after(step, panel, s));
    }
}

impl Authenticator for Watched<Box<dyn Authenticator>> {
    fn ticket(&mut self, server_steam_id: u64, ip: Ipv4Addr, port: u16, secure: bool) -> Result<Vec<u8>, String> {
        self.watch.run(|| self.inner.ticket(server_steam_id, ip, port, secure)).unwrap_or_else(|| Err("the plugin giving it failed".to_owned()))
    }

    fn end_session(&mut self) {
        self.watch.run(|| self.inner.end_session());
    }

    fn run_frame(&mut self) {
        self.watch.run(|| self.inner.run_frame());
    }

    fn steam_user_ticket(&self) -> bool {
        self.watch.run(|| self.inner.steam_user_ticket()).unwrap_or(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stream that plays `1.0`, and panics at its `n`th fill.
    struct Failing(u32);

    impl gs_sound::device::Stream for Failing {
        fn fill(&mut self, out: &mut [[f32; 2]]) {
            out.fill([1.0; 2]);
            self.0 -= 1;
            assert!(self.0 > 0, "no more");
        }
    }

    #[test]
    fn a_stream_that_fails_on_the_devices_thread_goes_silent_and_its_plugin_with_it() {
        let watch = Watch::default();
        let mut stream: Watched<Box<dyn gs_sound::device::Stream>> = Watched::new(&watch, Box::new(Failing(2)));
        let mut heard = std::thread::scope(|s| {
            s.spawn(|| {
                use gs_sound::device::Stream;
                [0; 3].map(|_| {
                    let mut out = [[9.0; 2]; 2];
                    stream.fill(&mut out);
                    out[0][0]
                })
            })
            .join()
            .unwrap()
        });
        assert_eq!(heard, [1.0, 0.0, 0.0]);
        assert_eq!(watch.fell().map(|s| s.contains("no more")), Some(true));
        assert_eq!(watch.run(|| heard = [5.0; 3]), None, "nothing of it is run any more");
        assert_eq!(heard, [1.0, 0.0, 0.0]);
    }

    #[test]
    fn a_wrong_call_to_the_gpu_is_the_plugins_that_made_it_or_the_games_to_place() {
        let (one, other) = (Watch::default(), Watch::default());
        one.run(|| complain("shader: 3:7 unknown".to_owned()));
        other.run(|| ());
        assert_eq!((one.trouble().as_deref(), other.trouble()), (Some("shader: 3:7 unknown"), None));
        assert!(one.fell().is_none(), "it goes on");
        complain("the frame".to_owned());
        assert_eq!(take_complaints(), ["the frame"]);
        assert!(take_complaints().is_empty());
    }
}
