//! What happens in the game, for the plugins' simple hooks ([`Plugin::on_kill`] and the like):
//! gathered from the server's messages as they come and from what the client has once a frame's
//! packets are in, and told then: [`Now`] already is as the last of them left it.
//!
//! [`Plugin::on_kill`]: crate::Plugin::on_kill

use cs_client::hud::{ChatPrint, MsgReader};

use crate::now::{Link, Now, Phase, Player, SLOTS, Seat, Team};

/// Several messages tell of a round's start, within this of each other (seconds).
const SAME_START: f64 = 1.0;
/// The freeze time's flag may come this long after them.
const SETTLED: f64 = 0.5;
/// A timer told again is within this of what is left of it (whole seconds are told).
const SAME_TIMER: f64 = 2.0;
/// A game that starts restarts this long after `#Game_Commencing`, one the server restarts as
/// many seconds after `#Game_will_restart_in` as that says; a round's timer sent more than
/// [`EARLY`] before that is another's.
const COMMENCING: f64 = 3.0;
const EARLY: f64 = 0.5;

/// Somebody died.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kill {
    /// Who did it, by their number; 0: the world (a fall, the bomb).
    pub killer: usize,
    pub victim: usize,
    /// With what, as the server names it: `ak47`, `grenade`, `knife`, `worldspawn`.
    pub weapon: String,
    pub headshot: bool,
}

/// The player hit somebody, or was hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    /// 0: the world, or nobody known.
    pub attacker: usize,
    pub victim: usize,
    /// Of the player's own hits it is worked out: the server does not tell it.
    pub damage: i32,
}

/// The round's turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Round {
    /// It starts, with its freeze time where there is one.
    Started,
    /// They may move.
    Live,
    /// Who won ([`Team::None`]: nobody), and by what.
    Ended { winner: Team, by: Won },
}

/// What a round was won by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Won {
    /// The others are dead.
    Killing,
    /// The bomb went off.
    Bomb,
    /// It was defused.
    Defusing,
    /// The hostages, the VIP or the escaping got away.
    Rescue,
    Time,
}

/// What became of the bomb.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bomb {
    /// These two the server tells the Terrorists alone.
    Dropped,
    PickedUp,
    Planted,
    Defused,
    Exploded,
}

/// What became of a player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerChange {
    Joined,
    /// They are gone; what they were called.
    Left(String),
    /// The side they were on before.
    Team(Team),
    /// What they were called before.
    Name(String),
    /// Alive again.
    Spawned,
}

/// A line of the chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chat {
    /// Who said it, by their number; 0: the server.
    pub from: usize,
    /// What they said; the whole line when it is the server's.
    pub text: String,
    /// The line as it shows, without its colours.
    pub line: String,
    /// To their side alone.
    pub team_only: bool,
}

/// What the player is about to say ([`Plugin::on_say`](crate::Plugin::on_say)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Say {
    pub text: String,
    /// To their side alone.
    pub team_only: bool,
}

/// One of them, each a hook's.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Event {
    Connection(Link),
    Player(usize, PlayerChange),
    Kill(Kill),
    Hit(Hit),
    Round(Round),
    Bomb(Bomb),
    Weapon(String),
    Chat(Chat),
    Recording(bool),
}

/// What there is to tell the plugins.
#[derive(Debug, Default)]
pub struct News {
    /// The game as it is; what the messages do not tell of it, the game sets.
    pub now: Now,
    events: Vec<Event>,
    /// As they were when last looked at.
    link: Link,
    weapon: String,
    recording: bool,
    freeze: bool,
    /// When the round started; the seconds the timer was last told to have, and when.
    since: Option<f64>,
    timer: Option<(i32, f64)>,
    /// The map has a bomb site: a round's start says so itself.
    bomb_map: bool,
    /// From when on the round's timer is that of a game started anew.
    restart: Option<f64>,
}

