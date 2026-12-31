//! Skype's SILK (SDK 1.0.9, before Opus took it in) decoded: the codec ReVoice sends the old
//! Speex clients' voice in. The SDK's decoder in Rust, for the 12 kHz this crate decodes at,
//! bit for bit the same on every stream its encoder makes: it takes any player's bytes, and
//! the original read and wrote past its buffers on made-up ones. Its licence is in
//! `LICENSE-SILK`.
//!
//! A payload is up to five frames of 20 ms at an internal rate of 8, 12, 16 or 24 kHz: each a
//! spectral envelope ([`lpc`]), pitch and gains with the pulses of an excitation ([`params`]),
//! put through a long-term and a short-term prediction filter (here); lost or broken ones are
//! made up ([`conceal`]). [`resample`] brings them to 12 kHz.

mod conceal;
pub mod lpc;
pub mod math;
mod params;
mod range;
pub mod resample;
pub mod tables;

use conceal::{Background, Concealment, long_term};
use lpc::whiten;
use math::{div_q, inverse_q, rand, round, sat16, smlawb, smulbb, smulwb, smulww};
use params::Control;
use range::{MAX_PAYLOAD, Range};
use resample::Resampler;

/// A frame's samples at 24 kHz.
const FRAME_MAX: usize = 480;
const SUBFRAMES: usize = 4;
const HALF: usize = SUBFRAMES / 2;
/// The short-term prediction's order at 12 kHz and up (10 at 8 kHz).
const ORDER_MAX: usize = 16;
/// The long-term prediction's taps.
const LTP: usize = 5;
/// The output rate.
const RATE: i32 = 12000;
/// The most frames of one payload, and samples they come to.
const FRAMES_MAX: usize = 5;
pub const PAYLOAD_MAX: usize = FRAMES_MAX * 240;

/// The shortest and longest pitch lags at a rate (2 and 18 ms).
fn lags(khz: i32) -> (i32, i32) {
    (2 * khz, 18 * khz)
}

/// One talker's decoder.
#[derive(Debug)]
pub struct Decoder {
    range: Range,
    /// The internal rate, and at it: a frame's and a subframe's samples, the prediction's order.
    khz: i32,
    frame: usize,
    subframe: usize,
    order: usize,
    /// The excitation before the long-term prediction, and the scaled residual that reads
    /// back: the last frame and the one being decoded.
    excitation_q10: [i32; FRAME_MAX],
    ltp_q16: [i32; 2 * FRAME_MAX],
    /// The last outputs of the short-term prediction, the newest last.
    lpc_q14: [i32; ORDER_MAX],
    /// The output: the last frame and the one being decoded.
    out: [i16; 2 * FRAME_MAX],
    inverse_gain_q16: i32,
    lag: i32,
    gain_index: i32,
    /// The last frame's signal type and quantizer offset, coded together.
    kind: usize,
    was_voiced: bool,
    nlsf: [i32; ORDER_MAX],
    /// No good frame since the start or a change of rate.
    after_reset: bool,
    high_pass: [i32; 2],
    /// Of the payload being decoded: the frames so far, whether another follows, what is left.
    frames_decoded: usize,
    more_frames: bool,
    bytes_left: i32,
    /// The last frame held speech.
    active: bool,
    /// Frames made up in a row.
    lost: u32,
    concealment: Concealment,
    background: Background,
    /// Whether the resampler was started for this output yet, and the resampler.
    resampling: bool,
    resampler: Resampler,
}

impl Default for Decoder {
    fn default() -> Self {
        let mut d = Self {
            range: Range::default(),
            khz: 0,
            frame: 0,
            subframe: 0,
            order: 0,
            excitation_q10: [0; FRAME_MAX],
            ltp_q16: [0; 2 * FRAME_MAX],
            lpc_q14: [0; ORDER_MAX],
            out: [0; 2 * FRAME_MAX],
            inverse_gain_q16: 1 << 16,
            lag: 0,
            gain_index: 0,
            kind: 0,
            was_voiced: false,
            nlsf: [0; ORDER_MAX],
            after_reset: true,
            high_pass: [0; 2],
            frames_decoded: 0,
            more_frames: false,
            bytes_left: 0,
            active: false,
            lost: 0,
            concealment: Concealment::default(),
            background: Background::default(),
            resampling: false,
            resampler: Resampler::default(),
        };
        d.set_rate(24);
        d
    }
}

