//! The bands' shapes (`quant_all_bands`), one channel: each coded as pulses, split in halves
//! while it has bits for more than one vector, or folded from the bands below, or noise. (Those
//! over the speech layer are above what 12 kHz carry: they are read for the bits' sake, and
//! what the first of them is folded from does not matter.) And written the same way
//! ([`write_shapes`]), where there is nothing to fold.

use std::ops::Range as Bands;

use super::pulses::{shape, write_shape};
use super::tables::{EDGES, LOG_WIDTH, PULSE_BITS, PULSE_BITS_AT};
use super::{BAND_MAX, BANDS, SPECTRUM, Spread, noise, normalize};
use crate::opus::range::{FINE, Range, width};
use crate::opus::writer::Writer;

/// What a frame says of its bands.
pub struct Layout<'a> {
    pub bands: Bands<usize>,
    pub lm: u32,
    /// The blocks interleaved in it: 1, or the short ones of 2.5 ms.
    pub blocks: usize,
    pub spread: Spread,
    /// Bands coded at all.
    pub coded: usize,
    /// Each band's change of time-frequency resolution.
    pub resolution: &'a [i32; BANDS],
    /// Each band's bits, the frame's and what the allocation left over (1/8 bits).
    pub bits: &'a [i32; BANDS],
    pub total: i32,
    pub balance: i32,
}

impl Layout<'_> {
    /// The bits of `band` with `left` of the frame's: its own and a share of what the ones
    /// before it left over.
    fn share(&self, band: usize, left: i32, balance: i32) -> i32 {
        if band >= self.coded {
            return 0;
        }
        let share = balance / (self.coded - band).min(3) as i32;
        (left + 1).min(self.bits[band].wrapping_add(share)).clamp(0, SHARE_MAX)
    }
}

/// Norms of the bands that can be folded from.
const FOLD_MAX: usize = 8 * EDGES_FOLD;
/// The last band's edge (nothing is folded from it).
const EDGES_FOLD: usize = 78;
/// The largest of `N << LM << BITRES`-style shares a band is given.
const SHARE_MAX: i32 = 16383;

/// Every band's shape into `x`, each of length 1; which blocks of each got any into `masks`.
pub fn shapes(r: &mut Range, l: &Layout, seed: &mut u32, x: &mut [f32; SPECTRUM], masks: &mut [u8; BANDS]) {
    let (start, end) = (l.bands.start, l.bands.end);
    let edge = |band: usize| EDGES[band] << l.lm;
    let from = edge(start);
    let mut folds = [0f32; FOLD_MAX];
    let (mut fold, mut better) = (0, true);
    let mut balance = l.balance;
    let mut c = Coder { r, band: start, spread: l.spread, left: 0, seed: *seed };
    for i in l.bands.clone() {
        let (at, n) = (edge(i), edge(i + 1) - edge(i));
        let told = c.r.tell_fine();
        if i != start {
            balance -= told;
        }
        c.band = i;
        c.left = l.total - told - 1;
        let bits = l.share(i, c.left, balance);
        // Folding is from the last bands with bits enough.
        if (at >= from + n || i == start + 1) && (better || fold == 0) {
            fold = i;
        }
        let all = (1 << l.blocks) - 1;
        let mut lower = [0f32; BAND_MAX];
        let (mut fill, mut folded) = (all, None);
        if fold != 0 && (l.spread != Spread::Aggressive || l.blocks > 1 || l.resolution[i] < 0) {
            let low = (edge(fold) - from).saturating_sub(n);
            lower[..n].copy_from_slice(&folds[low..low + n]);
            folded = Some(&mut lower[..n]);
            // Which blocks of what is folded there is anything in.
            let first = (start..fold).rev().find(|&b| edge(b) <= low + from).unwrap_or(start);
            let last = (fold..i).find(|&b| edge(b) >= low + from + n).unwrap_or(i.max(fold));
            fill = masks[first..last.max(first + 1)].iter().fold(0, |fill, &m| fill | u32::from(m));
        }
        let mask = c.band(&mut x[at..at + n], bits, l.blocks, folded, l.lm as i32, l.resolution[i], fill);
        if i + 1 < end {
            // Folded from as numbers of the size a bin's is.
            let scale = (n as f32).sqrt();
            folds[at - from..][..n].iter_mut().zip(&x[at..at + n]).for_each(|(f, &x)| *f = scale * x);
        }
        masks[i] = mask as u8;
        balance += l.bits[i].wrapping_add(told);
        better = bits > (n << FINE) as i32;
    }
    *seed = c.seed;
}

