//! The blood of hits for a plugin that shows it its own way ([`cs_plugin::Takeover::Blood`]):
//! the server's `TE_BLOODSPRITE` (`UTIL_BloodDrips` from `CBasePlayer::TraceAttack`'s
//! `SpawnBlood`, at the trace's end on the player hit) tells where and about how hard, its
//! `TE_BLOODSTREAM` (`BloodSplat`, only for the head) that it was the head; neither says where
//! the shot came from. The client fires every bullet itself (`EV_HLDM_FireBullets`, the
//! server's spread in the event), so the shot is the bullet of late whose line passes through
//! the hit. The server's message comes as its shot's event does, or, for the local player's
//! own predicted shots, a round trip after: a hit waits a little for its shot.

use gs_protocol::messages::TempEntity;

use super::Running;

/// `BloodSplat`'s stream colour: the head's.
const HEAD_STREAM: u8 = 223;
/// How long a bullet fired is kept to be matched (the local player's own come a round trip
/// before their blood), and how long a hit waits for its bullet.
const SHOT_KEPT: f64 = 1.0;
const HIT_WAITS: f64 = 0.25;
/// How long ago a hit was at the most whose blood still flies.
const BLOOD_LIFE: f64 = 1.0;
/// How far off a bullet's line a hit may be: the server's trace end, sent as coordinates of
/// an eighth of a unit [INFERENCE: a margin for the coordinates' rounding and the shooter's
/// origin as the event carries it].
const ON_LINE: f32 = 4.0;
/// A player's box about their origin (`VEC_HULL_MIN`/`MAX`, and ducked `VEC_DUCK_HULL_*`).
const HULL: [f32; 2] = [16.0, 36.0];
const DUCKED: f32 = 18.0;
/// How far outside its box a hit is still that player's (the server places the player as the
/// shooter saw them, the client as it last heard) [INFERENCE].
const BOX_SLACK: f32 = 16.0;

/// A hit heard and not yet handed on.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Hit {
    origin: [f32; 3],
    scale: u8,
    headshot: bool,
    heard: f64,
}

/// A bullet fired: from where to where, and when (`realtime`).
#[derive(Debug, Clone, Copy)]
struct Shot {
    src: [f32; 3],
    end: [f32; 3],
    fired: f64,
}

/// The hits of late, each until the bullet it is of is known.
#[derive(Debug, Default)]
pub(super) struct Wounds {
    /// The bullets fired of late, and the hits waiting for theirs.
    shots: Vec<Shot>,
    hits: Vec<Hit>,
    /// The head's stream heard last: where, when.
    head_stream: Option<([f32; 3], f64)>,
}

impl Wounds {
    /// A `TE_BLOODSTREAM` came: the head's tells of the hit that comes with it.
    fn stream(&mut self, origin: [f32; 3], color: u8, now: f64) {
        if color == HEAD_STREAM {
            self.head_stream = Some((origin, now));
        }
    }

    /// A `TE_BLOODSPRITE` came: a hit at `origin`.
    fn hit(&mut self, origin: [f32; 3], scale: u8, now: f64) {
        let headshot = self.head_stream.take().is_some_and(|(at, heard)| at == origin && now - heard < HIT_WAITS);
        self.hits.push(Hit { origin, scale, headshot, heard: now });
    }

    /// The bullets `fired` this frame kept, and the hits that found theirs, or waited long
    /// enough, let go: each with where its bullet came from.
    fn matched(&mut self, fired: &[([f32; 3], [f32; 3])], now: f64) -> Vec<(Hit, Option<[f32; 3]>)> {
        self.shots.retain(|s| now - s.fired < SHOT_KEPT);
        self.shots.extend(fired.iter().map(|&(src, end)| Shot { src, end, fired: now }));
        let mut matched = Vec::new();
        self.hits.retain(|hit| {
            if now - hit.heard >= BLOOD_LIFE {
                return false;
            }
            let from = shot_through(hit.origin, &self.shots);
            let waits = from.is_none() && now - hit.heard < HIT_WAITS;
            if !waits {
                matched.push((*hit, from));
            }
            waits
        });
        matched
    }
}

