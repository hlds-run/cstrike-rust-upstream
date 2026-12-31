//! A frame that did not come or came broken: the last ones carried on and faded
//! (`SKP_Silk_PLC`), with noise like the talker's background under them (`SKP_Silk_CNG`).

use super::math::{energy, rand, round, sat16, smlawb, smulbb, smulwb, sqrt};
use super::params::Control;
use super::{Decoder, FRAME_MAX, HALF, LTP, ORDER_MAX, SUBFRAMES, lags, lpc};

/// How a lost frame is made up (`SKP_Silk_PLC_struct`).
#[derive(Debug, Clone, Default)]
pub struct Concealment {
    khz: i32,
    /// Pitch lag (Q8 samples).
    lag_q8: i32,
    taps_q14: [i16; LTP],
    filter: lpc::Filter,
    seed: i32,
    noise_q14: i16,
    ltp_scale_q14: i32,
    gains_q16: [i32; SUBFRAMES],
    /// Whether the last frame was made up, and its energy and that one's shift.
    glue: bool,
    energy: (i32, u32),
}

/// The background noise's estimate (`SKP_Silk_CNG_struct`).
#[derive(Debug, Clone)]
pub struct Background {
    khz: i32,
    excitation: [i32; FRAME_MAX],
    nlsf: [i32; ORDER_MAX],
    past: [i32; ORDER_MAX],
    gain_q16: i32,
    seed: i32,
}

impl Default for Background {
    fn default() -> Self {
        Self { khz: 0, excitation: [0; FRAME_MAX], nlsf: [0; ORDER_MAX], past: [0; ORDER_MAX], gain_q16: 0, seed: 0 }
    }
}

/// The long-term taps' gain held between 0.7 and 0.95 (Q14).
const GAIN_Q14: (i32, i32) = (11469, 15565);
/// The excitation's end the made-up noise is taken from.
const NOISE: usize = 128;

impl Decoder {
    /// `SKP_Silk_PLC_Reset`, of a new rate.
    pub(super) fn reset_concealment(&mut self) {
        self.concealment.lag_q8 = self.frame as i32 >> 1;
    }

    fn concealment_of_rate(&mut self) {
        if self.khz != self.concealment.khz {
            self.reset_concealment();
            self.concealment.khz = self.khz;
        }
    }

    /// Keeps what a lost next frame would be made of (`SKP_Silk_PLC_update`).
    pub(super) fn remember(&mut self, c: &Control) {
        self.concealment_of_rate();
        self.was_voiced = c.voiced;
        let (khz, subframe) = (self.khz, self.subframe as i32);
        let plc = &mut self.concealment;
        if c.voiced {
            // The strongest taps of the subframes the last pitch period is in.
            let mut most = 0;
            for j in (0..SUBFRAMES).take_while(|&j| (j as i32) * subframe < c.lags[SUBFRAMES - 1]) {
                let taps = &c.taps_q14[SUBFRAMES - 1 - j];
                let gain = taps.iter().map(|&t| i32::from(t)).sum();
                if gain > most {
                    most = gain;
                    plc.taps_q14 = *taps;
                    plc.lag_q8 = c.lags[SUBFRAMES - 1 - j] << 8;
                }
            }
            plc.taps_q14 = [0; LTP];
            plc.taps_q14[LTP / 2] = most as i16;
            let (least, highest) = GAIN_Q14;
            let (scale, shift) = if most < least {
                ((least << 10) / most.max(1), 10)
            } else if most > highest {
                ((highest << 14) / most.max(1), 14)
            } else {
                (1 << 10, 10)
            };
            plc.taps_q14.iter_mut().for_each(|t| *t = (smulbb(i32::from(*t), scale) >> shift) as i16);
        } else {
            plc.lag_q8 = (khz * 18) << 8;
            plc.taps_q14 = [0; LTP];
        }
        plc.filter = c.filters[1];
        plc.ltp_scale_q14 = c.ltp_scale_q14;
        plc.gains_q16 = c.gains_q16;
    }

