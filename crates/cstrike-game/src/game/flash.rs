//! A flashbang that blinds the player without having been heard, for the plugins that show and
//! sound its going off (the original's client only blinds then). Its sound goes only where the
//! level's visibility reaches from it, so not from up by the sky, though it blinds from there,
//! and is lost with its packet; the blinding (`ScreenFade`) comes all the same: a quarter of
//! those of a match recorded in play came so.

use super::*;

/// `RadiusFlash`'s reach and damage (`flDamage`): the blinding goes down with the distance from
/// one to none.
const REACH: f32 = 1500.0;
const DAMAGE: f32 = 4.0;
/// `CGrenade::Explode`'s sound of it: its volume and attenuation.
const SOUND: (&str, f32, f32) = ("weapons/flashbang-1.wav", 0.55, 0.8);
/// Its model in flight.
const MODEL: &str = "models/w_flashbang.mdl";
/// The blinding comes within this of the sound (it waits for the reliable message before it).
const HEARD: f64 = 0.3;
/// One seen in flight within this long is the one that went off, when it is this near as far
/// off as the blinding tells.
const SEEN: f32 = 1.0;
const NEAR: f32 = 100.0;

/// The flashbangs of late.
#[derive(Debug, Default)]
pub(super) struct Flashes {
    /// When one was last heard going off.
    heard: Option<f64>,
    /// The white lights servers show with them (`TE_DLIGHT`, a common addition to a server):
    /// where and when.
    lights: Vec<([f32; 3], f64)>,
    /// The player was blinded since the last look.
    blinding: Option<Blinding>,
}

/// A flashbang's blinding: how far from the eye it went off, and whether before the player or
/// behind them.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Blinding {
    distance: f32,
    before: bool,
}

impl Blinding {
    /// What a `ScreenFade` as `RadiusFlash` sends it tells: plain white fading in, for 3 seconds
    /// of the damage left at the player and at full strength for one it went off before, 1.75
    /// and 200 of 255 for one with their back to it. (One blind already keeps the longer of the
    /// two fades: it was no nearer than told.) `None` for another fade.
    fn of(data: &[u8]) -> Option<Blinding> {
        let &[d0, d1, _, _, 0, 0, 255, 255, 255, alpha] = data.first_chunk::<10>()? else { return None };
        let (before, seconds) = match alpha {
            255 => (true, 3.0),
            200 => (false, 1.75),
            _ => return None,
        };
        let fade = f32::from(u16::from_le_bytes([d0, d1])) / 4096.0;
        (fade > 0.0).then(|| Blinding { distance: ((1.0 - fade / seconds / DAMAGE) * REACH).max(0.0), before })
    }

    /// Of `places`, the one it went off at by how far from `eye` it was: the nearest to that.
    fn nearest(&self, eye: [f32; 3], places: impl Iterator<Item = [f32; 3]>) -> Option<([f32; 3], f32)> {
        let off = |p: [f32; 3]| (Vec3::from(p).distance(Vec3::from(eye)) - self.distance).abs();
        places.map(|p| (p, off(p))).min_by(|a, b| a.1.total_cmp(&b.1))
    }
}

impl Flashes {
    /// One was heard going off.
    pub(super) fn hear(&mut self, now: f64) {
        self.heard = Some(now);
    }

    /// A `TE_DLIGHT` came.
    pub(super) fn light(&mut self, origin: [f32; 3], color: [u8; 3], now: f64) {
        self.lights.retain(|(_, at)| now - at < HEARD);
        if color == [255; 3] {
            self.lights.push((origin, now));
        }
    }

    /// A `ScreenFade` came.
    pub(super) fn fade(&mut self, data: &[u8]) {
        self.blinding = Blinding::of(data).or(self.blinding);
    }
}

impl Running {
    /// A flashbang went off at `origin`, for the plugins that show it.
    pub(super) fn flash_shown(&mut self, origin: [f32; 3]) {
        if self.plugins.takes(cs_plugin::Takeover::GrenadeExplosions) || self.plugins.takes(cs_plugin::Takeover::ScreenFlash) {
            let detonation = self.detonation(cs_plugin::Grenade::Flashbang, origin);
            self.happened.detonations.push(detonation);
        }
    }