impl Running {
    /// `te` as the engine still shows it where a plugin shows the blood: its blood sprites
    /// and streams not at all (the hits noted), nor its blood decals while the plugin places
    /// the world's.
    pub(super) fn blood(&mut self, te: TempEntity) -> Option<TempEntity> {
        use TempEntity as T;
        if !self.plugins.takes(cs_plugin::Takeover::Blood) {
            return Some(te);
        }
        match te {
            T::BloodSprite { origin, scale, .. } => {
                self.wounds.hit(origin, scale, self.clock.realtime);
                None
            }
            T::BloodStream { origin, color, .. } => {
                self.wounds.stream(origin, color, self.clock.realtime);
                None
            }
            T::Blood { .. } => None,
            T::Decal { texture, .. } | T::WorldDecal { texture, .. } if self.plugins.takes(cs_plugin::Takeover::ImpactDecals) && self.is_blood_decal(texture) => None,
            other => Some(other),
        }
    }

    /// Decal `texture` is one of blood (`{blood…`, `{bigblood…`, `{yblood…`).
    fn is_blood_decal(&self, texture: u16) -> bool {
        self.client.level().decals.get(usize::from(texture)).and_then(Option::as_deref).is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            name.starts_with('{') && name.contains("blood")
        })
    }

    /// The hits that found their shot among the bullets fired this frame and before it (or
    /// waited long enough) handed on as [`cs_plugin::Bleed`]s; `viewed` is the player the view
    /// looks out of (0: none).
    pub(super) fn bleeds(&mut self, bullets: &[([f32; 3], [f32; 3])], viewed: usize) {
        for (hit, from) in self.wounds.matched(bullets, self.clock.realtime) {
            let player = self.player_hit(hit.origin);
            self.happened.bleeds.push(cs_plugin::Bleed {
                origin: hit.origin,
                from,
                feet: player.map(|(_, feet)| feet),
                viewed: player.is_some_and(|(i, _)| i == viewed),
                scale: hit.scale,
                headshot: hit.headshot,
            });
        }
    }

    /// The player whose box holds `at` (the nearest such), with their feet.
    fn player_hit(&self, at: [f32; 3]) -> Option<(usize, [f32; 3])> {
        let clients = usize::from(self.client.protocol().maxclients);
        (1..=clients)
            .filter_map(|i| self.client.entities().get(i).filter(|e| e.curstate.modelindex() != 0).map(|e| (i, e)))
            .filter_map(|(i, e)| {
                let half = if e.curstate.usehull() == 1 { DUCKED } else { HULL[1] };
                let o = e.origin;
                let (dx, dy, dz) = ((at[0] - o[0]).abs(), (at[1] - o[1]).abs(), (at[2] - o[2]).abs());
                (dx <= HULL[0] + BOX_SLACK && dy <= HULL[0] + BOX_SLACK && dz <= half + BOX_SLACK).then(|| (dx * dx + dy * dy, (i, [o[0], o[1], o[2] - half])))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, hit)| hit)
    }
}

