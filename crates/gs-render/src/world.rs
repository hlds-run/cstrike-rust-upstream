//! Brush geometry: triangulated faces grouped into draw batches per BSP model
//! (docs/re/render.md §A.1.2, §A.7).

use std::ops::Range;

use bytemuck::{Pod, Zeroable};
use gs_formats::bsp::{Bsp, Face, Model};
use gs_formats::miptex::MipTex;

use crate::animation::{self, Animation, Shown};
use crate::lightmap::Lightmaps;

/// `GL_SubdivideSurface` grid for turbulent surfaces.
const SUBDIVIDE_SIZE: f32 = 64.0;
/// The most pieces a map's water is cut into: a layer over all of the engine's largest map is
/// 16384. A hostile map's few faces could be cut for ever.
const MAX_WATER_PIECES: usize = 1 << 18;
/// `plane.type` of a plane facing along z.
const PLANE_Z: i32 = 2;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct WorldVertex {
    pub pos: [f32; 3],
    /// Lit/sky faces: normalized texture coordinates. Water: raw `(os, ot)` texel coordinates.
    pub uv: [f32; 2],
    pub lm: [f32; 2],
    /// Water: z of the polygon's first vertex (wave sign test). A scrolling face: the share of
    /// its texture's width a texel is ([`Animation::scroll`]). 0 otherwise.
    pub aux: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SurfaceKind {
    Lit,
    Sky,
    Water,
}

impl SurfaceKind {
    /// Face flag assignment (`Mod_LoadFaces`, case-sensitive `sky`, case-insensitive `laser`/`water`).
    pub fn classify(texture_name: &str) -> Self {
        let starts_ci = |p: &str| texture_name.get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p));
        if texture_name.starts_with("sky") {
            Self::Sky
        } else if texture_name.starts_with('!') || starts_ci("laser") || starts_ci("water") {
            Self::Water
        } else {
            Self::Lit
        }
    }
}

#[derive(Debug, Clone)]
pub struct Batch {
    pub kind: SurfaceKind,
    /// What it shows, and what while its entity's `curstate.frame` is not 0 (the world's always
    /// is): [`Animation::texture`] has the texture of the time.
    pub shown: [Shown; 2],
    pub indices: Range<u32>,
    /// A brush entity's water: the height its faces lie at (`plane.dist`). `R_DrawBrushModel`
    /// draws of an entity's water only the faces on a horizontal plane (`gl_watersides` 0), not
    /// those at its bottom ([`Batch::water_drawn`]), each from either side (the batch holds both
    /// windings). `None` for the world's and for other surfaces.
    pub level: Option<f32>,
}

impl Batch {
    /// Whether `R_DrawBrushModel` draws the batch of an entity whose bounds start at `bottom`
    /// ([`entity_bottom`]): water faces must be more than a unit above it.
    pub fn water_drawn(&self, bottom: f32) -> bool {
        self.level.is_none_or(|level| bottom + 1.0 < level)
    }
}

/// The bottom of `R_DrawBrushModel`'s bounds of an entity of `model` at `origin_z`: the model's
/// (spread a unit by `Mod_LoadSubmodels`) moved there, or, `turned` (any angle), the cube of the
/// model's radius around it (render.md §A.9).
pub fn entity_bottom(model: &Model, origin_z: f32, turned: bool) -> f32 {
    let (mins, maxs) = (model.mins.map(|v| v - 1.0), model.maxs.map(|v| v + 1.0));
    if turned {
        let corner: [f32; 3] = std::array::from_fn(|i| mins[i].abs().max(maxs[i].abs()));
        origin_z - corner.iter().map(|c| c * c).sum::<f32>().sqrt()
    } else {
        origin_z + mins[2]
    }
}

#[derive(Debug, Clone)]
pub struct WorldMesh {
    pub vertices: Vec<WorldVertex>,
    pub indices: Vec<u32>,
    /// Batches of each BSP model (model 0 = world), sorted by kind then texture.
    pub models: Vec<Vec<Batch>>,
    pub animation: Animation,
    /// How much nearer than it is each model is drawn (clip space z), for one lying flush on
    /// what is drawn before it to show over that; 0 for the others.
    pub lifts: Vec<f32>,
}

fn dot4(p: [f32; 3], v: [f32; 4]) -> f32 {
    p[0] * v[0] + p[1] * v[1] + p[2] * v[2] + v[3]
}

