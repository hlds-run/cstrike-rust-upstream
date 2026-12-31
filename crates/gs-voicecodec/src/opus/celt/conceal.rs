//! A frame of the transform layer that did not come (`celt_decode_lost`): the last pitch period
//! repeated through the sound's own spectral envelope, or, after 100 ms and over the speech
//! layer, noise at the bands' fading energies.

use super::pitch::{self, autocorrelation, predict};
use super::tables::{EDGES, WINDOW};
use super::{COMB_MIN, Celt, Comb, LPC, MEMORY, OVERLAP, SPECTRUM, larger, noise, normalize};

/// The pitches looked for.
const PITCH_MIN: usize = 100;
const PITCH_MAX: usize = 720;
/// The end of the signal the envelope is taken from.
const PERIOD_MAX: usize = 1024;

impl Celt {
    /// The next `n` samples made up at the signal's end.
    pub(super) fn conceal(&mut self, n: usize, lm: u32) {
        if self.lost >= 40 || self.start != 0 || self.no_pitch {
            self.fill_with_noise(n, lm);
        } else {
            self.repeat(n);
        }
        self.lost = (self.lost + (1 << lm)).min(10000);
    }

    fn fill_with_noise(&mut self, n: usize, lm: u32) {
        self.signal.copy_within(n.., 0);
        if self.extended {
            self.fold(n);
        }
        let decay = if self.lost == 0 { 1.5 } else { 0.5 };
        let mut x = [0f32; SPECTRUM];
        for i in self.start..self.end {
            self.energy[i] = larger(self.background[i], self.energy[i] - decay);
        }
        for i in self.start..self.end {
            let band = &mut x[EDGES[i] << lm..EDGES[i + 1] << lm];
            band.iter_mut().for_each(|x| *x = (noise(&mut self.seed) as i32 >> 20) as f32);
            normalize(band, 1.0);
        }
        self.synthesize(&x, n, 1, false);
        self.extended = false;
        self.no_pitch = true;
    }

    fn repeat(&mut self, n: usize) {
        let first = self.lost == 0;
        if first {
            self.pitch = self.find_pitch();
        }
        let pitch = self.pitch;
        // The end of the signal, [`LPC`] samples before it, and its residual.
        let mut excitation = [0f32; LPC + PERIOD_MAX];
        excitation.copy_from_slice(&self.signal[MEMORY - PERIOD_MAX - LPC..MEMORY]);
        if first {
            let mut ac = [0f32; LPC + 1];
            autocorrelation(&excitation[LPC..], true, &mut ac);
            ac[0] *= 1.0001;
            for (i, a) in ac.iter_mut().enumerate().skip(1) {
                let i = i as f32;
                *a -= *a * (0.008 * 0.008) * i * i;
            }
            self.lpc = [0.0; LPC];
            predict(&ac, &mut self.lpc);
        }
        let length = (2 * pitch).min(PERIOD_MAX);
        let mut residual = [0f32; PERIOD_MAX];
        let residual = &mut residual[..length];
        for (i, r) in residual.iter_mut().enumerate() {
            let at = LPC + PERIOD_MAX - length + i;
            *r = excitation[at - LPC..at].iter().zip(self.lpc.iter().rev()).fold(excitation[at], |sum, (&x, &c)| sum + c * x);
        }
        // How much quieter its second half is than its first: the repeats fade as much.
        let half = length / 2;
        let energy = |x: &[f32]| x.iter().fold(1f32, |sum, &x| sum + x * x);
        let (second, one) = (energy(&residual[length - half..]), energy(&residual[length - 2 * half..length - half]));
        let decay = (if second < one { second } else { one } / one).sqrt();

        self.signal.copy_within(n..MEMORY, 0);
        let at = MEMORY - n;
        let count = n + OVERLAP;
        let period = &residual[length - pitch..];
        let mut level = if first { 1.0 } else { 0.8 } * decay;
        let mut wanted = 0f32;
        for i in 0..count {
            if i > 0 && i % pitch == 0 {
                level *= decay;
            }
            self.signal[at + i] = level * period[i % pitch];
            let before = self.signal[at - pitch + i % pitch];
            wanted += before * before;
        }
        // Through the envelope's filter.
        let mut past = [0f32; LPC];
        past.iter_mut().zip(self.signal[..at].iter().rev()).for_each(|(p, &s)| *p = s);
        filter(&mut self.signal[at..at + count], &self.lpc, &past);

        // Never louder than what it repeats.
        let made = &mut self.signal[at..at + count];
        let got = made.iter().fold(0f32, |sum, &x| sum + x * x);
        #[allow(clippy::neg_cmp_op_on_partial_ord, reason = "sums that do not compare are silenced too")]
        if !(wanted > 0.2 * got) {
            made.fill(0.0);
        } else if wanted < got {
            let ratio = ((wanted + 1.0) / (got + 1.0)).sqrt();
            for (i, x) in made.iter_mut().enumerate() {
                *x *= if i < OVERLAP { 1.0 - WINDOW[i] * (1.0 - ratio) } else { ratio };
            }
        }
        self.extended = true;
    }

    /// The extension's end made into an overlap the next transform's start completes
    /// (`prefilter_and_fold`).
    pub(super) fn fold(&mut self, n: usize) {
        let at = MEMORY - n;
        let mut end = [0f32; OVERLAP];
        end.copy_from_slice(&self.signal[at..at + OVERLAP]);
        // Its comb filter undone, at once and not faded.
        let now = self.combs[1];
        if now.gain != 0.0 {
            let taps = now.taps().map(|t| -t);
            let comb = Comb { period: now.period.max(COMB_MIN), ..now };
            for (i, e) in end.iter_mut().enumerate() {
                *e = comb.at(&self.signal, at + i, taps, self.signal[at + i]);
            }
        }
        for i in 0..OVERLAP / 2 {
            self.signal[at + i] = WINDOW[i] * end[OVERLAP - 1 - i] + WINDOW[OVERLAP - 1 - i] * end[i];
        }
    }

    /// The signal's pitch period (`celt_plc_pitch_search`).
    fn find_pitch(&self) -> usize {
        let low = pitch::halved(&self.signal[..MEMORY]);
        pitch::search(&low, PITCH_MAX, MEMORY - PITCH_MAX, PITCH_MAX - PITCH_MIN)
    }
}

/// `x` through the all-pole filter `lpc` in place, `past` its outputs before, the newest first
/// (`celt_iir`). Four samples at once as there, for the order the sums are made in.
fn filter(x: &mut [f32], lpc: &[f32; LPC], past: &[f32; LPC]) {
    let mut y = [0f32; LPC + SPECTRUM + OVERLAP];
    y[..LPC].iter_mut().zip(past.iter().rev()).for_each(|(y, &p)| *y = -p);
    for (i, four) in x.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let at = 4 * i + LPC;
        for (k, x) in four.iter_mut().enumerate() {
            // The outputs before these four, the oldest first; then these four's, the newest.
            let sum = y[at + k - LPC..at].iter().zip(lpc.iter().rev()).fold(*x, |sum, (&y, &c)| sum + c * y);
            let sum = y[at..at + k].iter().rev().zip(lpc).fold(sum, |sum, (&y, &c)| sum + y * c);
            *x = sum;
            y[at + k] = -sum;
        }
    }
}