struct Coder<'r, 'a> {
    r: &'r mut Range<'a>,
    band: usize,
    spread: Spread,
    /// The frame's bits left (1/8).
    left: i32,
    seed: u32,
}

impl Coder<'_, '_> {
    /// One band's shape (`quant_band`) with `b` bits; `lower` is what it may be folded from,
    /// `fill` which blocks of that hold anything.
    #[allow(clippy::too_many_arguments, reason = "quant_band's")]
    fn band(&mut self, x: &mut [f32], b: i32, blocks: usize, mut lower: Option<&mut [f32]>, lm: i32, change: i32, mut fill: u32) -> u32 {
        let n = x.len();
        if n == 1 {
            let mut negative = false;
            if self.left >= 1 << FINE {
                negative = self.r.raw(1) != 0;
                self.left -= 1 << FINE;
            }
            x[0] = if negative { -1.0 } else { 1.0 };
            return 1;
        }
        let long = blocks == 1;
        // Blocks joined for finer frequencies, or split for finer times.
        let joined = change.max(0) as usize;
        let (mut blocks, mut each) = (blocks, n / blocks);
        for k in 0..joined {
            if let Some(lower) = lower.as_deref_mut() {
                haar(lower, 1 << k);
            }
            const JOIN: [u32; 16] = [0, 1, 1, 1, 2, 3, 3, 3, 2, 3, 3, 3, 2, 3, 3, 3];
            fill = JOIN[fill as usize & 15] | JOIN[(fill >> 4) as usize & 15] << 2;
        }
        blocks >>= joined;
        each <<= joined;
        let mut split = 0;
        while each & 1 == 0 && change + split < 0 {
            if let Some(lower) = lower.as_deref_mut() {
                haar(lower, blocks);
            }
            fill |= fill << blocks;
            blocks <<= 1;
            each >>= 1;
            split += 1;
        }
        if blocks > 1
            && let Some(lower) = lower.as_deref_mut()
        {
            deinterleave(lower, blocks << joined, long);
        }
        let mut mask = self.part(x, b, blocks, lower.as_deref(), lm, 1.0, fill);
        if blocks > 1 {
            interleave(x, blocks << joined, long);
        }
        for _ in 0..split {
            blocks >>= 1;
            mask |= mask >> blocks;
            haar(x, blocks);
        }
        for k in 0..joined {
            const SPLIT: [u32; 16] = [0x00, 0x03, 0x0C, 0x0F, 0x30, 0x33, 0x3C, 0x3F, 0xC0, 0xC3, 0xCC, 0xCF, 0xF0, 0xF3, 0xFC, 0xFF];
            mask = SPLIT[mask as usize & 15];
            haar(x, 1 << k);
        }
        mask & ((1 << (blocks << joined)) - 1)
    }

