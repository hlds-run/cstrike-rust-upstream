//! Not in the original: the commands made while the connection hangs.
//!
//! `CL_Move` takes a sequence number every frame, heard or not. When a hung connection comes
//! back, the server gets the whole time's commands at once, or counts them as dropped, and
//! ReHLDS bans for that ("move commands flooding (burst)"). So once the server has acknowledged
//! nothing new for a while, frames share a command and only a few are made a second.

/// Seconds without a new acknowledgement, over the send and update intervals, that make a hang.
const GRACE: f64 = 0.2;
/// Seconds between the commands made in a hang: a quarter of its length, within these; the
/// longest while nothing at all comes from the server either.
const GAP: (f64, f64) = (0.25, 1.0);
const SILENT_GAP: f64 = 5.0;
/// Seconds of a hang the player is still predicted for; the original stops after 63
/// unacknowledged commands, about as long at its frame rate.
pub(super) const PREDICTED: f64 = 0.6;
/// The `msec` of a shared command at most: the longest frame the original makes one of.
pub(super) const MAX_MSEC: u8 = 250;

/// The acknowledgements as they come, and the last command made.
#[derive(Default)]
pub(super) struct Hang {
    acked: u32,
    acked_at: f64,
    command_at: f64,
}

impl Hang {
    /// The server's latest acknowledged command, each frame.
    pub fn acknowledged(&mut self, sequence: u32, now: f64) {
        if sequence != self.acked {
            self.acked = sequence;
            self.acked_at = now;
        }
    }

    /// How long nothing newer than `sequence` has been acknowledged, once that is a hang;
    /// `interval` is what the send and update rates put between two acknowledgements.
    pub fn quiet(&self, sequence: u32, now: f64, interval: f64) -> Option<f64> {
        let quiet = now - self.acked_at;
        (sequence == self.acked && quiet > GRACE + interval).then_some(quiet)
    }

    /// Whether this frame's command waits for the next frames' time, `quiet` into a hang, the
    /// server last heard at `heard`; otherwise it is made now.
    pub fn waits(&mut self, quiet: Option<f64>, heard: f64, now: f64) -> bool {
        let longest = if now - heard > GAP.1 { SILENT_GAP } else { GAP.1 };
        let waits = quiet.is_some_and(|q| now - self.command_at < (q * 0.25).clamp(GAP.0, longest));
        if !waits {
            self.command_at = now;
        }
        waits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f64 = 1.0 / 101.0;

    /// Commands made in `frames` from `from` on, the server acknowledging what `ack` says and
    /// last heard `silent` seconds before each.
    fn commands(hang: &mut Hang, from: f64, frames: u32, silent: f64, ack: impl Fn(u32) -> u32) -> u32 {
        let mut made = 0;
        for frame in 0..frames {
            let now = from + f64::from(frame) * FRAME;
            let sequence = ack(frame);
            hang.acknowledged(sequence, now);
            let quiet = hang.quiet(sequence, now, 2.0 * FRAME);
            made += u32::from(!hang.waits(quiet, now - silent, now));
        }
        made
    }

    #[test]
    fn a_hang_adds_few_commands_and_ends_with_an_acknowledgement() {
        let mut hang = Hang::default();
        // Acknowledgements every tenth frame, as a slow server's: a command every frame.
        assert_eq!(commands(&mut hang, 1.0, 505, 0.0, |f| 100 + f / 10), 505);
        // A minute's hang, up to cl_timeout, was 6060 commands.
        let made = commands(&mut hang, 10.0, 6060, 2.0, |_| 1000);
        assert!((30..=60).contains(&made), "{made}");
        // The server heard again, still acknowledging nothing: a command at once.
        assert_eq!(commands(&mut hang, 71.5, 1, 0.0, |_| 1000), 1);
        assert_eq!(commands(&mut hang, 72.0, 101, 0.0, |f| 2000 + f), 101);
    }
}
