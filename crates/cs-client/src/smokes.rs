//! The smoke grenades' smokes standing in the world, for a host that draws them its own way. The
//! original keeps no such list: a detonation it hears spawns its gas cloud (`CreateSmokePop`,
//! docs/re/client-sim.md §6.6), and that is all it knows. What the server sends tells more:
//!
//! - the detonation (`EV_CreateSmoke` with `iparam2` 1), unreliable and sent only to those near
//!   it: a packet lost, a player who comes later, and it is never heard;
//! - the puffs the grenade goes on making (`iparam2` 4, `CGrenade::SG_Smoke`): one a second for
//!   21 seconds, from wherever it rolled to (hundreds of units off), the place it went off in
//!   their angles (`m_vSmokeDetonate`): each says a smoke stands there;
//! - a server's own cloud in place of the original's: `TE_FIREFIELD`s of gas puffs where the
//!   grenade went off, the detonation's event sent off the map (servers in play do so).
//!
//! They live by a clock of their own ([`Smokes::run`]): `cl.time` steps back.

use gs_pmove::math::Vec3;

/// How long the original's cloud stands: its inner puffs are whole for 25 of their 30 seconds,
/// then gone within about one more (a frame takes 1% of their age off their brightness of 190:
/// 76 frames), dead at the end of the 30 whatever the frames.
const WHOLE: f64 = 25.0;
const GOING: f64 = 1.0;
const DEAD: f64 = 5.0;
/// The grenade's last puff, this long after it went off.
const LAST_PUFF: f64 = 21.0;
/// The age a smoke first known by a puff begins at: grown.
const GROWN: f64 = 6.0;
/// A server's clouds and the detonation's event within this many seconds at one place are one
/// smoke.
const TOGETHER: f64 = 0.5;
/// How far from the game's clock the smokes' own may be before it follows it, and how much of
/// its pace it gives up to be caught up with.
const SLACK: f64 = 0.5;
const SLOWED: f64 = 0.5;
/// The game's clock this far before a smoke's beginning: what is played started over (more than
/// the server's clock ever takes it back past a message it just sent).
const BEFORE: f64 = 1.0;
/// How long after a reset a puff of a smoke it cleared may still come (the reset is read before
/// the events sent with it).
const STRAY: f64 = 1.0;
/// The least radius of a fire field that is a grenade's cloud (the trail a server gives a
/// grenade in flight has 2).
const CLOUD_RADIUS: i16 = 64;

/// A smoke grenade's smoke standing in the world.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Smoke {
    /// Its own: no other smoke of the session has it.
    pub id: u32,
    /// Where the grenade went off.
    pub origin: Vec3,
    /// The seconds since then; it never goes back.
    pub age: f32,
    /// How much of it is left: 1 as long as the original's cloud is whole, then down to 0 as
    /// that goes; 0 while the last of its puffs may live.
    pub left: f32,
}

/// Two places the server told of one detonation: a temporary entity's are in eighths of a unit,
/// an event's finer, and a server may lift its own cloud off the ground (50 units seen).
pub fn same_place(a: Vec3, b: Vec3) -> bool {
    (0..2).all(|k| (a[k] - b[k]).abs() < 0.5) && (a[2] - b[2]).abs() < 64.0
}

/// A `TE_FIREFIELD` of `sprite`s over `radius` is a server's own cloud for a smoke grenade: gas
/// puffs (`gas_puff_01.spr` is the original's cloud's, the servers' are named after it) or smoke.
pub fn is_cloud(sprite: &str, radius: i16) -> bool {
    let name = sprite.rsplit(['/', '\\']).next().unwrap_or(sprite).to_ascii_lowercase();
    radius >= CLOUD_RADIUS && (name.starts_with("gas_puff") || name.contains("smoke"))
}

#[derive(Debug, Clone, Copy)]
struct Standing {
    id: u32,
    origin: Vec3,
    /// By the smokes' clock: when it began, when it begins to go, and when it leaves the list.
    began: f64,
    goes: f64,
    dead: f64,
    /// `cl.time` as it was first heard of.
    heard: f64,
    /// A server's cloud alone, no detonation heard with it.
    field: bool,
}

