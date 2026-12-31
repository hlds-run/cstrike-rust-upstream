//! The MDCT and its inverse (`mdct.c`) over a complex FFT of 480, 240, 120 or 60 (`kiss_fft.c`), in the
//! same order of operations, so that the samples are the same.

use super::OVERLAP;
use super::tables::{MDCT_TWIDDLES, ORDER_60, ORDER_120, ORDER_240, ORDER_480, TWIDDLES, WINDOW};

/// The largest FFT.
const FFT_MAX: usize = 480;

#[derive(Debug, Clone, Copy, Default)]
struct Complex {
    r: f32,
    i: f32,
}

impl Complex {
    fn plus(self, b: Self) -> Self {
        Self { r: self.r + b.r, i: self.i + b.i }
    }

    fn minus(self, b: Self) -> Self {
        Self { r: self.r - b.r, i: self.i - b.i }
    }

    /// Turned by twiddle `k` of 480.
    fn turned(self, k: usize) -> Self {
        let (r, i) = TWIDDLES[k];
        Self { r: self.r * r - self.i * i, i: self.r * i + self.i * r }
    }
}

/// The inverse transform of every `stride`th of `spectrum`, a block of `960 >> shift` of them,
/// added to `out` where the last one's end overlaps it.
pub fn inverse(spectrum: &[f32], stride: usize, shift: usize, out: &mut [f32]) {
    let half = 960 >> shift;
    let n = half / 2;
    let (turns, order) = tables(shift);
    let mut buffer = [Complex::default(); FFT_MAX];
    let z = &mut buffer[..n];
    for (i, &to) in order.iter().enumerate() {
        let (low, high) = (spectrum[2 * i * stride], spectrum[(half - 1 - 2 * i) * stride]);
        z[usize::from(to)] = Complex { i: high * turns[i] + low * turns[n + i], r: low * turns[i] - high * turns[n + i] };
    }
    fft(z, shift);
    let (kept, fresh) = out.split_at_mut(OVERLAP / 2);
    for (i, z) in z.iter().enumerate() {
        fresh[2 * i] = z.i * turns[i] + z.r * turns[n + i];
        fresh[half - 1 - 2 * i] = z.i * turns[n + i] - z.r * turns[i];
    }
    // The overlap, mirrored about its middle.
    for (i, (old, new)) in kept.iter_mut().zip(fresh[..OVERLAP / 2].iter_mut().rev()).enumerate() {
        let (one, other) = (*new, *old);
        let (rise, fall) = (WINDOW[i], WINDOW[OVERLAP - 1 - i]);
        *old = fall * other - rise * one;
        *new = rise * other + fall * one;
    }
}

/// The transform of `x`, a block of `960 >> shift` samples and the overlaps at its ends (one
/// before, one its own), into every `stride`th of `spectrum`.
pub fn forward(x: &[f32], stride: usize, shift: usize, spectrum: &mut [f32]) {
    let half = 960 >> shift;
    let n = half / 2;
    let (turns, order) = tables(shift);
    // The ends windowed and folded over the middle.
    const EDGE: usize = OVERLAP / 2;
    let mut buffer = [Complex::default(); FFT_MAX];
    let z = &mut buffer[..n];
    for (i, &to) in order.iter().enumerate() {
        let (up, down) = (EDGE + 2 * i, half + EDGE - 1 - 2 * i);
        let (r, m) = if i < EDGE / 2 {
            let (rise, fall) = (WINDOW[EDGE - 1 - 2 * i], WINDOW[EDGE + 2 * i]);
            (rise * x[up + half] + fall * x[down], fall * x[up] - rise * x[down - half])
        } else if i < n - EDGE / 2 {
            (x[down], x[up])
        } else {
            let k = 2 * (i - (n - EDGE / 2));
            let (rise, fall) = (WINDOW[k], WINDOW[OVERLAP - 1 - k]);
            (fall * x[down] - rise * x[up - half], fall * x[up] + rise * x[down + half])
        };
        let scale = 1.0 / n as f32;
        z[usize::from(to)] = Complex { r: scale * (r * turns[i] - m * turns[n + i]), i: scale * (m * turns[i] + r * turns[n + i]) };
    }
    fft(z, shift);
    for (i, z) in z.iter().enumerate() {
        spectrum[2 * i * stride] = z.i * turns[n + i] - z.r * turns[i];
        spectrum[(half - 1 - 2 * i) * stride] = z.r * turns[n + i] + z.i * turns[i];
    }
}

/// The MDCT's twiddles for blocks of `960 >> shift`, and the FFT's order of its inputs.
fn tables(shift: usize) -> (&'static [f32], &'static [u16]) {
    // The twiddles of the larger sizes come first.
    let turns = &MDCT_TWIDDLES[1920 - (1920 >> shift)..][..960 >> shift];
    let order: &[u16] = match shift {
        0 => &ORDER_480,
        1 => &ORDER_240,
        2 => &ORDER_120,
        _ => &ORDER_60,
    };
    (turns, order)
}

