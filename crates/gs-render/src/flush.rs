//! The brush entities lying flush on what is drawn before them: a ladder sunk into a wall up to
//! its face, a poster in the plane of the wall it hangs on. Two surfaces of one plane are at one
//! depth but for the rounding, which tells them apart anew in every view: the later drawn, meant
//! to show (`GL_LEQUAL`), comes and goes whole or in patches as the eye moves. Drawn a hair
//! nearer than they are ([`lifts`]) they stay (not in the original, which offsets its decals
//! alone).

use std::collections::HashMap;

use glam::Vec3;
use gs_formats::bsp::{Bsp, Face};
use gs_formats::entities;

use crate::world::SurfaceKind;

/// How much nearer (clip space z) an entity is drawn for each surface under it: over what the
/// rounding parts two surfaces of a plane by, which there is the same at any distance (up to
/// 5e-4 between 2048 and 4096 units off the map's middle). 0.4 units at a thousand.
const STEP: f32 = 1.5e-3;
/// The most surfaces counted under one.
const MOST: u8 = 3;
/// The most faces of entities looked at, and corners of theirs against others': far over any
/// map's, as entities may share a model and any number of faces a plane.
const MOST_FACES: usize = 1 << 20;
const MOST_CORNERS: usize = 1 << 26;
/// Two faces overlap by more than this, units; less is their corners' rounding.
const OVERLAP: f32 = 0.25;
/// The texture of the brushes that are not drawn (a ladder's own beside the one that shows it).
const TRIGGER: &str = "aaatrigger";

/// A plane, rounded for the faces lying in it to find each other: the way it looks, how far out.
type Plane = [i32; 4];

/// A face's polygon where it stands, and the box around it.
struct Polygon {
    points: Vec<Vec3>,
    lo: Vec3,
    hi: Vec3,
}

impl Polygon {
    fn new(bsp: &Bsp, face: &Face, at: Vec3) -> Polygon {
        let points: Vec<Vec3> = bsp.face_vertices(face).map(|p| Vec3::from(p) + at).collect();
        let (lo, hi) = points.iter().fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(lo, hi), p| (lo.min(*p), hi.max(*p)));
        Polygon { points, lo, hi }
    }

    /// Whether the two, convex and of the plane looking along `normal`, overlap.
    fn overlaps(&self, other: &Polygon, normal: Vec3) -> bool {
        let boxes_meet = self.lo.cmple(other.hi).all() && other.lo.cmple(self.hi).all();
        boxes_meet && !self.parted_from(other, normal) && !other.parted_from(self, normal)
    }

    /// Whether one of its edges has all of `other` on its far side.
    fn parted_from(&self, other: &Polygon, normal: Vec3) -> bool {
        let middle = self.points.iter().sum::<Vec3>() / self.points.len().max(1) as f32;
        self.points.iter().zip(self.points.iter().cycle().skip(1)).any(|(&a, &b)| {
            let across = normal.cross(b - a).normalize_or_zero();
            let out = if across.dot(middle - a) > 0.0 { -across } else { across };
            out != Vec3::ZERO && other.points.iter().all(|&p| out.dot(p - a) > -OVERLAP)
        })
    }
}

/// The plane `face` of a model at `at` looks out of, and the way it looks; `None` for one that
/// is not drawn, and for water, which sways.
fn plane(bsp: &Bsp, face: &Face, at: Vec3) -> Option<(Plane, Vec3)> {
    let texture = &bsp.textures[bsp.texinfo[usize::from(face.texinfo)].miptex as usize];
    let name = texture.as_ref().map_or("", |t| t.name.as_str());
    if name.eq_ignore_ascii_case(TRIGGER) || SurfaceKind::classify(name) == SurfaceKind::Water {
        return None;
    }
    let p = &bsp.planes[usize::from(face.plane)];
    let facing = if face.side == 0 { 1.0 } else { -1.0 };
    let normal = Vec3::from(p.normal) * facing;
    let dist = p.dist * facing + normal.dot(at);
    let [x, y, z] = (normal * 1024.0).to_array();
    Some(([x, y, z, dist * 8.0].map(|v| v.round() as i32), normal))
}