impl Decoder {
    /// One payload decoded onto the end of `out` at 12 kHz, frame after frame until it ends or
    /// breaks.
    pub fn decode(&mut self, payload: &[u8], out: &mut Vec<i16>) {
        self.frames_decoded = 0;
        loop {
            let good = out.len();
            if !self.decode_frame(payload, out) {
                out.truncate(good);
                return;
            }
            if !self.another_frame() {
                return;
            }
        }
    }

    /// Whether the payload being decoded holds another frame.
    fn another_frame(&self) -> bool {
        self.bytes_left > 0 && self.more_frames && self.frames_decoded < FRAMES_MAX
    }

    /// `SKP_Silk_decoder_set_fs`.
    fn set_rate(&mut self, khz: i32) {
        if self.khz == khz {
            return;
        }
        self.khz = khz;
        self.frame = 20 * khz as usize;
        self.subframe = self.frame / SUBFRAMES;
        self.order = if khz == 8 { 10 } else { ORDER_MAX };
        self.lpc_q14 = [0; ORDER_MAX];
        self.out[..FRAME_MAX].fill(0);
        self.nlsf = [0; ORDER_MAX];
        self.lag = 100;
        self.gain_index = 1;
        self.was_voiced = true;
        self.after_reset = true;
        self.reset_concealment();
    }

    /// The payload's next frame onto the end of `out` (`SKP_Silk_SDK_Decode`); whether it was
    /// good: a broken one is made up all the same, for the state.
    fn decode_frame(&mut self, payload: &[u8], out: &mut Vec<i16>) -> bool {
        let khz_before = self.khz;
        let too_long = self.frames_decoded == 0 && payload.len() > MAX_PAYLOAD;
        let mut good = !too_long;
        let mut pulses = [0i32; FRAME_MAX];
        let mut signal = [0i16; FRAME_MAX];
        let mut control = Control::default();
        if !too_long {
            if self.frames_decoded == 0 {
                self.range.start(payload);
            }
            control = self.parameters(&mut pulses);
            good = !self.range.error;
        }
        if good {
            self.frames_decoded += 1;
            self.synthesize(&mut control, &pulses);
            signal[..self.frame].copy_from_slice(&self.out[self.frame..2 * self.frame]);
            self.remember(&control);
            self.lost = 0;
            self.after_reset = false;
        } else {
            self.bytes_left = 0;
            self.set_rate(khz_before);
            let lag = self.conceal(&mut signal);
            control.lags = [lag; SUBFRAMES];
            self.lost = self.lost.saturating_add(1);
        }
        let signal = &mut signal[..self.frame];
        self.out[..self.frame].copy_from_slice(signal);
        self.glue(signal);
        self.background(&control, signal);
        self.high_pass(signal);
        self.lag = control.lags[SUBFRAMES - 1];

        if self.khz * 1000 == RATE {
            out.extend_from_slice(signal);
        } else {
            if self.khz != khz_before || !self.resampling {
                self.resampler.start(self.khz * 1000, RATE);
                // (The SDK forgets the frame was broken here.)
                good = true;
            }
            self.resampler.run(signal, out);
        }
        self.resampling = true;
        good
    }

