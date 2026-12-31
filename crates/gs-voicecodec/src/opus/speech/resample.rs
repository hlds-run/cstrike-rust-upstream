//! The speech layer's resampler into 12 kHz (`silk_resampler`): 8 kHz doubled and interpolated,
//! 12 kHz delayed alike, 16 kHz low-passed and interpolated down.

use super::tables::{DOWN_3_4, FRACTIONAL_FIR, UP2_EVEN, UP2_ODD};
use crate::silk::math::{round, sat16, smlawb, smulbb, smulwb};
use crate::silk::resample::{down, step};

/// The input is filtered 10 ms at once, 16 kHz the most.
const BATCH_MAX: usize = 160;
/// The interpolation filters' lengths, up and down.
const UP: usize = 8;
const DOWN: usize = 18;
/// The longest delay.
const DELAY_MAX: usize = 9;

#[derive(Debug, Clone, Default)]
pub struct Resampler {
    /// Input rate, 0 before the first.
    khz: usize,
    /// Input samples a step of the output is (Q16; of the doubled input, going up).
    step_q16: i32,
    /// The last input samples, which come out with the next; how many brings every rate to the
    /// same delay.
    delay: [i16; DELAY_MAX],
    delayed: usize,
    filter: [i32; 6],
    /// The end of the filtered input the next interpolation starts from.
    up: [i16; UP],
    down: [i32; DOWN],
}

impl Resampler {
    /// Started afresh for input at `khz`.
    pub fn start(&mut self, khz: i32) {
        let delayed = match khz {
            8 => 0,
            12 => DELAY_MAX,
            _ => 3,
        };
        *self = Self { khz: khz as usize, step_q16: step(khz * 1000, 12000), delayed, ..Self::default() };
    }

    /// `input` (10 ms or more) resampled into `out`, which is as long.
    pub fn run(&mut self, input: &[i16], out: &mut [i16]) {
        // The first millisecond begins with what was kept back.
        let mut first = [0i16; 16];
        let first = &mut first[..self.khz];
        let fresh = self.khz - self.delayed;
        first[..self.delayed].copy_from_slice(&self.delay[..self.delayed]);
        first[self.delayed..].copy_from_slice(&input[..fresh]);
        let (rest, kept) = input[fresh..].split_at(input.len() - self.khz);
        self.delay[..self.delayed].copy_from_slice(kept);
        let mut out = out.iter_mut();
        self.part(first, &mut out);
        for part in rest.chunks(10 * self.khz) {
            self.part(part, &mut out);
        }
    }

    fn part(&mut self, input: &[i16], out: &mut std::slice::IterMut<'_, i16>) {
        match self.khz {
            8 => self.up(input, out),
            12 => out.zip(input).for_each(|(o, &s)| *o = s),
            _ => {
                let mut buffer = [0i32; DOWN + BATCH_MAX];
                let (state, _) = self.filter.split_at_mut(2);
                down(input, &DOWN_3_4, 3, self.step_q16, state, &mut self.down, &mut buffer, |s| {
                    if let Some(o) = out.next() {
                        *o = s;
                    }
                });
            }
        }
    }

    fn up(&mut self, input: &[i16], out: &mut std::slice::IterMut<'_, i16>) {
        let mut buffer = [0i16; UP + 2 * BATCH_MAX];
        buffer[..UP].copy_from_slice(&self.up);
        let n = 2 * input.len();
        let (even, odd) = self.filter.split_at_mut(3);
        for (&s, pair) in input.iter().zip(buffer[UP..].chunks_exact_mut(2)) {
            pair[0] = half_band(i32::from(s) << 10, even, &UP2_EVEN);
            pair[1] = half_band(i32::from(s) << 10, odd, &UP2_ODD);
        }
        for (at, o) in (0..(n as i32) << 16).step_by(self.step_q16 as usize).zip(out) {
            let phase = smulwb(at & 0xFFFF, 12) as usize;
            let window = &buffer[(at >> 16) as usize..][..UP];
            let taps = FRACTIONAL_FIR[phase].iter().chain(FRACTIONAL_FIR[11 - phase].iter().rev());
            let sum = window.iter().zip(taps).fold(0i32, |sum, (&s, &t)| sum.wrapping_add(smulbb(i32::from(s), t)));
            *o = sat16(round(sum, 15));
        }
        self.up.copy_from_slice(&buffer[n..n + UP]);
    }
}

/// One of the doubled samples (`silk_resampler_private_up2_HQ`): three all-pass sections.
fn half_band(s: i32, state: &mut [i32], sections: &[i32; 3]) -> i16 {
    let mut value = s;
    for (i, (state, &c)) in state.iter_mut().zip(sections).enumerate() {
        let y = value.wrapping_sub(*state);
        // The last coefficient is one less than itself, to fit.
        let x = if i == 2 { smlawb(y, y, c) } else { smulwb(y, c) };
        let next = state.wrapping_add(x);
        *state = value.wrapping_add(x);
        value = next;
    }
    sat16(round(value, 10))
}