impl Standing {
    /// It stands whole until `goes` at least.
    fn last(&mut self, goes: f64) {
        self.goes = self.goes.max(goes);
        self.dead = self.dead.max(goes + DEAD);
    }
}

/// The smokes standing.
#[derive(Debug, Clone, Default)]
pub struct Smokes {
    standing: Vec<Standing>,
    /// The smokes' clock, `cl.time` and `realtime` as last run.
    now: f64,
    time: f64,
    realtime: f64,
    /// The smokes there have been.
    count: u32,
    /// Where those stood that were last cleared, and when (`realtime`).
    cleared: (Vec<Vec3>, f64),
}

impl Smokes {
    /// A host frame, drawn or not, before its messages are read: the smokes' clock goes on by the frame's real time (not while the game is
    /// `paused`) and follows `cl.time` (`time`) only where they part: at once when that is ahead
    /// (a demo played faster), by slowing down when it is behind (a server that hung); it never
    /// goes back. Those gone by it leave, and those `time` is well before (a demo started over).
    pub fn run(&mut self, time: f64, realtime: f64, paused: bool) {
        let step = if paused { 0.0 } else { (realtime - self.realtime).max(0.0) };
        (self.time, self.realtime) = (time, realtime);
        if self.standing.is_empty() {
            self.now = time;
            return;
        }
        let ahead = time - (self.now + step);
        self.now += if ahead > SLACK {
            step + ahead
        } else if ahead < -SLACK {
            step * SLOWED
        } else {
            step
        };
        let now = self.now;
        self.standing.retain(|s| now < s.dead && time > s.heard - BEFORE);
    }

    /// A grenade went off at `origin` (`EV_CreateSmoke`, `iparam2` 1): a smoke of its own, also
    /// beside another (one with a server's cloud there just now).
    pub fn went_off(&mut self, origin: Vec3) {
        let goes = self.now + WHOLE;
        let now = self.now;
        match self.standing.iter_mut().find(|s| s.field && now - s.began < TOGETHER && same_place(s.origin, origin)) {
            Some(s) => {
                s.field = false;
                s.last(goes);
            }
            None => self.begin(origin, now, goes, false),
        }
    }

    /// The grenade that went off at `origin` made a puff (`iparam2` 4): its smoke stands as long
    /// yet as the original's would after its last puff; one not heard of begins grown. A
    /// server's cloud stands as long as the server says, and its grenade's puffs begin no other
    /// after it.
    pub fn puffed(&mut self, origin: Vec3) {
        if self.realtime - self.cleared.1 < STRAY && self.cleared.0.iter().any(|&c| same_place(c, origin)) {
            return;
        }
        self.stands(origin, self.now - GROWN, WHOLE - LAST_PUFF, false);
    }

    /// A server's cloud ([`is_cloud`]) at `origin` for `seconds`: the smoke there stands as long.
    pub fn field(&mut self, origin: Vec3, seconds: f32) {
        self.stands(origin, self.now, f64::from(seconds), true);
    }

    /// The smokes at `origin` stand `more` seconds yet at least; with none there, one that
    /// `began` then.
    fn stands(&mut self, origin: Vec3, began: f64, more: f64, field: bool) {
        let goes = self.now + more;
        let mut known = false;
        for s in self.standing.iter_mut().filter(|s| same_place(s.origin, origin)) {
            if field || !s.field {
                s.last(goes);
            } else {
                s.dead = s.dead.max(self.now + DEAD);
            }
            known = true;
        }
        if !known {
            self.begin(origin, began, goes, field);
        }
    }

    fn begin(&mut self, origin: Vec3, began: f64, goes: f64, field: bool) {
        self.count = self.count.wrapping_add(1);
        self.standing.push(Standing { id: self.count, origin, began, goes, dead: goes + DEAD, heard: self.time, field });
    }

