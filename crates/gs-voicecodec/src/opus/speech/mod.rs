//! Opus' speech layer: SILK as Opus took it in, at 8, 12 or 16 kHz inside, brought to 12 kHz.
//! What it shares with Skype's SDK is in [`crate::silk`].

mod conceal;
mod envelope;
mod params;
mod resample;
mod tables;

use super::range::Range;
use crate::silk::lpc::whiten;
use crate::silk::math::{div_q, inverse_q, rand, round, sat16, shl_sat, smlawb, smulwb, smulww};
use conceal::{Background, Concealment};
use params::Control;
use resample::Resampler;
use tables::{Envelopes, NARROW, SPARE_FLAGS_2, SPARE_FLAGS_3, WIDE};

/// A frame's samples at 16 kHz.
const FRAME_MAX: usize = 320;
const SUBFRAMES_MAX: usize = 4;
const SUBFRAME_MAX: usize = FRAME_MAX / SUBFRAMES_MAX;
const HALF: usize = SUBFRAMES_MAX / 2;
/// The short-term prediction's order at 16 kHz (10 below).
const ORDER_MAX: usize = 16;
/// The long-term prediction's taps.
const LTP: usize = 5;

/// The shortest and longest pitch lags at a rate (2 and 18 ms).
fn lags(khz: i32) -> (i32, i32) {
    (2 * khz, 18 * khz)
}

/// A frame's signal type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Signal {
    /// No voice in it.
    #[default]
    Quiet,
    Unvoiced,
    Voiced,
}

/// The speech layer's state.
#[derive(Debug)]
pub struct Speech {
    /// The internal rate (0 before the first packet), and at it: a frame's and a subframe's
    /// samples, how many subframes, the prediction's order.
    khz: i32,
    frame: usize,
    subframe: usize,
    subframes: usize,
    order: usize,
    gain_q16: i32,
    /// The excitation before the long-term prediction.
    excitation_q14: [i32; FRAME_MAX],
    /// The last outputs of the short-term prediction, the newest last.
    lpc_q14: [i32; ORDER_MAX],
    /// The output: the last 20 ms, and room for half of the frame being decoded.
    out: [i16; FRAME_MAX + HALF * SUBFRAME_MAX],
    lag: i32,
    gain_index: i32,
    signal: Signal,
    nlsf: [i32; ORDER_MAX],
    /// No good frame since the start or a change of rate.
    after_reset: bool,
    /// The last frame coded (spare copies too): its signal type and pitch lag.
    coded_signal: Signal,
    coded_lag: i16,
    /// Of the packet being decoded: the frames so far, and which hold voice.
    decoded: usize,
    active: [bool; 3],
    /// Frames made up in a row.
    lost: u32,
    concealment: Concealment,
    background: Background,
    /// The last two samples, which the next frame's resampling starts from.
    tail: [i16; 2],
    resampler: Resampler,
}

impl Default for Speech {
    fn default() -> Self {
        Self {
            khz: 0,
            frame: 0,
            subframe: 0,
            subframes: 0,
            order: 0,
            gain_q16: 1 << 16,
            excitation_q14: [0; FRAME_MAX],
            lpc_q14: [0; ORDER_MAX],
            out: [0; FRAME_MAX + HALF * SUBFRAME_MAX],
            lag: 0,
            gain_index: 0,
            signal: Signal::Quiet,
            nlsf: [0; ORDER_MAX],
            after_reset: true,
            coded_signal: Signal::Quiet,
            coded_lag: 0,
            decoded: 0,
            active: [false; 3],
            lost: 0,
            concealment: Concealment::default(),
            background: Background::default(),
            tail: [0; 2],
            resampler: Resampler::default(),
        }
    }
}