    /// The frame's pulses through the prediction filters into `self.out`'s second half
    /// (`SKP_Silk_decode_core`).
    fn synthesize(&mut self, c: &mut Control, pulses: &[i32; FRAME_MAX]) {
        let (frame, subframe, order) = (self.frame, self.subframe, self.order);
        let mut seed = c.seed;
        for (e, &q) in self.excitation_q10[..frame].iter_mut().zip(pulses) {
            seed = rand(seed);
            let dither = seed >> 31;
            *e = ((q << 10).wrapping_add(c.offset_q10) ^ dither).wrapping_sub(dither);
            seed = seed.wrapping_add(q);
        }
        for k in 0..SUBFRAMES {
            let filter = &c.filters[k / HALF][..order];
            let gain = c.gains_q16[k];
            let inverse = inverse_q(gain.max(1), 32).clamp(1, i32::from(i16::MAX));
            let adjust = if inverse == self.inverse_gain_q16 { 1 << 16 } else { div_q(inverse, self.inverse_gain_q16, 16) };
            let at = frame + k * subframe;
            // From a made-up voiced frame into an unvoiced one: the pitch fades, not stops.
            let voiced = c.voiced || {
                let fades = self.lost > 0 && self.was_voiced && k < HALF;
                if fades {
                    c.taps_q14[k] = [0, 0, 1 << 12, 0, 0];
                    c.lags[k] = self.lag;
                }
                fades
            };
            let (shortest, longest) = lags(self.khz);
            let lag = c.lags[k].clamp(shortest, longest);
            if voiced {
                let reach = lag as usize + LTP / 2;
                if k == 0 || c.interpolated && k == HALF {
                    // The output so far through the new filter's inverse.
                    let mut inverse_q32 = inverse << 16;
                    if k == 0 {
                        inverse_q32 = smulwb(inverse_q32, c.ltp_scale_q14) << 2;
                    }
                    let from = frame - reach - order;
                    let mut whitened = [0i16; FRAME_MAX];
                    whiten(&self.out[from + k * subframe..][..frame - from], filter, &mut whitened[from..frame]);
                    for (l, &w) in self.ltp_q16[at - reach..at].iter_mut().zip(&whitened[frame - reach..frame]) {
                        *l = smulwb(inverse_q32, i32::from(w));
                    }
                } else if adjust != 1 << 16 {
                    self.ltp_q16[at - reach..at].iter_mut().for_each(|l| *l = smulww(adjust, *l));
                }
            }
            self.lpc_q14.iter_mut().for_each(|s| *s = smulww(adjust, *s));
            self.inverse_gain_q16 = inverse;

            let mut residual = [0i32; FRAME_MAX / SUBFRAMES];
            let residual = &mut residual[..subframe];
            residual.copy_from_slice(&self.excitation_q10[k * subframe..][..subframe]);
            if voiced {
                for (i, r) in residual.iter_mut().enumerate() {
                    *r = r.wrapping_add(round(long_term(&self.ltp_q16, at + i, lag, &c.taps_q14[k]), 4));
                    self.ltp_q16[at + i] = *r << 6;
                }
            }
            short_term(&mut self.lpc_q14, residual, filter);
            for (o, &r) in self.out[at..].iter_mut().zip(&*residual) {
                *o = lpc::scaled(r, gain);
            }
        }
    }

    /// The output's high-pass (`SKP_Silk_biquad`).
    fn high_pass(&mut self, signal: &mut [i16]) {
        let a = match self.khz {
            8 => &tables::HIGH_PASS_A_8,
            12 => &tables::HIGH_PASS_A_12,
            16 => &tables::HIGH_PASS_A_16,
            _ => &tables::HIGH_PASS_A_24,
        };
        let b = &tables::HIGH_PASS_B;
        let [mut s0, mut s1] = self.high_pass;
        for s in signal {
            let x = i32::from(*s);
            let out = s0.wrapping_add(smulbb(x, b[0]));
            s0 = s1.wrapping_add(smulbb(x, b[1])).wrapping_add(smulwb(out, -a[0]) << 3);
            s1 = (smulwb(out, -a[1]) << 3).wrapping_add(smulbb(x, b[2]));
            *s = sat16(round(out, 13).wrapping_add(1));
        }
        self.high_pass = [s0, s1];
    }
}

/// The residual `signal` (Q10) through the short-term prediction in place; `past` holds the
/// last outputs (Q14), the newest last.
fn short_term(past: &mut [i32; ORDER_MAX], signal: &mut [i32], filter: &[i16]) {
    for s in signal {
        let predicted = past.iter().rev().zip(filter).fold(0, |sum, (&p, &a)| smlawb(sum, p, i32::from(a)));
        *s = s.wrapping_add(predicted);
        past.rotate_left(1);
        past[ORDER_MAX - 1] = *s << 4;
    }
}

#[cfg(test)]
mod tests {
    use super::Decoder;

    #[test]
    fn every_stream_gives_the_originals_samples() {
        let original = [
            (480, 0x1B16_9208_4B75_1E36),
            (720, 0x1D96_F399_CEC3_6748),
            (240, 0xB7C7_6D6A_65EF_7661),
            (240, 0xBB52_737F_F75D_048C),
            (480, 0xD3A1_C7FB_3439_6289),
            (1200, 0xFA99_0E55_D4C4_4925),
            (1200, 0x7CFB_0B4D_7683_183C),
            (720, 0x0233_E44D_7876_DC61),
        ];
        crate::recorded::compare(include_bytes!("../../tests/data/silk.bin"), &original, |d: &mut Decoder, packet, out| {
            if !packet.is_empty() {
                d.decode(packet, out);
            }
        });
    }
}
