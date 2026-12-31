//! What the local player and each other player did each other since the local player's last
//! spawn, and the health the server tells of the others, for a plugin's HUD
//! ([`cs_plugin::Fight`]; CS2's death panel tells the killer's).
//!
//! What was taken the server says: `Damage` tells how much, and where the attacker or their
//! grenade was. What was given it does not tell: that is worked out. A hit makes the player hit
//! a pain (`CBasePlayer::Pain`), heard where they are, and the packet that brings it is the
//! first to acknowledge the command the shot was fired with. So a pain in that packet from
//! where the shot saw a player by its line is that shot's, and the gun, the way to them, the
//! walls on it and the pain's sound tell what it took ([`cs_client::weapons::damage`]). A knife
//! that hits sounds on who struck, and an HE grenade's entity tells who threw it. A hit the
//! server lets no pain be heard of is not counted: some send none from further off than it
//! would be heard (1250 units, `1000 / attenuation`).

use cs_client::hud::MsgReader;
use cs_client::weapons::damage::{self, Attack, Struck};
use cs_plugin::{Damage, Fight, Hit};
use gs_pmove::math::{Vec3, add, length, scale, sub};

/// Player numbers 1 to 32.
const SLOTS: usize = 33;
/// How far a player a shot hit may be from its line as the client has it: their axis across it,
/// their middle up or down (in a recorded match the server's bullets hit up to 36 across).
const ASIDE: f32 = 40.0;
const OVER: f32 = 80.0;
/// How far from where the shot saw them their pain may be (the server moves them back to there
/// for the shot, by its own reckoning of the lag: up to 31 units off in that match), and their
/// blood from their pain.
const NEAR: f32 = 48.0;
/// How far from `Damage`'s place its attacker is as it comes: it waits a moment, and they move.
const ATTACKER: f32 = 64.0;
/// How far a grenade's `Damage` may be from where its explosion showed, how far its blast
/// reaches, and how long after it `Damage` may still come, in seconds.
const BLAST: f32 = 24.0;
const BLAST_REACH: f32 = 350.0;
const BLAST_KEPT: f64 = 1.0;
/// How far a player the knife hits is (its swing reaches 48 units, the boxes 16 each).
const KNIFE_REACH: f32 = 96.0;
/// The most shots kept waiting for the server.
const MOST_SHOTS: usize = 64;
/// Half a player's height, standing and ducked.
const TALL: [f32; 2] = [36.0, 18.0];

/// A player by a shot's line: where the shot saw them, its damage as it reaches them, and
/// whether the server said it hit them.
#[derive(Debug)]
struct Seen {
    player: usize,
    at: Vec3,
    damage: i32,
    hit: bool,
}

/// A shot of the local player's the server has not answered: the command it was fired with, its
/// gun's factor of armour, the players by its line.
#[derive(Debug)]
struct Shot {
    command: u32,
    armour: f32,
    seen: Vec<Seen>,
}

/// A pain heard: where the hit struck, the entity it sounds on (a player's, or one a server
/// hides them behind) and its place.
#[derive(Debug)]
struct Pain {
    struck: Struck,
    entity: usize,
    at: Vec3,
}

/// An HE grenade's explosion: the grenade's place, who threw it, when it came (`realtime`), and
/// the players whose pain it was (a bit each).
#[derive(Debug)]
struct Blast {
    at: Vec3,
    owner: usize,
    when: f64,
    hurt: u64,
}

/// A `Damage` told: how much, what of it took health, where the attacker was.
#[derive(Debug)]
struct Blow {
    total: i32,
    health: i32,
    from: Vec3,
}

/// Another player: the fight with them, and whether they died since (it starts over with their
/// next hit, given or taken).
#[derive(Debug, Clone, Copy, Default)]
struct Met {
    fight: Fight,
    died: bool,
}

