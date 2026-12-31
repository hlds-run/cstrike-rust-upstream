//! The harness's scripted input (`--exec`, `--hold`, `--key`, `--shot`, …), on the clock of the
//! game entered.

use std::collections::VecDeque;
use std::path::PathBuf;

use super::{GameOptions, ScriptedMouse};

/// What is due of the script in a frame.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Act {
    /// Console text.
    Console(String),
    /// A press and release of an engine key.
    Key(u8),
    /// A character typed.
    Type(char),
    Mouse(i32, i32, ScriptedMouse),
}

/// A `+command` held from one time to another.
#[derive(Debug)]
struct Hold {
    command: &'static str,
    from: f64,
    to: f64,
    /// Not yet down, down, let go.
    phase: u8,
}

/// The script: what is left of it to do, each list in order.
#[derive(Debug, Default)]
pub(super) struct Script {
    /// When (`realtime`) the game was entered; its times but `launch_shots`' count from there.
    entered: Option<f64>,
    /// Console commands, one a second, the next at `next_command_at` (`realtime`).
    commands: VecDeque<String>,
    next_command_at: f64,
    holds: Vec<Hold>,
    /// View angles: pitch and yaw.
    looks: Vec<(f64, (f32, f32))>,
    keys: Vec<(f64, u8)>,
    typed: Vec<(f64, char)>,
    clicks: Vec<(f64, (i32, i32, ScriptedMouse))>,
    /// Screenshots, and those by the seconds after launch.
    shots: Vec<(f64, PathBuf)>,
    launch_shots: Vec<(f64, PathBuf)>,
    quit_after: Option<f64>,
}

impl Script {
    /// The script `opts` give, taken out of them.
    pub(super) fn new(opts: &mut GameOptions) -> Script {
        Script {
            entered: None,
            commands: std::mem::take(&mut opts.commands).into(),
            next_command_at: 0.0,
            holds: std::mem::take(&mut opts.holds).into_iter().map(|(command, from, to)| Hold { command, from, to, phase: 0 }).collect(),
            looks: std::mem::take(&mut opts.looks).into_iter().map(|(at, pitch, yaw)| (at, (pitch, yaw))).collect(),
            keys: std::mem::take(&mut opts.keys),
            typed: std::mem::take(&mut opts.typed),
            clicks: std::mem::take(&mut opts.clicks).into_iter().map(|(at, x, y, button)| (at, (x, y, button))).collect(),
            shots: std::mem::take(&mut opts.shots),
            launch_shots: std::mem::take(&mut opts.launch_shots),
            quit_after: opts.quit_after,
        }
    }

    /// The game is entered at `now` (`realtime`); the first command follows a second after.
    pub(super) fn enter(&mut self, now: f64) {
        self.entered = Some(now);
        self.next_command_at = now + 1.0;
    }

    /// The view angles (pitch, yaw) due at `now`: the last ones, when several are.
    pub(super) fn look(&mut self, now: f64) -> Option<(f32, f32)> {
        due(&mut self.looks, now - self.entered?).last()
    }

    /// The input due at `now`, in the order it goes in.
    pub(super) fn input(&mut self, now: f64) -> Vec<Act> {
        let Some(entered) = self.entered else { return Vec::new() };
        let mut acts = Vec::new();
        if now >= self.next_command_at
            && let Some(command) = self.commands.pop_front()
        {
            log::info!("console: {command}");
            acts.push(Act::Console(format!("{command}\n")));
            self.next_command_at = now + 1.0;
        }
        let t = now - entered;
        for hold in &mut self.holds {
            if hold.phase == 0 && t >= hold.from {
                acts.push(Act::Console(format!("+{}\n", hold.command)));
                hold.phase = 1;
            }
            if hold.phase == 1 && t >= hold.to {
                acts.push(Act::Console(format!("-{}\n", hold.command)));
                hold.phase = 2;
            }
        }
        acts.extend(due(&mut self.keys, t).map(Act::Key));
        acts.extend(due(&mut self.typed, t).map(Act::Type));
        acts.extend(due(&mut self.clicks, t).map(|(x, y, button)| Act::Mouse(x, y, button)));
        acts
    }

