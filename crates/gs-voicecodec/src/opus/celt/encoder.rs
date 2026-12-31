//! CELT the other way (`celt_encoder.c`): the player's own voice, always in frames of one kind,
//! 20 ms of one channel at 24 kHz with what is below 8 kHz of it (the game plays voice at
//! 11 kHz). The choices the original makes by watching for music are left at its plain ones.

use super::allocation::{self, FINE_MAX};
use super::tables::*;
use super::{BANDS, BLOCK, COMB_MIN, Comb, OVERLAP, SILENCE, SPECTRUM, Spread, bands, half_of_part, larger, part_of_step, pitch, prediction, share_of_one, transform};
use crate::opus::range::{FINE, width};
use crate::opus::writer::Writer;

/// Samples of a frame.
pub const FRAME: usize = 480;
/// Its packet's first byte: sound up to 8 kHz, 20 ms, one channel, one frame.
const SHAPE: u8 = 23 << 3;
/// The bands coded, and the frame's size as the tables count it: 8 blocks of 2.5 ms.
const END: usize = 17;
const LM: u32 = 3;
const BLOCKS: usize = 1 << LM;
/// Samples of 48 kHz one of the input is.
const UP: usize = SPECTRUM / FRAME;
/// The pre-emphasis the decoder takes off.
const EMPHASIS: f32 = 0.850_006_1;
/// The longest period of the comb filter (samples at 48 kHz).
const COMB_MAX: usize = 1024;

/// The microphone's encoder.
#[derive(Debug)]
pub struct Encoder {
    /// The signal before this frame, and the end of the last one's through its comb filter,
    /// which this one's first window overlaps.
    before: [f32; COMB_MAX],
    tail: [f32; OVERLAP],
    comb: Comb,
    /// The bands' energies as the decoder has them.
    energy: [f32; BANDS],
    /// Whether a frame went before, and how many in a row were of short blocks.
    going: bool,
    short: u32,
    /// How peaked the shapes have been, and what they were spread by.
    peaked: i32,
    spread: usize,
    /// The last frame's range at its end: a decoder in step with this has the same.
    #[cfg(test)]
    ended: u32,
}