impl Met {
    fn fight(&mut self) -> &mut Fight {
        if std::mem::take(&mut self.died) {
            self.fight = Fight { health: self.fight.health, ..Fight::default() };
        }
        &mut self.fight
    }
}

fn count(damage: &mut Damage, total: i32, health: i32) {
    damage.total += total;
    damage.health += health;
    damage.hits += 1;
}

#[derive(Debug)]
pub(crate) struct Fights {
    /// The newest command the server had acknowledged when its messages were last settled.
    acked: u32,
    shots: Vec<Shot>,
    /// What the messages since told: the pains, the blood (where, `TE_BLOODSPRITE`'s scale),
    /// the damage of the knife's hits and the blows the local player took.
    pains: Vec<Pain>,
    blood: Vec<(Vec3, u8)>,
    knife: Vec<i32>,
    blows: Vec<Blow>,
    /// The explosions of late.
    blasts: Vec<Blast>,
    /// The local player's health before and after its last change, who killed them, and the
    /// others who died since the messages were last settled.
    health: (i32, i32),
    killer: Option<usize>,
    dead: Vec<usize>,
    players: [Met; SLOTS],
    /// The hits found since they were last taken.
    hits: Vec<Hit>,
}

impl Default for Fights {
    fn default() -> Self {
        Fights {
            acked: 0,
            shots: Vec::new(),
            pains: Vec::new(),
            blood: Vec::new(),
            knife: Vec::new(),
            blows: Vec::new(),
            blasts: Vec::new(),
            health: (0, 0),
            killer: None,
            dead: Vec::new(),
            players: [Met::default(); SLOTS],
            hits: Vec::new(),
        }
    }
}

impl Fights {
    /// The fight with `player` so far.
    pub(crate) fn with(&self, player: usize) -> Fight {
        self.players.get(player).map_or_else(Fight::default, |met| met.fight)
    }

    /// The hits, given and taken, since the last call.
    pub(crate) fn take_hits(&mut self) -> Vec<Hit> {
        std::mem::take(&mut self.hits)
    }

    /// A shot of the local player's with `attack`'s gun, fired with command `command`, its
    /// bullets flying along `lines` (from, to), `players` where they are drawn (number, origin,
    /// ducked); `wall` as [`damage::Bullet::reaching`] takes it.
    pub(crate) fn fired(&mut self, command: u32, attack: Attack, lines: &[(Vec3, Vec3)], players: impl Iterator<Item = (usize, Vec3, bool)>, wall: &dyn Fn(Vec3, Vec3) -> Option<(f32, u8)>) {
        // (A shell's pellets fly about its aim.)
        let Some(&(src, _)) = lines.first() else { return };
        let sum = lines.iter().fold([0.0; 3], |sum, &(from, to)| add(sum, sub(to, from)));
        let dir = scale(sum, 1.0 / length(sum).max(f32::EPSILON));
        let level = dir[0] * dir[0] + dir[1] * dir[1];
        let seen: Vec<Seen> = players
            .filter_map(|(player, at, ducked)| {
                let way = sub(at, src);
                // Where the line passes their axis.
                let to = (way[0] * dir[0] + way[1] * dir[1]) / level.max(f32::EPSILON);
                let off = sub(scale(dir, to), way);
                let aside = off[0].hypot(off[1]);
                if to <= 0.0 || aside > ASIDE || off[2].abs() > OVER {
                    return None;
                }
                let damage = match attack {
                    Attack::Bullet(bullet) => bullet.reaching(src, dir, to, wall),
                    Attack::Shell(shell) => shell.on_player(to, aside, off[2], TALL[usize::from(ducked)]),
                };
                Some(Seen { player, at, damage, hit: false })
            })
            .collect();
        if seen.is_empty() {
            return;
        }
        if self.shots.len() >= MOST_SHOTS {
            self.shots.remove(0);
        }
        let armour = match attack {
            Attack::Bullet(bullet) => bullet.armour,
            Attack::Shell(_) => 1.0,
        };
        self.shots.push(Shot { command, armour, seen });
    }

