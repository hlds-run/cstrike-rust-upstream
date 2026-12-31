//! What the server's weapons take off a player they hit: each gun's `FireBullets3` arguments
//! (cs.so's `<Weapon>Fire`), `CBasePlayer::TraceAttack`'s share of each hit group and
//! `CBasePlayer::TakeDamage`'s armour, for telling what a hit did where the server does not.

use gs_pmove::math::{Vec3, add, scale};

/// A gun's bullet (`FireBullets3`'s arguments).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bullet {
    /// Its damage at the muzzle, and the share of it that 500 units leave.
    damage: i32,
    range: f64,
    /// `TakeDamage`'s factor of the gun: what armour lets through, over a blast's half.
    pub armour: f32,
    /// How many walls it goes through, and how far on from the face of each.
    walls: u8,
    depth: f32,
}

/// A shotgun's shell (`FireBullets`' arguments).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shell {
    pellets: i32,
    spread: f32,
    reach: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Attack {
    Bullet(Bullet),
    Shell(Shell),
}

/// Where a hit struck, as far as the sound of the player's pain tells it (`CBasePlayer::Pain`):
/// the bare head, the helmet, the armour (the chest, the stomach, the arms), or neither (the
/// legs, or a body without armour).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Struck {
    Head,
    Helmet,
    Armour,
    Flesh,
}

/// `CKnife::Swing`'s and `CKnife::Stab`'s damage, and the knife's factor of `TakeDamage`.
pub const SLASH: i32 = 15;
pub const STAB: i32 = 65;
pub const KNIFE_ARMOUR: f32 = 1.7;

/// `TraceAttack`'s shares of the head, the stomach and the legs (the chest and arms take all).
const HEAD: f32 = 4.0;
const STOMACH: f32 = 1.25;
const LEGS: f32 = 0.75;
/// What armour lets through before the weapon's factor.
const THROUGH_ARMOUR: f32 = 0.5;
/// A buckshot pellet's damage at the muzzle.
const PELLET: f32 = 20.0;
/// Half a body's width [INFERENCE: about its hit boxes' mean].
const BODY: f32 = 9.0;
/// A wall this near before a player is the corner they stand at, not one in the way
/// [INFERENCE].
const CORNER: f32 = 32.0;

impl Attack {
    /// That of the gun named as its view model is ([`crate::events::ClientEvents::shot_of`]).
    pub fn of(gun: &str, silenced: bool) -> Option<Self> {
        let bullet = |damage, range, armour, walls, depth| Attack::Bullet(Bullet { damage, range, armour, walls, depth });
        Some(match gun {
            "glock18" => bullet(25, 0.75, 1.05, 0, 0.0),
            "usp" => bullet(if silenced { 30 } else { 34 }, 0.79, 1.0, 0, 0.0),
            "p228" => bullet(32, 0.8, 1.25, 0, 0.0),
            "deagle" => bullet(54, 0.81, 1.5, 1, 30.0),
            "elite" => bullet(36, 0.75, 1.05, 0, 0.0),
            "fiveseven" => bullet(20, 0.885, 1.5, 0, 0.0),
            "mac10" => bullet(29, 0.82, 0.95, 0, 0.0),
            "tmp" => bullet(20, 0.85, 1.0, 0, 0.0),
            "mp5" => bullet(26, 0.84, 1.0, 0, 0.0),
            "ump45" => bullet(30, 0.82, 1.0, 0, 0.0),
            "p90" => bullet(21, 0.885, 1.5, 0, 0.0),
            "galil" => bullet(30, 0.98, 1.55, 1, 35.0),
            "famas" => bullet(30, 0.96, 1.4, 1, 35.0),
            "ak47" => bullet(36, 0.98, 1.55, 1, 39.0),
            "m4a1" if silenced => bullet(33, 0.95, 1.4, 1, 35.0),
            "m4a1" => bullet(32, 0.97, 1.4, 1, 35.0),
            "sg552" => bullet(33, 0.955, 1.4, 1, 35.0),
            "aug" => bullet(32, 0.96, 1.4, 1, 35.0),
            "scout" => bullet(75, 0.98, 1.7, 2, 39.0),
            "awp" => bullet(115, 0.99, 1.95, 2, 45.0),
            "g3sg1" => bullet(80, 0.98, 1.65, 2, 39.0),
            "sg550" => bullet(70, 0.98, 1.45, 1, 35.0),
            "m249" => bullet(32, 0.97, 1.5, 1, 35.0),
            "m3" => Attack::Shell(Shell { pellets: 9, spread: 0.0675, reach: 3000.0 }),
            "xm1014" => Attack::Shell(Shell { pellets: 6, spread: 0.0725, reach: 3048.0 }),
            _ => return None,
        })
    }
}

