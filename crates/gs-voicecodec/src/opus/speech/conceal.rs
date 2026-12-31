//! A frame of speech that did not come: the last ones carried on and faded (`silk_PLC`), with
//! noise like the talker's background under them (`silk_CNG`).

use super::envelope::{inverse_gain, prediction};
use super::params::Control;
use super::{FRAME_MAX, HALF, LTP, ORDER_MAX, SUBFRAME_MAX, Signal, Speech, lags, long_term, scaled, short_term};
use crate::silk::lpc::{Filter, whiten, widen};
use crate::silk::math::{inverse_q, rand, round, sat16, smlawb, smulbb, smulwb, smulww, sqrt};

/// How a lost frame is made up (`silk_PLC_struct`). There is always a good frame before the
/// first lost one, at the same rate.
#[derive(Debug, Clone, Default)]
pub struct Concealment {
    khz: i32,
    /// Pitch lag (Q8 samples).
    lag_q8: i32,
    taps_q14: [i16; LTP],
    filter: Filter,
    seed: i32,
    noise_q14: i16,
    ltp_scale_q14: i32,
    /// The last good frame's: the gains of its last two subframes, and its shape.
    gains_q16: [i32; HALF],
    subframe: usize,
    subframes: usize,
    /// Whether the last frame was made up, and its energy and that one's shift.
    glue: bool,
    energy: (i32, i32),
}

/// The background noise's estimate (`silk_CNG_struct`).
#[derive(Debug, Clone)]
pub struct Background {
    khz: i32,
    excitation_q14: [i32; FRAME_MAX],
    nlsf: [i32; ORDER_MAX],
    past_q14: [i32; ORDER_MAX],
    gain_q16: i32,
    seed: i32,
}

impl Default for Background {
    fn default() -> Self {
        Self { khz: 0, excitation_q14: [0; FRAME_MAX], nlsf: [0; ORDER_MAX], past_q14: [0; ORDER_MAX], gain_q16: 0, seed: 3_176_576 }
    }
}

/// The long-term taps' gain held between 0.7 and 0.95 (Q14).
const GAIN_Q14: (i32, i32) = (11469, 15565);
/// The excitation's end the made-up noise is taken from.
const NOISE: usize = 128;

impl Speech {
    /// Keeps what a lost next frame would be made of (`silk_PLC_update`).
    pub(super) fn remember(&mut self, c: &Control) {
        self.signal = c.signal;
        let (khz, subframes, subframe) = (self.khz, self.subframes, self.subframe as i32);
        let plc = &mut self.concealment;
        if khz != plc.khz {
            (plc.khz, plc.lag_q8) = (khz, (self.frame as i32) << 7);
        }
        plc.taps_q14 = [0; LTP];
        if c.signal == Signal::Voiced {
            // The strongest taps of the subframes the last pitch period is in.
            let mut most = 0;
            for j in (0..subframes).take_while(|&j| (j as i32) * subframe < c.lags[subframes - 1]) {
                let gain = c.taps_q14[subframes - 1 - j].iter().map(|&t| i32::from(t)).sum();
                if gain > most {
                    most = gain;
                    plc.lag_q8 = c.lags[subframes - 1 - j] << 8;
                }
            }
            let (least, highest) = GAIN_Q14;
            let (scale, shift) = if most < least {
                ((least << 10) / most.max(1), 10)
            } else if most > highest {
                ((highest << 14) / most.max(1), 14)
            } else {
                (1 << 10, 10)
            };
            plc.taps_q14[LTP / 2] = (smulbb(most, scale) >> shift) as i16;
        } else {
            plc.lag_q8 = (khz * 18) << 8;
        }
        plc.filter = c.filters[1];
        plc.ltp_scale_q14 = c.ltp_scale_q14;
        plc.gains_q16.copy_from_slice(&c.gains_q16[subframes - HALF..subframes]);
        (plc.subframe, plc.subframes) = (self.subframe, subframes);
    }