    /// The screenshots due at `now`.
    pub(super) fn shots(&mut self, now: f64) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = due(&mut self.launch_shots, now).collect();
        if let Some(entered) = self.entered {
            paths.extend(due(&mut self.shots, now - entered));
        }
        paths
    }

    /// The script ends the game at `now`.
    pub(super) fn quits(&self, now: f64) -> bool {
        self.entered.zip(self.quit_after).is_some_and(|(entered, after)| now - entered >= after)
    }
}

/// The first of `list` that are due at `t`, taken off it.
fn due<T>(list: &mut Vec<(f64, T)>, t: f64) -> impl Iterator<Item = T> {
    let n = list.iter().take_while(|(at, _)| t >= *at).count();
    list.drain(..n).map(|(_, what)| what)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn console(acts: &[Act]) -> Vec<&str> {
        acts.iter().map(|a| if let Act::Console(text) = a { text.trim_end() } else { "" }).collect()
    }

    #[test]
    fn nothing_goes_in_before_the_game_is_entered_and_then_a_command_a_second() {
        let mut script = Script { commands: ["jointeam 2", "slot1"].map(str::to_owned).into(), keys: vec![(0.0, 27)], quit_after: Some(3.0), ..Script::default() };
        assert_eq!(script.input(100.0), []);
        assert!(!script.quits(100.0));
        script.enter(100.0);
        assert_eq!(script.input(100.5), [Act::Key(27)]);
        assert_eq!(console(&script.input(101.0)), ["jointeam 2"]);
        assert_eq!(script.input(101.9), []);
        assert_eq!(console(&script.input(102.25)), ["slot1"]);
        assert_eq!(script.input(110.0), []);
        assert!(!script.quits(102.9) && script.quits(103.0));
    }

    #[test]
    fn a_held_command_goes_down_and_up_once_even_within_one_frame() {
        let hold = |command, from, to| Hold { command, from, to, phase: 0 };
        let mut script = Script { holds: vec![hold("forward", 1.0, 2.0), hold("duck", 1.5, 1.6)], ..Script::default() };
        script.enter(10.0);
        assert_eq!(console(&script.input(11.0)), ["+forward"]);
        assert_eq!(script.input(11.2), []);
        assert_eq!(console(&script.input(12.0)), ["-forward", "+duck", "-duck"]);
        assert_eq!(script.input(20.0), []);
    }

    #[test]
    fn what_came_due_together_goes_in_together_the_last_look_alone() {
        let click = (0.2, (5, 6, ScriptedMouse::Left));
        let mut script = Script { looks: vec![(0.1, (1.0, 2.0)), (0.2, (3.0, 4.0)), (0.9, (5.0, 6.0))], keys: vec![(0.1, 9), (0.3, 13)], typed: vec![(0.2, 'a')], clicks: vec![click], ..Script::default() };
        assert_eq!(script.look(50.0), None);
        script.enter(50.0);
        assert_eq!(script.look(50.25), Some((3.0, 4.0)));
        assert_eq!(script.look(50.25), None);
        assert_eq!(script.input(50.25), [Act::Key(9), Act::Type('a'), Act::Mouse(5, 6, ScriptedMouse::Left)]);
        assert_eq!(script.input(50.5), [Act::Key(13)]);
    }

    #[test]
    fn screenshots_count_from_the_launch_or_from_entering_the_game() {
        let path = |name: &str| PathBuf::from(name);
        let mut script = Script { launch_shots: vec![(5.0, path("menu"))], shots: vec![(1.0, path("spawn")), (2.0, path("later"))], ..Script::default() };
        assert!(script.shots(4.0).is_empty());
        assert_eq!(script.shots(5.0), [path("menu")]);
        script.enter(20.0);
        assert_eq!(script.shots(21.5), [path("spawn")]);
        assert_eq!(script.shots(22.0), [path("later")]);
    }
}