impl News {
    /// User message `name` of the server's.
    pub fn message(&mut self, name: &str, data: &[u8]) {
        let mut r = MsgReader::new(data);
        match name {
            "DeathMsg" => {
                let (killer, victim, headshot) = (slot(r.byte()), slot(r.byte()), r.byte() != 0);
                if victim != 0 {
                    self.events.push(Event::Kill(Kill { killer, victim, weapon: r.string(), headshot }));
                }
            }
            // Only a round's start sends it, on a map with a bomb site.
            "ShowTimer" => {
                self.bomb_map = true;
                self.start();
            }
            "RoundTime" => self.round_time(r.short()),
            "BombDrop" => {
                self.now.bomb_at = Some([r.coord(), r.coord(), r.coord()]);
                if r.byte() != 1 {
                    self.events.push(Event::Bomb(Bomb::Dropped));
                }
            }
            // (A round's start sends it too, to whom no bomb lies anywhere.)
            "BombPickup" => {
                if self.now.bomb_at.take().is_some() {
                    self.events.push(Event::Bomb(Bomb::PickedUp));
                }
            }
            "TextMsg" => {
                let _where = r.byte();
                let (text, argument) = (r.string(), r.string());
                self.text(&text, &argument);
            }
            _ => {}
        }
    }

    /// The round's timer is set: as a round starts, to its freeze time, and as that ends, to its
    /// own; or told again, over or not, to who joins and whose HUD starts over.
    fn round_time(&mut self, seconds: i32) {
        let now = self.now.time;
        let set = |(before, at): (i32, f64)| (f64::from(before) - (now - at) - f64::from(seconds)).abs() > SAME_TIMER;
        let anew = self.timer.is_none_or(set);
        // (The freeze time of no seconds, and the round's own at once after it.)
        let raised = self.timer.is_some_and(|(before, at)| self.since.is_some_and(|since| at >= since) && seconds > before);
        match self.now.phase {
            _ if self.restart.is_some_and(|at| now >= at) => self.start(),
            Phase::Over if anew && !self.bomb_map => self.start(),
            Phase::Freeze if raised || (anew && self.settled()) => self.live(),
            _ => {}
        }
        self.timer = Some((seconds, now));
    }

    /// A text of the server's, by its token.
    fn text(&mut self, token: &str, argument: &str) {
        let restart = match token {
            "#Game_Commencing" => Some(COMMENCING),
            "#Game_will_restart_in" => argument.trim().parse::<u8>().ok().map(f64::from),
            _ => None,
        };
        if let Some(wait) = restart {
            self.restart = Some(self.now.time + (wait - EARLY).max(0.0));
        }
        let bomb = match token {
            "#Bomb_Planted" => Some(Bomb::Planted),
            "#Bomb_Defused" => Some(Bomb::Defused),
            "#Target_Bombed" => Some(Bomb::Exploded),
            _ => None,
        };
        if let Some(bomb) = bomb {
            self.now.bomb = (bomb == Bomb::Planted).then_some(self.now.time);
            self.events.push(Event::Bomb(bomb));
        }
        if let Some((winner, by)) = round_end(token) {
            self.now.phase = Phase::Over;
            self.events.push(Event::Round(Round::Ended { winner, by }));
        }
    }

    /// A round starts, told once however many messages say so.
    fn start(&mut self) {
        self.restart = None;
        if self.since.is_some_and(|at| self.now.time - at < SAME_START) {
            return;
        }
        self.since = Some(self.now.time);
        (self.now.phase, self.now.bomb, self.now.bomb_at) = (Phase::Freeze, None, None);
        self.events.push(Event::Round(Round::Started));
    }

    fn live(&mut self) {
        self.now.phase = Phase::Live;
        self.events.push(Event::Round(Round::Live));
    }

    /// The round's start is long enough ago for the freeze time's flag to have come.
    fn settled(&self) -> bool {
        self.since.is_none_or(|at| self.now.time - at > SETTLED)
    }

    /// A line the chat shows.
    pub fn chat(&mut self, print: &ChatPrint) {
        let line: String = print.line.iter().map(|(c, _)| *c).filter(|c| !c.is_control()).collect();
        // (`#Cstrike_Chat_All`, `#Cstrike_Chat_CT`: who, then what.)
        let to = print.format.strip_prefix("#Cstrike_Chat_");
        let said = to.and_then(|_| print.args.get(1)).map(|text| text.trim_end().to_owned());
        self.events.push(Event::Chat(Chat {
            from: slot(print.sender),
            text: said.unwrap_or_else(|| line.clone()),
            line,
            team_only: to.is_some_and(|to| !to.starts_with("All")),
        }));
    }

