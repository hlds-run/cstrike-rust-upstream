//! A band's shape as a vector of whole pulses (`cwrs.c`, `vq.c`): all vectors of `n` numbers
//! with `k` pulses are counted, one number says which.

use std::f32::consts::PI;

use super::BAND_MAX;
use super::Spread;
use crate::opus::range::Range;
use crate::opus::writer::Writer;

/// The most pulses of one vector, and one more.
const PULSES_MAX: usize = 129;
/// Vectors both long and full do not fit 32 bits: the shorter way is never past this.
const SHORT_MAX: usize = 15;
const LONG_MAX: usize = if BAND_MAX > PULSES_MAX { BAND_MAX } else { PULSES_MAX } + 1;

/// `U(n, k)`: vectors of `n` numbers with `k` pulses, the first of them positive; the lesser of
/// the two first, as it is the same both ways. (Entries past 32 bits are never asked for.)
static WAYS: [[u32; LONG_MAX]; SHORT_MAX] = {
    let mut u = [[0u32; LONG_MAX]; SHORT_MAX];
    u[0][0] = 1;
    let mut n = 1;
    while n < SHORT_MAX {
        let mut k = 1;
        while k < LONG_MAX {
            u[n][k] = u[n - 1][k].wrapping_add(u[n][k - 1]).wrapping_add(u[n - 1][k - 1]);
            k += 1;
        }
        n += 1;
    }
    u
};

fn ways(n: usize, k: usize) -> u32 {
    WAYS[n.min(k)][n.max(k)]
}

/// Whether the vectors of `n` numbers with `k` pulses are ones [`shape`] can count.
#[cfg(test)]
pub fn countable(n: usize, k: usize) -> bool {
    n.min(k + 1) < SHORT_MAX && n.max(k + 1) < LONG_MAX && ways(n, k).checked_add(ways(n, k + 1)).is_some()
}

/// The band's shape of `pulses` (one or more) in `blocks` interleaved blocks into `out` (two
/// numbers or more), of length `gain`; which of the blocks got any.
pub fn shape(r: &mut Range, out: &mut [f32], pulses: usize, spread: Spread, blocks: usize, gain: f32) -> u32 {
    let n = out.len();
    let mut counts = [0i32; BAND_MAX];
    let counts = &mut counts[..n];
    let which = r.uniform(ways(n, pulses).wrapping_add(ways(n, pulses + 1)));
    let energy = vector(which, pulses, counts);
    let scale = (1.0 / energy.sqrt()) * gain;
    out.iter_mut().zip(&*counts).for_each(|(o, &c)| *o = scale * c as f32);
    rotate(out, blocks, pulses, spread, false);
    if blocks <= 1 {
        return 1;
    }
    counts.chunks_exact(n / blocks).take(blocks).enumerate().fold(0, |mask, (i, block)| mask | u32::from(block.iter().any(|&c| c != 0)) << i)
}

/// Vector `index` of those with `k` pulses into `out`; its energy (`cwrsi`).
fn vector(mut index: u32, mut k: usize, out: &mut [i32]) -> f32 {
    let mut energy = 0f32;
    let count = out.len();
    let mut put = |at: usize, before: usize, after: usize, negative: bool| {
        let value = (before - after) as i32;
        out[at] = if negative { -value } else { value };
        energy += value as f32 * value as f32;
    };
    for at in 0..count - 2 {
        let n = count - at;
        let before = k;
        let mut negative = false;
        if k >= n {
            // Pulses to spare.
            let half = ways(n, k + 1);
            negative = index >= half;
            if negative {
                index -= half;
            }
            if ways(n, n) > index {
                k = n - 1;
            }
            while ways(n, k) > index {
                k -= 1;
            }
            index -= ways(n, k);
        } else {
            // More numbers than pulses: most are 0.
            let (low, high) = (ways(k, n), ways(k + 1, n));
            if low <= index && index < high {
                index -= low;
            } else {
                negative = index >= high;
                if negative {
                    index -= high;
                }
                k -= 1;
                while ways(k, n) > index {
                    k -= 1;
                }
                index -= ways(k, n);
            }
        }
        put(at, before, k, negative);
    }
    // Two numbers left.
    let half = 2 * k as u32 + 1;
    let negative = index >= half;
    if negative {
        index -= half;
    }
    let before = k;
    k = (index as usize).div_ceil(2);
    if k > 0 {
        index -= 2 * k as u32 - 1;
    }
    put(count - 2, before, k, negative);
    put(count - 1, k, 0, index != 0);
    energy
}