/// What a wall of texture type `texture` leaves of a bullet's damage, and of how far on it goes.
fn wall_share(texture: u8) -> (f64, f32) {
    match texture {
        b'C' => (0.5, 0.25),
        b'G' => (0.4, 0.5),
        b'M' => (0.2, 0.15),
        b'P' => (0.45, 0.4),
        b'T' => (0.3, 0.65),
        b'V' => (0.45, 0.5),
        b'W' => (0.6, 1.0),
        _ => (0.5, 1.0),
    }
}

impl Bullet {
    /// The damage left of `damage` after `units` more.
    fn flown(&self, damage: i32, units: f32) -> i32 {
        (f64::from(damage) * self.range.powf(f64::from(units.max(0.0)) / 500.0)) as i32
    }

    /// Its damage at a player `to` units from `src` along `dir`: what the way leaves of it and
    /// the walls on it (`wall` traces from one point to another: how far the first one is, and
    /// its texture type).
    pub fn reaching(&self, src: Vec3, dir: Vec3, to: f32, wall: &dyn Fn(Vec3, Vec3) -> Option<(f32, u8)>) -> i32 {
        let (mut damage, mut from, mut depth) = (self.damage, 0.0, self.depth);
        for _ in 0..self.walls {
            let Some((met, texture)) = wall(add(src, scale(dir, from)), add(src, scale(dir, to))).filter(|(met, _)| from + met < to - CORNER) else { break };
            let (left, further) = wall_share(texture);
            damage = (f64::from(self.flown(damage, met)) * left) as i32;
            depth = (depth * further).trunc();
            from += met + depth;
        }
        self.flown(damage, to - from)
    }
}

impl Shell {
    /// The damage of its pellets that hit, on average, a player `distance` away and `tall`
    /// units from their middle up and down, its aim passing `aside` of them and `over` their
    /// middle: of one at least (the server's pellets fly its own way).
    pub fn on_player(&self, distance: f32, aside: f32, over: f32, tall: f32) -> i32 {
        let wide = self.spread * distance;
        // Each way, the sum of two randoms from −0.5 to 0.5, both within the unit circle.
        let (mut on, mut all) = (0.0, 0.0);
        for (x, y) in (-7..=7).flat_map(|x| (-7..=7).map(move |y| (x as f32 / 8.0, y as f32 / 8.0))).filter(|(x, y)| x * x + y * y <= 1.0) {
            let share = (1.0 - x.abs()) * (1.0 - y.abs());
            all += share;
            if (aside + x * wide).abs() <= BODY && (over + y * wide).abs() <= tall {
                on += share;
            }
        }
        let hit = (self.pellets as f32 * on / all).round().max(1.0) as i32;
        hit * ((1.0 - distance / self.reach) * PELLET) as i32
    }
}

impl Struck {
    /// By the pain's sound (its path under `sound/`), when `name` is one.
    pub fn of_sound(name: &str) -> Option<Self> {
        let is = |start: &str| name.get(..start.len()).is_some_and(|n| n.eq_ignore_ascii_case(start));
        if is("player/bhit_kevlar") {
            Some(Struck::Armour)
        } else if is("player/bhit_helmet") {
            Some(Struck::Helmet)
        } else if is("player/bhit_flesh") {
            Some(Struck::Flesh)
        } else if is("player/headshot") {
            Some(Struck::Head)
        } else {
            None
        }
    }
}

/// `UTIL_BloodDrips`' scale of a hit's blood in multiplayer.
fn blood_scale(damage: f32) -> u8 {
    (damage as i32 * 2 / 10).clamp(3, 16) as u8
}

/// The health a hit of `damage` takes, `armour` the weapon's factor: one on the armour as if on
/// the chest or the arms (the stomach's share is a quarter more, which nothing tells); one on
/// neither by the scale of its blood (`TE_BLOODSPRITE`'s), where there is any: the part of the
/// body it is of, else, of none (a wall that was not in the way after all), what it tells alone.
pub fn taken(damage: i32, armour: f32, struck: Struck, blood: Option<u8>) -> i32 {
    let hit = |share: f32| damage as f32 * share;
    let health = match (struck, blood) {
        (Struck::Head, _) => hit(HEAD),
        (Struck::Helmet, _) => hit(HEAD * THROUGH_ARMOUR * armour),
        (Struck::Armour, _) => hit(THROUGH_ARMOUR * armour),
        (Struck::Flesh, None) => hit(1.0),
        (Struck::Flesh, Some(scale)) => [1.0, LEGS, STOMACH].map(hit).into_iter().find(|&h| blood_scale(h) == scale).unwrap_or(f32::from(scale) * 5.0 + 2.0),
    };
    health as i32
}