impl WorldMesh {
    pub fn build(bsp: &Bsp, lightmaps: &Lightmaps) -> Self {
        let names: Vec<&str> = bsp.textures.iter().map(|t| t.as_ref().map_or("", |t| t.name.as_str())).collect();
        let mut mesh = Self { vertices: Vec::new(), indices: Vec::new(), models: Vec::with_capacity(bsp.models.len()), animation: Animation::new(&names), lifts: crate::flush::lifts(bsp) };
        let mut pieces = MAX_WATER_PIECES;
        for (index, model) in bsp.models.iter().enumerate() {
            let first = model.first_face as usize;
            let mut faces: Vec<(SurfaceKind, [Shown; 2], Option<f32>, usize)> = (first..first + model.num_faces as usize)
                .filter_map(|fi| {
                    let tex = &bsp.texinfo[usize::from(bsp.faces[fi].texinfo)];
                    let name = names[tex.miptex as usize];
                    let kind = SurfaceKind::classify(name);
                    if kind == SurfaceKind::Lit {
                        let size = bsp.textures[tex.miptex as usize].as_ref().map_or([16; 2], |t| [t.width, t.height]);
                        let cell = animation::tile(size, bsp.surface_extents(&bsp.faces[fi]).texture_mins);
                        let [shown, alternate] = mesh.animation.shown(name, tex.miptex, cell);
                        return Some((kind, [shown, if index == 0 { shown } else { alternate }], None, fi));
                    }
                    let shown = [Shown::Texture(tex.miptex); 2];
                    if kind != SurfaceKind::Water || index == 0 {
                        return Some((kind, shown, None, fi));
                    }
                    let plane = bsp.planes.get(usize::from(bsp.faces[fi].plane)).filter(|p| p.kind == PLANE_Z)?;
                    Some((kind, shown, Some(plane.dist), fi))
                })
                .collect();
            faces.sort_by_key(|&(kind, shown, level, _)| (kind, shown, level.map(f32::to_bits)));
            let mut batches: Vec<Batch> = Vec::new();
            for (kind, shown, level, fi) in faces {
                let start = mesh.indices.len() as u32;
                match kind {
                    SurfaceKind::Water => mesh.push_water(bsp, &bsp.faces[fi], level.is_some(), &mut pieces),
                    _ => mesh.push_face(bsp, lightmaps, fi, kind),
                }
                let end = mesh.indices.len() as u32;
                match batches.last_mut() {
                    Some(b) if b.kind == kind && b.shown == shown && b.level == level && b.indices.end == start => b.indices.end = end,
                    _ => batches.push(Batch { kind, shown, indices: start..end, level }),
                }
            }
            mesh.models.push(batches);
        }
        mesh
    }

    /// `waterFogColor` (`pal[3]`) and `waterFogDensity` (`pal[4].r`) of the world's last water
    /// texture, of the map's `textures`: the engine takes them from the last `EmitWaterPolys`.
    pub fn water_fog(&self, textures: &[Option<MipTex>]) -> Option<([u8; 3], u8)> {
        let water = self.models.first()?.iter().rev().find(|b| b.kind == SurfaceKind::Water)?;
        let palette = &textures.get(self.animation.texture(water.shown[0], 0.0) as usize)?.as_ref()?.data.as_ref()?.palette;
        Some((*palette.get(3)?, palette.get(4)?[0]))
    }

    /// The polygon's triangles, and with `both_sides` the same reversed (seen from behind).
    fn push_polygon(&mut self, verts: impl Iterator<Item = WorldVertex>, both_sides: bool) {
        let base = self.vertices.len() as u32;
        self.vertices.extend(verts);
        let n = self.vertices.len() as u32 - base;
        for k in 1..n.saturating_sub(1) {
            self.indices.extend_from_slice(&[base, base + k, base + k + 1]);
        }
        if both_sides {
            for k in 1..n.saturating_sub(1) {
                self.indices.extend_from_slice(&[base, base + k + 1, base + k]);
            }
        }
    }

    fn push_face(&mut self, bsp: &Bsp, lightmaps: &Lightmaps, fi: usize, kind: SurfaceKind) {
        let face = &bsp.faces[fi];
        let tex = &bsp.texinfo[usize::from(face.texinfo)];
        let (name, tw, th) = bsp.textures[tex.miptex as usize].as_ref().map_or(("", 16, 16), |t| (t.name.as_str(), t.width, t.height));
        let scroll = if kind == SurfaceKind::Lit && animation::scrolls(name, tex.flags) { self.animation.add_scrolling(tw) } else { 0.0 };
        let verts: Vec<WorldVertex> = bsp
            .face_vertices(face)
            .map(|p| {
                let st = [dot4(p, tex.vecs[0]), dot4(p, tex.vecs[1])];
                let lm = lightmaps.coords(fi, st).unwrap_or_else(|| lightmaps.white_coords());
                WorldVertex { pos: p, uv: [st[0] / tw as f32, st[1] / th as f32], lm, aux: scroll }
            })
            .collect();
        self.push_polygon(verts.into_iter(), false);
    }

    fn push_water(&mut self, bsp: &Bsp, face: &Face, both_sides: bool, pieces: &mut usize) {
        let tex = &bsp.texinfo[usize::from(face.texinfo)];
        let verts: Vec<[f32; 3]> = bsp.face_vertices(face).collect();
        let mut polys = Vec::new();
        subdivide(verts, pieces, &mut polys);
        for poly in polys {
            let z0 = poly[0][2];
            let verts = poly.into_iter().map(|p| {
                let s = p[0] * tex.vecs[0][0] + p[1] * tex.vecs[0][1] + p[2] * tex.vecs[0][2];
                let t = p[0] * tex.vecs[1][0] + p[1] * tex.vecs[1][1] + p[2] * tex.vecs[1][2];
                WorldVertex { pos: p, uv: [s, t], lm: [0.0; 2], aux: z0 }
            });
            self.push_polygon(verts, both_sides);
        }
    }
}

