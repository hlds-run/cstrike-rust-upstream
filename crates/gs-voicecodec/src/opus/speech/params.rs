//! What a packet says of one frame of speech: its parameters (`silk_decode_indices`,
//! `silk_decode_parameters`) and the pulses of its excitation (`silk_decode_pulses`).

use super::envelope::{envelope, prediction, unpack};
use super::{FRAME_MAX, LTP, ORDER_MAX, SUBFRAMES_MAX, Signal, Speech, tables::*};
use crate::opus::range::Range;
use crate::silk::lpc::{self, Filter};
use crate::silk::math::{log2lin, smulwb};

/// A frame's symbols, as coded.
#[derive(Debug, Clone, Default)]
pub struct Symbols {
    pub signal: Signal,
    /// Which of the signal type's two quantizer offsets.
    pub offset: usize,
    gains: [i32; SUBFRAMES_MAX],
    vector: usize,
    residuals: [i32; ORDER_MAX],
    /// The envelope's interpolation from the last frame's, in quarters; 4 for none.
    toward: i32,
    lag: i16,
    contour: usize,
    book: usize,
    taps: [usize; SUBFRAMES_MAX],
    ltp_scale: usize,
    seed: i32,
}

/// A frame's parameters.
#[derive(Debug, Clone, Default)]
pub struct Control {
    /// Pitch lags in samples, by subframe.
    pub lags: [i32; SUBFRAMES_MAX],
    pub gains_q16: [i32; SUBFRAMES_MAX],
    /// The prediction filters of the frame's halves.
    pub filters: [Filter; 2],
    /// The long-term prediction's taps, by subframe.
    pub taps_q14: [[i16; LTP]; SUBFRAMES_MAX],
    pub ltp_scale_q14: i32,
    pub signal: Signal,
    /// Quantizer offset (Q10).
    pub offset_q10: i32,
    /// Whether the halves' filters differ.
    pub interpolated: bool,
    /// The dither's seed.
    pub seed: i32,
}

/// The gains' logarithmic steps: 2 to 88 dB in 64.
const GAIN_STEP_Q16: i32 = (65536 * (((88 - 2) * 128) / 6)) / 63;
const GAIN_OFFSET: i32 = (2 * 128) / 6 + 16 * 128;
/// `BWE_AFTER_LOSS_Q16`.
const AFTER_LOSS_Q16: i32 = 63570;
/// `SILK_MAX_PULSES`: a block of more has its low bits apart.
const PULSES_MAX: usize = 16;
/// Samples of a block of pulses.
const BLOCK: usize = 16;

impl Speech {
    /// The next frame's symbols; after another in its packet they are coded `conditional` on
    /// it. (Also of a spare copy, which only the coded state remembers.)
    pub(super) fn symbols(&mut self, r: &mut Range, active: bool, conditional: bool) -> Symbols {
        let (subframes, order) = (self.subframes, self.order);
        let kind = if active { r.icdf(&KIND_ACTIVE) + 2 } else { r.icdf(&KIND_QUIET) };
        let signal = [Signal::Quiet, Signal::Unvoiced, Signal::Voiced][kind >> 1];
        let mut s = Symbols { signal, offset: kind & 1, toward: 4, ..Symbols::default() };
        s.gains[0] = if conditional { r.icdf(&DELTA_GAIN) } else { r.icdf(&GAIN[kind >> 1]) << 3 | r.icdf(&UNIFORM_8) } as i32;
        s.gains[1..subframes].iter_mut().for_each(|g| *g = r.icdf(&DELTA_GAIN) as i32);

        let book = self.book();
        let first = usize::from(signal == Signal::Voiced) * 32;
        s.vector = r.icdf(&book.first[first..first + 32]);
        for (residual, (at, _)) in s.residuals.iter_mut().zip(unpack(book, s.vector, order)) {
            *residual = match r.icdf(&book.residual[at..at + 9]) as i32 {
                0 => -(r.icdf(&NLSF_EXTENSION) as i32),
                8 => 8 + r.icdf(&NLSF_EXTENSION) as i32,
                inner => inner,
            } - 4;
        }
        if subframes == SUBFRAMES_MAX {
            s.toward = r.icdf(&INTERPOLATION) as i32;
        }

        if signal == Signal::Voiced {
            let step = if conditional && self.coded_signal == Signal::Voiced { r.icdf(&PITCH_DELTA) } else { 0 };
            s.lag = if step > 0 {
                self.coded_lag.wrapping_add(step as i16 - 9)
            } else {
                let low: &[u8] = match self.khz {
                    16 => &UNIFORM_8,
                    12 => &UNIFORM_6,
                    _ => &UNIFORM_4,
                };
                (r.icdf(&PITCH_LAG) * (self.khz as usize / 2) + r.icdf(low)) as i16
            };
            self.coded_lag = s.lag;
            s.contour = r.icdf(match (self.khz, subframes) {
                (8, SUBFRAMES_MAX) => &CONTOUR_NARROW,
                (8, _) => &CONTOUR_HALF_NARROW,
                (_, SUBFRAMES_MAX) => &CONTOUR,
                _ => &CONTOUR_HALF,
            });
            s.book = r.icdf(&LTP_BOOK);
            let taps: &[u8] = [&LTP_GAIN_0[..], &LTP_GAIN_1, &LTP_GAIN_2][s.book];
            s.taps[..subframes].iter_mut().for_each(|t| *t = r.icdf(taps));
            if !conditional {
                s.ltp_scale = r.icdf(&LTP_SCALE);
            }
        }
        self.coded_signal = signal;
        s.seed = r.icdf(&UNIFORM_4) as i32;
        s
    }