/// The start of the bullet, of `shots`, whose line passes nearest `at` (within [`ON_LINE`],
/// between its ends).
fn shot_through(at: [f32; 3], shots: &[Shot]) -> Option<[f32; 3]> {
    shots
        .iter()
        .filter_map(|s| {
            let d = [0, 1, 2].map(|k| s.end[k] - s.src[k]);
            let len2 = d.iter().map(|c| c * c).sum::<f32>();
            if len2 <= 0.0 {
                return None;
            }
            let t = (0..3).map(|k| (at[k] - s.src[k]) * d[k]).sum::<f32>() / len2;
            if !(0.0..=1.0).contains(&t) {
                return None;
            }
            let off = (0..3).map(|k| (at[k] - (s.src[k] + d[k] * t)).powi(2)).sum::<f32>().sqrt();
            (off <= ON_LINE).then_some((off, s.src))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, src)| src)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hit_is_the_bullet_s_whose_line_passes_through_it() {
        let shot = |src: [f32; 3], end: [f32; 3]| Shot { src, end, fired: 0.0 };
        let shots = [shot([0.0, 0.0, 64.0], [8192.0, 0.0, 64.0]), shot([0.0, 500.0, 64.0], [8192.0, 500.0, 64.0])];
        // On the second's line, a little off it: the second's.
        assert_eq!(shot_through([1000.0, 501.5, 63.0], &shots), Some([0.0, 500.0, 64.0]));
        // Off every line, or behind a shooter: none.
        assert_eq!(shot_through([1000.0, 250.0, 64.0], &shots), None);
        assert_eq!(shot_through([-100.0, 0.0, 64.0], &shots), None);
    }

    const LINE: ([f32; 3], [f32; 3]) = ([0.0, 0.0, 64.0], [8192.0, 0.0, 64.0]);
    const ON_IT: [f32; 3] = [500.0, 0.0, 64.0];

    #[test]
    fn a_hit_waits_for_its_shot_and_is_handed_on_once() {
        let from = |matched: Vec<(Hit, Option<[f32; 3]>)>| matched.into_iter().map(|(_, from)| from).collect::<Vec<_>>();
        // Another player's: the shot came with it.
        let mut wounds = Wounds::default();
        wounds.hit(ON_IT, 5, 10.0);
        assert_eq!(from(wounds.matched(&[LINE], 10.0)), [Some(LINE.0)]);
        assert_eq!(from(wounds.matched(&[], 10.01)), []);
        // One's own: the shot flew a round trip before.
        wounds.hit(ON_IT, 5, 10.2);
        assert_eq!(from(wounds.matched(&[], 10.2)), [Some(LINE.0)]);
        // A shot of over a second ago is no more; then the hit waits, and goes on without.
        wounds.hit(ON_IT, 5, 11.5);
        assert_eq!(from(wounds.matched(&[], 11.5)), []);
        assert_eq!(from(wounds.matched(&[], 11.7)), []);
        assert_eq!(from(wounds.matched(&[], 11.8)), [None]);
        // The shot that comes while it waits is its.
        wounds.hit(ON_IT, 5, 20.0);
        assert_eq!(from(wounds.matched(&[], 20.0)), []);
        assert_eq!(from(wounds.matched(&[LINE], 20.1)), [Some(LINE.0)]);
        // One no frame looked at for as long as its blood flies is let go of.
        wounds.hit(ON_IT, 5, 30.0);
        assert_eq!(from(wounds.matched(&[LINE], 31.0)), []);
    }

    #[test]
    fn a_headshot_is_the_hit_where_the_heads_stream_just_was() {
        let headshots = |wounds: &mut Wounds, now: f64| wounds.matched(&[LINE], now).iter().map(|(hit, _)| hit.headshot).collect::<Vec<_>>();
        let mut wounds = Wounds::default();
        wounds.stream(ON_IT, HEAD_STREAM, 1.0);
        wounds.hit(ON_IT, 5, 1.0);
        wounds.hit(ON_IT, 5, 1.0);
        assert_eq!(headshots(&mut wounds, 1.0), [true, false], "one stream tells of one hit");
        // Elsewhere, another colour's, or one of long before.
        wounds.stream([600.0, 0.0, 64.0], HEAD_STREAM, 2.0);
        wounds.hit(ON_IT, 5, 2.0);
        wounds.stream(ON_IT, 70, 2.0);
        wounds.hit(ON_IT, 5, 2.0);
        wounds.stream(ON_IT, HEAD_STREAM, 2.0);
        wounds.hit(ON_IT, 5, 2.5);
        assert_eq!(headshots(&mut wounds, 2.5), [false; 3]);
    }
}