/// Per model of the map, how much nearer than it is it is drawn (clip space z): 0 but for the
/// entities with a face lying, where the map places them, on one drawn before them.
pub fn lifts(bsp: &Bsp) -> Vec<f32> {
    let mut lifts = vec![0.0; bsp.models.len()];
    // In the order they are drawn: the opaque, then the others, each in the map's.
    let mut entities: Vec<(bool, usize, Vec3)> = entities::parse(&bsp.entities)
        .unwrap_or_default()
        .iter()
        .filter_map(|e| {
            let model = e.brush_model().filter(|m| (1..bsp.models.len()).contains(m))?;
            let opaque = e.get("rendermode").and_then(|m| m.trim().parse::<i32>().ok()).unwrap_or(0) == 0;
            Some((!opaque, model, e.vec3("origin").map_or(Vec3::ZERO, Vec3::from)))
        })
        .collect();
    entities.sort_by_key(|&(late, model, _)| (late, model));
    let mut room = MOST_FACES;
    entities.retain(|&(_, model, _)| {
        let faces = 1 + bsp.models[model].num_faces as usize;
        let kept = faces <= room;
        room -= if kept { faces } else { 0 };
        kept
    });
    let faces = |model: usize| {
        let m = &bsp.models[model];
        bsp.faces.iter().skip(m.first_face as usize).take(m.num_faces as usize)
    };
    // The faces drawn so far in the entities' planes, each with what is counted up to it.
    let planes = entities.iter().flat_map(|&(_, model, at)| faces(model).filter_map(move |f| plane(bsp, f, at)));
    let mut drawn: HashMap<Plane, Vec<(u8, Polygon)>> = planes.map(|(plane, _)| (plane, Vec::new())).collect();
    for face in faces(0) {
        if let Some(there) = plane(bsp, face, Vec3::ZERO).and_then(|(plane, _)| drawn.get_mut(&plane)) {
            there.push((0, Polygon::new(bsp, face, Vec3::ZERO)));
        }
    }
    let mut corners = MOST_CORNERS;
    for (_, model, at) in entities {
        let own: Vec<(Plane, Vec3, Polygon)> = faces(model).filter_map(|f| plane(bsp, f, at).map(|(plane, normal)| (plane, normal, Polygon::new(bsp, f, at)))).collect();
        let mut count = 0;
        for (plane, normal, polygon) in &own {
            for (under, other) in drawn.get(plane).into_iter().flatten().rev() {
                if count == MOST || corners == 0 {
                    break;
                }
                corners = corners.saturating_sub(polygon.points.len() * other.points.len());
                if *under >= count && polygon.overlaps(other, *normal) {
                    count = (under + 1).min(MOST);
                }
            }
        }
        for (plane, _, polygon) in own {
            drawn.entry(plane).or_default().push((count, polygon));
        }
        lifts[model] = f32::from(count) * STEP;
    }
    lifts
}

#[cfg(test)]
mod tests {
    use gs_formats::bsp::{Model, Plane};

    use super::*;
    use crate::test_bsp::floor;

    /// `bsp` with one more model, a brush entity of `keys`: a rectangle `x0 y0 x1 y1` at height
    /// `z` looking up, or down.
    fn add(bsp: &mut Bsp, [x0, y0, x1, y1]: [f32; 4], z: f32, up: bool, keys: &str) {
        let (vertex, edge, model) = (bsp.vertices.len() as u16, bsp.edges.len() as i32, bsp.models.len());
        bsp.vertices.extend([[x0, y0, z], [x1, y0, z], [x1, y1, z], [x0, y1, z]]);
        bsp.edges.extend((0..4).map(|k| [vertex + k, vertex + (k + 1) % 4]));
        bsp.surfedges.extend(edge..edge + 4);
        bsp.planes.push(Plane { normal: [0.0, 0.0, 1.0], dist: z, kind: 2 });
        let face = Face { plane: bsp.planes.len() as u16 - 1, side: u16::from(!up), first_edge: bsp.surfedges.len() as u32 - 4, ..bsp.faces[0] };
        bsp.faces.push(face);
        bsp.models.push(Model { first_face: bsp.faces.len() as i32 - 1, ..bsp.models[0] });
        bsp.entities += &format!("{{ \"classname\" \"func_wall\" \"model\" \"*{model}\" {keys} }}\n");
    }

