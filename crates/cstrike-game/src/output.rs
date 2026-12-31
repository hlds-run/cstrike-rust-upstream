//! The window, the GPU, and what a frame is drawn into on its way to the screen: the window's
//! surface, the mode-sized FBO of a fullscreen window of another size, an offscreen texture in a
//! windowless run; the swap with `gl_vsync` and `gl_lowlatency`.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gs_console::Console;
use gs_console::cvar::Cvars;
use gs_draw::localize::Localize;
use gs_fs::FileSystem;
use gs_render::Gpu;
use gs_render::present::{self, Present};
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::window::Window;

use crate::notify;
use crate::video::Video;

/// How many frames a windowless run lets the GPU be behind (a swap chain's default latency).
const OFFSCREEN_LATENCY: u64 = 2;

/// The window and the frames' way to it.
pub struct Output {
    pub window: Arc<Window>,
    /// Windowless run: the window stays invisible and frames go to `offscreen`, with the
    /// frames handed to the GPU and those it has finished (no swap chain holds the CPU back).
    pub hidden: bool,
    pub offscreen: Option<wgpu::Texture>,
    offscreen_frames: (u64, Arc<AtomicU64>),
    /// The engine run's video modes (IGameUIFuncs) and windowed flag.
    pub video: Video,
    /// `vid.width × vid.height`: what the engine, the HUD and VGUI draw at (the mode).
    pub vid: (u32, u32),
    /// Fullscreen with the window larger than the mode: the mode-sized FBO, its presenter,
    /// `-stretchaspect` (stretched rather than letterboxed, as `vid_stretch` makes it too) and
    /// the letterbox scale factors the cursor mapping reads.
    pub fbo: Option<(wgpu::Texture, Present)>,
    stretch_aspect: bool,
    letterbox_scale: (f32, f32),
    surface: wgpu::Surface<'static>,
    pub gpu: Gpu,
    pub config: wgpu::SurfaceConfiguration,
    /// `GL_BeginRendering`'s last applied `(int)gl_vsync`.
    swap_interval: i32,
    /// `gl_lowlatency`'s post-swap sleep (ms, never reset) and the end of the last swap (ms on
    /// the engine clock).
    throttle_ms: f64,
    last_swap_end_ms: f64,
}