impl Default for Encoder {
    fn default() -> Self {
        Self { before: [0.0; COMB_MAX], tail: [0.0; OVERLAP], comb: Comb::default(), energy: [0.0; BANDS], going: false, short: 0, peaked: 0, spread: 2, #[cfg(test)] ended: 0 }
    }
}

impl Encoder {
    /// A frame of `pcm` as a packet of all of `packet` (40 bytes at the least).
    pub fn encode(&mut self, pcm: &[i16; FRAME], packet: &mut [u8]) {
        let Some((first, frame)) = packet.split_first_mut() else { return };
        *first = SHAPE;
        let bits = frame.len() as i32 * 8;
        let mut w = Writer::new(frame);

        // Pre-emphasized at 48 kHz, every other sample 0.
        let mut plain = [0f32; COMB_MAX + SPECTRUM];
        plain[..COMB_MAX].copy_from_slice(&self.before);
        for (two, &s) in plain[COMB_MAX..].as_chunks_mut::<UP>().0.iter_mut().zip(pcm) {
            two[0] = f32::from(s);
            two[1] = -EMPHASIS * f32::from(s);
        }
        self.before.copy_from_slice(&plain[SPECTRUM..]);
        // What the voice repeats taken out of it; the decoder puts it back.
        let comb = self.comb(&plain);
        let mut signal = [0f32; OVERLAP + SPECTRUM];
        signal[..OVERLAP].copy_from_slice(&self.tail);
        comb_out(&plain, self.comb, comb, &mut signal[OVERLAP..]);
        self.tail.copy_from_slice(&signal[SPECTRUM..]);
        self.comb = comb;

        let (transient, sharp) = transient(&signal);
        let blocks = if transient { BLOCKS } else { 1 };
        let mut x = [0f32; SPECTRUM];
        for b in 0..blocks {
            transform::forward(&signal[b * BLOCK..], blocks, if transient { LM as usize } else { 0 }, &mut x[b..]);
        }
        // Each band's energy, in 6 dB from what it has on the whole, and its shape.
        let mut level = [0f32; BANDS];
        for i in 0..END {
            let band = &mut x[EDGES[i] << LM..EDGES[i + 1] << LM];
            band.iter_mut().for_each(|x| *x *= UP as f32);
            let length = (1e-27 + band.iter().map(|x| x * x).sum::<f32>()).sqrt();
            level[i] = length.log2() - MEANS[i];
            band.iter_mut().for_each(|x| *x /= length);
        }

        // Not silent.
        w.bit(false, 15);
        write_comb(&mut w, comb);
        w.bit(transient, 3);
        let mut rest = self.write_energies(&mut w, &level);
        // Every band in the resolution of the frame's blocks: that is change 1 of short ones,
        // of the first of the two tables.
        w.bit(transient, if transient { 2 } else { 4 });
        for _ in 1..END {
            w.bit(false, if transient { 4 } else { 5 });
        }
        if transient {
            w.bit(false, 1);
        }
        self.spread = if transient { 2 } else { self.spread(&x) };
        w.symbol(self.spread, &SPREAD, 5);

        let caps = allocation::caps(LM);
        for &cap in &caps[..END] {
            if w.tell_fine() + (6 << FINE) < bits << FINE && cap > 0 {
                w.bit(false, 6);
            }
        }
        let trim = trim(&level, sharp);
        w.symbol(trim, &TRIM, 7);
        let left = (bits << FINE) - w.tell_fine() - 1;
        let collapses = if transient && left >= (LM as i32 + 2) << FINE { 1 << FINE } else { 0 };
        let keep = || {
            w.bit(true, 1);
            true
        };
        let shares = allocation::allocate(keep, 0..END, LM, &[0; BANDS], &caps, trim as i32, left - collapses);

        for i in (0..END).filter(|&i| shares.energy[i] > 0) {
            let parts = 1 << shares.energy[i];
            let at = ((rest[i] + 0.5) * parts as f32).floor().clamp(0.0, (parts - 1) as f32) as u32;
            w.raw(at, shares.energy[i] as u32);
            let step = part_of_step(at, shares.energy[i] as u32);
            self.energy[i] += step;
            rest[i] -= step;
        }
        let layout = bands::Layout {
            bands: 0..END,
            lm: LM,
            blocks,
            spread: [Spread::None, Spread::Light, Spread::Normal, Spread::Aggressive][self.spread],
            coded: shares.coded,
            resolution: &[0; BANDS],
            bits: &shares.shape,
            total: (bits << FINE) - collapses,
            balance: shares.balance,
        };
        bands::write_shapes(&mut w, &layout, &mut x);
        if collapses > 0 {
            // Blocks left empty filled with noise, unless frames like this go on.
            w.raw(u32::from(self.short < 2), 1);
        }
        let mut spare = bits - w.tell();
        for later in [false, true] {
            for i in (0..END).filter(|&i| shares.energy[i] < FINE_MAX && shares.later[i] == later) {
                if spare < 1 {
                    break;
                }
                let half = u32::from(rest[i] >= 0.0);
                w.raw(half, 1);
                self.energy[i] += half_of_part(half, shares.energy[i]);
                spare -= 1;
            }
        }
        #[cfg(test)]
        {
            self.ended = w.seed();
        }
        w.finish();
        self.short = if transient { self.short + 1 } else { 0 };
        self.going = true;
    }

