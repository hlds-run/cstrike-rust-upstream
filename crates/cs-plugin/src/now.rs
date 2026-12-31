//! The game as it is at a moment, for the plugins' simple hooks.

use std::net::SocketAddrV4;

use gs_common::info::InfoString;

/// Player numbers: 1 to 32 (0 is the world).
pub(crate) const SLOTS: usize = 33;

/// A player's side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Team {
    /// None yet, or watching.
    #[default]
    None,
    T,
    Ct,
}

impl Team {
    /// As the HUD numbers them: 1 the Terrorists, 2 the Counter-Terrorists.
    pub fn of(number: i32) -> Team {
        match number {
            1 => Team::T,
            2 => Team::Ct,
            _ => Team::None,
        }
    }
}

/// What the game is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Link {
    /// In the menu, connected to nothing.
    #[default]
    Menu,
    /// Connecting, or loading a map.
    Loading,
    /// On a server.
    Playing,
    /// A demo plays.
    Demo,
}

/// Where the round is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    /// There is none: the menu, a map loading.
    #[default]
    None,
    /// Its freeze time.
    Freeze,
    Live,
    /// It is over, and the next has not started.
    Over,
}

/// A player on the server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Player {
    /// What everything calls them by, 1 to 32.
    pub number: usize,
    pub name: String,
    pub team: Team,
    pub alive: bool,
    pub frags: i32,
    pub deaths: i32,
    pub ping: i32,
    /// The server says it is a bot.
    pub bot: bool,
    /// 0 without one.
    pub steam_id: u64,
    /// Their userinfo, which the two above were read of.
    info: String,
}

/// A player as the client has them now ([`News::settle`](crate::News::settle)).
#[derive(Debug, Clone, Copy, Default)]
pub struct Seat<'a> {
    pub name: &'a str,
    pub info: &'a str,
    pub team: Team,
    pub alive: bool,
    pub frags: i32,
    pub deaths: i32,
    pub ping: i32,
}

impl Player {
    pub(crate) fn new(number: usize, seat: &Seat) -> Player {
        let mut player = Player { number, ..Player::default() };
        player.update(seat);
        player
    }

    pub(crate) fn update(&mut self, seat: &Seat) {
        if self.name != seat.name {
            seat.name.clone_into(&mut self.name);
        }
        if self.info != seat.info {
            seat.info.clone_into(&mut self.info);
            let info = InfoString::from_raw(seat.info, 512);
            let number = |key: &str| info.get(key).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
            (self.bot, self.steam_id) = (number("*bot") > 0, number("*sid"));
        }
        (self.team, self.alive, self.frags, self.deaths, self.ping) = (seat.team, seat.alive, seat.frags, seat.deaths, seat.ping);
    }
}

/// The game as it is now. A [`Game`](crate::Game) reads as one: `game.map`, `game.health`.
#[derive(Debug, Clone, Default)]
pub struct Now {
    /// Seconds since the game started, and what this frame took of them.
    pub time: f64,
    pub frametime: f64,
    pub link: Link,
    /// Why the last server was left, in the game's words.
    pub left: String,
    /// The map (`de_dust2`), empty in the menu.
    pub map: String,
    /// The server; none in the menu and in a demo.
    pub server: Option<SocketAddrV4>,
    /// A demo is being recorded.
    pub recording: bool,

    pub phase: Phase,
    /// The seconds the round's timer shows, while it does.
    pub time_left: Option<f32>,
    /// Rounds won.
    pub score_t: i32,
    pub score_ct: i32,
    /// When the bomb was planted ([`Now::time`]), while it ticks.
    pub bomb: Option<f64>,
    /// Where it lies, planted or dropped, as far as the server says (to the Terrorists alone).
    pub bomb_at: Option<[f32; 3]>,

    /// The player's own: alive, how much is left, what is in their hands (`ak47`, empty without a
    /// weapon; the rounds in its clip, -1 where it has none, and those besides).
    pub alive: bool,
    pub health: i32,
    pub armor: i32,
    pub money: i32,
    pub weapon: String,
    pub clip: i32,
    pub ammo: i32,
    /// Where they are, how fast they go, where they look (pitch, yaw, roll).
    pub origin: [f32; 3],
    pub velocity: [f32; 3],
    pub angles: [f32; 3],
    pub on_ground: bool,
    pub ducked: bool,

    pub(crate) me: usize,
    pub(crate) players: Vec<Option<Player>>,
}

impl Now {
    /// The player's own number (0 in the menu).
    pub fn me(&self) -> usize {
        self.me
    }

    /// The player's own side.
    pub fn team(&self) -> Team {
        self.player(self.me).map_or(Team::None, |p| p.team)
    }

    /// Player `number`, if there is one.
    pub fn player(&self, number: usize) -> Option<&Player> {
        self.players.get(number)?.as_ref()
    }

    /// Everyone on the server, by their numbers.
    pub fn players(&self) -> impl Iterator<Item = &Player> {
        self.players.iter().flatten()
    }

    /// What player `number` is called, empty for the world.
    pub fn name(&self, number: usize) -> &str {
        self.player(number).map_or("", |p| p.name.as_str())
    }

    /// How fast the player goes over the ground.
    pub fn speed(&self) -> f32 {
        self.velocity[0].hypot(self.velocity[1])
    }

    /// The level is gone, and all there was in it.
    pub(crate) fn leave(&mut self) {
        self.players.clear();
        self.weapon.clear();
        (self.me, self.phase, self.time_left, self.bomb, self.bomb_at) = (0, Phase::None, None, None, None);
        (self.score_t, self.score_ct, self.alive, self.health, self.armor, self.money) = (0, 0, false, 0, 0, 0);
    }
}
