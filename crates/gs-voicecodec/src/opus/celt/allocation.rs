//! How a frame's bits are shared among its bands (`rate.c`), one channel. All in 1/8 bits.

use std::ops::Range as Bands;

use super::BANDS;
use super::tables::{ALLOCATION, CAPS, EDGES, LOG_WIDTH};
use crate::opus::range::FINE;

/// The most bits of fine energy.
pub const FINE_MAX: i32 = 8;
/// How much finer energy is worth coding than shape.
const FINE_OFFSET: i32 = 21;
/// A whole bit.
const BIT: i32 = 1 << FINE;

#[derive(Debug, Clone, Default)]
pub struct Allocation {
    /// Bands coded at all; the rest is filled with noise.
    pub coded: usize,
    /// What was left over.
    pub balance: i32,
    /// Bits of each band's shape, and whole bits of its fine energy.
    pub shape: [i32; BANDS],
    pub energy: [i32; BANDS],
    /// Bands whose energy is not first in line for bits left at the end.
    pub later: [bool; BANDS],
}

/// A band's bins, by the frame size `lm`'s blocks.
fn width(band: usize) -> i32 {
    (EDGES[band + 1] - EDGES[band]) as i32
}

/// `n / d` as the original divides: unsigned.
fn divided(n: i32, d: i32) -> i32 {
    (n as u32 / d as u32) as i32
}

/// The most bits each band can use at the frame size `lm` (`init_caps`).
pub fn caps(lm: u32) -> [i32; BANDS] {
    std::array::from_fn(|i| ((CAPS[lm as usize][i] + 64) * (width(i) << lm)) >> 2)
}

/// How many bits one boost adds to `band` at the frame size `lm`.
pub fn boost(band: usize, lm: u32) -> i32 {
    let n = width(band) << lm;
    (n << FINE).min(n.max(6 << FINE))
}

/// The shares of `total` bits: `boosts` and `trim` as coded, `caps` the most a band can use.
/// `keep` reads or writes whether a band that has bits enough is the last one coded.
pub fn allocate(keep: impl FnMut() -> bool, bands: Bands<usize>, lm: u32, boosts: &[i32; BANDS], caps: &[i32; BANDS], trim: i32, total: i32) -> Allocation {
    let (start, end) = (bands.start, bands.end);
    let total = total.max(0);
    // A bit is kept for ending the search for the last band coded.
    let kept = if total >= BIT { BIT } else { 0 };
    let total = total - kept;
    let mut least = [0; BANDS];
    let mut tilt = [0; BANDS];
    for j in bands.clone() {
        let n = width(j);
        least[j] = BIT.max(((3 * n) << lm << FINE) >> 4);
        tilt[j] = (n * (trim - 5 - lm as i32) * (end - j - 1) as i32 * (1 << (lm + FINE))) >> 6;
        if n << lm == 1 {
            tilt[j] -= BIT;
        }
    }
    // Row `quality` of the table, tilted.
    let row = |quality: usize, j: usize| {
        let bits = (width(j) * ALLOCATION[quality][j]) << lm >> 2;
        if bits > 0 { (bits + tilt[j]).max(0) } else { bits }
    };
    let (mut low, mut high) = (1, ALLOCATION.len() - 1);
    while low <= high {
        let middle = (low + high) >> 1;
        if sum(&bands, &least, caps, |j| row(middle, j) + boosts[j]) > total {
            high = middle - 1;
        } else {
            low = middle + 1;
        }
    }
    let (above, quality) = (low, low - 1);
    // The bits of the row below, and how many the one above adds.
    let mut below = [0; BANDS];
    let mut more = [0; BANDS];
    let mut skip_from = start;
    for j in bands.clone() {
        let mut one = row(quality, j);
        let mut other = if above >= ALLOCATION.len() { (caps[j] + if caps[j] > 0 { tilt[j] } else { 0 }).max(0) } else { row(above, j) };
        if quality > 0 {
            one += boosts[j];
        }
        other += boosts[j];
        if boosts[j] > 0 {
            skip_from = j;
        }
        below[j] = one;
        more[j] = (other - one).max(0);
    }
    interpolate(keep, bands, lm, &Search { below, more, least, caps, total, kept, skip_from })
}

/// The bits `share` gives the bands, those under their least from the top left with none.
fn sum(bands: &Bands<usize>, least: &[i32; BANDS], caps: &[i32; BANDS], share: impl Fn(usize) -> i32) -> i32 {
    let (mut sum, mut started) = (0i32, false);
    for j in bands.clone().rev() {
        let bits = share(j);
        if bits >= least[j] || started {
            started = true;
            sum += bits.min(caps[j]);
        } else if bits >= BIT {
            sum += BIT;
        }
    }
    sum
}