impl Speech {
    /// The next frame (`silk_Decode`) of a packet of `ms` milliseconds at `khz` inside into
    /// `out` at 12 kHz, `first` starting the packet; without a packet one made up. Its samples.
    pub fn decode(&mut self, mut packet: Option<&mut Range>, first: bool, khz: i32, ms: usize, out: &mut [i16]) -> usize {
        if first {
            self.decoded = 0;
        }
        if self.decoded == 0 {
            self.set_shape(khz, if ms <= 10 { HALF } else { SUBFRAMES_MAX });
            if let Some(r) = packet.as_deref_mut() {
                self.header(r, ms.div_ceil(20));
            }
        }
        // The frame after the last one's end; the resampler lags it by a sample.
        let mut samples = [0i16; 2 + FRAME_MAX];
        samples[..2].copy_from_slice(&self.tail);
        let samples = &mut samples[..2 + self.frame];
        self.decode_frame(packet.as_deref_mut(), &mut samples[2..]);
        self.decoded += 1;
        self.tail.copy_from_slice(&samples[self.frame..]);
        let n = self.frame * 12 / self.khz as usize;
        self.resampler.run(&samples[1..=self.frame], &mut out[..n]);
        if packet.is_none() {
            self.gain_index = 10;
        }
        n
    }

    /// `silk_decoder_set_fs`.
    fn set_shape(&mut self, khz: i32, subframes: usize) {
        self.subframes = subframes;
        self.subframe = 5 * khz as usize;
        self.frame = subframes * self.subframe;
        if self.khz == khz {
            return;
        }
        self.khz = khz;
        self.order = if khz == 16 { ORDER_MAX } else { 10 };
        self.resampler.start(khz);
        self.after_reset = true;
        self.lag = 100;
        self.gain_index = 10;
        self.signal = Signal::Quiet;
        self.out.fill(0);
        self.lpc_q14 = [0; ORDER_MAX];
    }