/// The health an HE grenade's blast takes `distance` away (`RadiusDamage`: 100 at the grenade,
/// none 350 units off, walls or not).
pub fn blast(distance: f32, armoured: bool) -> i32 {
    ((100.0 - distance / 3.5).max(0.0) * if armoured { THROUGH_ARMOUR } else { 1.0 }) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(gun: &str, silenced: bool, distance: f32) -> (i32, f32) {
        match Attack::of(gun, silenced) {
            Some(Attack::Bullet(b)) => (b.reaching([0.0; 3], [1.0, 0.0, 0.0], distance, &|_, _| None), b.armour),
            other => panic!("{gun}: {other:?}"),
        }
    }

    #[test]
    fn hits_take_what_a_server_took() {
        // A recorded match: the `Damage` a player was sent, how far off its attacker was, the
        // pain it made and the blood it drew.
        for (gun, silenced, distance, struck, blood, took) in [
            ("ak47", false, 232.0, Struck::Armour, None, 27),
            ("ak47", false, 1380.0, Struck::Armour, None, 26),
            ("ak47", false, 246.0, Struck::Helmet, None, 108),
            ("ak47", false, 509.0, Struck::Head, Some(16), 140),
            ("ak47", false, 218.0, Struck::Flesh, Some(7), 35),
            ("ak47", false, 1210.0, Struck::Flesh, Some(5), 25),
            ("m4a1", false, 322.0, Struck::Armour, None, 21),
            ("m4a1", false, 512.0, Struck::Flesh, Some(4), 23),
            ("m4a1", true, 1304.0, Struck::Armour, None, 19),
            ("m4a1", true, 1304.0, Struck::Helmet, None, 78),
            ("deagle", false, 526.0, Struck::Armour, None, 32),
            ("glock18", false, 288.0, Struck::Armour, None, 11),
            ("glock18", false, 302.0, Struck::Helmet, None, 44),
        ] {
            let (damage, armour) = at(gun, silenced, distance);
            assert_eq!(taken(damage, armour, struck, blood), took, "{gun} {struck:?} at {distance}");
        }
        for (distance, took) in [(135.3, 30), (167.5, 26), (181.2, 24), (302.9, 6), (322.3, 3), (337.5, 1)] {
            assert_eq!(blast(distance, true), took, "a blast {distance} away");
        }
        assert_eq!(blast(400.0, false), 0);
    }

    #[test]
    fn blood_tells_the_legs_from_the_body_without_armour() {
        let (damage, armour) = at("deagle", false, 128.0);
        assert_eq!(taken(damage, armour, Struck::Flesh, Some(10)), 51);
        assert_eq!(taken(damage, armour, Struck::Flesh, Some(7)), 38);
        assert_eq!(taken(damage, armour, Struck::Flesh, Some(12)), 63);
        assert_eq!(taken(damage, armour, Struck::Flesh, Some(5)), 27, "none of them: 25 to 29");
        assert_eq!(taken(damage, armour, Struck::Head, None), 204);
    }

    #[test]
    fn walls_in_the_way_take_their_share_but_no_corner_does() {
        let Some(Attack::Bullet(ak)) = Attack::of("ak47", false) else { panic!("no bullet") };
        let wall = |x: f32, texture: u8| move |from: Vec3, to: Vec3| (from[0] < x && to[0] > x).then(|| (x - from[0], texture));
        let shot = |wall: &dyn Fn(Vec3, Vec3) -> Option<(f32, u8)>| ak.reaching([0.0; 3], [1.0, 0.0, 0.0], 500.0, wall);
        assert_eq!(shot(&|_, _| None), 35);
        assert_eq!(shot(&wall(200.0, b'C')), 16, "half through concrete");
        assert_eq!(shot(&wall(200.0, b'M')), 6, "a fifth through metal");
        assert_eq!(shot(&wall(480.0, b'C')), 35, "the corner they stand at");
        // One more wall than the bullet goes through takes nothing more.
        let two = |from: Vec3, to: Vec3| wall(100.0, b'W')(from, to).or_else(|| wall(300.0, b'W')(from, to));
        assert_eq!(shot(&two), 20);
    }

    #[test]
    fn a_shell_spreads_over_the_distance() {
        let Some(Attack::Shell(m3)) = Attack::of("m3", false) else { panic!("no shell") };
        assert_eq!(m3.on_player(60.0, 0.0, 10.0, 36.0), 9 * 19, "all of it in the face");
        let far = m3.on_player(800.0, 0.0, 0.0, 36.0);
        assert!((14..=4 * 14).contains(&far), "a few pellets: {far}");
        assert_eq!(m3.on_player(1500.0, 200.0, 0.0, 36.0), 10, "one at least: the server said it hit");
    }
}
