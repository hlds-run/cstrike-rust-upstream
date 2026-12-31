//! Command lines of a plugin's own (`cstrike-game cs2-shot …`), run in place of the game, and
//! the game's offline shot, which one may draw into.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use glam::Vec3;
use gs_assets::MapAssets;
use gs_fs::FileSystem;
use gs_render::{Gpu, Renderer, View};

/// The program as a plugin's command line finds it ([`crate::Plugin::command_line`]).
pub trait Program {
    /// The game's files: the Half-Life directory `basedir` (else `$GS_BASEDIR` or Steam's) with
    /// the mod `game`.
    fn file_system(&self, basedir: Option<PathBuf>, game: &str) -> Result<FileSystem>;

    /// Views of a map drawn offscreen into a PNG, with `layers` in them.
    fn shot(&self, fs: &FileSystem, shot: &ShotRequest, layers: &mut dyn ShotLayers) -> Result<()>;
}

/// A camera; missing parts default to the map's first spawn point.
#[derive(Debug, Clone, Copy)]
pub struct ViewSpec {
    pub pos: Option<Vec3>,
    pub angles: Option<Vec3>,
}

impl ViewSpec {
    /// `"x y z pitch yaw roll"`.
    pub fn parse(text: &str) -> Result<Self> {
        let v: Vec<f32> = text
            .split_ascii_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .with_context(|| format!("bad view {text:?}"))?;
        if v.len() != 6 {
            bail!("view {text:?}: expected 6 numbers");
        }
        Ok(Self { pos: Some(Vec3::new(v[0], v[1], v[2])), angles: Some(Vec3::new(v[3], v[4], v[5])) })
    }
}

pub struct ShotRequest {
    pub map: String,
    pub views: Vec<ViewSpec>,
    /// Each view is repeated with yaw rotated in `360 / yaws` steps.
    pub yaws: u32,
    pub fov: f32,
    /// Size of one view.
    pub size: (u32, u32),
    pub time: f64,
    pub out: PathBuf,
    pub fog: gs_render::Fog,
}

/// What draws into an offline shot besides the map's own world.
pub trait ShotLayers {
    /// The backends it draws on, the first the adapter has taken (`WGPU_BACKEND` decides when
    /// set); none: the engine's own choice.
    fn backends(&self) -> &[wgpu::Backend] {
        &[]
    }
    /// Once the map is loaded into the renderer, before the first view.
    fn prepare(&mut self, gpu: &Gpu, renderer: &mut Renderer, map: &MapAssets) -> Result<()>;
    /// A view about to be drawn (`draw` the map's brush entities): layers added to it, the
    /// world left out, the view's reach changed.
    fn view(&mut self, gpu: &Gpu, view: &mut View, size: (u32, u32), draw: &mut gs_render::Scene);
}

/// `R,G,B,DENSITY` (the `Fog` message's colour and density) as the renderer's user fog.
pub fn parse_fog(text: &str) -> Result<([f32; 3], f32)> {
    let v: Vec<f32> = text.split(',').map(|s| s.trim().parse::<f32>()).collect::<Result<_, _>>().context("--fog R,G,B,DENSITY")?;
    let [r, g, b, density] = v[..] else { bail!("--fog expects R,G,B,DENSITY, got {text}") };
    Ok(([r / 255.0, g / 255.0, b / 255.0], density))
}