    /// A lost frame made up into `out`; its pitch lag (`SKP_Silk_PLC_conceal`).
    pub(super) fn conceal(&mut self, out: &mut [i16]) -> i32 {
        self.concealment_of_rate();
        let (frame, subframe, order) = (self.frame, self.subframe, self.order);
        let plc = &mut self.concealment;
        self.ltp_q16.copy_within(frame..2 * frame, 0);
        lpc::widen(&mut plc.filter[..order], 64880);

        // Noise from the quieter of the last two subframes' excitation.
        let mut ends = [0i16; FRAME_MAX / 2];
        for (k, end) in (HALF..SUBFRAMES).zip(ends.chunks_exact_mut(subframe)) {
            for (e, &x) in end.iter_mut().zip(&self.excitation_q10[k * subframe..]) {
                *e = (super::math::smulww(x, plc.gains_q16[k]) >> 10) as i16;
            }
        }
        let quieter = lpc::quieter(&ends[..subframe], &ends[subframe..2 * subframe]);
        let from = if quieter { 3 * subframe } else { frame }.saturating_sub(NOISE);
        let mut noise = [0i32; NOISE];
        noise.copy_from_slice(&self.excitation_q10[from..from + NOISE]);

        let later = self.lost > 0;
        let fade_q15 = if later { 31130 } else { 32440 };
        let mut noise_fade_q15 = match (self.was_voiced, later) {
            (true, false) => 31130,
            (true, true) => 26214,
            (false, false) => 32440,
            (false, true) => 29491,
        };
        let mut noise_q14 = plc.noise_q14;
        if !later {
            noise_q14 = 1 << 14;
            if self.was_voiced {
                noise_q14 = plc.taps_q14.iter().fold(noise_q14, |n, &t| n.wrapping_sub(t)).max(3277);
                noise_q14 = (smulbb(i32::from(noise_q14), plc.ltp_scale_q14) >> 14) as i16;
            } else {
                // Less noise the more the filter would amplify it.
                let (_, inverse) = lpc::inverse_gain(&plc.filter[..order]);
                let scale = ((1 << 30) >> 8).max(((1 << 30) >> 3).min(inverse)) << 3;
                noise_fade_q15 = smulwb(scale, noise_fade_q15) >> 14;
            }
        }

        let mut lag = round(plc.lag_q8, 8);
        let (shortest, longest) = lags(self.khz);
        let mut signal = [0i32; FRAME_MAX];
        for (k, part) in signal[..frame].chunks_exact_mut(subframe).enumerate() {
            // (The SDK's lag is as short as 0 after a reset, and it reads past the buffer's end.)
            lag = lag.clamp(shortest, longest);
            let at = frame + k * subframe;
            for (i, s) in part.iter_mut().enumerate() {
                plc.seed = rand(plc.seed);
                let harmonic = long_term(&self.ltp_q16, at + i, lag, &plc.taps_q14);
                let hiss = noise[(plc.seed >> 25) as usize & (NOISE - 1)];
                *s = (smulwb(hiss, i32::from(noise_q14)) << 2).wrapping_add(round(harmonic, 4));
                self.ltp_q16[at + i] = *s << 6;
            }
            plc.taps_q14.iter_mut().for_each(|t| *t = (smulbb(fade_q15, i32::from(*t)) >> 15) as i16);
            noise_q14 = (smulbb(i32::from(noise_q14), noise_fade_q15) >> 15) as i16;
            // The pitch drifts down.
            plc.lag_q8 = plc.lag_q8.wrapping_add(smulwb(plc.lag_q8, 655)).min(longest << 8);
            lag = round(plc.lag_q8, 8);
        }
        plc.noise_q14 = noise_q14;

        let gain = plc.gains_q16[SUBFRAMES - 1];
        for (part, out) in signal[..frame].chunks_exact_mut(subframe).zip(out.chunks_exact_mut(subframe)) {
            super::short_term(&mut self.lpc_q14, part, &plc.filter[..order]);
            out.iter_mut().zip(&*part).for_each(|(o, &s)| *o = lpc::scaled(s, gain));
        }
        lag
    }

    /// The first good frame after a lost one faded in from its loudness
    /// (`SKP_Silk_PLC_glue_frames`).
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
        if now_shift > before_shift {
            before >>= (now_shift - before_shift).min(31);
        } else {
            now >>= (before_shift - now_shift).min(31);
        }
        if now > before {
            let room = before.leading_zeros() as i32 - 1;
            before <<= room;
            now >>= (24 - room).max(0);
            let mut gain = sqrt(before / now.max(1));
            let step = ((1 << 12) - gain) / signal.len() as i32;
            for s in signal {
                *s = (gain.wrapping_mul(i32::from(*s)) >> 12) as i16;
                gain = (gain + step).min(1 << 12);
            }
        }
        plc.energy.0 = before;
    }

    /// The background noise learned from a quiet frame, or put under a made-up one.
    pub(super) fn background(&mut self, c: &Control, signal: &mut [i16]) {
        let (order, subframe) = (self.order, self.subframe);
        let b = &mut self.background;
        if self.khz != b.khz {
            let step = i32::from(i16::MAX) / (order as i32 + 1);
            b.nlsf[..order].iter_mut().zip(1..).for_each(|(n, i)| *n = i * step);
            (b.gain_q16, b.seed, b.khz) = (0, 3_176_576, self.khz);
        }
        if self.lost == 0 && !self.active {
            for (n, &now) in b.nlsf[..order].iter_mut().zip(&self.nlsf) {
                *n += smulwb(now - *n, 16348);
            }
            // The loudest subframe's excitation in front of the ones kept.
            let mut loudest = (0, 0);
            for (k, &gain) in c.gains_q16.iter().enumerate() {
                if gain > loudest.0 {
                    loudest = (gain, k);
                }
            }
            b.excitation.copy_within(..(SUBFRAMES - 1) * subframe, subframe);
            b.excitation[..subframe].copy_from_slice(&self.excitation_q10[loudest.1 * subframe..][..subframe]);
            for &gain in &c.gains_q16 {
                b.gain_q16 = b.gain_q16.wrapping_add(smulwb(gain.wrapping_sub(b.gain_q16), 4634));
            }
        }
        if self.lost == 0 {
            b.past[..order].fill(0);
            return;
        }
        let mut mask = 255;
        while mask > signal.len() {
            mask >>= 1;
        }
        let mut noise = [0i16; FRAME_MAX];
        let noise = &mut noise[..signal.len()];
        for n in noise.iter_mut() {
            b.seed = rand(b.seed);
            *n = lpc::scaled(b.excitation[(b.seed >> 24) as usize & mask], b.gain_q16);
        }
        lpc::synthesize(noise, &lpc::prediction(&b.nlsf[..order])[..order], &mut b.past[..order]);
        for (s, &n) in signal.iter_mut().zip(&*noise) {
            *s = sat16(i32::from(*s) + i32::from(n));
        }
    }
}

/// The long-term prediction (Q14) at `at` of the scaled output `past`, `lag` samples back.
#[inline]
pub fn long_term(past: &[i32], at: usize, lag: i32, taps: &[i16; LTP]) -> i32 {
    let newest = at + LTP / 2 - lag as usize;
    taps.iter().zip(past[newest + 1 - LTP..=newest].iter().rev()).fold(0, |sum, (&t, &p)| smlawb(sum, p, i32::from(t)))
}
