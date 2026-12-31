//! A frag counter: the example of a plugin. Your kills on the map in a corner of the screen, with
//! the headshots among them and those of this round; what it says, where and how big is set in
//! the launcher or on the pause menu.
//!
//! `cargo build -p frags --release` makes the plugin; in dev mode (the launcher's Plugins page)
//! the running game takes the new build in at once.

use cstrike_engine::prelude::*;

#[derive(Default)]
struct Frags {
    kills: u32,
    headshots: u32,
    /// Those of this round.
    round: u32,
}

cstrike_engine::plugin!(Frags, "Frag counter", "Your kills on the map, in a corner of the screen");

impl Plugin for Frags {
    fn setup(&self, my: &mut Setup) {
        my.switch("show", "Show the counter", true);
        my.choice("corner", "Corner", &["Left", "Right"], 1);
        my.slider("size", "Text size", 14.0..=48.0, 24.0);
        my.text("label", "Label", "Frags");
        my.command("reset");
    }

    fn on_kill(&mut self, game: &Game, kill: &Kill) {
        if kill.killer == game.me() && kill.victim != game.me() {
            self.kills += 1;
            self.round += 1;
            self.headshots += u32::from(kill.headshot);
        }
    }

    fn on_round(&mut self, _game: &Game, round: Round) {
        if round == Round::Started {
            self.round = 0;
        }
    }

    fn on_connection(&mut self, game: &Game, _was: Link) {
        if game.link == Link::Loading {
            *self = Frags::default();
        }
    }

    /// `frags_reset` in the console.
    fn on_command(&mut self, game: &Game, _name: &str, _args: &[String]) {
        *self = Frags::default();
        game.print("The frags are counted anew");
    }

    fn on_draw(&mut self, draw: &mut Draw) {
        if !draw.is_on("show") {
            return;
        }
        let text = format!("{}: {} (headshots {}, this round {})", draw.string("label"), self.kills, self.headshots, self.round);
        let style = Style::new(draw.whole("size")).bold().color(YELLOW);
        if draw.whole("corner") == 0 {
            draw.styled(&style, 24, 240, text);
        } else {
            draw.styled(&style.right(), draw.width() - 24, 240, text);
        }
    }

    /// What a new build of it goes on from while the game runs.
    fn keep(&mut self) -> Vec<u8> {
        [self.kills, self.headshots, self.round].iter().flat_map(|n| n.to_le_bytes()).collect()
    }

    fn restore(&mut self, kept: &[u8]) {
        let (numbers, _) = kept.as_chunks::<4>();
        if let [kills, headshots, round] = numbers {
            *self = Frags { kills: u32::from_le_bytes(*kills), headshots: u32::from_le_bytes(*headshots), round: u32::from_le_bytes(*round) };
        }
    }
}