    /// A hit of the player's, or one they took.
    pub fn hit(&mut self, hit: Hit) {
        self.events.push(Event::Hit(hit));
    }

    /// The frame's packets are in and [`News::now`] is set to what the client has: what changed
    /// since the last time is told too. `me`: the player's number; `freeze`: the
    /// freeze time's flag, where the server sends the player one; `seat`: who is on the server under a number.
    pub fn settle<'a>(&mut self, me: usize, freeze: Option<bool>, seat: impl Fn(usize) -> Option<Seat<'a>>) {
        let was = std::mem::replace(&mut self.link, self.now.link);
        if was != self.link {
            self.events.push(Event::Connection(was));
        }
        if self.recording != self.now.recording {
            self.recording = self.now.recording;
            self.events.push(Event::Recording(self.recording));
        }
        if !matches!(self.link, Link::Playing | Link::Demo) {
            self.now.leave();
            self.weapon.clear();
            (self.freeze, self.since, self.restart, self.timer, self.bomb_map) = (false, None, None, None, false);
            return;
        }
        // (Whoever was there first did not join now.)
        let entered = was != self.link;
        self.now.me = me;
        self.seat(entered, seat);
        if self.weapon != self.now.weapon {
            let before = std::mem::replace(&mut self.weapon, self.now.weapon.clone());
            if !entered {
                self.events.push(Event::Weapon(before));
            }
        }
        let flagged = std::mem::replace(&mut self.freeze, freeze.unwrap_or(false));
        match (self.now.phase, freeze) {
            // Joined in the middle of it: nothing turned.
            (Phase::None, _) => self.now.phase = if self.freeze { Phase::Freeze } else { Phase::Live },
            (Phase::Freeze, Some(false)) if flagged || self.settled() => self.live(),
            (Phase::Live | Phase::Over, Some(true)) if !flagged => self.start(),
            _ => {}
        }
    }

    /// Everyone brought up to date.
    fn seat<'a>(&mut self, entered: bool, seat: impl Fn(usize) -> Option<Seat<'a>>) {
        self.now.players.resize(SLOTS, None);
        for (number, player) in self.now.players.iter_mut().enumerate().skip(1) {
            let mut tell = |change| self.events.push(Event::Player(number, change));
            match (player.as_mut(), seat(number)) {
                (Some(p), Some(seat)) => {
                    if p.name != seat.name {
                        tell(PlayerChange::Name(p.name.clone()));
                    }
                    if p.team != seat.team {
                        tell(PlayerChange::Team(p.team));
                    }
                    if seat.alive && !p.alive {
                        tell(PlayerChange::Spawned);
                    }
                    p.update(&seat);
                }
                (None, Some(seat)) => {
                    *player = Some(Player::new(number, &seat));
                    if !entered {
                        tell(PlayerChange::Joined);
                    }
                }
                (Some(p), None) => {
                    tell(PlayerChange::Left(std::mem::take(&mut p.name)));
                    *player = None;
                }
                (None, None) => {}
            }
        }
    }

    pub(crate) fn take(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }
}

/// A player's number in a message; 0 for what is none.
fn slot(number: i32) -> usize {
    usize::try_from(number).ok().filter(|n| *n < SLOTS).unwrap_or(0)
}