    /// The comb filter for the frame that ends `plain` (`run_prefilter`): at its pitch, as strong
    /// as the voice repeats itself there, or none.
    fn comb(&self, plain: &[f32; COMB_MAX + SPECTRUM]) -> Comb {
        let low = pitch::halved(plain);
        // (The shortest periods are alike by themselves.)
        let found = pitch::search(&low, COMB_MAX, SPECTRUM, COMB_MAX - 3 * COMB_MIN);
        let last = self.comb;
        let (period, gain) = pitch::refined(&low, COMB_MAX, SPECTRUM, found, (last.period, last.gain));
        let period = period.min(COMB_MAX - 2);
        let mut gain = 0.7 * gain;
        let mut least = 0.2f32;
        if period.abs_diff(last.period) * 10 > period {
            least += 0.2;
        }
        if last.gain > 0.4 {
            least -= 0.1;
        }
        if last.gain > 0.55 {
            least -= 0.1;
        }
        if gain < least.max(0.2) {
            return Comb { period, ..Comb::default() };
        }
        if (gain - last.gain).abs() < 0.1 {
            gain = last.gain;
        }
        Comb { period, gain: COMB_STEP * (gain / COMB_STEP).round().clamp(1.0, 8.0), shape: 0 }
    }

    /// The bands' energies written to 6 dB (`quant_coarse_energy`); what is left of each.
    fn write_energies(&mut self, w: &mut Writer, level: &[f32; BANDS]) -> [f32; BANDS] {
        /// The most a band falls by from one frame to the next, in 6 dB: one of few bins would
        /// go up and down with every period of the voice.
        const FALL: f32 = 10.0;
        let alone = !self.going;
        w.bit(alone, 3);
        let (from_last, from_below) = prediction(alone, LM as usize);
        let model = &ENERGY_MODEL[LM as usize][usize::from(alone)];
        let mut below = 0f32;
        let mut rest = [0f32; BANDS];
        for i in 0..END {
            let last = from_last * larger(-9.0, self.energy[i]);
            let off = level[i] - last - below;
            let mut step = (off + 0.5).floor() as i32;
            let least = larger(SILENCE, self.energy[i]) - FALL;
            if step < 0 && level[i] < least {
                step = (step + (least - level[i]) as i32).min(0);
            }
            let step = write_step(w, step, u32::from(model[2 * i]) << 7, i32::from(model[2 * i + 1]) << 6) as f32;
            rest[i] = off - step;
            self.energy[i] = last + below + step;
            below = below + step - from_below * step;
        }
        rest
    }