/// The shape `x` (used up) written as `pulses` in `blocks` interleaved blocks (`alg_quant`).
pub fn write_shape(w: &mut Writer, x: &mut [f32], pulses: usize, spread: Spread, blocks: usize) {
    let n = x.len();
    rotate(x, blocks, pulses, spread, true);
    let mut counts = [0i32; BAND_MAX];
    let counts = &mut counts[..n];
    nearest(x, pulses, counts);
    w.uniform(index(counts), ways(n, pulses).wrapping_add(ways(n, pulses + 1)));
}

/// The vector of `k` pulses nearest in direction to `x`, into `out`, all 0 (`op_pvq_search`).
fn nearest(x: &mut [f32], k: usize, out: &mut [i32]) {
    let n = x.len();
    // What the pulses put so far come to along `x`, and by themselves.
    let (mut along, mut energy) = (0f32, 0f32);
    let mut left = k;
    if k > n / 2 {
        // Most of them at once.
        let mut sum: f32 = x.iter().map(|x| x.abs()).sum();
        if sum <= 1e-15 || sum >= 64.0 {
            x.fill(0.0);
            x[0] = 1.0;
            sum = 1.0;
        }
        let scale = (k as f32 + 0.8) / sum;
        for (o, x) in out.iter_mut().zip(&*x) {
            let c = (scale * x.abs()).floor();
            *o = c as i32;
            along += x.abs() * c;
            energy += c * c;
            left = left.saturating_sub(c as usize);
        }
    }
    for _ in 0..left {
        // One where it brings the direction nearest.
        energy += 1.0;
        let (mut best, mut best_along, mut best_energy) = (0, 0f32, 1f32);
        for (j, (x, &c)) in x.iter().zip(&*out).enumerate() {
            let (a, e) = (along + x.abs(), energy + 2.0 * c as f32);
            if a * a * best_energy > best_along * e {
                (best, best_along, best_energy) = (j, a * a, e);
            }
        }
        along += x[best].abs();
        energy += 2.0 * out[best] as f32;
        out[best] += 1;
    }
    for (o, x) in out.iter_mut().zip(&*x) {
        if *x < 0.0 {
            *o = -*o;
        }
    }
}

/// Which vector `counts` is of those with as many pulses (`icwrs`): [`vector`] undone.
fn index(counts: &[i32]) -> u32 {
    let (mut index, mut k) = (0u32, 0usize);
    for (n, &c) in (1..).zip(counts.iter().rev()) {
        if n == 1 {
            index = u32::from(c < 0);
        } else {
            index = index.wrapping_add(ways(n, k));
        }
        k += c.unsigned_abs() as usize;
        if n > 1 && c < 0 {
            index = index.wrapping_add(ways(n, k + 1));
        }
    }
    index
}

/// The pulses spread over their neighbours, more the fewer there are; or gathered `back`
/// (`exp_rotation`).
fn rotate(x: &mut [f32], blocks: usize, pulses: usize, spread: Spread, back: bool) {
    let n = x.len();
    let factor = match spread {
        Spread::None => return,
        Spread::Light => 15,
        Spread::Normal => 10,
        Spread::Aggressive => 5,
    };
    if 2 * pulses >= n {
        return;
    }
    let gain = n as f32 / (n + factor * pulses) as f32;
    let angle = 0.5 * (gain * gain);
    let cosine = |x: f32| f64::from(0.5 * PI * x).cos() as f32;
    let (c, s) = (cosine(angle), cosine(1.0 - angle));
    // Wide bands are turned over distant neighbours as well.
    let mut stride = 0;
    if n >= 8 * blocks {
        stride = 1;
        while (stride * stride + stride) * blocks + (blocks >> 2) < n {
            stride += 1;
        }
    }
    for block in x.chunks_exact_mut(n / blocks).take(blocks) {
        if back {
            turn(block, 1, c, -s);
        }
        if stride > 0 {
            turn(block, stride, s, if back { -c } else { c });
        }
        if !back {
            turn(block, 1, c, s);
        }
    }
}

fn turn(x: &mut [f32], stride: usize, c: f32, s: f32) {
    let n = x.len();
    let mut pair = |i: usize| {
        let (one, other) = (x[i], x[i + stride]);
        x[i + stride] = c * other + s * one;
        x[i] = c * one + -s * other;
    };
    (0..n.saturating_sub(stride)).for_each(&mut pair);
    (0..n.saturating_sub(2 * stride)).rev().for_each(pair);
}