    /// All gone: a new round (`EV_RemoveAllDecals`, as the original's clouds), a new level.
    pub fn clear(&mut self) {
        if !self.standing.is_empty() {
            self.cleared = (self.standing.drain(..).map(|s| s.origin).collect(), self.realtime);
        }
    }

    /// Those standing now, the first begun first.
    pub fn standing(&self) -> Vec<Smoke> {
        let left = |s: &Standing| (1.0 - (self.now - s.goes) / GOING).clamp(0.0, 1.0) as f32;
        self.standing.iter().map(|s| Smoke { id: s.id, origin: s.origin, age: (self.now - s.began) as f32, left: left(s) }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Vec3 = [100.0, 200.0, 32.0];
    const FRAME: f64 = 0.01;

    /// The smokes and the two clocks they are run by.
    struct Game {
        smokes: Smokes,
        time: f64,
        realtime: f64,
    }

    impl Game {
        fn new() -> Game {
            let mut game = Game { smokes: Smokes::default(), time: 50.0, realtime: 1000.0 };
            game.run(FRAME);
            game
        }

        /// Frames for `seconds`.
        fn run(&mut self, seconds: f64) {
            for _ in 0..(seconds / FRAME).round() as usize {
                self.time += FRAME;
                self.realtime += FRAME;
                self.smokes.run(self.time, self.realtime, false);
            }
        }

        fn ages(&self) -> Vec<f32> {
            self.smokes.standing().iter().map(|s| (s.age * 10.0).round() / 10.0).collect()
        }
    }

    #[test]
    fn the_clock_pulled_back_neither_ends_a_smoke_nor_turns_its_age_round() {
        // Right as it went off, before its birth by the game's clock.
        let mut game = Game::new();
        game.smokes.went_off(A);
        game.time -= 0.3;
        game.run(0.1);
        assert_eq!(game.ages(), [0.1]);
        // In its middle, again and again.
        for _ in 0..40 {
            let before = game.smokes.standing()[0].age;
            game.time -= 0.2;
            game.run(FRAME);
            assert!(game.smokes.standing()[0].age > before);
            game.time += 0.2;
            game.run(0.25);
        }
        assert_eq!(game.ages(), [10.5]);
    }

    #[test]
    fn a_smoke_is_whole_as_long_as_the_original_s_and_goes_with_it() {
        let mut game = Game::new();
        game.smokes.went_off(A);
        game.run(24.9);
        assert_eq!(game.smokes.standing()[0].left, 1.0);
        game.run(0.6);
        assert!((game.smokes.standing()[0].left - 0.5).abs() < 0.05);
        game.run(0.6);
        assert_eq!(game.smokes.standing()[0].left, 0.0);
        game.run(4.0);
        assert!(game.smokes.standing().is_empty());
    }

    #[test]
    fn a_paused_game_holds_the_smokes_and_a_hung_server_s_clock_keeps_them() {
        let mut game = Game::new();
        game.smokes.went_off(A);
        game.run(5.0);
        for _ in 0..1000 {
            game.realtime += FRAME;
            game.smokes.run(game.time, game.realtime, true);
        }
        assert_eq!(game.ages(), [5.0]);
        // The server hung for three seconds the client ran on through: they come back out of
        // the smoke's life by its going slower, not by a step back.
        game.time -= 3.0;
        game.run(4.0);
        assert_eq!(game.ages(), [7.0]);
        game.run(3.0);
        assert_eq!(game.ages(), [9.5], "caught up with, they run by the real time again");
    }

    #[test]
    fn a_demo_played_fast_ages_them_by_its_clock_and_one_started_over_has_none() {
        let mut game = Game::new();
        game.smokes.went_off(A);
        for _ in 0..100 {
            game.time += 0.1;
            game.realtime += FRAME;
            game.smokes.run(game.time, game.realtime, false);
        }
        let age = f64::from(game.smokes.standing()[0].age);
        assert!((9.5..=10.0).contains(&age), "{age}");
        game.time = 20.0;
        game.run(FRAME);
        assert!(game.smokes.standing().is_empty());
    }

    #[test]
    fn a_smoke_never_heard_going_off_stands_as_long_as_its_grenade_puffs() {
        let mut game = Game::new();
        for _ in 0..15 {
            game.smokes.puffed(A);
            game.run(1.0);
        }
        let standing = game.smokes.standing();
        assert_eq!(standing.len(), 1, "one smoke of all its puffs");
        assert_eq!((standing[0].origin, standing[0].left), (A, 1.0));
        assert!(standing[0].age > GROWN as f32);
        // Its last puff heard, it goes when the original's would.
        game.run(2.5);
        assert_eq!(game.smokes.standing()[0].left, 1.0);
        game.run(2.0);
        assert_eq!(game.smokes.standing()[0].left, 0.0);
    }

    #[test]
    fn a_puff_sent_with_the_reset_brings_no_smoke_back() {
        let mut game = Game::new();
        game.smokes.went_off(A);
        game.run(10.0);
        game.smokes.clear();
        game.smokes.puffed(A);
        assert!(game.smokes.standing().is_empty());
        // One gone off there after it is a new one, its puffs its own.
        game.smokes.went_off(A);
        game.smokes.puffed(A);
        assert_eq!(game.ages(), [0.0]);
    }

    #[test]
    fn puffs_neither_lengthen_a_server_s_shorter_cloud_nor_follow_it() {
        let mut game = Game::new();
        game.smokes.field(A, 10.0);
        for _ in 0..21 {
            game.smokes.puffed(A);
            game.run(1.0);
        }
        let standing = game.smokes.standing();
        assert_eq!((standing.len(), standing[0].left), (1, 0.0));
        assert_eq!(game.ages(), [21.0]);
    }

    #[test]
    fn a_server_s_cloud_told_of_as_the_clock_is_pulled_back_stands() {
        let mut game = Game::new();
        game.time += 3.0;
        game.run(FRAME);
        game.time -= 3.0;
        game.run(FRAME);
        game.smokes.field(A, 15.0);
        game.run(1.0);
        assert_eq!(game.ages(), [1.0]);
    }

    #[test]
    fn a_grenade_s_puffs_are_its_own_smoke_s_and_every_detonation_has_its_own() {
        let mut game = Game::new();
        game.smokes.went_off(A);
        game.run(0.1);
        game.smokes.puffed(A);
        assert_eq!(game.ages(), [0.1], "the puff is of the smoke that stands");
        game.smokes.went_off([A[0] + 30.0, A[1], A[2]]);
        game.smokes.went_off(A);
        assert_eq!(game.ages(), [0.1, 0.0, 0.0]);
    }

    #[test]
    fn a_server_s_cloud_is_one_smoke_for_as_long_as_it_says() {
        assert!(is_cloud("sprites/gas_puff_01o.spr", 100) && is_cloud("sprites/zone/Smoke1.spr", 150));
        assert!(!is_cloud("sprites/gas_puff_01o.spr", 2), "a grenade's trail");
        assert!(!is_cloud("sprites/flame.spr", 100));
        let mut game = Game::new();
        // Two fields and the detonation it sent off the map; then the puffs, from finer numbers.
        game.smokes.field(A, 15.0);
        game.smokes.field(A, 15.0);
        game.smokes.went_off(A);
        assert_eq!(game.ages(), [0.0]);
        game.smokes.clear();
        game.run(1.5);
        game.smokes.field(A, 15.0);
        for _ in 0..12 {
            game.smokes.puffed([A[0] + 0.11, A[1] - 0.07, A[2] - 50.0]);
            game.run(1.0);
        }
        assert_eq!(game.ages(), [12.0]);
        game.run(2.9);
        assert_eq!(game.smokes.standing()[0].left, 1.0);
        game.run(1.2);
        assert_eq!(game.smokes.standing()[0].left, 0.0);
    }
}