/// The round's end `token` tells of: who won, and by what.
fn round_end(token: &str) -> Option<(Team, Won)> {
    Some(match token {
        "#Terrorists_Win" | "#VIP_Assassinated" => (Team::T, Won::Killing),
        "#CTs_Win" | "#Escaping_Terrorists_Neutralized" => (Team::Ct, Won::Killing),
        "#Target_Bombed" => (Team::T, Won::Bomb),
        "#Bomb_Defused" => (Team::Ct, Won::Defusing),
        "#Target_Saved" | "#CTs_PreventEscape" | "#Terrorists_Not_Escaped" => (Team::Ct, Won::Time),
        "#Hostages_Not_Rescued" | "#VIP_Not_Escaped" => (Team::T, Won::Time),
        "#All_Hostages_Rescued" | "#VIP_Escaped" => (Team::Ct, Won::Rescue),
        "#Terrorists_Escaped" => (Team::T, Won::Rescue),
        "#Round_Draw" => (Team::None, Won::Time),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game the player is in, looked at once.
    fn joined() -> News {
        let mut news = News::default();
        news.now.link = Link::Playing;
        news.settle(1, Some(false), |_| None);
        assert_eq!(news.take(), [Event::Connection(Link::Menu)]);
        news
    }

    /// `seconds` later, with the freeze time's flag as it then is.
    fn later(news: &mut News, seconds: f64, freeze: Option<bool>) -> Vec<Event> {
        news.now.time += seconds;
        news.settle(1, freeze, |_| None);
        news.take()
    }

    fn rounds(events: &[Event]) -> Vec<Round> {
        events.iter().filter_map(|e| if let Event::Round(r) = e { Some(*r) } else { None }).collect()
    }

    #[test]
    fn a_round_starts_once_goes_live_and_ends() {
        let mut news = joined();
        assert_eq!(news.now.phase, Phase::Live, "joined in the middle of it");
        news.message("TextMsg", b"\x04#Bomb_Planted\0");
        assert!(news.now.bomb.is_some());
        news.message("TextMsg", b"\x04#Target_Bombed\0");
        assert_eq!(later(&mut news, 0.0, Some(false)), [Event::Bomb(Bomb::Planted), Event::Bomb(Bomb::Exploded), Event::Round(Round::Ended { winner: Team::T, by: Won::Bomb })]);
        assert_eq!((news.now.phase, news.now.bomb), (Phase::Over, None));
        news.now.time += 5.0;
        news.message("RoundTime", &[6, 0]);
        news.message("ShowTimer", &[]);
        assert_eq!(rounds(&later(&mut news, 0.0, Some(false))), [Round::Started], "the flag is still to come");
        assert_eq!(rounds(&later(&mut news, 0.1, Some(true))), [], "it is the same start");
        assert_eq!(rounds(&later(&mut news, 5.9, Some(false))), [Round::Live]);
        news.message("RoundTime", &[44, 1]);
        assert_eq!(rounds(&later(&mut news, 0.1, Some(false))), []);
    }

    /// Where there is no bomb site, a game started anew shows in the round's timer alone.
    #[test]
    fn a_game_started_anew_starts_a_round() {
        let mut news = joined();
        news.message("TextMsg", b"\x04#Game_will_restart_in\x001\0");
        news.message("RoundTime", &[44, 1]);
        assert_eq!(rounds(&later(&mut news, 0.0, Some(false))), [], "that is who joined");
        news.now.time += 1.0;
        news.message("RoundTime", &[44, 1]);
        assert_eq!(rounds(&later(&mut news, 0.0, Some(false))), [Round::Started]);
        assert_eq!(rounds(&later(&mut news, 0.6, Some(false))), [Round::Live], "no freeze time");
    }

    /// Whose HUD starts over after a round's end is told what is left of its timer: no round
    /// starts by that, with a bomb site or without.
    #[test]
    fn a_timer_told_again_starts_no_round() {
        for bomb_map in [false, true] {
            let mut news = joined();
            if bomb_map {
                news.message("ShowTimer", &[]);
            }
            news.message("RoundTime", &[36, 1]);
            later(&mut news, 6.0, None);
            news.message("TextMsg", b"\x04#Round_Draw\0");
            news.now.time += 1.0;
            news.message("RoundTime", &[29, 1]);
            assert_eq!(rounds(&later(&mut news, 0.0, None)), [Round::Ended { winner: Team::None, by: Won::Time }]);
            news.now.time += 4.0;
            if bomb_map {
                news.message("ShowTimer", &[]);
            } else {
                news.message("RoundTime", &[6, 0]);
            }
            assert_eq!(rounds(&later(&mut news, 0.0, None)), [Round::Started]);
            news.now.time += 6.0;
            news.message("RoundTime", &[44, 1]);
            assert_eq!(rounds(&later(&mut news, 0.0, None)), [Round::Live], "a bomb site: {bomb_map}");
        }
    }

    #[test]
    fn who_watches_sees_the_freeze_time_end_by_the_timer() {
        let mut news = joined();
        news.message("TextMsg", b"\x04#Round_Draw\0");
        later(&mut news, 5.0, None);
        news.message("RoundTime", &[6, 0]);
        assert_eq!(rounds(&later(&mut news, 0.0, None)), [Round::Started]);
        assert_eq!(rounds(&later(&mut news, 5.0, None)), []);
        news.message("RoundTime", &[44, 1]);
        assert_eq!(rounds(&later(&mut news, 0.0, None)), [Round::Live]);
        // Where there is no freeze time, both come at once.
        news.now.time += 60.0;
        news.message("ShowTimer", &[]);
        for seconds in [[0, 0], [0, 0], [44, 1]] {
            news.message("RoundTime", &seconds);
        }
        assert_eq!(rounds(&later(&mut news, 0.0, None)), [Round::Started, Round::Live]);
    }

    #[test]
    fn who_comes_goes_and_changes_is_told_but_not_who_was_there_first() {
        let zoe = Seat { name: "Zoe", info: "\\*bot\\1", team: Team::T, alive: true, ..Seat::default() };
        let mut news = News::default();
        news.now.link = Link::Playing;
        news.settle(1, Some(false), |n| (n == 3).then_some(zoe));
        assert_eq!(news.take(), [Event::Connection(Link::Menu)]);
        assert!(news.now.player(3).is_some_and(|p| p.bot && p.alive));
        let mut settle = |seats: &[(usize, Seat<'static>)]| {
            news.settle(1, Some(false), |n| seats.iter().find(|(k, _)| *k == n).map(|(_, seat)| *seat));
            news.take()
        };
        let player = Seat { name: "Player", ..Seat::default() };
        assert_eq!(settle(&[(3, zoe), (1, player)]), [Event::Player(1, PlayerChange::Joined)]);
        let player = Seat { name: "Gordon", team: Team::Ct, alive: true, ..player };
        let told = [PlayerChange::Name("Player".into()), PlayerChange::Team(Team::None), PlayerChange::Spawned];
        assert_eq!(settle(&[(3, Seat { alive: false, ..zoe }), (1, player)]), told.map(|c| Event::Player(1, c)));
        assert_eq!(settle(&[(1, player)]), [Event::Player(3, PlayerChange::Left("Zoe".into()))]);
        assert_eq!((news.now.team(), news.now.name(1), news.now.name(0)), (Team::Ct, "Gordon", ""));
        news.now.link = Link::Loading;
        news.settle(1, None, |_| Some(player));
        assert_eq!(news.take(), [Event::Connection(Link::Playing)], "the level is gone, nobody left it");
        assert_eq!(news.now.players().count(), 0);
    }

    #[test]
    fn a_dropped_bomb_is_picked_up_once() {
        let mut news = joined();
        news.message("BombPickup", &[]);
        news.message("BombDrop", &[8, 0, 16, 0, 24, 0, 0]);
        assert_eq!(news.now.bomb_at, Some([1.0, 2.0, 3.0]));
        news.message("BombPickup", &[]);
        assert_eq!((news.take(), news.now.bomb_at), (vec![Event::Bomb(Bomb::Dropped), Event::Bomb(Bomb::PickedUp)], None));
    }

    #[test]
    fn a_death_names_who_and_a_wrong_one_nobody() {
        let mut news = joined();
        news.message("DeathMsg", b"\x05\x03\x01ak47\0");
        news.message("DeathMsg", b"\x05\xc8\x01ak47\0");
        news.message("DeathMsg", b"");
        assert_eq!(news.take(), [Event::Kill(Kill { killer: 5, victim: 3, weapon: "ak47".into(), headshot: true })]);
    }

    #[test]
    fn the_chat_tells_what_was_said_and_the_servers_line_whole() {
        let mut news = joined();
        let line = |text: &str| text.chars().map(|c| (c, [255; 3])).collect::<Vec<_>>();
        let args = ["Zoe".to_owned(), "rush b\n".to_owned()];
        news.chat(&ChatPrint { print: 1, format: "#Cstrike_Chat_T", sender: 3, team: 1, args: &args, line: &line("\u{2}(Terrorist) Zoe : rush b") });
        news.chat(&ChatPrint { print: 2, format: "\u{4}[Shop] sale", sender: 0, team: 0, args: &[], line: &line("\u{4}[Shop] sale") });
        assert_eq!(
            news.take(),
            [
                Event::Chat(Chat { from: 3, text: "rush b".into(), line: "(Terrorist) Zoe : rush b".into(), team_only: true }),
                Event::Chat(Chat { from: 0, text: "[Shop] sale".into(), line: "[Shop] sale".into(), team_only: false }),
            ]
        );
    }
}
