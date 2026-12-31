//! The pitch of a signal (`pitch.c`): what the concealment repeats, and what the comb filter of
//! the player's own voice is set to.

use super::tables::WINDOW;
use super::{COMB_MIN, MEMORY, larger};

/// The longest signal looked at.
const LONGEST: usize = MEMORY;

/// `x` at half its rate and whitened, for the search (`pitch_downsample`).
pub fn halved(x: &[f32]) -> [f32; LONGEST / 2] {
    let mut whole = [0f32; LONGEST / 2];
    let low = &mut whole[..x.len() / 2];
    low[0] = 0.25 * x[1] + 0.5 * x[0];
    for (i, l) in low.iter_mut().enumerate().skip(1) {
        *l = 0.25 * x[2 * i - 1] + 0.25 * x[2 * i + 1] + 0.5 * x[2 * i];
    }
    let mut ac = [0f32; 5];
    autocorrelation(low, false, &mut ac);
    ac[0] *= 1.0001;
    for (i, a) in ac.iter_mut().enumerate().skip(1) {
        let i = 0.008 * i as f32;
        *a -= *a * i * i;
    }
    let mut lpc = [0f32; 4];
    predict(&ac, &mut lpc);
    let mut fade = 1f32;
    for c in &mut lpc {
        fade *= 0.9;
        *c *= fade;
    }
    // With a zero that lifts the high end.
    let taps = [lpc[0] + 0.8, lpc[1] + 0.8 * lpc[0], lpc[2] + 0.8 * lpc[1], lpc[3] + 0.8 * lpc[2], 0.8 * lpc[3]];
    let mut past = [0f32; 5];
    for x in low {
        let y = taps.iter().zip(&past).fold(*x, |sum, (&t, &p)| sum + t * p);
        past.rotate_right(1);
        past[0] = *x;
        *x = y;
    }
    whole
}

/// The period, of the `lags` up to `most`, the last `length` samples of a signal are the most
/// alike to themselves one earlier at; `low` is the signal [`halved`], from `most` samples
/// before them (`pitch_search`).
pub fn search(low: &[f32], most: usize, length: usize, lags: usize) -> usize {
    // At a quarter of the rate, then around the two best at half of it.
    let recent = &low[most / 2..];
    let mut coarse = [0f32; LONGEST / 4];
    let coarse = &mut coarse[..(length + lags) / 4];
    coarse.iter_mut().zip(low.iter().step_by(2)).for_each(|(c, &l)| *c = l);
    let mut target = [0f32; LONGEST / 4];
    let target = &mut target[..length / 4];
    target.iter_mut().zip(recent.iter().step_by(2)).for_each(|(t, &r)| *t = r);
    let mut likeness = [0f32; LONGEST / 4];
    let likeness = &mut likeness[..lags / 2];
    for (i, l) in likeness[..lags / 4].iter_mut().enumerate() {
        *l = dot(target, &coarse[i..]);
    }
    let best = best_two(&likeness[..lags / 4], coarse, length / 4);
    for (i, l) in likeness.iter_mut().enumerate() {
        *l = if best.iter().any(|&b| i.abs_diff(2 * b) <= 2) { larger(-1.0, dot(&recent[..length / 2], &low[i..])) } else { 0.0 };
    }
    let [best, _] = best_two(likeness, low, length / 2);
    // Between two of them when a neighbour is nearly as like.
    let mut lag = 2 * best;
    if best > 0 && best < lags / 2 - 1 {
        let (a, b, c) = (likeness[best - 1], likeness[best], likeness[best + 1]);
        if c - a > 0.7 * (b - a) {
            lag -= 1;
        } else if a - c > 0.7 * (b - c) {
            lag += 1;
        }
    }
    most - lag
}