    /// Sound `name` the server played at `at` on `entity`.
    pub(crate) fn heard(&mut self, name: &str, entity: usize, at: Vec3, local: usize) {
        let knife = |start: &str| name.get(..start.len()).is_some_and(|n| n.eq_ignore_ascii_case(start));
        if entity != local {
            self.pains.extend(Struck::of_sound(name).map(|struck| Pain { struck, entity, at }));
        } else if knife("weapons/knife_stab") {
            self.knife.push(damage::STAB);
        } else if knife("weapons/knife_hit") && !knife("weapons/knife_hitwall") {
            self.knife.push(damage::SLASH);
        }
    }

    /// The blood of a hit (`TE_BLOODSPRITE`).
    pub(crate) fn bled(&mut self, at: Vec3, scale: u8) {
        self.blood.push((at, scale));
    }

    /// An HE grenade `owner` threw goes off, the explosion out of the ground at `at`.
    pub(crate) fn blast(&mut self, at: Vec3, owner: usize, now: f64) {
        self.blasts.push(Blast { at, owner, when: now, hurt: 0 });
    }

    /// A user message; `users` is the local player's observer state (`iuser1` to `iuser3`).
    pub(crate) fn message(&mut self, name: &str, data: &[u8], local: usize, users: [i32; 3]) {
        let mut r = MsgReader::new(data);
        let mut told = |player: i32, health: i32| {
            if let Some(met) = usize::try_from(player).ok().filter(|&p| p > 0).and_then(|p| self.players.get_mut(p)) {
                met.fight.health = Some(health).filter(|&h| h > 0);
            }
        };
        match name {
            // The local player spawned, or the level is new.
            "ResetHUD" | "InitHUD" => {
                *self = Fights { acked: self.acked, shots: std::mem::take(&mut self.shots), health: self.health, hits: std::mem::take(&mut self.hits), ..Fights::default() };
            }
            "Health" => {
                let health = r.byte();
                if health != self.health.1 {
                    self.health = (self.health.1, health);
                }
            }
            "Damage" => {
                let (_armour, total, _kind) = (r.byte(), r.byte(), r.long());
                let from = [r.coord(), r.coord(), r.coord()];
                if total > 0 {
                    // (`Health` comes before it.)
                    let lost = self.health.0 - self.health.1;
                    self.blows.push(Blow { total, health: if lost > 0 { total.min(lost) } else { total }, from });
                }
            }
            "DeathMsg" => {
                let (killer, victim) = (r.byte(), usize::try_from(r.byte()).unwrap_or(0));
                log::debug!("{killer} killed {victim}, {:?}", self.with(if victim == local { usize::try_from(killer).unwrap_or(0) } else { victim }));
                if victim == local {
                    self.killer = usize::try_from(killer).ok().filter(|&k| k > 0 && k != local);
                } else if let Some(met) = self.players.get_mut(victim) {
                    met.fight.health = None;
                    self.dead.push(victim);
                }
            }
            // The one watched's; just after a death (`CBasePlayer::Killed`: watching oneself)
            // the killer's, whom `iuser3` then names.
            "SpecHealth" => told(if usize::try_from(users[1]) == Ok(local) { users[2] } else { users[1] }, r.byte()),
            "SpecHealth2" => {
                let health = r.byte();
                told(r.byte(), health);
            }
            _ => {}
        }
    }

