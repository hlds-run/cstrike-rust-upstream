//! CELT, Opus' transform layer (`celt_decoder.c`): one channel at 48 kHz, every fourth sample
//! of it given out. Alone it carries any sound; over the speech layer the bands above 8 kHz.
//!
//! A frame of 2.5 to 20 ms is the bands' energies ([`Celt::decode`]), their bits
//! ([`allocation`]) and shapes ([`bands`], [`pulses`]), an inverse MDCT ([`transform`]) and a
//! comb filter at the pitch. The arithmetic is libopus' own, step for step, so that the samples
//! are too.

mod allocation;
mod bands;
mod conceal;
pub mod encoder;
mod pitch;
mod pulses;
mod tables;
mod transform;

use super::range::{FINE, Range};
use allocation::FINE_MAX;
use tables::*;

const BANDS: usize = 21;
/// Bins of 20 ms.
const SPECTRUM: usize = 960;
/// Bins of the widest band at 20 ms.
const BAND_MAX: usize = 176;
/// Samples of the shortest block, 2.5 ms at 48 kHz.
const BLOCK: usize = 120;
/// Samples a block overlaps the next by.
const OVERLAP: usize = 120;
/// Samples kept of the output, for the comb filter and the concealment.
const MEMORY: usize = 2048;
/// Samples of 48 kHz one of the output is.
const DOWN: usize = 4;
/// The least pitch of the comb filter.
const COMB_MIN: usize = 15;
/// The order of the concealment's prediction.
const LPC: usize = 24;
/// The energy of silence.
const SILENCE: f32 = -28.0;

/// How far pulses are spread over their neighbours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spread {
    None,
    Light,
    Normal,
    Aggressive,
}

/// The comb filter at the pitch.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Comb {
    period: usize,
    gain: f32,
    shape: usize,
}

impl Comb {
    /// Its three taps.
    fn taps(&self) -> [f32; 3] {
        const TAPS: [[f32; 3]; 3] = [[0.306_640_62, 0.217_041_02, 0.129_638_67], [0.463_867_2, 0.268_066_4, 0.0], [0.799_804_7, 0.100_097_656, 0.0]];
        TAPS[self.shape].map(|t| self.gain * t)
    }

    /// What it adds at `at` of `x`.
    fn at(&self, x: &[f32], at: usize, taps: [f32; 3], from: f32) -> f32 {
        let back = at - self.period;
        from + taps[0] * x[back] + taps[1] * (x[back + 1] + x[back - 1]) + taps[2] * (x[back + 2] + x[back - 2])
    }
}

/// The transform layer's state.
#[derive(Debug)]
pub struct Celt {
    /// The bands coded: from 0 or, over the speech layer, 17.
    pub start: usize,
    pub end: usize,
    seed: u32,
    /// The pitch the concealment repeats, and its prediction filter.
    pitch: usize,
    lpc: [f32; LPC],
    /// Blocks of 2.5 ms made up in a row.
    lost: i32,
    /// Too little was decoded to look for a pitch in.
    no_pitch: bool,
    /// The comb filter of the frame before the last, and the last's.
    combs: [Comb; 2],
    /// The last frame was extended, not transformed: its end is not an overlap yet.
    extended: bool,
    /// The de-emphasis filter's state.
    emphasis: f32,
    signal: [f32; MEMORY + OVERLAP],
    /// The bands' energies: as decoded or decayed, as last decoded, of the frames before, and
    /// the background's.
    energy: [f32; BANDS],
    decoded: [f32; BANDS],
    before: [[f32; BANDS]; 2],
    background: [f32; BANDS],
}

impl Default for Celt {
    fn default() -> Self {
        Self {
            start: 0,
            end: BANDS,
            seed: 0,
            pitch: 0,
            lpc: [0.0; LPC],
            lost: 0,
            no_pitch: true,
            combs: [Comb::default(); 2],
            extended: false,
            emphasis: 0.0,
            signal: [0.0; MEMORY + OVERLAP],
            energy: [0.0; BANDS],
            decoded: [0.0; BANDS],
            before: [[SILENCE; BANDS]; 2],
            background: [0.0; BANDS],
        }
    }
}

