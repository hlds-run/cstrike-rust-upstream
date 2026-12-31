//! What a payload says of one frame: its parameters (`SKP_Silk_decode_parameters`) and the
//! pulses of its excitation (`SKP_Silk_decode_pulses`).

use super::math::{log2lin, smulwb};
use super::range::Range;
use super::{Decoder, FRAME_MAX, LTP, ORDER_MAX, SUBFRAMES, lpc, tables::*};

/// A frame's parameters.
#[derive(Debug, Clone, Default)]
pub struct Control {
    /// Pitch lags in samples, by subframe.
    pub lags: [i32; SUBFRAMES],
    pub gains_q16: [i32; SUBFRAMES],
    /// The dither's seed.
    pub seed: i32,
    /// The prediction filters of the frame's halves.
    pub filters: [lpc::Filter; 2],
    /// The long-term prediction's taps, by subframe.
    pub taps_q14: [[i16; LTP]; SUBFRAMES],
    pub ltp_scale_q14: i32,
    pub voiced: bool,
    /// Quantizer offset (Q10).
    pub offset_q10: i32,
    /// Whether the halves' filters differ.
    pub interpolated: bool,
}

/// `INV_SCALE_Q16` and `OFFSET` of the gains' logarithmic steps (6 to 86 dB in 64).
const GAIN_STEP_Q16: i32 = (65536 * (((86 - 6) * 128) / 6)) / 63;
const GAIN_OFFSET: i32 = (6 * 128) / 6 + 16 * 128;
/// `BWE_AFTER_LOSS_Q16`.
const AFTER_LOSS_Q16: i32 = 63570;
/// `MAX_PULSES`: a block of more has its low bits apart.
const PULSES_MAX: usize = 18;
/// Samples of a block of pulses.
const BLOCK: usize = 16;

impl Decoder {
    /// The next frame's parameters and pulses. Read to the end whatever the payload is, as the
    /// SDK does: what of the state a broken one changes stays changed.
    pub(super) fn parameters(&mut self, pulses: &mut [i32; FRAME_MAX]) -> Control {
        let first = self.frames_decoded == 0;
        if first {
            let rate = self.range.symbol(&SAMPLING_RATES_CDF, 2);
            self.set_rate([8, 12, 16, 24][rate]);
        }
        let (khz, order) = (self.khz, self.order);
        let r = &mut self.range;
        let kind = if first { r.symbol(&TYPE_OFFSET_CDF, 2) } else { r.symbol(&TYPE_OFFSET_JOINT_CDF[self.kind], 2) };
        self.kind = kind;
        let (signal, offset) = (kind >> 1, kind & 1);
        let mut c = Control { voiced: signal == 0, offset_q10: QUANTIZATION_OFFSETS_Q10[signal][offset], ..Control::default() };

        let mut steps = [0; SUBFRAMES];
        steps[0] = if first { r.symbol(&GAIN_CDF[signal], 32) } else { r.symbol(&DELTA_GAIN_CDF, 5) };
        steps[1..].iter_mut().for_each(|s| *s = r.symbol(&DELTA_GAIN_CDF, 5));
        for (k, (gain, &step)) in c.gains_q16.iter_mut().zip(&steps).enumerate() {
            self.gain_index = if first && k == 0 { step as i32 } else { self.gain_index + step as i32 - 4 };
            *gain = log2lin((smulwb(GAIN_STEP_Q16, self.gain_index) + GAIN_OFFSET).min(3967));
        }

        let book = match (order, c.voiced) {
            (10, true) => &VOICED_10,
            (10, false) => &UNVOICED_10,
            (_, true) => &VOICED_16,
            (_, false) => &UNVOICED_16,
        };
        let mut nlsf = [0i32; ORDER_MAX];
        for stage in book.stages {
            let at = (stage.first + r.symbol(&book.cdf[stage.cdf.clone()], stage.middle)) * order;
            nlsf.iter_mut().zip(&book.vectors[at..at + order]).for_each(|(n, &v)| *n += i32::from(v));
        }
        let nlsf = &mut nlsf[..order];
        lpc::stabilize(nlsf, book.min_distance, true);
        let toward = r.symbol(&NLSF_INTERPOLATION_CDF, 4) as i32;
        c.interpolated = toward < 4 && !self.after_reset;
        c.filters[1] = lpc::prediction(nlsf);
        c.filters[0] = if c.interpolated {
            let mut between = [0i32; ORDER_MAX];
            for ((b, &n), &p) in between.iter_mut().zip(&*nlsf).zip(&self.nlsf) {
                *b = p + ((toward * (n - p)) >> 2);
            }
            lpc::prediction(&between[..order])
        } else {
            c.filters[1]
        };
        self.nlsf[..order].copy_from_slice(nlsf);
        if self.lost > 0 {
            c.filters.iter_mut().for_each(|f| lpc::widen(&mut f[..order], AFTER_LOSS_Q16));
        }

        if c.voiced {
            let (lag, contour) = match khz {
                8 => (r.symbol(&PITCH_LAG_NB_CDF, 43), r.symbol(&PITCH_CONTOUR_NB_CDF, 5)),
                12 => (r.symbol(&PITCH_LAG_MB_CDF, 64), r.symbol(&PITCH_CONTOUR_CDF, 17)),
                16 => (r.symbol(&PITCH_LAG_WB_CDF, 86), r.symbol(&PITCH_CONTOUR_CDF, 17)),
                _ => (r.symbol(&PITCH_LAG_SWB_CDF, 128), r.symbol(&PITCH_CONTOUR_CDF, 17)),
            };
            let (shortest, longest) = super::lags(khz);
            for (k, l) in c.lags.iter_mut().enumerate() {
                let bend = if khz == 8 { CONTOURS_NB[k][contour] } else { CONTOURS[k][contour] };
                *l = (shortest + lag as i32 + i32::from(bend)).clamp(shortest, longest);
            }
            let book = r.symbol(&LTP_PER_INDEX_CDF, 1);
            for taps in &mut c.taps_q14 {
                *taps = match book {
                    0 => LTP_GAINS_0[r.symbol(&LTP_GAIN_CDF_0, 1)],
                    1 => LTP_GAINS_1[r.symbol(&LTP_GAIN_CDF_1, 3)],
                    _ => LTP_GAINS_2[r.symbol(&LTP_GAIN_CDF_2, 10)],
                };
            }
            c.ltp_scale_q14 = LTP_SCALES_Q14[r.symbol(&LTP_SCALE_CDF, 2)];
        }
        c.seed = r.symbol(&SEED_CDF, 2) as i32;
        excitation(r, signal, offset, &mut pulses[..self.frame]);
        self.active = r.symbol(&VAD_FLAG_CDF, 1) == 1;
        self.more_frames = r.symbol(&FRAME_TERMINATION_CDF, 2) == 1;

        self.bytes_left = r.bytes_left();
        if self.bytes_left < 0 || self.bytes_left == 0 && !r.ends_whole() {
            r.error = true;
        }
        c
    }
}