    /// How far the pulses are to be spread: less the more of the shapes is in a few of their
    /// numbers (`spreading_decision`).
    fn spread(&mut self, x: &[f32; SPECTRUM]) -> usize {
        let (mut sum, mut count) = (0, 0);
        for i in 0..END {
            let band = &x[EDGES[i] << LM..EDGES[i + 1] << LM];
            if band.len() <= 8 {
                continue;
            }
            // Of each band: whether half of it is under a half, a quarter, an eighth of the mean.
            let under = |most: f32| 2 * band.iter().filter(|&x| x * x * (band.len() as f32) < most).count() >= band.len();
            sum += [0.25, 0.0625, 0.015_625].into_iter().filter(|&most| under(most)).count() as i32;
            count += 1;
        }
        self.peaked = ((sum << 8) / count + self.peaked) >> 1;
        let held = (3 * self.peaked + ((3 - self.spread as i32) << 7) + 64 + 2) >> 2;
        match held {
            ..80 => 3,
            80..256 => 2,
            256..384 => 1,
            _ => 0,
        }
    }
}

/// A step of the comb filter's gain.
const COMB_STEP: f32 = 0.093_75;

/// The last frame of `plain` without what the comb filter will add to it again, which fades
/// from `last` to `now` over the frame's first 2.5 ms.
fn comb_out(plain: &[f32; COMB_MAX + SPECTRUM], last: Comb, now: Comb, out: &mut [f32]) {
    let bounded = |c: Comb| Comb { period: c.period.max(COMB_MIN), ..c };
    let (last, now) = (bounded(last), bounded(now));
    let (old, new) = (last.taps(), now.taps());
    for (i, o) in out.iter_mut().enumerate() {
        let at = COMB_MAX + i;
        let f = WINDOW.get(i).map_or(1.0, |w| w * w);
        let x = last.at(plain, at, old.map(|t| -(1.0 - f) * t), plain[at]);
        *o = now.at(plain, at, new.map(|t| -f * t), x);
    }
}

fn write_comb(w: &mut Writer, comb: Comb) {
    let on = comb.gain > 0.0;
    w.bit(on, 1);
    if on {
        let period = comb.period as u32 + 1;
        let octave = width(period) as u32 - 5;
        w.uniform(octave, 6);
        w.raw(period - (16 << octave), 4 + octave);
        w.raw((comb.gain / COMB_STEP).round() as u32 - 1, 3);
        w.symbol(comb.shape, &TAPSET, 2);
    }
}

/// A step of energy written (`ec_laplace_encode`), [`super::laplace`]'s other end; the step
/// written, nearer to 0 when there is no code for one so far.
fn write_step(w: &mut Writer, step: i32, zero: u32, decay: i32) -> i32 {
    if step == 0 {
        w.put_part_of_power(0, zero, 15);
        return 0;
    }
    let (negative, far) = (u32::from(step < 0), step.abs());
    let (mut at, mut low, mut size) = (1, zero, share_of_one(zero, decay));
    while size > 0 && at < far {
        low += 2 * size + 2;
        size = (2 * size * decay as u32) >> 15;
        at += 1;
    }
    if size == 0 {
        // Everything further is as likely as one part.
        let most = (32768 - low + negative) >> 1;
        let more = ((far - at) as u32).min(most - 1);
        low += 2 * more + 1 - negative;
        w.put_part_of_power(low, (low + 1).min(32768), 15);
        at += more as i32;
    } else {
        size += 1;
        low += size * (1 - negative);
        w.put_part_of_power(low, low + size, 15);
    }
    if step < 0 { -at } else { at }
}

/// Whether the frame's sound starts so sharply that it is better told in short blocks, and how
/// sharply (`transient_analysis`): by how much its loudest stands over what masks it.
fn transient(signal: &[f32; OVERLAP + SPECTRUM]) -> (bool, f32) {
    const HALF: usize = (OVERLAP + SPECTRUM) / 2;
    /// 6·64/x, made on real sounds.
    const INVERSE: [u8; 128] = [
        255, 255, 156, 110, 86, 70, 59, 51, 45, 40, 37, 33, 31, 28, 26, 25, 23, 22, 21, 20, 19, 18, 17, 16, 16, 15, 15, 14, 13, 13, 12, 12, 12, 12, 11, 11, 11, 10, 10, 10, 9, 9, 9, 9, 9, 9, 8, 8, 8, 8, 8, 7, 7, 7, 7,
        7, 7, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3,
        3, 2,
    ];
    // The energy of what is high in it, two samples at a time.
    let mut energy = [0f32; HALF];
    let (mut one, mut two) = (0f32, 0f32);
    for (i, &x) in signal.iter().enumerate() {
        let y = one + x;
        let before = one;
        one = before - x + 0.5 * two;
        two = x - before;
        // (The filter starts from nothing.)
        if i >= 12 {
            energy[i / 2] += y * y;
        }
    }
    let mut mean: f32 = energy.iter().sum();
    // What masks it: after a sound, and before one.
    let mut level = 0f32;
    for e in &mut energy {
        level = *e + (1.0 - 0.0625) * level;
        *e = 0.0625 * level;
    }
    let (mut level, mut most) = (0f32, 0f32);
    for e in energy.iter_mut().rev() {
        level = *e + 0.875 * level;
        *e = 0.125 * level;
        most = most.max(*e);
    }
    mean = (mean * most * 0.5 * HALF as f32).sqrt();
    let scale = HALF as f32 / (1e-15 + mean);
    let unmasked: i32 = energy[12..HALF - 5].iter().step_by(4).map(|e| i32::from(INVERSE[(64.0 * scale * (e + 1e-15)).clamp(0.0, 127.0) as usize])).sum();
    let unmasked = 64 * unmasked * 4 / (6 * (HALF as i32 - 17));
    let over = ((27 * unmasked) as f32).sqrt() - 42.0;
    (unmasked > 200, (0.0069 * over.clamp(0.0, 163.0) - 0.139).max(0.0).sqrt())
}

/// How the bits lean from the low bands to the high, 0 to 10 (`alloc_trim_analysis`): to the
/// low the steeper the spectrum falls, and in a sharp sound.
fn trim(level: &[f32; BANDS], sharp: f32) -> usize {
    let tilt = level[..END - 1].iter().zip(0..).map(|(l, i)| l * (2 + 2 * i - END as i32) as f32).sum::<f32>() / (END - 1) as f32;
    let trim = 4.0 - ((tilt + 1.0) / 6.0).clamp(-2.0, 2.0) - 2.0 * sharp;
    (trim + 0.5).floor().clamp(0.0, 10.0) as usize
}

#[cfg(test)]
mod tests {
    use super::super::Celt;
    use super::*;
    use crate::opus::Decoder;
    use crate::opus::range::Range;