    /// The packets just in were gone through, the newest acknowledging command `acked`: each hit
    /// they told of finds whose it was. `place` is where a player is in the newest one (none for
    /// who is not in it, or no player), `now` `realtime`.
    pub(crate) fn settle(&mut self, acked: u32, now: f64, local: usize, place: &dyn Fn(usize) -> Option<Vec3>) {
        let before = std::mem::replace(&mut self.acked, acked);
        let distance = |a: Vec3, b: Vec3| length(sub(a, b));
        let nearest = |at: Vec3, reach: f32| {
            let others = (1..SLOTS).filter(|&p| p != local).filter_map(|p| Some((p, distance(place(p)?, at))));
            others.filter(|(_, d)| *d < reach).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(p, _)| p)
        };
        for blow in std::mem::take(&mut self.blows) {
            let thrown = self.blasts.iter().find(|b| distance(b.at, blow.from) < BLAST).map(|b| b.owner);
            let by = thrown.or_else(|| nearest(blow.from, ATTACKER)).or(self.killer).filter(|&p| p != local);
            if let Some(met) = by.and_then(|p| self.players.get_mut(p)) {
                count(&mut met.fight().taken, blow.total, blow.health);
            }
            self.hits.push(Hit { attacker: by.unwrap_or(0), victim: local, damage: blow.total });
        }
        for pain in std::mem::take(&mut self.pains) {
            let known = place(pain.entity).is_some();
            let who = if known { Some(pain.entity) } else { nearest(pain.at, NEAR) };
            let mut give = |player: usize, took: i32| {
                log::debug!("a hit on {player}: {took} ({:?}, {pain:?})", self.players.get(player).map(|met| met.fight.given));
                if let Some(met) = self.players.get_mut(player) {
                    count(&mut met.fight().given, took, took);
                    self.hits.push(Hit { attacker: local, victim: player, damage: took });
                }
            };
            // The pains a blast's packet brings from its reach are its own, two of who lives.
            if let Some(blast) = self.blasts.iter_mut().find(|b| b.when == now && distance(b.at, pain.at) < BLAST_REACH) {
                let bit = who.map_or(0, |p| 1u64 << p);
                if let Some(player) = who.filter(|_| blast.owner == local && blast.hurt & bit == 0) {
                    give(player, damage::blast(distance(blast.at, pain.at), pain.struck == Struck::Armour));
                }
                blast.hurt |= bit;
                continue;
            }
            if let Some(player) = who.filter(|_| place(local).is_some_and(|at| distance(at, pain.at) < KNIFE_REACH))
                && let Some(hit) = self.knife.pop()
            {
                give(player, damage::taken(hit, damage::KNIFE_ARMOUR, pain.struck, None));
                continue;
            }
            // (A command more either way: which one the shot went with is known to one.)
            let answered = |command: u32| command.wrapping_sub(before) as i32 >= 0 && acked.wrapping_sub(command) as i32 >= -1;
            let shots = self.shots.iter_mut().filter(|shot| answered(shot.command)).flat_map(|shot| shot.seen.iter_mut().map(|seen| (shot.armour, seen)));
            let hit = shots
                .filter(|(_, seen)| !seen.hit && (!known || seen.player == pain.entity))
                .map(|(armour, seen)| (distance(seen.at, pain.at), armour, seen))
                .filter(|(off, ..)| *off < NEAR)
                .min_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((_, armour, seen)) = hit {
                seen.hit = true;
                let blood = self.blood.iter().map(|&(at, scale)| (distance(at, pain.at), scale)).filter(|(off, _)| *off < NEAR).min_by(|a, b| a.0.total_cmp(&b.0));
                give(seen.player, damage::taken(seen.damage, armour, pain.struck, blood.map(|(_, scale)| scale)));
            }
        }
        // (The hit that killed them comes with the news of it, in either order.)
        for dead in std::mem::take(&mut self.dead) {
            self.players[dead].died = true;
        }
        self.blood.clear();
        self.knife.clear();
        self.blasts.retain(|b| now - b.when < BLAST_KEPT);
        self.shots.retain(|shot| shot.command.wrapping_sub(acked) as i32 >= 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: usize = 3;
    const FOE: usize = 5;
    /// Where the foe stands: 500 units ahead.
    const THERE: Vec3 = [500.0, 0.0, 0.0];

    fn place(player: usize) -> Option<Vec3> {
        match player {
            ME => Some([0.0; 3]),
            FOE => Some(THERE),
            _ => None,
        }
    }

    /// An AK-47's shot at the foe with command `command`.
    fn shoot(fights: &mut Fights, command: u32) {
        let ak = Attack::of("ak47", false).expect("a gun");
        fights.fired(command, ak, &[([0.0, 0.0, 17.0], [8192.0, 0.0, 17.0])], [(FOE, THERE, false)].into_iter(), &|_, _| None);
    }

    fn message(fights: &mut Fights, name: &str, data: &[u8]) {
        fights.message(name, data, ME, [0; 3]);
    }

    /// `Damage`'s bytes: `total` from an attacker at (`x`, 0, 0).
    fn hurt(total: u8, x: i16) -> Vec<u8> {
        let mut data = vec![0, total, 0, 0, 0, 0];
        data.extend_from_slice(&(x * 8).to_le_bytes());
        data.extend_from_slice(&[0; 4]);
        data
    }

    #[test]
    fn a_pain_in_the_packet_answering_a_shot_is_its_hit() {
        let mut fights = Fights::default();
        fights.settle(100, 1.0, ME, &place);
        shoot(&mut fights, 110);
        // One before the server ran the command is another's.
        fights.heard("player/bhit_kevlar-1.wav", FOE, THERE, ME);
        fights.settle(104, 1.04, ME, &place);
        assert_eq!(fights.with(FOE).given, Damage::default());
        // With it: the entity one the server hides the player behind, their place its own.
        fights.heard("player/bhit_kevlar-1.wav", 79, [495.0, 8.0, 0.0], ME);
        fights.settle(110, 1.1, ME, &place);
        assert_eq!(fights.with(FOE).given, Damage { total: 27, health: 27, hits: 1 });
        // One after is another's again, and so is a second one of the same shot.
        shoot(&mut fights, 120);
        fights.heard("player/headshot1.wav", FOE, THERE, ME);
        fights.heard("player/headshot1.wav", FOE, THERE, ME);
        fights.settle(121, 1.2, ME, &place);
        assert_eq!(fights.with(FOE).given, Damage { total: 27 + 140, health: 27 + 140, hits: 2 });
        fights.heard("player/bhit_helmet-1.wav", FOE, THERE, ME);
        fights.settle(130, 1.3, ME, &place);
        assert_eq!(fights.with(FOE).given.hits, 2);
    }

    #[test]
    fn a_pain_off_the_line_is_anothers() {
        let mut fights = Fights::default();
        let ak = Attack::of("ak47", false).expect("a gun");
        fights.fired(1, ak, &[([0.0, 0.0, 17.0], [0.0, 8192.0, 17.0])], [(FOE, THERE, false)].into_iter(), &|_, _| None);
        fights.heard("player/bhit_kevlar-1.wav", FOE, THERE, ME);
        fights.settle(1, 1.0, ME, &place);
        assert_eq!(fights.with(FOE).given.hits, 0);
    }

    #[test]
    fn a_thrown_grenade_hurts_once_and_only_its_owner_dealt_it() {
        let mut fights = Fights::default();
        let pains = |fights: &mut Fights| {
            fights.heard("player/bhit_kevlar-1.wav", FOE, THERE, ME);
            fights.heard("player/bhit_flesh-2.wav", FOE, THERE, ME);
        };
        fights.blast([500.0, 140.0, 0.0], ME, 1.0);
        pains(&mut fights);
        fights.settle(1, 1.0, ME, &place);
        assert_eq!(fights.with(FOE).given, Damage { total: 30, health: 30, hits: 1 });
        fights.blast([500.0, 140.0, 0.0], 7, 5.0);
        pains(&mut fights);
        fights.settle(2, 5.0, ME, &place);
        assert_eq!(fights.with(FOE).given.hits, 1);
        // What it does the local player is its thrower's, though the message is late.
        message(&mut fights, "Damage", &hurt(12, 500));
        fights.blasts[0].at = [500.0, 0.0, 0.0];
        fights.settle(3, 5.1, ME, &place);
        assert_eq!((fights.with(7).taken.total, fights.with(FOE).taken.total), (12, 0));
    }

    #[test]
    fn a_knife_that_hit_sounds_on_who_struck() {
        let near = |player: usize| (player == FOE).then_some([40.0, 0.0, 0.0]).or_else(|| place(player));
        let mut fights = Fights::default();
        fights.heard("player/bhit_kevlar-1.wav", FOE, [40.0, 0.0, 0.0], ME);
        fights.heard("weapons/knife_stab.wav", ME, [0.0; 3], ME);
        fights.settle(1, 1.0, ME, &near);
        assert_eq!(fights.with(FOE).given, Damage { total: 55, health: 55, hits: 1 });
        fights.heard("weapons/knife_hitwall1.wav", ME, [0.0; 3], ME);
        fights.heard("player/bhit_kevlar-1.wav", FOE, [40.0, 0.0, 0.0], ME);
        fights.settle(2, 1.1, ME, &near);
        assert_eq!(fights.with(FOE).given.hits, 1, "a wall it hit");
    }

    #[test]
    fn what_was_taken_is_whose_who_stood_there_and_no_more_than_the_health() {
        let mut fights = Fights::default();
        message(&mut fights, "Health", &[100]);
        message(&mut fights, "Health", &[73]);
        message(&mut fights, "Damage", &hurt(27, 480));
        fights.settle(1, 1.0, ME, &place);
        assert_eq!(fights.with(FOE).taken, Damage { total: 27, health: 27, hits: 1 });
        // The last blow, from one out of sight: the killer's.
        message(&mut fights, "DeathMsg", b"\x05\x03\x00ak47\0");
        message(&mut fights, "Health", &[0]);
        message(&mut fights, "Health", &[0]);
        message(&mut fights, "Damage", &hurt(108, -2000));
        fights.settle(2, 1.1, ME, &|_| None);
        assert_eq!(fights.with(FOE).taken, Damage { total: 135, health: 100, hits: 2 });
        message(&mut fights, "ResetHUD", &[]);
        assert_eq!(fights.with(FOE), Fight::default(), "a new life");
    }

    #[test]
    fn a_fight_starts_over_with_the_others_next_life() {
        let mut fights = Fights::default();
        let hit = |fights: &mut Fights, command: u32| {
            shoot(fights, command);
            fights.heard("player/bhit_kevlar-1.wav", FOE, THERE, ME);
            fights.settle(command, 1.0, ME, &place);
        };
        hit(&mut fights, 1);
        message(&mut fights, "DeathMsg", b"\x03\x05\x00ak47\0");
        hit(&mut fights, 5);
        assert_eq!(fights.with(FOE).given.total, 54, "the hit that killed is of the life it ended");
        hit(&mut fights, 9);
        assert_eq!(fights.with(FOE).given, Damage { total: 27, health: 27, hits: 1 });
    }

    #[test]
    fn the_health_told_just_after_a_death_is_the_killers() {
        let mut fights = Fights::default();
        fights.message("SpecHealth", &[79], ME, [2, ME as i32, FOE as i32]);
        assert_eq!(fights.with(FOE).health, Some(79));
        fights.message("SpecHealth2", &[64, 7], ME, [2, 7, 0]);
        fights.message("SpecHealth", &[31], ME, [2, 7, 0]);
        assert_eq!((fights.with(7).health, fights.with(FOE).health), (Some(31), Some(79)));
        fights.message("SpecHealth", &[0], ME, [2, 7, 0]);
        assert_eq!(fights.with(7).health, None);
    }
}