impl Output {
    /// The way of the frames of mode `vid` to `window` (`fullscreen`: through an FBO whenever the
    /// window is not the mode's size), or in a `hidden` run into a texture.
    pub fn new(
        window: Arc<Window>,
        (surface, gpu, config): (wgpu::Surface<'static>, Gpu, wgpu::SurfaceConfiguration),
        video: Video,
        vid: (u32, u32),
        fullscreen: bool,
        hidden: bool,
    ) -> Output {
        let formats = (config.format, &config.view_formats[..]);
        let offscreen = hidden.then(|| frame_texture(&gpu.device, vid, formats, "offscreen frame", wgpu::TextureUsages::RENDER_ATTACHMENT));
        let fbo = (fullscreen && (config.width, config.height) != vid).then(|| new_fbo(&gpu.device, vid, formats));
        Output {
            window,
            hidden,
            offscreen,
            offscreen_frames: Default::default(),
            video,
            vid,
            fbo,
            stretch_aspect: crate::cmdline::check_parm("-stretchaspect"),
            letterbox_scale: (1.0, 1.0),
            surface,
            gpu,
            config,
            swap_interval: 0,
            throttle_ms: 0.0,
            last_swap_end_ms: 0.0,
        }
    }

    /// The engine as the plugins' hooks see it ([`cs_plugin::Host`]), with the parts of it that
    /// are not the window's.
    pub fn plugin_host<'a>(&'a self, fs: &'a FileSystem, console: &'a Console, localize: &'a Localize, commands: &'a RefCell<Vec<String>>) -> cs_plugin::Host<'a> {
        cs_plugin::Host {
            window: &self.window,
            device: &self.gpu.device,
            queue: &self.gpu.queue,
            format: self.config.format,
            fs,
            size: self.vid,
            cvars: &console.cvars,
            localize,
            commands,
        }
    }

    /// SDL_WINDOWEVENT_RESIZED: the window rect follows; the mode (vid, fonts, HUD) stays. The
    /// window equals the mode while windowed; fullscreen shows the mode's FBO.
    pub fn resized(&mut self, size: PhysicalSize<u32>) {
        self.config.width = size.width;
        self.config.height = size.height;
        self.surface.configure(&self.gpu.device, &self.config);
        if (size.width, size.height) == self.vid {
            return;
        }
        if self.video.windowed {
            let _ = self.window.request_inner_size(PhysicalSize::new(self.vid.0, self.vid.1));
        } else if self.fbo.is_none() {
            self.fbo = Some(new_fbo(&self.gpu.device, self.vid, (self.config.format, &self.config.view_formats)));
        }
    }

    /// `GetWindowCenterX/Y`: the window's client area centre in screen coordinates.
    pub fn window_center(&self) -> (i32, i32) {
        let pos = self.window.inner_position().unwrap_or_default();
        let size = self.window.inner_size();
        (pos.x + size.width as i32 / 2, pos.y + size.height as i32 / 2)
    }

    /// `SetCursorPos(window centre)` (`IN_ResetMouse`, `SDL_WarpMouseInWindow(ww/2, wh/2)`).
    pub fn center_cursor(&self) {
        let size = self.window.inner_size();
        if let Err(err) = self.window.set_cursor_position(PhysicalPosition::new(size.width / 2, size.height / 2)) {
            log::warn!("cursor warp: {err}");
        }
    }

    /// The fullscreen cursor mapping: window pixels to the mode's; windowed it is the identity.
    pub fn window_to_vid(&self, x: i32, y: i32) -> (i32, i32) {
        if self.video.windowed {
            return (x, y);
        }
        window_to_mode((self.config.width, self.config.height), (self.vid.0 as i32, self.vid.1 as i32), self.letterbox_scale, (x, y))
    }

    /// Where the fullscreen FBO goes in the window: its corners, and the scale the cursor mapping
    /// reads. It keeps the mode's shape (letterboxed) unless stretched by `-stretchaspect` or
    /// `vid_stretch`.
    pub fn letterbox(&self, cvars: &Cvars) -> ([i32; 4], (f32, f32)) {
        let keep_aspect = !self.stretch_aspect && cvars.value("vid_stretch") == 0.0;
        present::letterbox((self.vid.0 as i32, self.vid.1 as i32), (self.config.width as i32, self.config.height as i32), keep_aspect)
    }

    /// `GL_EndRendering`: `picture`, the mode-sized FBO's, into the letterbox rectangle of the
    /// window's image `target`; the rectangle, by its position and size.
    pub fn present_fbo(&mut self, picture: &wgpu::TextureView, target: &wgpu::TextureView, cvars: &Cvars) -> Option<(i32, i32, i32, i32)> {
        let (rect, scale) = self.letterbox(cvars);
        let (_, present) = self.fbo.as_ref()?;
        present.draw(&self.gpu.device, &self.gpu.queue, picture, target, rect);
        self.letterbox_scale = scale;
        let [x0, y0, x1, y1] = rect;
        Some((x0, y0, x1 - x0, y1 - y0))
    }

    /// `SDL_GL_SetSwapInterval(interval)`.
    pub fn set_swap_interval(&mut self, interval: i32) {
        self.config.present_mode = present_mode_for(&self.surface, &self.gpu.adapter, interval);
        self.surface.configure(&self.gpu.device, &self.config);
    }

    /// The window's next image to draw to; `None` for a frame that is not drawn.
    pub fn window_frame(&mut self, cvars: &Cvars) -> Option<wgpu::SurfaceTexture> {
        // SCR_UpdateScreen is skipped while the window is minimised (the host frame still runs).
        if self.window.is_minimized() == Some(true) {
            return None;
        }
        // GL_BeginRendering: a changed (int)gl_vsync → SDL_GL_SetSwapInterval(gl_vsync > 0).
        let vsync = cvars.value("gl_vsync");
        if vsync as i32 != self.swap_interval {
            self.swap_interval = vsync as i32;
            self.set_swap_interval(i32::from(vsync > 0.0));
        }
        match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => Some(frame),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.gpu.device, &self.config);
                None
            }
            _ => None,
        }
    }

    /// `GL_EndRendering`: the swap, timed (on the engine's clock, from its `start`) for
    /// `gl_lowlatency`.
    pub fn swap(&mut self, frame: wgpu::SurfaceTexture, start: Instant, cvars: &Cvars) {
        let ms = || start.elapsed().as_secs_f64() * 1000.0;
        let t0 = ms();
        let frame_ms = if t0 > self.last_swap_end_ms { t0 - self.last_swap_end_ms } else { 0.0 };
        self.window.pre_present_notify();
        self.gpu.queue.present(frame);
        let t1 = ms();
        if cvars.value("gl_lowlatency") > 0.0 {
            self.low_latency_throttle((t0, t1), frame_ms, cvars);
        }
        self.last_swap_end_ms = t1;
    }

    /// `gl_lowlatency` after the swap from `t0` to `t1` (engine-video.md §5.3.8): wait for the
    /// GPU, then sleep [`throttle`]'s time.
    fn low_latency_throttle(&mut self, (t0, t1): (f64, f64), frame_ms: f64, cvars: &Cvars) {
        // glFinish.
        if let Err(e) = self.gpu.device.poll(wgpu::PollType::wait_indefinitely()) {
            log::debug!("gl_lowlatency wait: {e}");
        }
        // SDL_GetCurrentDisplayMode(0): the primary display's whole-hertz rate, else 60.
        let hz = self.window.primary_monitor().and_then(|m| m.refresh_rate_millihertz()).map_or(0, |mhz| mhz / 1000);
        let vblank = 1.0 / f64::from(if hz > 1 { hz } else { 60 }) * 1000.0;
        let limits = (f64::from(cvars.value("gl_lowlatency_minslop_ms")), f64::from(cvars.value("gl_lowlatency_maxslop_ms")));
        let mut slop = (vblank - frame_ms).max(0.0);
        if t1 - t0 <= slop {
            slop = (t1 - t0).max(0.0);
        }
        self.throttle_ms = throttle(self.throttle_ms, slop, limits, vblank);
        if cvars.value("gl_lowlatency_debugoutput") > 0.0 {
            notify::con_printf(&format!(
                "gl_lowlatency: VBlank Interval: {vblank:.2} Frame Time: {frame_ms:.2}, Slop: {slop:.2} Throttle:{:.2}\n",
                self.throttle_ms
            ));
        }
        std::thread::sleep(Duration::from_millis(self.throttle_ms as u64));
    }

    /// A windowless frame waits, as a swap chain's would, while the GPU is more than
    /// [`OFFSCREEN_LATENCY`] frames behind: else a CPU outrunning it queues frames, and what they
    /// hold, without end.
    pub fn offscreen_frame_latency(&mut self) {
        let (submitted, done) = &mut self.offscreen_frames;
        *submitted += 1;
        let finished = Arc::clone(done);
        self.gpu.queue.on_submitted_work_done(move || {
            finished.fetch_add(1, Ordering::Relaxed);
        });
        if *submitted - done.load(Ordering::Relaxed) > OFFSCREEN_LATENCY
            && let Err(e) = self.gpu.device.poll(wgpu::PollType::wait_indefinitely())
        {
            log::warn!("offscreen frame wait: {e}");
        }
    }
}

