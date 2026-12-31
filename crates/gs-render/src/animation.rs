//! The map's textures that do not stay as they are (docs/re/render.md §A.2.2, §A.7.6): the sets
//! shown a frame after another (`+0`…`+9`, the alternates `+a`…`+j`), those tiled at random
//! (`-0`…`-9`), and the scrolling ones.

use std::collections::BTreeMap;

use gs_common::rng::Rng;
use gs_formats::bsp::TEX_SPECIAL;

/// `R_TextureAnimation` steps by `(int)(cl.time * 10)`.
const FRAMES_A_SECOND: f64 = 10.0;
/// The random tiling's table is this many cells each way.
const TILES: u32 = 20;
/// What the random tiling's table is drawn from. The original fills it from the engine's
/// generator at its first use, so its walls differ from one start to the next; here every
/// renderer of a map has the same.
const TILES_SEED: i32 = 1;

/// What a face shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Shown {
    /// One texture (an index into `bsp.textures`).
    Texture(u32),
    /// The frames of a sequence of [`Animation`]'s in turn.
    Sequence(u32),
}

/// The frames of a set's one half (its digits or its letters), in order.
#[derive(Debug, Clone)]
struct Sequence {
    frames: Vec<u32>,
    /// Its faces keep a frame each, picked by where they lie (its first is a `-`).
    random: bool,
}

/// A map's texture sets (`Mod_LoadTextures`' tail) and its scrolling faces.
#[derive(Debug, Clone)]
pub struct Animation {
    sequences: Vec<Sequence>,
    /// Per texture the sequence it is in and its alternate (`alternate_anims`; itself without
    /// one); `None` in no set.
    of: Vec<Option<[u32; 2]>>,
    /// `rtable[20][20]`.
    tiles: Vec<u32>,
    /// The texels after which every scrolling texture is where it was (their widths' least
    /// common multiple), 0 without one.
    period: u64,
}

/// A set texture's name: the half it is in (0 the digits, 1 the letters), its frame and the
/// set's name.
fn frame_of(name: &str) -> Option<(usize, u8, &[u8])> {
    let [b'+' | b'-', frame, set @ ..] = name.as_bytes() else { return None };
    match frame.to_ascii_uppercase() {
        n @ b'0'..=b'9' => Some((0, n - b'0', set)),
        n @ b'A'..=b'J' => Some((1, n - b'A', set)),
        _ => None,
    }
}

impl Animation {
    /// The sets of the map's textures, by their names (empty for a missing one).
    pub(crate) fn new(names: &[&str]) -> Self {
        let mut sequences: Vec<Sequence> = Vec::new();
        let mut of: Vec<Option<[u32; 2]>> = vec![None; names.len()];
        for (first, name) in names.iter().enumerate() {
            let Some((.., set)) = frame_of(name).filter(|_| of[first].is_none()) else { continue };
            let mut halves: [BTreeMap<u8, u32>; 2] = Default::default();
            for (i, name) in names.iter().enumerate().skip(first) {
                if let Some((half, frame, _)) = frame_of(name).filter(|(.., s)| *s == set) {
                    halves[half].insert(frame, i as u32);
                }
            }
            // The original stops at such a map ("Missing frame %i of %s").
            if halves.iter().any(|h| h.last_key_value().is_some_and(|(last, _)| usize::from(*last) + 1 != h.len())) {
                log::warn!("texture {name}: a frame of its set is missing; not animated");
                continue;
            }
            let ids = halves.map(|half| {
                let frames: Vec<u32> = half.into_values().collect();
                let random = names[*frames.first()? as usize].starts_with('-');
                sequences.push(Sequence { frames, random });
                Some(sequences.len() as u32 - 1)
            });
            for (own, alternate) in [(ids[0], ids[1]), (ids[1], ids[0])] {
                let Some(own) = own else { continue };
                for &t in &sequences[own as usize].frames {
                    of[t as usize] = Some([own, alternate.unwrap_or(own)]);
                }
            }
        }
        let mut rng = Rng::new(TILES_SEED);
        let tiles = (0..TILES * TILES).map(|_| rng.long(0, 0x7FFF) as u32).collect();
        Self { sequences, of, tiles, period: 0 }
    }