    /// Frame `k` of a voice: 40 harmonics of a pitch that wanders about 120 Hz.
    fn voice(k: usize) -> [i16; FRAME] {
        std::array::from_fn(|i| {
            let t = (k * FRAME + i) as f32 / 24000.0;
            let turn = std::f32::consts::TAU * (120.0 * t + 0.3 * (7.0 * t).sin());
            ((1..40).map(|h| (turn * h as f32 + h as f32).sin() / h as f32).sum::<f32>() * 6000.0) as i16
        })
    }

    #[test]
    fn a_voice_comes_back_as_it_was() {
        let (mut encoder, mut decoder) = (Encoder::default(), Decoder::default());
        let (mut said, mut heard) = (Vec::new(), Vec::new());
        for k in 0..50 {
            let mut packet = [0u8; 120];
            let pcm = voice(k);
            encoder.encode(&pcm, &mut packet);
            said.extend(pcm.into_iter().step_by(2).map(f32::from));
            assert!(decoder.decode(&packet, &mut heard).is_some());
        }
        // 2.5 ms later, the overlap of the frames.
        let (mut energy, mut noise) = (0f32, 0f32);
        for (&s, &h) in said.iter().zip(&heard[30..]).skip(1200) {
            energy += s * s;
            noise += (s - f32::from(h)) * (s - f32::from(h));
        }
        let over = 10.0 * (energy / noise).log10();
        assert!(over > 18.0, "{over} dB over the noise");
    }

    #[test]
    fn the_decoder_ends_every_frame_where_the_encoder_did() {
        let mut seed = 1u32;
        let mut random = || super::super::noise(&mut seed) as i32 >> 16;
        for size in [40, 77, 120, 160] {
            let (mut encoder, mut decoder) = (Encoder::default(), Celt { end: END, ..Celt::default() });
            for k in 0..48 {
                let pcm: [i16; FRAME] = match k / 6 {
                    0 | 4 => voice(k),
                    1 => [0; FRAME],
                    2 => std::array::from_fn(|_| random() as i16),
                    3 => std::array::from_fn(|i| if i == 70 * (k % 6) { i16::MAX } else { 0 }),
                    5 => std::array::from_fn(|i| if i / 20 % 2 == 0 { i16::MIN } else { i16::MAX }),
                    6 => std::array::from_fn(|i| if i < 300 { 1 } else { random() as i16 }),
                    _ => [i16::MIN; FRAME],
                };
                let mut packet = vec![0u8; size];
                encoder.encode(&pcm, &mut packet);
                let mut out = [0f32; 240];
                assert!(decoder.decode(Some((&mut Range::new(&packet[1..]), size - 1)), &mut out).is_some(), "frame {k} of {size} bytes");
                assert_eq!(decoder.seed, encoder.ended, "frame {k} of {size} bytes");
            }
        }
    }
}