    fn book(&self) -> &'static Envelopes {
        if self.order == ORDER_MAX { &WIDE } else { &NARROW }
    }

    /// A packet's start: which of its frames hold voice, and the spare copies of the packet
    /// before's, read past.
    fn header(&mut self, r: &mut Range, frames: usize) {
        self.active[..frames].iter_mut().for_each(|a| *a = r.bit(1));
        if !r.bit(1) {
            return;
        }
        let spare = match frames {
            1 => 1,
            2 => r.icdf(&SPARE_FLAGS_2) + 1,
            _ => r.icdf(&SPARE_FLAGS_3) + 1,
        };
        for i in (0..frames).filter(|i| spare >> i & 1 != 0) {
            let symbols = self.symbols(r, true, i > 0 && spare >> (i - 1) & 1 != 0);
            params::pulses(r, &symbols, self.frame, &mut [0; FRAME_MAX]);
        }
    }

    /// `silk_decode_frame`.
    fn decode_frame(&mut self, packet: Option<&mut Range>, signal: &mut [i16]) {
        let mut control = Control::default();
        if let Some(r) = packet {
            let conditional = self.decoded > 0;
            let active = self.active.get(self.decoded).copied().unwrap_or(false);
            let symbols = self.symbols(r, active, conditional);
            let mut pulses = [0i16; FRAME_MAX];
            params::pulses(r, &symbols, self.frame, &mut pulses);
            control = self.parameters(&symbols, conditional);
            self.synthesize(&mut control, &pulses, signal);
            self.keep(signal);
            self.remember(&control);
            self.lost = 0;
            self.after_reset = false;
        } else {
            control.lags = [self.conceal(signal); SUBFRAMES_MAX];
            self.lost = self.lost.saturating_add(1);
            self.keep(signal);
        }
        self.background(&control, signal);
        self.glue(signal);
        self.lag = control.lags[self.subframes - 1];
    }

    /// The last 20 ms of output with the frame `signal` at their end.
    fn keep(&mut self, signal: &[i16]) {
        let memory = 20 * self.khz as usize;
        self.out.copy_within(self.frame..memory, 0);
        self.out[memory - self.frame..memory].copy_from_slice(signal);
    }

    /// The frame's pulses through the prediction filters into `out` (`silk_decode_core`).
    fn synthesize(&mut self, c: &mut Control, pulses: &[i16; FRAME_MAX], out: &mut [i16]) {
        let (subframe, order, memory) = (self.subframe, self.order, 20 * self.khz as usize);
        let mut seed = c.seed;
        for (e, &q) in self.excitation_q14[..self.frame].iter_mut().zip(pulses) {
            let q = i32::from(q);
            seed = rand(seed);
            // A pulse is a little less than its size, and all is off centre.
            let level = (q << 14) - q.signum() * (80 << 4) + (c.offset_q10 << 4);
            *e = if seed < 0 { -level } else { level };
            seed = seed.wrapping_add(q);
        }
        let mut ltp_q15 = [0i32; 2 * FRAME_MAX];
        for k in 0..self.subframes {
            let filter = &c.filters[k / HALF][..order];
            let gain = c.gains_q16[k];
            let mut inverse_q31 = inverse_q(gain, 47);
            let adjust = if gain == self.gain_q16 { 1 << 16 } else { div_q(self.gain_q16, gain, 16) };
            if gain != self.gain_q16 {
                self.lpc_q14.iter_mut().for_each(|s| *s = smulww(adjust, *s));
            }
            self.gain_q16 = gain;
            // From a made-up voiced frame into an unvoiced one: the pitch fades, not stops.
            let fades = self.lost > 0 && self.signal == Signal::Voiced && c.signal != Signal::Voiced && k < HALF;
            if fades {
                c.taps_q14[k] = [0, 0, 1 << 12, 0, 0];
                c.lags[k] = self.lag;
            }
            let voiced = fades || c.signal == Signal::Voiced;
            let (shortest, longest) = lags(self.khz);
            let lag = c.lags[k].clamp(shortest, longest);
            let at = memory + k * subframe;
            if voiced {
                let reach = lag as usize + LTP / 2;
                if k == 0 || k == HALF && c.interpolated {
                    // The output so far through the new filter's inverse.
                    if k == HALF {
                        self.out[memory..at].copy_from_slice(&out[..HALF * subframe]);
                    } else {
                        inverse_q31 = smulwb(inverse_q31, c.ltp_scale_q14) << 2;
                    }
                    let from = memory - reach - order;
                    let mut whitened = [0i16; FRAME_MAX];
                    whiten(&self.out[from + k * subframe..at], filter, &mut whitened[from..memory]);
                    for (l, &w) in ltp_q15[at - reach..at].iter_mut().zip(&whitened[memory - reach..memory]) {
                        *l = smulwb(inverse_q31, i32::from(w));
                    }
                } else if adjust != 1 << 16 {
                    ltp_q15[at - reach..at].iter_mut().for_each(|l| *l = smulww(adjust, *l));
                }
            }
            // The last outputs, then the residual, which becomes the subframe's.
            let mut signal = [0i32; ORDER_MAX + SUBFRAME_MAX];
            let signal = &mut signal[..ORDER_MAX + subframe];
            signal[..ORDER_MAX].copy_from_slice(&self.lpc_q14);
            signal[ORDER_MAX..].copy_from_slice(&self.excitation_q14[k * subframe..][..subframe]);
            if voiced {
                for (i, s) in signal[ORDER_MAX..].iter_mut().enumerate() {
                    *s = s.wrapping_add(long_term(&ltp_q15, at + i, lag, &c.taps_q14[k]) << 1);
                    ltp_q15[at + i] = *s << 1;
                }
            }
            short_term(signal, filter);
            for (o, &s) in out[k * subframe..].iter_mut().zip(&signal[ORDER_MAX..]) {
                *o = scaled(s, gain >> 6);
            }
            self.lpc_q14.copy_from_slice(&signal[subframe..]);
        }
    }
}

/// The long-term prediction (Q13 of `past` in Q15) at `at`, `lag` samples back.
#[inline]
fn long_term(past: &[i32], at: usize, lag: i32, taps: &[i16; LTP]) -> i32 {
    let newest = at + LTP / 2 - lag as usize;
    taps.iter().zip(past[newest + 1 - LTP..=newest].iter().rev()).fold(2, |sum, (&t, &p)| smlawb(sum, p, i32::from(t)))
}

/// The residual after the first [`ORDER_MAX`] of `signal` (Q14), which are the last outputs,
/// through the short-term prediction in place.
fn short_term(signal: &mut [i32], filter: &[i16]) {
    let bias = filter.len() as i32 / 2;
    for i in ORDER_MAX..signal.len() {
        let predicted = signal[i - filter.len()..i].iter().rev().zip(filter).fold(bias, |sum, (&p, &a)| smlawb(sum, p, i32::from(a)));
        signal[i] = signal[i].saturating_add(shl_sat(predicted, 4));
    }
}

/// `value · gain` (Q14 · Q10), as a sample.
#[inline]
fn scaled(value_q14: i32, gain_q10: i32) -> i16 {
    sat16(round(smulww(value_q14, gain_q10), 8))
}