    /// What a face of `texture` (named `name`) shows, and what as an entity's whose
    /// `curstate.frame` is not 0; `cell` its place in the random tiling ([`tile`]).
    pub(crate) fn shown(&self, name: &str, texture: u32, cell: [usize; 2]) -> [Shown; 2] {
        let Some(&Some([own, alternate])) = self.of.get(texture as usize) else { return [Shown::Texture(texture); 2] };
        let show = |id: u32, random: bool| match self.sequences[id as usize].frames.as_slice() {
            &[only] => Shown::Texture(only),
            frames if random => Shown::Texture(frames[self.tiles[cell[0] * TILES as usize + cell[1]] as usize % frames.len()]),
            _ => Shown::Sequence(id),
        };
        let as_is = show(own, name.starts_with('-'));
        [as_is, if alternate == own { as_is } else { show(alternate, self.sequences[alternate as usize].random) }]
    }

    /// The texture `shown` is at `time` (`cl.time`): `R_TextureAnimation`'s.
    pub fn texture(&self, shown: Shown, time: f64) -> u32 {
        match shown {
            Shown::Texture(t) => t,
            Shown::Sequence(id) => {
                let frames = &self.sequences[id as usize].frames;
                frames[((time * FRAMES_A_SECOND) as i64).rem_euclid(frames.len() as i64) as usize]
            }
        }
    }

    /// Every texture `shown` is in its time.
    pub fn frames<'a>(&'a self, shown: &'a Shown) -> &'a [u32] {
        match shown {
            Shown::Texture(t) => std::slice::from_ref(t),
            Shown::Sequence(id) => &self.sequences[*id as usize].frames,
        }
    }

    /// Takes in a scrolling face's texture, `width` wide: the share of it a texel is.
    pub(crate) fn add_scrolling(&mut self, width: u32) -> f32 {
        let (width, period) = (u64::from(width.max(1)), self.period.max(1));
        let (mut a, mut b) = (width, period);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        self.period = (period / a).saturating_mul(width);
        1.0 / width as f32
    }

    /// Whether any face of the map scrolls.
    pub fn scrolls(&self) -> bool {
        self.period != 0
    }

    /// How far along their textures (texels of `s`) the scrolling faces of an entity whose
    /// `rendercolor` is `color` are at `time` (`cl.time`): `ScrollOffset`'s speed, its high and
    /// low byte in green and blue in sixteenths of a texel a second, backwards with no red. Less
    /// whole turns of all of the map's scrolling textures, to stay exact in a shader's floats.
    pub fn scroll(&self, color: [u8; 3], time: f64) -> f32 {
        if self.period == 0 {
            return 0.0;
        }
        let speed = f64::from(u16::from_be_bytes([color[1], color[2]])) * 0.0625;
        ((if color[0] == 0 { -speed } else { speed }) * time).rem_euclid(self.period as f64) as f32
    }
}

/// Whether a lit face scrolls (`SURF_DRAWTILED`, `Mod_LoadFaces`): by its texture's name or its
/// `texinfo.flags`.
pub(crate) fn scrolls(name: &str, flags: u32) -> bool {
    name.starts_with("scroll") || flags & TEX_SPECIAL != 0
}