/// Whether the pitch is a whole part of the `period` found rather (`remove_doubling`): the
/// period, and how much of the last `length` samples one earlier explains, 0 to 1. `low` and
/// `most` are as [`search`]'s, `last` the period and gain of the frame before.
pub fn refined(low: &[f32], most: usize, length: usize, period: usize, last: (usize, f32)) -> (usize, f32) {
    /// Another multiple of each part, which must be as like.
    const SECOND: [usize; 16] = [0, 0, 3, 2, 3, 2, 5, 2, 3, 2, 3, 2, 5, 2, 3, 2];
    const SHORTEST: usize = COMB_MIN / 2;
    // All at half the rate.
    let (most, n) = (most / 2, length / 2);
    let x = &low[most..most + n];
    let earlier = |lag: usize| &low[most - lag..][..n];
    let own = dot(x, x);
    let mut energies = [0f32; LONGEST / 4 + 1];
    let mut energy = own;
    energies[0] = own;
    for lag in 1..=most {
        energy += low[most - lag] * low[most - lag] - low[most + n - lag] * low[most + n - lag];
        energies[lag] = larger(0.0, energy);
    }
    let gain = |like: f32, energy: f32| like / (1.0 + own * energy).sqrt();
    let whole = (period / 2).min(most - 1);
    let (mut best, mut like, mut energy) = (whole, dot(x, earlier(whole)), energies[whole]);
    let whole_gain = gain(like, energy);
    let mut best_gain = whole_gain;
    for (k, &second) in SECOND.iter().enumerate().skip(2) {
        let part = (2 * whole + k) / (2 * k);
        if part < SHORTEST {
            break;
        }
        let other = match k {
            2 if part + whole > most => whole,
            2 => part + whole,
            _ => (2 * second * whole + k) / (2 * k),
        };
        let both = 0.5 * (dot(x, earlier(part)) + dot(x, earlier(other)));
        let there = 0.5 * (energies[part] + energies[other]);
        let going = match part.abs_diff(last.0 / 2) {
            0 | 1 => last.1,
            2 if 5 * k * k < whole => 0.5 * last.1,
            _ => 0.0,
        };
        // Very short periods are alike by themselves.
        let least = if part < 3 * SHORTEST { (0.85 * whole_gain - going).max(0.4) } else { (0.7 * whole_gain - going).max(0.3) };
        if gain(both, there) > least {
            (best, like, energy, best_gain) = (part, both, there, gain(both, there));
        }
    }
    let like = larger(0.0, like);
    let explained = if energy <= like { 1.0 } else { like / (energy + 1.0) };
    let [a, b, c] = [best - 1, best, best + 1].map(|lag| dot(x, earlier(lag)));
    let period = if c - a > 0.7 * (b - a) {
        2 * best + 1
    } else if a - c > 0.7 * (b - c) {
        2 * best - 1
    } else {
        2 * best
    };
    (period.max(COMB_MIN), explained.min(best_gain))
}

/// The sum of the products of `a` and the start of `b`.
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).fold(0f32, |sum, (&a, &b)| sum + a * b)
}

/// The two lags most alike for the energy of `y` there (`find_best_pitch`), over `length`
/// samples.
fn best_two(likeness: &[f32], y: &[f32], length: usize) -> [usize; 2] {
    let mut best = [(-1f32, 0f32, 0usize), (-1.0, 0.0, 1)];
    let mut energy = y[..length].iter().fold(1f32, |sum, &y| sum + y * y);
    for (i, &l) in likeness.iter().enumerate() {
        if l > 0.0 {
            let l = l * 1e-12;
            let l = l * l;
            let beats = |other: (f32, f32, usize)| l * other.1 > other.0 * energy;
            if beats(best[1]) {
                if beats(best[0]) {
                    best = [(l, energy, i), best[0]];
                } else {
                    best[1] = (l, energy, i);
                }
            }
        }
        energy += y[i + length] * y[i + length] - y[i] * y[i];
        energy = larger(1.0, energy);
    }
    best.map(|b| b.2)
}

/// How alike `x` is to itself shifted by 0 up to `ac.len() - 1`, its ends `windowed` or not
/// (`_celt_autocorr`).
pub fn autocorrelation(x: &[f32], windowed: bool, ac: &mut [f32]) {
    let n = x.len();
    let mut kept = [0f32; LONGEST / 2];
    let kept = &mut kept[..n];
    kept.copy_from_slice(x);
    if windowed {
        for (i, &w) in WINDOW.iter().enumerate() {
            kept[i] = x[i] * w;
            kept[n - i - 1] = x[n - i - 1] * w;
        }
    }
    let whole = n - (ac.len() - 1);
    for (k, a) in ac.iter_mut().enumerate() {
        *a = dot(&kept[..whole], &kept[k..]) + dot(&kept[whole + k..], &kept[whole..]);
    }
}

/// The prediction filter of an autocorrelation (`_celt_lpc`).
pub fn predict(ac: &[f32], lpc: &mut [f32]) {
    if ac[0] <= 1e-10 || ac[0].is_nan() {
        return;
    }
    let mut error = ac[0];
    for i in 0..lpc.len() {
        let mut sum = lpc[..i].iter().zip(ac[1..=i].iter().rev()).fold(0f32, |sum, (&l, &a)| sum + l * a);
        sum += ac[i + 1];
        let r = -(sum / error);
        lpc[i] = r;
        for j in 0..i.div_ceil(2) {
            let (one, other) = (lpc[j], lpc[i - 1 - j]);
            lpc[j] = one + r * other;
            lpc[i - 1 - j] = other + r * one;
        }
        error -= r * r * error;
        if error <= 0.001 * ac[0] {
            break;
        }
    }
}