    /// A lost frame made up into `out`; its pitch lag (`silk_PLC_conceal`).
    pub(super) fn conceal(&mut self, out: &mut [i16]) -> i32 {
        let (subframe, order, memory) = (self.subframe, self.order, 20 * self.khz as usize);
        let plc = &mut self.concealment;
        let gains_q10 = plc.gains_q16.map(|g| g >> 6);
        if self.after_reset {
            plc.filter = [0; ORDER_MAX];
        }

        // Noise from the quieter of the last two subframes' excitation.
        let end = |k: usize| {
            let mut end = [0i16; SUBFRAME_MAX];
            for (e, &x) in end[..subframe].iter_mut().zip(&self.excitation_q14[(self.subframes - HALF + k) * subframe..]) {
                *e = sat16(smulww(x, gains_q10[k]) >> 8);
            }
            energy(&end[..subframe])
        };
        let ((first, first_shift), (second, second_shift)) = (end(0), end(1));
        let quieter = first >> second_shift < second >> first_shift;
        let from = ((plc.subframes - usize::from(quieter)) * plc.subframe).saturating_sub(NOISE);
        let noise = &self.excitation_q14[from..from + NOISE];

        let later = self.lost > 0;
        let voiced = self.signal == Signal::Voiced;
        let fade_q15 = if later { 31130 } else { 32440 };
        let mut noise_fade_q15 = match (voiced, later) {
            (true, false) => 31130,
            (true, true) => 26214,
            (false, false) => 32440,
            (false, true) => 29491,
        };
        widen(&mut plc.filter[..order], 64881);
        let filter = plc.filter;
        let filter = &filter[..order];
        let mut noise_q14 = plc.noise_q14;
        if !later {
            noise_q14 = 1 << 14;
            if voiced {
                noise_q14 = plc.taps_q14.iter().fold(noise_q14, |n, &t| n.wrapping_sub(t)).max(3277);
                noise_q14 = (smulbb(i32::from(noise_q14), plc.ltp_scale_q14) >> 14) as i16;
            } else {
                // Less noise the more the filter would amplify it.
                let scale = inverse_gain(filter).clamp((1 << 30) >> 8, (1 << 30) >> 3) << 3;
                noise_fade_q15 = smulwb(scale, noise_fade_q15) >> 14;
            }
        }

        // The output so far through the filter's inverse, then the pitch repeated.
        let (shortest, longest) = lags(self.khz);
        let mut lag = round(plc.lag_q8, 8).clamp(shortest, longest);
        let from = memory - lag as usize - order - LTP / 2;
        let mut whitened = [0i16; FRAME_MAX];
        whiten(&self.out[from..memory], filter, &mut whitened[from..memory]);
        let inverse_q30 = inverse_q(plc.gains_q16[1], 46).min(i32::MAX >> 1);
        let mut ltp_q14 = [0i32; 2 * FRAME_MAX];
        for (l, &w) in ltp_q14[from + order..memory].iter_mut().zip(&whitened[from + order..memory]) {
            *l = smulwb(inverse_q30, i32::from(w));
        }
        for k in 0..self.subframes {
            for at in memory + k * subframe..memory + (k + 1) * subframe {
                let harmonic = long_term(&ltp_q14, at, lag, &plc.taps_q14);
                plc.seed = rand(plc.seed);
                let hiss = noise[(plc.seed >> 25) as usize & (NOISE - 1)];
                ltp_q14[at] = smlawb(harmonic, hiss, i32::from(noise_q14)) << 2;
            }
            plc.taps_q14.iter_mut().for_each(|t| *t = (smulbb(fade_q15, i32::from(*t)) >> 15) as i16);
            noise_q14 = (smulbb(i32::from(noise_q14), noise_fade_q15) >> 15) as i16;
            // The pitch drifts down.
            plc.lag_q8 = smlawb(plc.lag_q8, plc.lag_q8, 655).min(longest << 8);
            lag = round(plc.lag_q8, 8).clamp(shortest, longest);
        }
        plc.noise_q14 = noise_q14;

        let signal = &mut ltp_q14[memory - ORDER_MAX..memory + self.frame];
        signal[..ORDER_MAX].copy_from_slice(&self.lpc_q14);
        short_term(signal, filter);
        out.iter_mut().zip(&signal[ORDER_MAX..]).for_each(|(o, &s)| *o = scaled(s, gains_q10[1]));
        self.lpc_q14.copy_from_slice(&signal[self.frame..]);
        lag
    }