/// A face's cell in the random tiling's table, by its texture's `size` and its `texturemins`
/// (unsigned 32-bit arithmetic, as the original's).
pub(crate) fn tile(size: [u32; 2], mins: [i32; 2]) -> [usize; 2] {
    std::array::from_fn(|k| {
        let side = size[k].max(1);
        ((side << 16).wrapping_add(mins[k] as u32) / side % TILES) as usize
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(a: &Animation, shown: Shown, time: f64) -> u32 {
        a.texture(shown, time)
    }

    #[test]
    fn a_set_shows_ten_frames_a_second_and_its_alternates_by_the_entitys_frame() {
        // A lamp of two frames, out of order, and a button of one frame with two alternates.
        let names = ["wall", "+1lamp", "+0button", "+0lamp", "+bbutton", "+Abutton", "+1Lamp"];
        let a = Animation::new(&names);
        let [lamp, alternate] = a.shown("+1lamp", 1, [0, 0]);
        assert_eq!(lamp, alternate, "no alternates: the same either way");
        assert_eq!(lamp, a.shown("+0lamp", 3, [0, 0])[0], "whichever frame a face names");
        assert_eq!([0.0, 0.09, 0.1, 0.19, 0.2, 100.35].map(|t| at(&a, lamp, t)), [3, 3, 1, 1, 3, 1]);
        let [button, pressed] = a.shown("+0button", 2, [0, 0]);
        assert_eq!([0.0, 0.1].map(|t| at(&a, button, t)), [2, 2]);
        assert_eq!([0.0, 0.1, 0.2].map(|t| at(&a, pressed, t)), [5, 4, 5]);
        // A face naming an alternate shows those, and the digits when its entity's frame is set.
        let [named, other] = a.shown("+bbutton", 4, [0, 0]);
        assert_eq!((named, other), (pressed, button));
        assert_eq!(a.shown("wall", 0, [0, 0]), [Shown::Texture(0); 2]);
    }

    #[test]
    fn a_set_of_ten_comes_round_in_a_second() {
        let names: Vec<String> = (0..10).map(|n| format!("+{n}fire")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let a = Animation::new(&names);
        let fire = a.shown("+0fire", 0, [0, 0])[0];
        assert_eq!(a.frames(&fire).len(), 10);
        assert_eq!([0.05, 0.95, 1.05, 61.75].map(|t| at(&a, fire, t)), [0, 9, 0, 7]);
    }

    #[test]
    fn a_random_tiles_cell_is_its_place_in_whole_textures() {
        // ((64 << 16) + 0) / 64 = 65536, 16 past a multiple of 20.
        assert_eq!(tile([64, 128], [0, 0]), [16, 16]);
        assert_eq!(tile([64, 128], [63, 128]), [16, 17]);
        assert_eq!(tile([64, 128], [-1, -256]), [15, 14]);
        assert_eq!(tile([64, 64], [64 * 4, -64 * 17]), [0, 19]);
        // A set tiled at random keeps a face's frame whatever the time, and is not all one.
        let names = ["-0sand", "-1sand", "-2sand"];
        let a = Animation::new(&names);
        let row: Vec<u32> = (0..20)
            .map(|k| match a.shown("-0sand", 0, [k, 3])[0] {
                Shown::Texture(t) => t,
                Shown::Sequence(_) => panic!("animated"),
            })
            .collect();
        assert!((0..3).all(|t| row.contains(&t)), "{row:?}");
    }

    #[test]
    fn a_conveyors_colour_is_its_speed() {
        let mut a = Animation::new(&[]);
        assert_eq!(a.scroll([0, 6, 64], 1.0), 0.0, "nothing to scroll");
        let shares = [a.add_scrolling(128), a.add_scrolling(96)];
        // 100 units a second: 1600 = 0x0640. Backwards without red.
        for (color, speed) in [([0, 6, 64], -100.0), ([1, 6, 64], 100.0), ([1, 0, 8], 0.5), ([1, 0, 0], 0.0)] {
            for time in [0.0, 0.3, 7.9, 5000.123] {
                for (share, width) in shares.iter().zip([128.0, 96.0]) {
                    let want = (speed * time / width) % 1.0;
                    let got = f64::from(a.scroll(color, time) * share);
                    let apart = (got - want).rem_euclid(1.0);
                    assert!(apart.min(1.0 - apart) < 1e-5, "{color:?} at {time}: {got} for {want}");
                }
            }
        }
    }
}