/// The excitation's pulses into `out` (whole blocks).
fn excitation(r: &mut Range, signal: usize, offset: usize, out: &mut [i32]) {
    let level = r.symbol(&RATE_LEVELS_CDF[signal], 4);
    // Each block's pulses, and how many low bits theirs have besides.
    let mut blocks = [(0usize, 0u32); FRAME_MAX / BLOCK];
    let count = out.len() / BLOCK;
    for (pulses, low) in &mut blocks[..count] {
        *pulses = r.symbol(&PULSES_PER_BLOCK_CDF[level], 6);
        while *pulses == PULSES_MAX + 1 {
            *low += 1;
            *pulses = r.symbol(&PULSES_PER_BLOCK_CDF[9], 6);
        }
    }
    for (block, &(pulses, _)) in out.chunks_exact_mut(BLOCK).zip(&blocks) {
        split(r, pulses, block);
    }
    for (block, &(_, low)) in out.chunks_exact_mut(BLOCK).zip(&blocks).filter(|(_, b)| b.1 > 0) {
        for q in block {
            for _ in 0..low {
                *q = (*q << 1) + r.symbol(&LSB_CDF, 1) as i32;
            }
        }
    }
    let sign = [0, SIGN_CDF[9 * (2 * signal + offset) + level], 0xFFFF];
    for q in out.iter_mut().filter(|q| **q > 0) {
        if r.symbol(&sign, 1) == 0 {
            *q = -*q;
        }
    }
}

/// `pulses` dealt out over `out`, half by half (`SKP_Silk_shell_decoder`).
fn split(r: &mut Range, pulses: usize, out: &mut [i32]) {
    let table: &[u16] = match out.len() {
        16 => &SHELL_CODE_3,
        8 => &SHELL_CODE_2,
        4 => &SHELL_CODE_1,
        2 => &SHELL_CODE_0,
        _ => {
            out.iter_mut().for_each(|o| *o = pulses as i32);
            return;
        }
    };
    let left = match pulses {
        0 => 0,
        // (A count its table does not go to is no SILK's: the symbol fails.)
        _ => r.symbol(SHELL_CODE_OFFSETS.get(pulses).and_then(|&at| table.get(at..at + pulses + 2)).unwrap_or(&[]), pulses >> 1),
    };
    let (first, second) = out.split_at_mut(out.len() / 2);
    split(r, left.min(pulses), first);
    split(r, pulses - left.min(pulses), second);
}