    /// The messages of a frame are in: a blinding whose flashbang none of them let be heard goes
    /// off for the plugins, where the server's light for it was, else where one flew last, about
    /// as far off as the blinding tells; and with neither known heard alone, that far before or
    /// behind the player.
    pub(super) fn unheard_flash(&mut self) {
        let now = self.clock.realtime;
        let Some(blinding) = self.flashes.blinding.take() else { return };
        if self.flashes.heard.is_some_and(|at| now - at < HEARD) {
            return;
        }
        // (Not again for a blinding the server sends in two.)
        self.flashes.heard = Some(now);
        let (eye, angles) = self.engine.view;
        let lit = blinding.nearest(eye, self.flashes.lights.iter().filter(|(_, at)| now - at < HEARD).map(|&(p, _)| p));
        let place = lit.or_else(|| {
            let (level, entities, time) = (self.client.level(), self.client.entities(), self.client.time() as f32);
            let flew = (1..entities.num_entities())
                .filter_map(|i| entities.get(i))
                .filter(|e| time - e.curstate.msg_time() < SEEN && level.model_name(e.curstate.modelindex()).is_some_and(|m| m.eq_ignore_ascii_case(MODEL)))
                .map(|e| e.curstate.origin());
            blinding.nearest(eye, flew).filter(|&(_, off)| off < NEAR)
        });
        log::debug!("a flashbang not heard: {blinding:?} from {eye:?}: {place:?}");
        let at = if let Some((place, _)) = place {
            self.flash_shown(place);
            place
        } else {
            let (forward, ..) = gs_pmove::math::angle_vectors(angles);
            let along = if blinding.before { blinding.distance } else { -blinding.distance };
            std::array::from_fn(|k| eye[k] + forward[k] * along)
        };
        if let Some(audio) = &mut self.audio {
            let (sample, volume, attenuation) = SOUND;
            audio.plugin_sound(sample, at, volume, attenuation);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The message of a fade of `seconds`, held for half a second.
    fn fade(seconds: f32, color: [u8; 3], alpha: u8) -> Vec<u8> {
        let fixed = |s: f32| ((s * 4096.0) as u16).to_le_bytes();
        [&fixed(seconds)[..], &fixed(0.5), &[0, 0], &color, &[alpha]].concat()
    }

    #[test]
    fn a_blinding_tells_how_far_off_the_flashbang_was() {
        // `RadiusFlash` 600 units off: 4 − 600 · 4 / 1500 = 2.4 of its damage are left.
        let before = Blinding::of(&fade(2.4 * 3.0, [255; 3], 255));
        assert!(before.is_some_and(|b| b.before && (b.distance - 600.0).abs() < 1.0), "{before:?}");
        let behind = Blinding::of(&fade(2.4 * 1.75, [255; 3], 200));
        assert!(behind.is_some_and(|b| !b.before && (b.distance - 600.0).abs() < 1.0), "{behind:?}");
        // A server's other fades: a hit's blue one, a white glow, the one that ends a blinding.
        assert_eq!(Blinding::of(&fade(0.25, [0, 0, 255], 65)), None);
        assert_eq!(Blinding::of(&fade(1.0, [255; 3], 60)), None);
        assert_eq!(Blinding::of(&fade(0.0, [255; 3], 255)), None);
        assert_eq!(Blinding::of(&[0; 4]), None);
    }

    #[test]
    fn of_the_places_known_the_blindings_distance_picks_its_own() {
        let b = Blinding { distance: 990.0, before: true };
        let eye = [1443.0, 1232.0, 36.0];
        // The player's own flashbang just thrown, and the light of the one that went off.
        let places = [[1304.0, 1148.0, 86.0], [837.0, 534.0, 415.0]];
        assert!(b.nearest(eye, places.into_iter()).is_some_and(|(p, off)| p == places[1] && off < 30.0));
        assert_eq!(b.nearest(eye, std::iter::empty()), None);
    }
}
