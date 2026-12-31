//! The engine's clock and its frame limiter (`CEngine::Frame`, `Host_FilterTime`), and the time
//! its frames take (`host_speeds`, `host_profile`).

use std::time::{Duration, Instant};

/// How long an app that is not active waits (for input) before its next loop iteration.
const INACTIVE_WAIT: Duration = Duration::from_millis(20);
/// The longest step of a host frame.
const LONGEST_FRAME: f64 = 0.25;
/// How many of its calls `host_profile` averages over.
const PROFILED: u32 = 1000;

/// How the host frames step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Step {
    /// `host_framerate`: every loop iteration is a frame of that many seconds.
    Fixed(f64),
    /// `timedemo`: every loop iteration is a frame, of the time gone by.
    Free,
    /// At most this many frames a second.
    Limited(f64),
}

#[derive(Debug)]
pub(super) struct Clock {
    /// `realtime` / `oldrealtime` (`Host_FilterTime`), and `host_frametime`.
    pub realtime: f64,
    oldrealtime: f64,
    pub frametime: f64,
    /// The engine's start, which `Sys_FloatTime` counts from.
    pub start: Instant,
    /// `CEngine::Frame`'s previous `Sys_FloatTime` (every loop iteration, frame or not).
    last_loop: Instant,
    /// `host_speeds`' end stamp of the previous host frame.
    pub speeds_prev_end: Instant,
    /// `host_profile`'s call count and summed seconds since its last print.
    profile: (u32, f64),
}

impl Clock {
    pub(super) fn new(now: Instant) -> Clock {
        // Sys_FloatTime counts from start-up, so the first frame's `host` spans it.
        Clock { realtime: 0.0, oldrealtime: 0.0, frametime: 0.0, start: now, last_loop: now, speeds_prev_end: now, profile: (0, 0.0) }
    }

    /// A loop iteration at `now`: `realtime` advances by its elapsed time (scaled by
    /// `timescale`) whether or not a host frame runs; `true` when one does, with `frametime` set.
    pub(super) fn filter(&mut self, now: Instant, timescale: f64, step: Step) -> bool {
        let dt = (now - self.last_loop).as_secs_f64();
        self.last_loop = now;
        if let Step::Fixed(framerate) = step {
            self.realtime += timescale * framerate;
            self.frametime = timescale * framerate;
            return true;
        }
        self.realtime += dt * timescale;
        if let Step::Limited(fps) = step
            && self.realtime - self.oldrealtime < timescale / (fps + 0.5)
        {
            return false;
        }
        self.frametime = (self.realtime - self.oldrealtime).min(LONGEST_FRAME);
        self.oldrealtime = self.realtime;
        true
    }

    /// When the next loop iteration is due: an app that is not `active` waits (input wakes it
    /// sooner); an active one spins, here until the limiter would let the next frame through.
    pub(super) fn next_loop(&self, active: bool, timescale: f64, step: Step) -> Instant {
        if !active {
            return self.last_loop + INACTIVE_WAIT;
        }
        match step {
            Step::Limited(fps) if timescale > 0.0 => {
                let due = timescale / (fps + 0.5) - (self.realtime - self.oldrealtime);
                self.last_loop + Duration::from_secs_f64((due / timescale).max(0.0))
            }
            _ => self.last_loop,
        }
    }

    /// `host_profile`: a call that took `elapsed`; each [`PROFILED`] of them their average in
    /// milliseconds.
    pub(super) fn profiled(&mut self, elapsed: Duration) -> Option<i32> {
        self.profile.0 += 1;
        self.profile.1 += elapsed.as_secs_f64();
        if self.profile.0 < PROFILED {
            return None;
        }
        let (calls, seconds) = std::mem::take(&mut self.profile);
        Some((seconds * 1000.0 / f64::from(calls)) as i32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// The milliseconds of `clock`'s frames over `ms` loop iterations a millisecond apart.
    fn frames(clock: &mut Clock, ms: u32, timescale: f64, step: Step) -> Vec<u32> {
        let start = clock.last_loop;
        (1..=ms).filter(|&k| clock.filter(start + MS * k, timescale, step)).collect()
    }

    #[test]
    fn the_limiter_lets_a_frame_through_once_its_time_is_up_and_loses_none() {
        let mut clock = Clock::new(Instant::now());
        // 100 fps are frames 1/100.5 s (9.95 ms) apart: every tenth iteration.
        assert_eq!(frames(&mut clock, 35, 1.0, Step::Limited(100.0)), [10, 20, 30]);
        assert!((clock.frametime - 0.010).abs() < 1e-9);
        assert!((clock.realtime - 0.035).abs() < 1e-9, "the clock runs between the frames too");
        // The five gone by since the last one count for the next, due when it is: 9.95 ms after it.
        let due = clock.next_loop(true, 1.0, Step::Limited(100.0)) - clock.last_loop;
        assert!((due.as_secs_f64() - (1.0 / 100.5 - 0.005)).abs() < 1e-6, "{due:?}");
        assert_eq!(frames(&mut clock, 5, 1.0, Step::Limited(100.0)), [5]);
    }

    #[test]
    fn a_long_stall_is_one_frame_no_longer_than_a_quarter_second() {
        let mut clock = Clock::new(Instant::now());
        assert!(clock.filter(clock.last_loop + MS * 3000, 1.0, Step::Limited(100.0)));
        assert_eq!(clock.frametime, 0.25);
        assert!((clock.realtime - 3.0).abs() < 1e-9);
        assert!(frames(&mut clock, 9, 1.0, Step::Limited(100.0)).is_empty(), "it is not made up for");
    }

    #[test]
    fn a_fixed_step_and_a_timed_demo_run_every_iteration() {
        let mut clock = Clock::new(Instant::now());
        assert_eq!(frames(&mut clock, 3, 0.5, Step::Fixed(0.02)), [1, 2, 3]);
        assert!((clock.realtime - 0.03).abs() < 1e-9, "the step, scaled, not the time gone by");
        assert_eq!(clock.next_loop(true, 1.0, Step::Fixed(0.02)), clock.last_loop);
        assert_eq!(frames(&mut clock, 3, 1.0, Step::Free), [1, 2, 3]);
        assert_eq!(clock.next_loop(true, 1.0, Step::Free), clock.last_loop);
        // Not active, it waits whatever the step.
        assert_eq!(clock.next_loop(false, 1.0, Step::Free), clock.last_loop + INACTIVE_WAIT);
    }

    #[test]
    fn the_profile_is_the_average_of_a_thousand_calls_and_starts_over() {
        let mut clock = Clock::new(Instant::now());
        let took = Duration::from_micros(4500);
        for _ in 0..2 {
            assert!((1..PROFILED).all(|_| clock.profiled(took).is_none()));
            assert_eq!(clock.profiled(took), Some(4));
        }
    }
}