/// A `vid`-sized frame texture in the surface's format, viewable as its view formats.
fn frame_texture(device: &wgpu::Device, vid: (u32, u32), (format, view_formats): (wgpu::TextureFormat, &[wgpu::TextureFormat]), label: &'static str, usage: wgpu::TextureUsages) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: vid.0, height: vid.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats,
    })
}

/// The fullscreen FBO (mode-sized, sampled by the presenter) and its presenter.
fn new_fbo(device: &wgpu::Device, vid: (u32, u32), formats: (wgpu::TextureFormat, &[wgpu::TextureFormat])) -> (wgpu::Texture, Present) {
    (frame_texture(device, vid, formats, "fbo", wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING), Present::new(device, formats.0))
}

/// A swap interval as a present mode: 1 vsync, -1 adaptive (relaxed FIFO where the surface has
/// it), 0 none.
fn present_mode_for(surface: &wgpu::Surface, adapter: &wgpu::Adapter, interval: i32) -> wgpu::PresentMode {
    match interval {
        0 => wgpu::PresentMode::AutoNoVsync,
        i if i < 0 && surface.get_capabilities(adapter).present_modes.contains(&wgpu::PresentMode::FifoRelaxed) => wgpu::PresentMode::FifoRelaxed,
        _ => wgpu::PresentMode::AutoVsync,
    }
}