    /// Part of a band, of length `gain` (`quant_partition`).
    #[allow(clippy::too_many_arguments, reason = "quant_partition's")]
    fn part(&mut self, x: &mut [f32], mut b: i32, blocks: usize, lower: Option<&[f32]>, lm: i32, gain: f32, mut fill: u32) -> u32 {
        let n = x.len();
        let row = costs(self.band, lm);
        if splits(row, n, b, lm) {
            let half = n / 2;
            let lm = lm - 1;
            if blocks == 1 {
                fill = fill & 1 | fill << 1;
            }
            let halves = blocks.div_ceil(2);
            let told = self.r.tell_fine();
            let angle = self.angle(half, b, blocks, lm);
            let spent = self.r.tell_fine() - told;
            b -= spent;
            match angle {
                0 => fill &= (1 << halves) - 1,
                16384 => fill &= ((1 << halves) - 1) << halves,
                _ => {}
            }
            let (one, other, delta) = weights(angle, half);
            let (mut first, mut second) = halve(b, delta, angle, half, blocks, lm);
            self.left -= spent;
            let (low, high) = x.split_at_mut(half);
            let (below, above) = lower.map_or((None, None), |l| (Some(&l[..half]), Some(&l[half..])));
            let gains = (gain * ((1.0 / 32768.0) * one as f32), gain * ((1.0 / 32768.0) * other as f32));
            let before = self.left;
            // The half with more bits first; what it leaves goes to the other.
            if first >= second {
                let mask = self.part(low, first, halves, below, lm, gains.0, fill);
                let spare = first - (before - self.left);
                if spare > SPARE && angle != 0 {
                    second += spare - SPARE;
                }
                return mask | self.part(high, second, halves, above, lm, gains.1, fill >> halves) << (blocks >> 1);
            }
            let mask = self.part(high, second, halves, above, lm, gains.1, fill >> halves) << (blocks >> 1);
            let spare = second - (before - self.left);
            if spare > SPARE && angle != 16384 {
                first += spare - SPARE;
            }
            return mask | self.part(low, first, halves, below, lm, gains.0, fill);
        }

        let pulses = afford(row, b, &mut self.left);
        if pulses > 0 {
            return shape(self.r, x, pulses, self.spread, blocks, gain);
        }
        fill &= (1 << blocks) - 1;
        if fill == 0 {
            x.fill(0.0);
            return 0;
        }
        match lower {
            None => {
                x.iter_mut().for_each(|x| *x = (noise(&mut self.seed) as i32 >> 20) as f32);
                fill = (1 << blocks) - 1;
            }
            Some(lower) => {
                // About 48 dB under the folded level.
                for (x, &l) in x.iter_mut().zip(lower) {
                    *x = l + if noise(&mut self.seed) & 0x8000 != 0 { 1.0 / 256.0 } else { -1.0 / 256.0 };
                }
            }
        }
        normalize(x, gain);
        fill
    }

    /// The angle (0 to 16384) between a part's halves of `n` numbers: how much of its energy is
    /// in the second (`compute_theta`).
    fn angle(&mut self, n: usize, b: i32, blocks: usize, lm: i32) -> i32 {
        let steps = angle_steps(self.band, n, b, lm);
        if steps == 1 {
            return 0;
        }
        let at = if blocks > 1 {
            self.r.uniform(steps + 1)
        } else {
            // Halves alike are likelier: a triangle over the steps.
            let half = steps >> 1;
            let total = (half + 1) * (half + 1);
            let value = self.r.below(total);
            let (at, size, low);
            if value < (half * (half + 1)) >> 1 {
                at = ((8 * value + 1).isqrt() - 1) >> 1;
                (size, low) = (at + 1, (at * (at + 1)) >> 1);
            } else {
                at = (2 * (steps + 1) - (8 * (total - value - 1) + 1).isqrt()) >> 1;
                size = steps + 1 - at;
                low = total - (((steps + 1 - at) * (steps + 2 - at)) >> 1);
            }
            self.r.take(low, low + size, total);
            at
        };
        (at * 16384 / steps) as i32
    }
}

/// Bits the first half of a part may leave without the second getting any.
const SPARE: i32 = 3 << FINE;

/// The bits each number of pulses takes in a part of `band`, by its number; the first says how
/// many there are.
fn costs(band: usize, lm: i32) -> &'static [u8] {
    usize::try_from(PULSE_BITS_AT[(lm + 1) as usize][band]).map_or(&[0], |at| &PULSE_BITS[at..])
}