impl Celt {
    /// Everything forgotten but the bands coded.
    pub fn reset(&mut self) {
        *self = Self { start: self.start, end: self.end, ..Self::default() };
    }

    /// The frame `r` holds, of `out.len()` samples at 12 kHz (2.5, 5, 10 or 20 ms) with `len`
    /// bytes, decoded into `out`; made up without one. `None` when it said more than it has.
    pub fn decode(&mut self, frame: Option<(&mut Range, usize)>, out: &mut [f32]) -> Option<()> {
        let n = out.len() * DOWN;
        let lm = (n / BLOCK).ilog2();
        let Some((r, len)) = frame.filter(|&(_, len)| len > 1) else {
            self.conceal(n, lm);
            self.emphasize(n, out);
            return Some(());
        };
        if self.lost == 0 {
            self.no_pitch = false;
        }
        for (e, &d) in self.energy.iter_mut().zip(&self.decoded) {
            *e = larger(*e, d);
        }

        let bits = len as i32 * 8;
        let silent = match r.tell() {
            told if told >= bits => true,
            1 => r.bit(15),
            _ => false,
        };
        if silent {
            r.finish();
        }
        let mut comb = Comb::default();
        if self.start == 0 && r.tell() + 16 <= bits && r.bit(1) {
            let octave = r.uniform(6);
            comb.period = (16 << octave) + r.raw(4 + octave) as usize - 1;
            let gain = r.raw(3);
            if r.tell() + 2 <= bits {
                comb.shape = r.symbol(&TAPSET, 2);
            }
            comb.gain = 0.09375 * (gain + 1) as f32;
        }
        let transient = lm > 0 && r.tell() + 3 <= bits && r.bit(3);
        let alone = r.tell() + 3 <= bits && r.bit(3);
        if !alone && self.lost != 0 {
            self.energies_after_loss(lm);
        }
        self.coarse_energies(r, alone, lm);
        let resolution = self.resolutions(r, transient, lm);
        let spread = if r.tell() + 4 <= bits { r.symbol(&SPREAD, 5) } else { 2 };
        let spread = [Spread::None, Spread::Light, Spread::Normal, Spread::Aggressive][spread];

        // What each band gets besides its share, and the shares.
        let caps = allocation::caps(lm);
        let mut boosts = [0; BANDS];
        let mut fine_bits = bits << FINE;
        let mut cost = 6;
        for i in self.start..self.end {
            let step = allocation::boost(i, lm);
            let mut next = cost;
            while r.tell_fine() + ((next as i32) << FINE) < fine_bits && boosts[i] < caps[i] && r.bit(next) {
                boosts[i] += step;
                fine_bits -= step;
                next = 1;
            }
            if boosts[i] > 0 {
                cost = 2.max(cost - 1);
            }
        }
        let trim = if r.tell_fine() + (6 << FINE) <= fine_bits { r.symbol(&TRIM, 7) as i32 } else { 5 };
        let left = (bits << FINE) - r.tell_fine() - 1;
        let collapses = if transient && lm >= 2 && left >= (lm as i32 + 2) << FINE { 1 << FINE } else { 0 };
        let shares = allocation::allocate(|| r.bit(1), self.start..self.end, lm, &boosts, &caps, trim, left - collapses);

        for i in (self.start..self.end).filter(|&i| shares.energy[i] > 0) {
            let bits = shares.energy[i] as u32;
            self.energy[i] += part_of_step(r.raw(bits), bits);
        }
        self.signal.copy_within(n.., 0);

        let layout = bands::Layout {
            bands: self.start..self.end,
            lm,
            blocks: if transient { 1 << lm } else { 1 },
            spread,
            coded: shares.coded,
            resolution: &resolution,
            bits: &shares.shape,
            total: (bits << FINE) - collapses,
            balance: shares.balance,
        };
        let mut x = [0f32; SPECTRUM];
        let mut masks = [0u8; BANDS];
        bands::shapes(r, &layout, &mut self.seed, &mut x, &mut masks);
        let refill = collapses > 0 && r.raw(1) != 0;
        // The bits left, one for each band's energy, those least sure of it first.
        let mut spare = bits - r.tell();
        for later in [false, true] {
            for i in (self.start..self.end).filter(|&i| shares.energy[i] < FINE_MAX && shares.later[i] == later) {
                if spare < 1 {
                    break;
                }
                self.energy[i] += half_of_part(r.raw(1), shares.energy[i]);
                spare -= 1;
            }
        }
        if refill {
            self.refill(&mut x, &masks, &shares.shape, lm);
        }
        if silent {
            self.energy = [SILENCE; BANDS];
        }
        if self.extended {
            self.fold(n);
        }
        self.synthesize(&x, n, layout.blocks, silent);

        // The comb filter fades from the last frame's to this one's.
        for c in &mut self.combs {
            c.period = c.period.max(COMB_MIN);
        }
        let [last, now] = self.combs;
        let at = MEMORY - n;
        comb_filter(&mut self.signal, at, BLOCK, last, now);
        if lm > 0 {
            comb_filter(&mut self.signal, at + BLOCK, n - BLOCK, now, comb);
        }
        self.combs = if lm > 0 { [comb, comb] } else { [now, comb] };

        self.decoded = self.energy;
        if transient {
            self.before[0].iter_mut().zip(&self.energy).for_each(|(b, &e)| *b = lesser(*b, e));
        } else {
            self.before = [self.energy, self.before[0]];
        }
        let rise = (self.lost + (1 << lm)).min(160) as f32 * 0.001;
        for (b, &e) in self.background.iter_mut().zip(&self.energy) {
            *b = lesser(*b + rise, e);
        }
        for i in (0..self.start).chain(self.end..BANDS) {
            (self.energy[i], self.decoded[i]) = (0.0, 0.0);
            self.before.iter_mut().for_each(|b| b[i] = SILENCE);
        }
        self.seed = r.seed();
        self.emphasize(n, out);
        self.lost = 0;
        self.extended = false;
        (r.tell() <= bits).then_some(())
    }