/// The FFT of `z`, already in the order the smallest butterflies take.
fn fft(z: &mut [Complex], shift: usize) {
    // Each size's factors, the last applied first, with what each leaves.
    let factors: &[(usize, usize)] = match shift {
        0 => &[(5, 96), (3, 32), (4, 8), (2, 4), (4, 1)],
        1 => &[(5, 48), (3, 16), (4, 4), (4, 1)],
        2 => &[(5, 24), (3, 8), (2, 4), (4, 1)],
        _ => &[(5, 12), (3, 4), (4, 1)],
    };
    for &(p, m) in factors.iter().rev() {
        // Every block of `p · m` is one butterfly; its twiddles are this far apart.
        let step = FFT_MAX / (p * m);
        for block in z.chunks_exact_mut(p * m) {
            match p {
                2 => by_2(block),
                3 => by_3(block, m, step),
                4 if m == 1 => by_4_first(block),
                4 => by_4(block, m, step),
                _ => by_5(block, m, step),
            }
        }
    }
}

/// `kf_bfly2`, which comes only after a 4.
fn by_2(z: &mut [Complex]) {
    const TURN: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let (low, high) = z.split_at_mut(4);
    for (k, (a, b)) in low.iter_mut().zip(high).enumerate() {
        let t = match k {
            0 => *b,
            1 => Complex { r: (b.r + b.i) * TURN, i: (b.i - b.r) * TURN },
            2 => Complex { r: b.i, i: -b.r },
            _ => Complex { r: (b.i - b.r) * TURN, i: -(b.i + b.r) * TURN },
        };
        *b = a.minus(t);
        *a = a.plus(t);
    }
}

fn by_3(z: &mut [Complex], m: usize, step: usize) {
    let turn = TWIDDLES[step * m].1;
    for k in 0..m {
        let (one, two) = (z[m + k].turned(k * step), z[2 * m + k].turned(2 * k * step));
        let sum = one.plus(two);
        let difference = one.minus(two);
        let middle = Complex { r: z[k].r - sum.r * 0.5, i: z[k].i - sum.i * 0.5 };
        let (r, i) = (difference.r * turn, difference.i * turn);
        z[k] = z[k].plus(sum);
        z[2 * m + k] = Complex { r: middle.r + i, i: middle.i - r };
        z[m + k] = Complex { r: middle.r - i, i: middle.i + r };
    }
}

fn by_4_first(z: &mut [Complex]) {
    let first = z[0].minus(z[2]);
    let sum = z[0].plus(z[2]);
    let odd = z[1].plus(z[3]);
    let other = z[1].minus(z[3]);
    z[2] = sum.minus(odd);
    z[0] = sum.plus(odd);
    z[1] = Complex { r: first.r + other.i, i: first.i - other.r };
    z[3] = Complex { r: first.r - other.i, i: first.i + other.r };
}

fn by_4(z: &mut [Complex], m: usize, step: usize) {
    for k in 0..m {
        let one = z[m + k].turned(k * step);
        let two = z[2 * m + k].turned(2 * k * step);
        let three = z[3 * m + k].turned(3 * k * step);
        let first = z[k].minus(two);
        let sum = z[k].plus(two);
        let odd = one.plus(three);
        let other = one.minus(three);
        z[2 * m + k] = sum.minus(odd);
        z[k] = sum.plus(odd);
        z[m + k] = Complex { r: first.r + other.i, i: first.i - other.r };
        z[3 * m + k] = Complex { r: first.r - other.i, i: first.i + other.r };
    }
}

fn by_5(z: &mut [Complex], m: usize, step: usize) {
    let (a, b) = (TWIDDLES[step * m], TWIDDLES[2 * step * m]);
    for k in 0..m {
        let zero = z[k];
        let one = z[m + k].turned(k * step);
        let two = z[2 * m + k].turned(2 * k * step);
        let three = z[3 * m + k].turned(3 * k * step);
        let four = z[4 * m + k].turned(4 * k * step);
        let (outer, outer_difference) = (one.plus(four), one.minus(four));
        let (inner, inner_difference) = (two.plus(three), two.minus(three));
        z[k] = Complex { r: zero.r + (outer.r + inner.r), i: zero.i + (outer.i + inner.i) };
        let even = Complex { r: zero.r + (outer.r * a.0 + inner.r * b.0), i: zero.i + (outer.i * a.0 + inner.i * b.0) };
        let odd = Complex { r: outer_difference.i * a.1 + inner_difference.i * b.1, i: -(outer_difference.r * a.1 + inner_difference.r * b.1) };
        z[m + k] = even.minus(odd);
        z[4 * m + k] = even.plus(odd);
        let even = Complex { r: zero.r + (outer.r * b.0 + inner.r * a.0), i: zero.i + (outer.i * b.0 + inner.i * a.0) };
        let odd = Complex { r: inner_difference.i * a.1 - outer_difference.i * b.1, i: outer_difference.r * b.1 - inner_difference.r * a.1 };
        z[2 * m + k] = even.plus(odd);
        z[3 * m + k] = even.minus(odd);
    }
}