/// Point `(x, y)` of a fullscreen window as the mode's (gameui-engine.md §9.2): through the
/// share of the window it is at, then through the letterbox scale.
fn window_to_mode(window: (u32, u32), (mw, mh): (i32, i32), (sx, sy): (f32, f32), (x, y): (i32, i32)) -> (i32, i32) {
    let fx = (mw as f32 / window.0 as f32 * x as f32) as i32;
    let fy = (mh as f32 / window.1 as f32 * y as f32) as i32;
    (((sx - 1.0) * (fx - mw / 2) as f32 + fx as f32) as i32, ((sy - 1.0) * (fy - mh / 2) as f32 + fy as f32) as i32)
}

/// `gl_lowlatency`'s post-swap sleep after a frame that left `slop` ms of the `vblank` interval
/// unused: grown by 0.1 ms while that is more than `maxslop`, cut by 1 ms when it is less than
/// `minslop`, never past the interval less `minslop`.
fn throttle(ms: f64, slop: f64, (minslop, maxslop): (f64, f64), vblank: f64) -> f64 {
    let ms = if slop > maxslop {
        ms + 0.1
    } else if slop < minslop {
        ms - 1.0
    } else {
        ms
    };
    let cap = (vblank - minslop).max(0.0);
    if ms > cap { cap } else { ms.max(0.0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_corners_of_the_letterboxed_picture_are_the_modes() {
        // 1024×768 in a 1920×1080 window: bars at the sides.
        let (mode, window) = ((1024, 768), (1920, 1080));
        let ([x0, y0, x1, y1], scale) = present::letterbox(mode, window, true);
        assert_eq!((x0, y0, x1, y1), (240, 0, 1680, 1080));
        let to_mode = |x, y| window_to_mode((1920, 1080), mode, scale, (x, y));
        assert_eq!(to_mode(960, 540), (512, 384), "the middle");
        let near = |(x, y): (i32, i32), (mx, my): (i32, i32)| (x - mx).abs() <= 1 && (y - my).abs() <= 1;
        assert!(near(to_mode(x0, y0), (0, 0)), "{:?}", to_mode(x0, y0));
        assert!(near(to_mode(x1, y1), mode), "{:?}", to_mode(x1, y1));
        // Stretched over the window, by its share of it alone.
        let (_, scale) = present::letterbox(mode, window, false);
        assert_eq!(window_to_mode((1920, 1080), mode, scale, (480, 270)), (256, 192));
    }

    #[test]
    fn the_low_latency_sleep_takes_up_the_time_left_and_gives_way_when_it_runs_out() {
        let (limits, vblank) = ((1.0, 2.0), 10.0);
        assert!((throttle(3.0, 5.0, limits, vblank) - 3.1).abs() < 1e-9, "time to spare");
        assert_eq!(throttle(3.0, 0.5, limits, vblank), 2.0, "too late");
        assert_eq!(throttle(3.0, 1.5, limits, vblank), 3.0, "between the two it stays");
        assert_eq!(throttle(0.5, 0.0, limits, vblank), 0.0, "never below none");
        assert_eq!(throttle(9.0, 5.0, limits, vblank), 9.0, "nor past the interval less its slop");
    }
}