/// Whether a part of `n` numbers is split in halves: it has bits for more than one vector takes.
fn splits(row: &[u8], n: usize, b: i32, lm: i32) -> bool {
    lm != -1 && b > i32::from(row[usize::from(row[0])]) + 12 && n > 2
}

/// How many steps of a quarter turn the angle between halves of `n` numbers is told in with `b`
/// bits; 1 when it is not.
fn angle_steps(band: usize, n: usize, b: i32, lm: i32) -> u32 {
    const EXP2: [i32; 8] = [16384, 17866, 19483, 21247, 23170, 25267, 27554, 30048];
    let cap = LOG_WIDTH[band] + lm * (1 << FINE);
    let offset = (cap >> 1) - 4;
    let free = 2 * n as i32 - 1;
    let bits = ((b + free * offset) / free).min(b - cap - (4 << FINE)).min(8 << FINE);
    if bits < 1 << FINE >> 1 { 1 } else { (((EXP2[(bits & 7) as usize] >> (14 - (bits >> FINE))) + 1) >> 1 << 1) as u32 }
}

/// The lengths of halves of `n` numbers at `angle` (Q15), and how many more bits the second is
/// worth than the first.
fn weights(angle: i32, n: usize) -> (i32, i32, i32) {
    match angle {
        0 => (32767, 0, -16384),
        16384 => (0, 32767, 16384),
        _ => {
            let (one, other) = (cosine(angle), cosine(16384 - angle));
            (one, other, product((n as i32 - 1) << 7, log_tangent(other, one)))
        }
    }
}

/// `b` bits between halves of `n` numbers, the second worth `delta` more.
fn halve(b: i32, mut delta: i32, angle: i32, n: usize, blocks: usize, lm: i32) -> (i32, i32) {
    // Short blocks: the earlier hides less of the later than it seems.
    if blocks > 1 && angle & 0x3FFF != 0 {
        delta = if angle > 8192 { delta - (delta >> (4 - lm)) } else { (delta + ((n as i32) << FINE >> (5 - lm))).min(0) };
    }
    let first = ((b - delta) / 2).min(b).max(0);
    (first, b - first)
}

/// The pulses of one vector: those `b` bits are nearest to, and no more than `left` pays for,
/// which they are taken off.
fn afford(row: &[u8], b: i32, left: &mut i32) -> usize {
    let cost = |q: usize| if q == 0 { 0 } else { i32::from(row[q]) + 1 };
    let mut q = nearest(row, usize::from(row[0]), b);
    *left -= cost(q);
    while *left < 0 && q > 0 {
        *left += cost(q);
        q -= 1;
        *left -= cost(q);
    }
    if q < 8 { q } else { (8 + (q & 7)) << ((q >> 3) - 1) }
}

/// Every band's shape written from `x`, where each is of length 1 (it is used up).
pub fn write_shapes(w: &mut Writer, l: &Layout, x: &mut [f32; SPECTRUM]) {
    let mut balance = l.balance;
    let mut c = Shaper { w, band: 0, spread: l.spread, left: 0 };
    for i in l.bands.clone() {
        let told = c.w.tell_fine();
        if i != l.bands.start {
            balance -= told;
        }
        c.band = i;
        c.left = l.total - told - 1;
        let bits = l.share(i, c.left, balance);
        c.band(&mut x[EDGES[i] << l.lm..EDGES[i + 1] << l.lm], bits, l.blocks, l.lm as i32, l.resolution[i]);
        balance += l.bits[i].wrapping_add(told);
    }
}

/// [`Coder`]'s other end.
struct Shaper<'w, 'a> {
    w: &'w mut Writer<'a>,
    band: usize,
    spread: Spread,
    left: i32,
}