    /// The parameters those symbols mean.
    pub(super) fn parameters(&mut self, s: &Symbols, conditional: bool) -> Control {
        let (subframes, order) = (self.subframes, self.order);
        let offsets = if s.signal == Signal::Voiced { [32, 100] } else { [100, 240] };
        let mut c = Control { signal: s.signal, offset_q10: offsets[s.offset], seed: s.seed, ..Control::default() };
        for (k, (gain, &step)) in c.gains_q16[..subframes].iter_mut().zip(&s.gains).enumerate() {
            let last = self.gain_index;
            let index = if k == 0 && !conditional {
                step.max(last - 16)
            } else {
                // Steps past the threshold count twice.
                let (step, threshold) = (step - 4, 2 * 36 - 64 + last);
                last + if step > threshold { 2 * step - threshold } else { step }
            };
            self.gain_index = index.clamp(0, 63);
            *gain = log2lin((smulwb(GAIN_STEP_Q16, self.gain_index) + GAIN_OFFSET).min(3967));
        }

        let nlsf = envelope(self.book(), s.vector, &s.residuals[..order]);
        c.filters[1] = prediction(&nlsf[..order]);
        c.interpolated = s.toward < 4 && !self.after_reset;
        c.filters[0] = if c.interpolated {
            let mut between = [0i32; ORDER_MAX];
            for ((b, &n), &p) in between.iter_mut().zip(&nlsf).zip(&self.nlsf) {
                *b = p + ((s.toward * (n - p)) >> 2);
            }
            prediction(&between[..order])
        } else {
            c.filters[1]
        };
        self.nlsf = nlsf;
        if self.lost > 0 {
            c.filters.iter_mut().for_each(|f| lpc::widen(&mut f[..order], AFTER_LOSS_Q16));
        }

        if s.signal == Signal::Voiced {
            let (shortest, longest) = super::lags(self.khz);
            for (k, lag) in c.lags[..subframes].iter_mut().enumerate() {
                let bend = match (self.khz, subframes) {
                    (8, SUBFRAMES_MAX) => CONTOURS_NARROW[k][s.contour],
                    (8, _) => CONTOURS_HALF_NARROW[k][s.contour],
                    (_, SUBFRAMES_MAX) => CONTOURS[k][s.contour],
                    _ => CONTOURS_HALF[k][s.contour],
                };
                *lag = (shortest + i32::from(s.lag) + i32::from(bend)).clamp(shortest, longest);
            }
            for (taps, &t) in c.taps_q14[..subframes].iter_mut().zip(&s.taps) {
                let q7 = match s.book {
                    0 => LTP_GAINS_0[t],
                    1 => LTP_GAINS_1[t],
                    _ => LTP_GAINS_2[t],
                };
                *taps = q7.map(|g| i16::from(g) << 7);
            }
            c.ltp_scale_q14 = LTP_SCALES_Q14[s.ltp_scale];
        }
        c
    }
}

/// A frame's pulses into `out`, whole blocks of them.
pub fn pulses(r: &mut Range, s: &Symbols, frame: usize, out: &mut [i16; FRAME_MAX]) {
    let level = r.icdf(&RATE_LEVELS[usize::from(s.signal == Signal::Voiced)]);
    let blocks = frame.div_ceil(BLOCK);
    // Each block's pulses, and how many low bits theirs have besides.
    let mut counts = [(0usize, 0u32); FRAME_MAX / BLOCK];
    for (pulses, low) in &mut counts[..blocks] {
        *pulses = r.icdf(&PULSES_PER_BLOCK[level]);
        while *pulses == PULSES_MAX + 1 {
            *low += 1;
            // (Ten times at most: then the escape is no longer among the symbols.)
            *pulses = r.icdf(&PULSES_PER_BLOCK[9][usize::from(*low == 10)..]);
        }
    }
    let out = &mut out[..blocks * BLOCK];
    for (block, &(pulses, _)) in out.chunks_exact_mut(BLOCK).zip(&counts) {
        split(r, pulses, block);
    }
    for (block, &(_, low)) in out.chunks_exact_mut(BLOCK).zip(&counts).filter(|(_, c)| c.1 > 0) {
        for q in block {
            for _ in 0..low {
                *q = (*q << 1) + r.icdf(&LOW_BIT) as i16;
            }
        }
    }
    let signs = &SIGN[2 * s.signal as usize + s.offset];
    for (block, &(pulses, low)) in out.chunks_exact_mut(BLOCK).zip(&counts).filter(|(_, c)| **c != (0, 0)) {
        debug_assert!(pulses <= PULSES_MAX && low <= 10);
        let sign = [signs[pulses.min(6)], 0];
        for q in block.iter_mut().filter(|q| **q > 0) {
            if r.icdf(&sign) == 0 {
                *q = -*q;
            }
        }
    }
}

/// `pulses` dealt out over `out`, half by half (`silk_shell_decoder`).
fn split(r: &mut Range, pulses: usize, out: &mut [i16]) {
    let table = match out.len() {
        16 => &SHELL_3,
        8 => &SHELL_2,
        4 => &SHELL_1,
        2 => &SHELL_0,
        _ => {
            out.iter_mut().for_each(|o| *o = pulses as i16);
            return;
        }
    };
    let left = if pulses == 0 { 0 } else { r.icdf(&table[usize::from(SHELL_OFFSETS[pulses])..]) };
    let (first, second) = out.split_at_mut(out.len() / 2);
    split(r, left, first);
    split(r, pulses - left, second);
}