    /// The first good frame after a lost one faded in from its loudness
    /// (`silk_PLC_glue_frames`).
    pub(super) fn glue(&mut self, signal: &mut [i16]) {
        let plc = &mut self.concealment;
        if self.lost > 0 {
            plc.energy = energy(signal);
            plc.glue = true;
            return;
        }
        if !std::mem::take(&mut plc.glue) {
            return;
        }
        let ((mut before, before_shift), (mut now, now_shift)) = (plc.energy, energy(signal));
        before >>= (now_shift - before_shift).max(0);
        now >>= (before_shift - now_shift).max(0);
        if now > before {
            let room = before.leading_zeros() as i32 - 1;
            before <<= room;
            now >>= (24 - room).max(0);
            let mut gain = sqrt(before / now.max(1)) << 4;
            // Four times as steep as the frame is long.
            let step = (((1 << 16) - gain) / signal.len() as i32) << 2;
            for s in signal {
                *s = smulwb(gain, i32::from(*s)) as i16;
                gain += step;
                if gain > 1 << 16 {
                    break;
                }
            }
        }
        plc.energy.0 = before;
    }

    /// The background noise learned from a frame without voice, or put under a made-up one.
    pub(super) fn background(&mut self, c: &Control, signal: &mut [i16]) {
        let (order, subframe, subframes) = (self.order, self.subframe, self.subframes);
        let b = &mut self.background;
        if self.khz != b.khz {
            let step = i32::from(i16::MAX) / (order as i32 + 1);
            b.nlsf[..order].iter_mut().zip(1..).for_each(|(n, i)| *n = i * step);
            (b.gain_q16, b.seed, b.khz) = (0, 3_176_576, self.khz);
        }
        if self.lost == 0 && self.signal == Signal::Quiet {
            for (n, &now) in b.nlsf[..order].iter_mut().zip(&self.nlsf) {
                *n += smulwb(now - *n, 16348);
            }
            // The loudest subframe's excitation in front of the ones kept.
            let mut loudest = (0, 0);
            for (k, &gain) in c.gains_q16[..subframes].iter().enumerate() {
                if gain > loudest.0 {
                    loudest = (gain, k);
                }
            }
            b.excitation_q14.copy_within(..(subframes - 1) * subframe, subframe);
            b.excitation_q14[..subframe].copy_from_slice(&self.excitation_q14[loudest.1 * subframe..][..subframe]);
            for &gain in &c.gains_q16[..subframes] {
                b.gain_q16 = b.gain_q16.wrapping_add(smulwb(gain.wrapping_sub(b.gain_q16), 4634));
                // Never 3 dB above the frame's.
                if smulww(b.gain_q16, 46396) > gain {
                    b.gain_q16 = gain;
                }
            }
        }
        if self.lost == 0 {
            b.past_q14[..order].fill(0);
            return;
        }
        // As loud as the background is above the noise the made-up frame has already.
        let plc = &self.concealment;
        let had = smulww(i32::from(plc.noise_q14), plc.gains_q16[1]);
        let gain_q10 = if had >= 1 << 21 || b.gain_q16 > 1 << 23 {
            let square = |g: i32| (g >> 16) * (g >> 16);
            sqrt(square(b.gain_q16).wrapping_sub(square(had) << 5)) << 16
        } else {
            sqrt(smulww(b.gain_q16, b.gain_q16).wrapping_sub(smulww(had, had) << 5)) << 8
        } >> 6;
        let mut mask = 255;
        while mask > signal.len() {
            mask >>= 1;
        }
        let mut noise = [0i32; ORDER_MAX + FRAME_MAX];
        let noise = &mut noise[..ORDER_MAX + signal.len()];
        noise[..ORDER_MAX].copy_from_slice(&b.past_q14);
        for n in &mut noise[ORDER_MAX..] {
            b.seed = rand(b.seed);
            *n = b.excitation_q14[(b.seed >> 24) as usize & mask];
        }
        short_term(noise, &prediction(&b.nlsf[..order])[..order]);
        for (s, &n) in signal.iter_mut().zip(&noise[ORDER_MAX..]) {
            *s = s.saturating_add(scaled(n, gain_q10));
        }
        b.past_q14.copy_from_slice(&noise[signal.len()..]);
    }
}

/// The energy of `x`, down by the shift that keeps it in 30 bits (`silk_sum_sqr_shift`).
fn energy(x: &[i16]) -> (i32, i32) {
    let sum = |start: i32, shift: i32| {
        x.chunks(2).fold(start, |sum, pair| {
            let square = pair.iter().map(|&s| (i32::from(s) * i32::from(s)) as u32).fold(0, u32::wrapping_add);
            (sum as u32).wrapping_add(square >> shift) as i32
        })
    };
    let n = x.len() as i32;
    let shift = 31 - n.leading_zeros() as i32;
    let shift = (shift + 3 - sum(n, shift).leading_zeros() as i32).max(0);
    (sum(0, shift), shift)
}