    fn steps(bsp: &Bsp) -> Vec<f32> {
        lifts(bsp).iter().map(|l| (l / STEP).round()).collect()
    }

    #[test]
    fn an_entity_is_lifted_off_a_world_face_it_lies_on() {
        let mut bsp = floor();
        let on_it = [16.0, 16.0, 48.0, 48.0];
        add(&mut bsp, on_it, 0.0, true, "");
        // Under it, above it, looking the other way: at other depths, or never seen at once.
        add(&mut bsp, on_it, -1.0, true, "");
        add(&mut bsp, on_it, 1.0, true, "");
        add(&mut bsp, on_it, 0.0, false, "");
        assert_eq!(steps(&bsp), [0.0, 1.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn beside_a_face_in_its_plane_nothing_is_lifted() {
        let mut bsp = floor();
        // Against its side, over its corner only by a rounding, far off.
        add(&mut bsp, [128.0, 0.0, 160.0, 128.0], 0.0, true, "");
        add(&mut bsp, [127.9, 127.9, 160.0, 160.0], 0.0, true, "");
        add(&mut bsp, [512.0, 0.0, 544.0, 32.0], 0.0, true, "");
        assert_eq!(steps(&bsp), [0.0; 4]);
    }

    #[test]
    fn an_entity_is_taken_where_its_origin_puts_it() {
        let mut bsp = floor();
        add(&mut bsp, [-16.0, -16.0, 16.0, 16.0], -8.0, true, "\"origin\" \"64 64 8\"");
        add(&mut bsp, [16.0, 16.0, 48.0, 48.0], 0.0, true, "\"origin\" \"0 0 8\"");
        assert_eq!(steps(&bsp), [0.0, 1.0, 0.0]);
    }

    #[test]
    fn those_on_each_other_are_lifted_in_the_order_they_are_drawn() {
        let mut bsp = floor();
        // A see-through one, drawn after the opaque it shares its place with, whichever the map
        // has first; a third, on the second's part off the floor.
        add(&mut bsp, [16.0, 16.0, 48.0, 48.0], 0.0, true, "\"rendermode\" \"4\"");
        add(&mut bsp, [32.0, 32.0, 200.0, 48.0], 0.0, true, "");
        add(&mut bsp, [150.0, 32.0, 200.0, 48.0], 0.0, true, "");
        assert_eq!(steps(&bsp), [0.0, 2.0, 1.0, 2.0]);
        // A pile counts up to the most.
        let mut bsp = floor();
        (0..6).for_each(|_| add(&mut bsp, [16.0, 16.0, 48.0, 48.0], 0.0, true, ""));
        assert_eq!(steps(&bsp), [0.0, 1.0, 2.0, 3.0, 3.0, 3.0, 3.0]);
    }

    #[test]
    fn brushes_that_are_not_drawn_do_not_count() {
        let mut bsp = floor();
        let mut trigger = bsp.textures[0].clone();
        trigger.iter_mut().for_each(|t| t.name = "AAATRIGGER".into());
        bsp.textures.push(trigger);
        bsp.texinfo.push(gs_formats::bsp::TexInfo { miptex: 1, ..bsp.texinfo[0] });
        add(&mut bsp, [16.0, 16.0, 48.0, 48.0], 0.0, true, "");
        bsp.faces[1].texinfo = 1;
        add(&mut bsp, [16.0, 16.0, 48.0, 48.0], 0.0, true, "\"rendermode\" \"4\"");
        assert_eq!(steps(&bsp), [0.0, 0.0, 1.0]);
    }
}