impl Shaper<'_, '_> {
    fn band(&mut self, x: &mut [f32], b: i32, blocks: usize, lm: i32, change: i32) {
        let n = x.len();
        if n == 1 {
            if self.left >= 1 << FINE {
                self.w.raw(u32::from(x[0] < 0.0), 1);
                self.left -= 1 << FINE;
            }
            return;
        }
        let long = blocks == 1;
        let joined = change.max(0) as usize;
        let (mut blocks, mut each) = (blocks, n / blocks);
        for k in 0..joined {
            haar(x, 1 << k);
        }
        blocks >>= joined;
        each <<= joined;
        let mut split = 0;
        while each & 1 == 0 && change + split < 0 {
            haar(x, blocks);
            blocks <<= 1;
            each >>= 1;
            split += 1;
        }
        if blocks > 1 {
            deinterleave(x, blocks << joined, long);
        }
        self.part(x, b, blocks, lm);
    }

    fn part(&mut self, x: &mut [f32], mut b: i32, blocks: usize, lm: i32) {
        let n = x.len();
        let row = costs(self.band, lm);
        if !splits(row, n, b, lm) {
            let pulses = afford(row, b, &mut self.left);
            if pulses > 0 {
                write_shape(self.w, x, pulses, self.spread, blocks);
            }
            return;
        }
        let half = n / 2;
        let lm = lm - 1;
        let (low, high) = x.split_at_mut(half);
        let told = self.w.tell_fine();
        let angle = self.angle(low, high, b, blocks, lm);
        let spent = self.w.tell_fine() - told;
        b -= spent;
        self.left -= spent;
        let (_, _, delta) = weights(angle, half);
        let (mut first, mut second) = halve(b, delta, angle, half, blocks, lm);
        let halves = blocks.div_ceil(2);
        let before = self.left;
        if first >= second {
            self.part(low, first, halves, lm);
            let spare = first - (before - self.left);
            if spare > SPARE && angle != 0 {
                second += spare - SPARE;
            }
            self.part(high, second, halves, lm);
        } else {
            self.part(high, second, halves, lm);
            let spare = second - (before - self.left);
            if spare > SPARE && angle != 16384 {
                first += spare - SPARE;
            }
            self.part(low, first, halves, lm);
        }
    }

    /// The angle between two halves told as finely as `b` bits allow, as the decoder takes it.
    fn angle(&mut self, low: &[f32], high: &[f32], b: i32, blocks: usize, lm: i32) -> i32 {
        let n = low.len();
        let steps = angle_steps(self.band, n, b, lm);
        if steps == 1 {
            return 0;
        }
        let length = |x: &[f32]| (1e-15 + x.iter().map(|x| x * x).sum::<f32>()).sqrt();
        let turn = length(high).atan2(length(low)) / std::f32::consts::FRAC_PI_2;
        let mut at = ((turn * steps as f32).round() as u32).min(steps);
        let told = |at: u32| (at * 16384 / steps) as i32;
        if blocks > 1 && at > 0 && at < steps {
            // One half's bits would all go to the other: better silent than noise as loud.
            let delta = weights(told(at), n).2;
            if delta > b {
                at = steps;
            } else if delta < -b {
                at = 0;
            }
        }
        if blocks > 1 {
            self.w.uniform(at, steps + 1);
        } else {
            let half = steps >> 1;
            let total = (half + 1) * (half + 1);
            let (size, low) = if at <= half { (at + 1, (at * (at + 1)) >> 1) } else { (steps + 1 - at, total - (((steps + 1 - at) * (steps + 2 - at)) >> 1)) };
            self.w.put_part(low, low + size, total);
        }
        told(at)
    }
}

/// The number of pulses (as numbered in `row`) whose bits are nearest to `b`.
fn nearest(row: &[u8], most: usize, b: i32) -> usize {
    let b = b - 1;
    let (mut low, mut high) = (0, most);
    for _ in 0..6 {
        let middle = (low + high + 1) >> 1;
        if i32::from(row[middle]) >= b {
            high = middle;
        } else {
            low = middle;
        }
    }
    let below = if low == 0 { -1 } else { i32::from(row[low]) };
    if b - below <= i32::from(row[high]) - b { low } else { high }
}