struct Search<'a> {
    below: [i32; BANDS],
    more: [i32; BANDS],
    least: [i32; BANDS],
    caps: &'a [i32; BANDS],
    total: i32,
    kept: i32,
    skip_from: usize,
}

/// `interp_bits2pulses`.
fn interpolate(mut keep: impl FnMut() -> bool, bands: Bands<usize>, lm: u32, s: &Search) -> Allocation {
    const STEPS: u32 = 6;
    let (start, end) = (bands.start, bands.end);
    let share = |part: i32, j: usize| s.below[j] + ((part * s.more[j]) >> STEPS);
    let (mut low, mut high) = (0, 1 << STEPS);
    for _ in 0..STEPS {
        let middle = (low + high) >> 1;
        if sum(&bands, &s.least, s.caps, |j| share(middle, j)) > s.total {
            high = middle;
        } else {
            low = middle;
        }
    }
    let mut a = Allocation::default();
    let (mut used, mut started) = (0i32, false);
    for j in bands.clone().rev() {
        let mut bits = share(low, j);
        if bits < s.least[j] && !started {
            bits = if bits >= BIT { BIT } else { 0 };
        } else {
            started = true;
        }
        a.shape[j] = bits.min(s.caps[j]);
        used += a.shape[j];
    }

    // The last band coded: from the top down, each may be said not to be.
    let mut total = s.total;
    let mut coded = end;
    let first = EDGES[start] as i32;
    loop {
        let j = coded - 1;
        if j <= s.skip_from {
            total += s.kept;
            break;
        }
        let left = total.wrapping_sub(used);
        let wide = EDGES[coded] as i32 - first;
        let each = divided(left, wide);
        let rest = left.wrapping_sub(wide.wrapping_mul(each));
        let mut bits = a.shape[j].wrapping_add(each.wrapping_mul(width(j))).wrapping_add((rest - (EDGES[j] as i32 - first)).max(0));
        if bits >= s.least[j].max(2 * BIT) {
            if keep() {
                break;
            }
            used += BIT;
            bits -= BIT;
        }
        used -= a.shape[j];
        a.shape[j] = if bits >= BIT { BIT } else { 0 };
        used += a.shape[j];
        coded -= 1;
    }
    a.coded = coded;

    // What is left, over the coded bands.
    let left = total.wrapping_sub(used);
    let wide = EDGES[coded] as i32 - first;
    let each = divided(left, wide);
    let mut left = left.wrapping_sub(wide.wrapping_mul(each));
    for j in start..coded {
        a.shape[j] = a.shape[j].wrapping_add(each.wrapping_mul(width(j)));
    }
    for j in start..coded {
        let more = left.min(width(j));
        a.shape[j] = a.shape[j].wrapping_add(more);
        left -= more;
    }

    // Each band's bits into its shape's and its energy's.
    let mut balance = 0i32;
    for (j, &log_width) in LOG_WIDTH.iter().enumerate().take(coded).skip(start) {
        let n = width(j) << lm;
        let bits = a.shape[j].wrapping_add(balance);
        let mut excess;
        if n > 1 {
            excess = (bits - s.caps[j]).max(0);
            a.shape[j] = bits - excess;
            let logs = n * (log_width + (lm << FINE) as i32);
            let mut offset = (logs >> 1) - n * FINE_OFFSET;
            if n == 2 {
                offset += n << FINE >> 2;
            }
            if a.shape[j] + offset < (n * 2) << FINE {
                offset += logs >> 2;
            } else if a.shape[j] + offset < (n * 3) << FINE {
                offset += logs >> 3;
            }
            let fine = divided((a.shape[j] + offset + (n << (FINE - 1))).max(0), n) >> FINE;
            a.energy[j] = if fine > a.shape[j] >> FINE { a.shape[j] >> FINE } else { fine }.min(FINE_MAX);
            a.later[j] = a.energy[j] * (n << FINE) >= a.shape[j] + offset;
            a.shape[j] -= a.energy[j] << FINE;
        } else {
            excess = (bits - BIT).max(0);
            a.shape[j] = bits - excess;
            a.energy[j] = 0;
            a.later[j] = true;
        }
        if excess > 0 {
            let more = (excess >> FINE).min(FINE_MAX - a.energy[j]);
            a.energy[j] += more;
            a.later[j] = more << FINE >= excess - balance;
            excess -= more << FINE;
        }
        balance = excess;
    }
    a.balance = balance;
    // The bands not coded have energy alone.
    for j in coded..end {
        a.energy[j] = a.shape[j] >> FINE;
        a.shape[j] = 0;
        a.later[j] = a.energy[j] < 1;
    }
    a
}