    /// Energies made up while frames were lost brought to where the ones before them led.
    fn energies_after_loss(&mut self, lm: u32) {
        let missing = (self.lost >> lm).min(10);
        let safety = match lm {
            0 => 1.5,
            1 => 0.5,
            _ => 0.0,
        };
        for i in self.start..self.end {
            let (e, one, two) = (self.energy[i], self.before[0][i], self.before[1][i]);
            self.energy[i] = if e < larger(one, two) {
                let slope = larger(one - e, 0.5 * (two - e));
                larger(-20.0, e - larger(0.0, (1 + missing) as f32 * slope))
            } else {
                lesser(lesser(e, one), two)
            } - safety;
        }
    }

    /// The bands' energies to 6 dB (`unquant_coarse_energy`), as steps from what the last frame
    /// (unless this one stands `alone`) and the band below predict.
    fn coarse_energies(&mut self, r: &mut Range, alone: bool, lm: u32) {
        let lm = lm as usize;
        let (from_last, from_below) = prediction(alone, lm);
        let model = &ENERGY_MODEL[lm][usize::from(alone)];
        let mut below = 0f32;
        for i in self.start..self.end {
            let step = match r.bits_in() - r.tell() {
                15.. => {
                    let at = 2 * i.min(20);
                    laplace(r, u32::from(model[at]) << 7, i32::from(model[at + 1]) << 6)
                }
                2.. => {
                    let s = r.symbol(&[2, 1, 0], 2) as i32;
                    (s >> 1) ^ -(s & 1)
                }
                1 => -i32::from(r.bit(1)),
                _ => -1,
            } as f32;
            self.energy[i] = from_last * larger(-9.0, self.energy[i]) + below + step;
            below = below + step - from_below * step;
        }
    }

