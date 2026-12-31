//! A map with everything needed to draw and simulate its world model.

use std::collections::HashSet;

use gs_formats::bsp::Bsp;
use gs_formats::entities::{self, Entity};
use gs_formats::miptex::MipTex;
use gs_formats::wad::Wad;
use gs_fs::FileSystem;

use crate::{AssetError, RgbaImage};

/// Sky used when worldspawn has no `skyname`.
pub const DEFAULT_SKY: &str = "desert";
/// The most texels a map's textures hold in all: ten times what the largest map's do. Small
/// files could otherwise name one large texture any number of times.
const MAX_TEXELS: usize = 64 << 20;
/// Skybox face suffixes in the order stored in [`SkyBox::faces`].
pub const SKY_SUFFIXES: [&str; 6] = ["rt", "bk", "lf", "ft", "up", "dn"];

#[derive(Debug, Clone)]
pub struct SkyBox {
    pub name: String,
    /// Indexed like [`SKY_SUFFIXES`].
    pub faces: [RgbaImage; 6],
}

impl SkyBox {
    pub fn load(fs: &FileSystem, name: &str) -> Result<Self, AssetError> {
        let load = |suffix: &str| RgbaImage::load(fs, &format!("gfx/env/{name}{suffix}.tga"));
        Ok(Self {
            name: name.to_owned(),
            faces: [load("rt")?, load("bk")?, load("lf")?, load("ft")?, load("up")?, load("dn")?],
        })
    }
}

#[derive(Debug, Clone)]
pub struct MapAssets {
    /// Map name without directory/extension, e.g. `de_dust2`.
    pub name: String,
    pub bsp: Bsp,
    pub entities: Vec<Entity>,
    /// Indexed like `bsp.textures`: embedded or WAD-resolved texture, `None` when unresolvable.
    pub textures: Vec<Option<MipTex>>,
    pub sky: Option<SkyBox>,
}

impl MapAssets {
    /// Texture `index` in its own colours: a clear texel of a masked one all zero, the rest
    /// opaque; `None` for one that is not there, and for the sky's (`Mod_LoadTextures`: a name
    /// starting `sky`), whose surfaces show the skybox.
    pub fn texture_image(&self, index: usize) -> Option<RgbaImage> {
        let texture = self.textures.get(index)?.as_ref().filter(|t| !t.name.to_ascii_lowercase().starts_with("sky"))?;
        let data = texture.data.as_ref()?;
        let masked = texture.is_masked();
        let pixels = data.mips[0]
            .iter()
            .flat_map(|&p| match data.palette.get(usize::from(p)) {
                _ if masked && p == 255 => [0; 4],
                Some(&[r, g, b]) => [r, g, b, 255],
                None => [0, 0, 0, 255],
            })
            .collect();
        Some(RgbaImage { width: texture.width, height: texture.height, pixels })
    }

    /// The sky's faces opaque throughout, as the sky draws them.
    pub fn sky_images(&self) -> Option<[RgbaImage; 6]> {
        let mut faces = self.sky.as_ref()?.faces.clone();
        for face in &mut faces {
            face.pixels.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        }
        Some(faces)
    }

    /// Loads `maps/<name>.bsp`, its WAD textures and skybox.
    pub fn load(fs: &FileSystem, name: &str) -> Result<Self, AssetError> {
        let path = format!("maps/{name}.bsp");
        let data = fs.read(&path)?;
        let bsp = Bsp::parse(&data).map_err(|source| AssetError::Format { path: path.clone(), source })?;
        let entities = entities::parse(&bsp.entities).map_err(|source| AssetError::Format { path: path.clone(), source })?;
        let world = entities.iter().find(|e| e.classname() == "worldspawn");

        let wads = load_wads(fs, world.and_then(|w| w.get("wad")).unwrap_or(""));
        let mut room = MAX_TEXELS;
        let textures = bsp
            .textures
            .iter()
            .map(|tex| {
                let tex = tex.as_ref()?;
                if tex.data.is_some() {
                    return Some(tex.clone());
                }
                if room == 0 {
                    return None;
                }
                let found = wads.iter().find_map(|(wad_name, wad)| match wad.miptex(&tex.name)? {
                    Ok(t) => Some(t),
                    Err(err) => {
                        log::warn!("{wad_name}: texture {}: {err}", tex.name);
                        None
                    }
                });
                if found.is_none() {
                    log::warn!("{name}: texture {} not found in any WAD", tex.name);
                }
                room = room.saturating_sub(found.as_ref().map_or(0, |t| (t.width * t.height) as usize));
                if room == 0 {
                    log::warn!("{name}: more than {MAX_TEXELS} texels of textures, the rest left out");
                }
                found
            })
            .collect();

        let sky_name = world.and_then(|w| w.get("skyname")).filter(|s| !s.is_empty()).unwrap_or(DEFAULT_SKY);
        let sky = SkyBox::load(fs, sky_name)
            .inspect_err(|err| log::warn!("{name}: skybox {sky_name}: {err}"))
            .ok();

        Ok(Self { name: name.to_owned(), bsp, entities, textures, sky })
    }
}

/// WADs named by worldspawn's `wad` key (`;`-separated, absolute author paths); only the file
/// name is used and looked up through the search paths.
fn load_wads(fs: &FileSystem, list: &str) -> Vec<(String, Wad)> {
    let mut out: Vec<(String, Wad)> = Vec::new();
    let mut seen = HashSet::new();
    for entry in list.split(';').map(str::trim).filter(|e| !e.is_empty()) {
        let file = entry.rsplit(['/', '\\']).next().unwrap_or(entry);
        if !seen.insert(file.to_ascii_lowercase()) {
            continue;
        }
        match fs.read(file).map_err(AssetError::from).and_then(|data| {
            Wad::parse(data).map_err(|source| AssetError::Format { path: file.to_owned(), source })
        }) {
            Ok(wad) => out.push((file.to_owned(), wad)),
            Err(err) => log::warn!("wad {file}: {err}"),
        }
    }
    out
}
