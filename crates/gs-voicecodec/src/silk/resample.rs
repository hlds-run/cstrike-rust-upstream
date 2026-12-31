//! SILK's own resampler, for its internal rates into 12 kHz: 8 kHz doubled and interpolated,
//! 16 and 24 kHz low-passed and interpolated down.

use super::math::{round, sat16, smlawb, smulbb, smulwb, smulww};
use super::tables::{DOWN_1_2, DOWN_3_4, FRACTIONAL_FIR, UP2_EVEN, UP2_NOTCH, UP2_ODD};

/// Input samples filtered at once: 10 ms at 24 kHz the most.
const BATCH_MAX: usize = 240;
/// The interpolation filters' lengths, up and down.
const UP: usize = 6;
const DOWN: usize = 12;

#[derive(Debug, Clone, Default)]
pub struct Resampler {
    /// Input rate (Hz), 0 before the first.
    from: i32,
    /// Input samples a step of the output is (Q16; of the doubled input, going up).
    step_q16: i32,
    filter: [i32; UP],
    /// The end of the filtered input the next interpolation starts from.
    up: [i16; UP],
    down: [i32; DOWN],
}

impl Resampler {
    /// Started afresh for input at `from` Hz, output at `to`.
    pub fn start(&mut self, from: i32, to: i32) {
        *self = Self { from, step_q16: step(from, to), ..Self::default() };
    }

    /// `input` resampled onto the end of `out`.
    pub fn run(&mut self, input: &[i16], out: &mut Vec<i16>) {
        let batch = (self.from / 100) as usize;
        for part in input.chunks(batch.clamp(1, BATCH_MAX)) {
            match self.from {
                8000 => self.up(part, out),
                16000 => self.down(part, &DOWN_3_4, 3, out),
                _ => self.down(part, &DOWN_1_2, 1, out),
            }
        }
    }

    fn down(&mut self, input: &[i16], coefficients: &[i32], phases: usize, out: &mut Vec<i16>) {
        let mut buffer = [0i32; DOWN + BATCH_MAX];
        let (state, _) = self.filter.split_at_mut(2);
        down(input, coefficients, phases, self.step_q16, state, &mut self.down, &mut buffer, |s| out.push(s));
    }

    fn up(&mut self, input: &[i16], out: &mut Vec<i16>) {
        let mut buffer = [0i16; UP + 2 * BATCH_MAX];
        buffer[..UP].copy_from_slice(&self.up);
        let n = 2 * input.len();
        for (&s, pair) in input.iter().zip(buffer[UP..].chunks_exact_mut(2)) {
            let s = i32::from(s) << 10;
            let [a, b, c, d, notch_odd, notch_even] = &mut self.filter;
            pair[0] = half_band(s, a, b, &UP2_EVEN, notch_even, *notch_odd);
            pair[1] = half_band(s, c, d, &UP2_ODD, notch_odd, *notch_even);
        }
        for at in (0..(n as i32) << 16).step_by(self.step_q16 as usize) {
            let phase = smulwb(at & 0xFFFF, 144) as usize;
            let window = &buffer[(at >> 16) as usize..][..UP];
            let (left, right) = (&FRACTIONAL_FIR[phase], &FRACTIONAL_FIR[143 - phase]);
            let taps = left.iter().chain(right.iter().rev());
            let sum = window.iter().zip(taps).fold(0i32, |sum, (&s, &t)| sum.wrapping_add(smulbb(i32::from(s), t)));
            out.push(sat16(round(sum, 15)));
        }
        self.up.copy_from_slice(&buffer[n..n + UP]);
    }
}

/// Input samples (Q16) an output one is, of the input doubled when going up.
pub fn step(from: i32, to: i32) -> i32 {
    let doubled = i32::from(from < to);
    let mut step = ((from << (14 + doubled)) / to) << 2;
    // Never less than the ratio, so that no more samples come out than there is room for.
    while smulww(step, to) < from << doubled {
        step += 1;
    }
    step
}

/// `input` low-passed and interpolated `step_q16` samples apart: by the two feedback
/// `coefficients` with their `state`, then by the FIR of `phases` halves behind them, which
/// starts from `tail`, the filtered input before. `buffer` is for both.
#[allow(clippy::too_many_arguments, reason = "the two codecs' filters differ in all of them")]
pub fn down(input: &[i16], coefficients: &[i32], phases: usize, step_q16: i32, state: &mut [i32], tail: &mut [i32], buffer: &mut [i32], mut out: impl FnMut(i16)) {
    let (feedback, fir) = coefficients.split_at(2);
    let taps = tail.len();
    buffer[..taps].copy_from_slice(tail);
    for (&s, b) in input.iter().zip(&mut buffer[taps..]) {
        *b = state[0].wrapping_add(i32::from(s) << 8);
        let fed = *b << 2;
        state[0] = smlawb(state[1], fed, feedback[0]);
        state[1] = smulwb(fed, feedback[1]);
    }
    let half = taps / 2;
    for at in (0..(input.len() as i32) << 16).step_by(step_q16 as usize) {
        let window = &buffer[(at >> 16) as usize..][..taps];
        let sum = if phases == 1 {
            (0..half).fold(0, |sum, i| smlawb(sum, window[i].wrapping_add(window[taps - 1 - i]), fir[i]))
        } else {
            let phase = smulwb(at & 0xFFFF, phases as i32) as usize;
            let (left, right) = (&fir[half * phase..][..half], &fir[half * (phases - 1 - phase)..][..half]);
            let first = (0..half).fold(0, |sum, i| smlawb(sum, window[i], left[i]));
            (0..half).fold(first, |sum, i| smlawb(sum, window[taps - 1 - i], right[i]))
        };
        out(sat16(round(sum, 6)));
    }
    tail.copy_from_slice(&buffer[input.len()..][..taps]);
}

/// One of the doubled samples (`SKP_Silk_resampler_private_up2_HQ`): two all-pass sections with
/// their states `a` and `b`, then the notch, whose two states the even and odd samples share.
fn half_band(s: i32, a: &mut i32, b: &mut i32, sections: &[i32; 2], own: &mut i32, other: i32) -> i16 {
    let x = smulwb(s.wrapping_sub(*a), sections[0]);
    let first = a.wrapping_add(x);
    *a = s.wrapping_add(x);
    let y = first.wrapping_sub(*b);
    let x = smlawb(y, y, sections[1]);
    let second = b.wrapping_add(x);
    *b = first.wrapping_add(x);
    let notched = smlawb(smlawb(second, *own, UP2_NOTCH[2]), other, UP2_NOTCH[1]);
    let out = smlawb(notched, other, UP2_NOTCH[0]);
    *own = notched.wrapping_sub(*own);
    sat16(smlawb(256, out, UP2_NOTCH[3]) >> 9)
}