    /// Each band's change of time-frequency resolution (`tf_decode`).
    fn resolutions(&self, r: &mut Range, transient: bool, lm: u32) -> [i32; BANDS] {
        let mut changes = [0; BANDS];
        let table = &TIME_FREQUENCY[lm as usize];
        let short = usize::from(transient);
        let mut cost = if transient { 2 } else { 4 };
        let mut bits = r.bits_in();
        let choice = lm > 0 && r.tell() + cost < bits;
        bits -= i32::from(choice);
        let (mut now, mut any) = (false, false);
        for change in &mut changes[self.start..self.end] {
            if r.tell() + cost <= bits {
                now ^= r.bit(cost as u32);
                any |= now;
            }
            *change = i32::from(now);
            cost = if transient { 4 } else { 5 };
        }
        let at = 4 * short + usize::from(any);
        let other = choice && table[at] != table[at + 2] && r.bit(1);
        for change in &mut changes[self.start..self.end] {
            *change = table[4 * short + 2 * usize::from(other) + *change as usize];
        }
        changes
    }

    /// Short blocks a band got nothing in filled with noise as loud as the bands were before
    /// (`anti_collapse`).
    fn refill(&mut self, x: &mut [f32; SPECTRUM], masks: &[u8; BANDS], bits: &[i32; BANDS], lm: u32) {
        let mut seed = self.seed;
        for i in self.start..self.end {
            let width = EDGES[i + 1] - EDGES[i];
            let depth = ((1 + bits[i]) as u32 / width as u32) >> lm;
            let most = 0.5 * power_of_two(-0.125 * depth as f32);
            let unit = 1.0 / ((width << lm) as f32).sqrt();
            let above = larger(0.0, self.energy[i] - lesser(self.before[0][i], self.before[1][i]));
            let mut level = 2.0 * power_of_two(-above);
            if lm == 3 {
                level *= std::f32::consts::SQRT_2;
            }
            let level = lesser(most, level) * unit;
            let band = &mut x[EDGES[i] << lm..EDGES[i + 1] << lm];
            let mut filled = false;
            for k in (0..1 << lm).filter(|k| masks[i] >> k & 1 == 0) {
                for x in band[k..].iter_mut().step_by(1 << lm) {
                    *x = if noise(&mut seed) & 0x8000 != 0 { level } else { -level };
                }
                filled = true;
            }
            if filled {
                normalize(band, 1.0);
            }
        }
    }

    /// The bands' shapes at their energies, transformed onto the end of the signal
    /// (`celt_synthesis`).
    fn synthesize(&mut self, x: &[f32; SPECTRUM], n: usize, blocks: usize, silent: bool) {
        let m = n / BLOCK;
        let mut spectrum = [0f32; SPECTRUM];
        if !silent {
            // Nothing above what the output's rate can carry.
            let top = (m * EDGES[self.end]).min(n / DOWN);
            for i in self.start..self.end {
                let gain = power_of_two(lesser(32.0, self.energy[i] + MEANS[i]));
                let band = (m * EDGES[i]).min(top)..(m * EDGES[i + 1]).min(top);
                spectrum[band.clone()].iter_mut().zip(&x[band]).for_each(|(s, &x)| *s = x * gain);
            }
        }
        let at = MEMORY - n;
        let shift = (SPECTRUM / (n / blocks)).ilog2() as usize;
        for b in 0..blocks {
            transform::inverse(&spectrum[b..n], blocks, shift, &mut self.signal[at + b * (n / blocks)..]);
        }
    }

    /// The last `n` samples de-emphasized, every fourth given out (`deemphasis`).
    fn emphasize(&mut self, n: usize, out: &mut [f32]) {
        const TINY: f32 = 1e-30;
        let mut m = self.emphasis;
        for (o, four) in out.iter_mut().zip(self.signal[MEMORY - n..MEMORY].as_chunks::<DOWN>().0) {
            for (k, &s) in four.iter().enumerate() {
                let y = s + TINY + m;
                m = 0.850_006_1 * y;
                if k == 0 {
                    *o = y * (1.0 / 32768.0);
                }
            }
        }
        self.emphasis = m;
    }
}