/// `SubdividePolygon`: recursively split at 64-unit grid lines until no axis spans more than
/// a cell (skipping splits that would leave a sliver under 8 units), or into as many as
/// `pieces`, which are taken off it.
fn subdivide(verts: Vec<[f32; 3]>, pieces: &mut usize, out: &mut Vec<Vec<[f32; 3]>>) {
    if *pieces == 0 {
        out.push(verts);
        return;
    }
    let mut mins = [f32::MAX; 3];
    let mut maxs = [f32::MIN; 3];
    for v in &verts {
        for i in 0..3 {
            mins[i] = mins[i].min(v[i]);
            maxs[i] = maxs[i].max(v[i]);
        }
    }
    for axis in 0..3 {
        let m = SUBDIVIDE_SIZE * ((mins[axis] + maxs[axis]) * 0.5 / SUBDIVIDE_SIZE + 0.5).floor();
        if maxs[axis] - m < 8.0 || m - mins[axis] < 8.0 {
            continue;
        }
        let n = verts.len();
        let dist: Vec<f32> = verts.iter().map(|v| v[axis] - m).collect();
        let (mut front, mut back) = (Vec::new(), Vec::new());
        for j in 0..n {
            let (v, d) = (verts[j], dist[j]);
            let (next, dn) = (verts[(j + 1) % n], dist[(j + 1) % n]);
            if d >= 0.0 {
                front.push(v);
            }
            if d <= 0.0 {
                back.push(v);
            }
            if d == 0.0 || dn == 0.0 || (d > 0.0) == (dn > 0.0) {
                continue;
            }
            let frac = d / (d - dn);
            let mid = [0, 1, 2].map(|i| v[i] + frac * (next[i] - v[i]));
            front.push(mid);
            back.push(mid);
        }
        subdivide(front, pieces, out);
        subdivide(back, pieces, out);
        return;
    }
    *pieces -= 1;
    out.push(verts);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_follows_engine_prefix_rules() {
        assert_eq!(SurfaceKind::classify("sky"), SurfaceKind::Sky);
        assert_eq!(SurfaceKind::classify("SKY"), SurfaceKind::Lit, "sky prefix is case-sensitive");
        assert_eq!(SurfaceKind::classify("!waterblue"), SurfaceKind::Water);
        assert_eq!(SurfaceKind::classify("WATER1"), SurfaceKind::Water);
        assert_eq!(SurfaceKind::classify("*lava"), SurfaceKind::Lit, "* is not turbulent in GoldSrc");
    }

    #[test]
    fn subdivision_cuts_on_64_unit_grid() {
        let quad = vec![[0.0, 0.0, 0.0], [128.0, 0.0, 0.0], [128.0, 128.0, 0.0], [0.0, 128.0, 0.0]];
        let mut out = Vec::new();
        subdivide(quad, &mut 1000, &mut out);
        assert_eq!(out.len(), 4);
        for poly in &out {
            for axis in 0..2 {
                let (lo, hi) = poly.iter().fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(v[axis]), b.max(v[axis])));
                assert_eq!(hi - lo, 64.0);
            }
        }
        // Four million pieces: a hundred made, what is left of each cut left whole.
        let (mut out, mut pieces) = (Vec::new(), 100);
        subdivide(vec![[-65536.0, -65536.0, 0.0], [65536.0, -65536.0, 0.0], [65536.0, 65536.0, 0.0], [-65536.0, 65536.0, 0.0]], &mut pieces, &mut out);
        assert_eq!(pieces, 0);
        assert!((100..200).contains(&out.len()), "{}", out.len());
    }

    #[test]
    fn an_entitys_water_is_drawn_above_its_bottom() {
        let model = Model { mins: [-64.0, -64.0, -256.0], maxs: [64.0, 64.0, -224.0], origin: [0.0; 3], head_nodes: [0; 4], vis_leafs: 0, first_face: 0, num_faces: 0 };
        let at = |level| Batch { kind: SurfaceKind::Water, shown: [Shown::Texture(0); 2], indices: 0..0, level: Some(level) };
        let bottom = entity_bottom(&model, 0.0, false);
        assert!(!at(-256.0).water_drawn(bottom), "the bottom (on the floor it rests on)");
        assert!(at(-224.0).water_drawn(bottom), "the top");
        assert!(!at(-224.0).water_drawn(entity_bottom(&model, 32.0, false)), "raised to its top's height, the top is its bottom");
        // Turned: the cube of the radius of the spread bounds (65, 65, 257: 272.9) around it.
        assert!(!at(-272.5).water_drawn(entity_bottom(&model, 0.0, true)));
        assert!(at(-271.5).water_drawn(entity_bottom(&model, 0.0, true)));
        let world = Batch { kind: SurfaceKind::Water, shown: [Shown::Texture(0); 2], indices: 0..0, level: None };
        assert!(world.water_drawn(f32::MAX));
    }
}