/// `a · b` (Q15) of 16-bit factors, rounded (`FRAC_MUL16`).
fn product(a: i32, b: i32) -> i32 {
    (16384 + i32::from(a as i16) * i32::from(b as i16)) >> 15
}

/// The cosine of a quarter turn's `x / 16384` (Q15), the same on every machine.
fn cosine(x: i32) -> i32 {
    let square = (4096 + x * x) >> 13;
    1 + (32767 - square) + product(square, -7651 + product(square, 8277 + product(-626, square)))
}

/// log2 of a sine over its cosine (Q11), the same on every machine.
fn log_tangent(sine: i32, cosine: i32) -> i32 {
    let (s, c) = (width(sine as u32), width(cosine as u32));
    let curve = |x: i32| product(x, product(x, -2597) + 7932);
    (s - c) * (1 << 11) + curve(sine << (15 - s)) - curve(cosine << (15 - c))
}

/// Neighbours `stride` apart into their sums and differences (`haar1`).
fn haar(x: &mut [f32], stride: usize) {
    const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
    for pair in x.chunks_exact_mut(2 * stride) {
        let (one, other) = pair.split_at_mut(stride);
        for (a, b) in one.iter_mut().zip(other) {
            let (x, y) = (HALF * *a, HALF * *b);
            (*a, *b) = (x + y, x - y);
        }
    }
}

/// The order blocks joined from long ones are in, for 2, 4, 8 and 16 of them.
const HADAMARD: [usize; 30] = [1, 0, 3, 0, 2, 1, 7, 0, 4, 3, 6, 1, 5, 2, 15, 0, 8, 7, 12, 3, 11, 4, 14, 1, 9, 6, 13, 2, 10, 5];

/// Where block `i` of `stride` goes.
fn place(i: usize, stride: usize, hadamard: bool) -> usize {
    if hadamard { HADAMARD[stride - 2 + i] } else { i }
}

/// `stride` interleaved blocks one after another.
fn deinterleave(x: &mut [f32], stride: usize, hadamard: bool) {
    let mut kept = [0f32; BAND_MAX];
    let kept = &mut kept[..x.len()];
    kept.copy_from_slice(x);
    let n = x.len() / stride;
    for i in 0..stride {
        let to = place(i, stride, hadamard) * n;
        x[to..to + n].iter_mut().zip(kept[i..].iter().step_by(stride)).for_each(|(x, &k)| *x = k);
    }
}

/// And interleaved again.
fn interleave(x: &mut [f32], stride: usize, hadamard: bool) {
    let mut kept = [0f32; BAND_MAX];
    let kept = &mut kept[..x.len()];
    kept.copy_from_slice(x);
    let n = x.len() / stride;
    for i in 0..stride {
        let from = place(i, stride, hadamard) * n;
        x[i..].iter_mut().step_by(stride).zip(&kept[from..from + n]).for_each(|(x, &k)| *x = k);
    }
}

#[cfg(test)]
mod tests {
    use super::super::pulses::countable;
    use super::*;

    #[test]
    fn every_number_of_pulses_in_the_tables_can_be_counted() {
        for (lm, band) in (-1..=3).flat_map(|lm| (0..BANDS).map(move |band| (lm, band))) {
            let n = (EDGES[band + 1] - EDGES[band]) << (lm + 1) >> 1;
            let row = costs(band, lm);
            for q in 1..=usize::from(row[0]) {
                // As many bits as it takes, and no fewer pulses for them.
                let pulses = afford(row, i32::from(row[q]) + 1, &mut (1 << 20));
                assert!(countable(n, pulses), "{pulses} pulses of {n} numbers: band {band}, size {lm}");
            }
        }
    }
}