/// The signal from `at` through a comb filter that fades from `last` to `now` over its first
/// 2.5 ms (`comb_filter`, in place).
fn comb_filter(x: &mut [f32], at: usize, n: usize, last: Comb, now: Comb) {
    if last.gain == 0.0 && now.gain == 0.0 {
        return;
    }
    let bounded = |c: Comb| Comb { period: c.period.max(COMB_MIN), ..c };
    let (last, now) = (bounded(last), bounded(now));
    let (old, new) = (last.taps(), now.taps());
    let fade = if last == now { 0 } else { OVERLAP };
    for i in 0..fade {
        let f = WINDOW[i] * WINDOW[i];
        let y = last.at(x, at + i, old.map(|t| (1.0 - f) * t), x[at + i]);
        x[at + i] = now.at(x, at + i, new.map(|t| f * t), y);
    }
    if now.gain == 0.0 {
        return;
    }
    for i in at + fade..at + n {
        x[i] = now.at(x, i, new, x[i]);
    }
}

/// How much of a band's energy is taken from the last frame's and from the step of the band
/// below, in a frame of size `lm`, or in one that stands `alone`.
fn prediction(alone: bool, lm: usize) -> (f32, f32) {
    if alone {
        (0.0, 4915.0 / 32768.0)
    } else {
        ([29440.0 / 32768.0, 26112.0 / 32768.0, 21248.0 / 32768.0, 16384.0 / 32768.0][lm], [30147.0 / 32768.0, 22282.0 / 32768.0, 12124.0 / 32768.0, 6554.0 / 32768.0][lm])
    }
}

/// What part `at` of `1 << bits` of a 6 dB step of energy is, from the step's middle.
fn part_of_step(at: u32, bits: u32) -> f32 {
    (at as f32 + 0.5) * (1 << (14 - bits)) as f32 * (1.0 / 16384.0) - 0.5
}

/// The upper (1) or lower (0) half of such a part, from its middle.
fn half_of_part(half: u32, bits: i32) -> f32 {
    (half as f32 - 0.5) * (1 << (14 - bits - 1)) as f32 * (1.0 / 16384.0)
}

/// Steps of energy that are never less likely than one part.
const SURE: u32 = 16;

/// The share of a step of 1 or -1, its two signs' alike, after that of 0 (`ec_laplace_get_freq1`).
fn share_of_one(zero: u32, decay: i32) -> u32 {
    ((32768 - 2 * SURE - zero) * (16384 - decay) as u32) >> 15
}

/// A step of energy: a two-sided geometric distribution whose 0 has the share `zero` of 32768
/// and whose others fall by `decay` / 16384 (`ec_laplace_decode`).
fn laplace(r: &mut Range, zero: u32, decay: i32) -> i32 {
    let at = r.below_power(15);
    let (mut value, mut low, mut size) = (0, 0, zero);
    if at >= zero {
        value = 1;
        low = zero;
        size = share_of_one(zero, decay) + 1;
        while size > 1 && at >= low + 2 * size {
            size *= 2;
            low += size;
            size = (((size - 2) * decay as u32) >> 15) + 1;
            value += 1;
        }
        if size <= 1 {
            let more = (at - low) >> 1;
            value += more as i32;
            low += 2 * more;
        }
        if at < low + size {
            value = -value;
        } else {
            low += size;
        }
    }
    r.take(low, (low + size).min(32768), 32768);
    value
}

/// The window's rise at sample `i` of the 12 kHz output.
pub fn window(i: usize) -> f32 {
    WINDOW[i * DOWN]
}

/// The next of the linear congruential noise.
fn noise(seed: &mut u32) -> u32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    *seed
}

/// `x` scaled to the length `gain` (`renormalise_vector`).
fn normalize(x: &mut [f32], gain: f32) {
    let energy = 1e-15 + x.iter().fold(0f32, |sum, &x| sum + x * x);
    let scale = (1.0 / energy.sqrt()) * gain;
    x.iter_mut().for_each(|x| *x *= scale);
}

/// `celt_exp2`.
fn power_of_two(x: f32) -> f32 {
    (std::f64::consts::LN_2 * f64::from(x)).exp() as f32
}

/// `MAX32` and `MIN32`: the second where they do not compare.
pub fn larger(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

pub fn lesser(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}
