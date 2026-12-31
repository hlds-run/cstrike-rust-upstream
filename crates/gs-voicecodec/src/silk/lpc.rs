//! The spectral envelope: line spectral frequencies kept apart, made into the prediction filter,
//! and the filter kept stable.

use super::ORDER_MAX;
use super::math::{energy, inverse_q, round, sat16, shl_sat, smlawb, smmul, smulww};
use super::tables::LSF_COS_Q12;

/// A prediction filter's coefficients (Q12), those of its order.
pub type Filter = [i16; ORDER_MAX];

/// Moves the frequencies `nlsf` (Q15) apart to at least `min` between each other and the ends,
/// changing them as little as it can (`SKP_Silk_NLSF_stabilize`). The larger half of an `odd`
/// distance counts at its upper end (Opus' SILK drops it).
pub fn stabilize(nlsf: &mut [i32], min: &[i32], odd: bool) {
    let n = nlsf.len();
    for _ in 0..20 {
        // The gap least enough.
        let gaps = (0..=n).map(|i| {
            let below = if i == 0 { 0 } else { nlsf[i - 1] };
            let here = if i == n { 1 << 15 } else { nlsf[i] };
            here - below - min[i]
        });
        let Some((at, gap)) = gaps.enumerate().min_by_key(|&(i, gap)| (gap, i)) else { return };
        if gap >= 0 {
            return;
        }
        if at == 0 {
            nlsf[0] = min[0];
        } else if at == n {
            nlsf[n - 1] = (1 << 15) - min[n];
        } else {
            let lowest = min[..at].iter().sum::<i32>() + (min[at] >> 1);
            let above = (min[at] + i32::from(odd)) >> 1;
            let highest = (1 << 15) - min[at + 1..].iter().sum::<i32>() - above;
            let sum = nlsf[at - 1] + nlsf[at];
            let centre = limit((sum >> 1) + (sum & 1), lowest, highest);
            nlsf[at - 1] = centre - (min[at] >> 1);
            nlsf[at] = nlsf[at - 1] + min[at];
        }
    }
    nlsf.sort_unstable();
    nlsf[0] = nlsf[0].max(min[0]);
    for i in 1..n {
        nlsf[i] = nlsf[i].max(nlsf[i - 1] + min[i]);
    }
    nlsf[n - 1] = nlsf[n - 1].min((1 << 15) - min[n]);
    for i in (0..n - 1).rev() {
        nlsf[i] = nlsf[i].min(nlsf[i + 1] - min[i + 1]);
    }
}

/// `SKP_LIMIT`: the ends in either order.
fn limit(a: i32, one: i32, other: i32) -> i32 {
    a.clamp(one.min(other), one.max(other))
}

/// The polynomial of every other frequency's cosine, in Q`q` as they are.
pub fn polynomial(cos: &[i32], q: u32) -> [i32; ORDER_MAX / 2 + 1] {
    let product = |a: i32, b: i32| ((((i64::from(a) * i64::from(b)) >> (q - 1)) + 1) >> 1) as i32;
    let mut out = [0; ORDER_MAX / 2 + 1];
    out[0] = 1 << q;
    out[1] = cos[0].wrapping_neg();
    for (k, &c) in cos.iter().step_by(2).enumerate().skip(1) {
        out[k + 1] = (out[k - 1] << 1).wrapping_sub(product(c, out[k]));
        for n in (2..=k).rev() {
            out[n] = out[n].wrapping_add(out[n - 2].wrapping_sub(product(c, out[n - 1])));
        }
        out[1] = out[1].wrapping_sub(c);
    }
    out
}

/// The prediction filter of the envelope `nlsf`, made stable (`SKP_Silk_NLSF2A_stable`).
pub fn prediction(nlsf: &[i32]) -> Filter {
    let order = nlsf.len();
    // 2·cos of each, along the table's straight pieces.
    let mut cos = [0i32; ORDER_MAX];
    for (c, &f) in cos.iter_mut().zip(nlsf) {
        let f = f.clamp(0, 0x7FFF);
        let (at, rest) = ((f >> 8) as usize, f & 0xFF);
        *c = (LSF_COS_Q12[at] << 8) + (LSF_COS_Q12[at + 1] - LSF_COS_Q12[at]) * rest;
    }
    let (p, q) = (polynomial(&cos[..order], 20), polynomial(&cos[1..order], 20));
    let mut a = [0i32; ORDER_MAX];
    for k in 0..order / 2 {
        let (sum, difference) = (p[k + 1].wrapping_add(p[k]), q[k + 1].wrapping_sub(q[k]));
        a[k] = round(sum.wrapping_add(difference), 9).wrapping_neg();
        a[order - k - 1] = round(difference.wrapping_sub(sum), 9);
    }
    // Into 16 bits, by widening the resonances.
    for _ in 0..10 {
        let (mut most, mut at) = (0, 0);
        for (k, c) in a[..order].iter().enumerate() {
            if c.wrapping_abs() > most {
                (most, at) = (c.wrapping_abs(), k as i32);
            }
        }
        if most <= i32::from(i16::MAX) {
            break;
        }
        let most = most.min(98369);
        let chirp = 65470 - ((65470 >> 2) * (most - i32::from(i16::MAX))) / ((most * (at + 1)) >> 2);
        let mut factor = chirp;
        for c in &mut a[..order] {
            *c = smulww(*c, factor);
            factor = smulww(chirp, factor);
        }
    }
    let mut filter = [0i16; ORDER_MAX];
    for (f, &c) in filter.iter_mut().zip(&a[..order]) {
        *f = sat16(c);
    }
    for i in 0..20 {
        if inverse_gain(&filter[..order]).0 {
            return filter;
        }
        widen(&mut filter[..order], 65536 - (10 + i) * i);
    }
    [0; ORDER_MAX]
}

/// Widens a filter's resonances: its coefficients scaled by the powers of `chirp` (Q16).
pub fn widen(filter: &mut [i16], chirp: i32) {
    let (mut factor, step) = (chirp, chirp - 65536);
    for c in filter {
        *c = round(factor.wrapping_mul(i32::from(*c)), 16) as i16;
        factor = factor.wrapping_add(round(factor.wrapping_mul(step), 16));
    }
}

/// Whether a filter is stable, and the inverse of its power gain (Q30; as far as it was worked
/// out for an unstable one).
pub fn inverse_gain(filter: &[i16]) -> (bool, i32) {
    const LIMIT: i32 = 65520;
    let mut now = [0i32; ORDER_MAX];
    for (n, &c) in now.iter_mut().zip(filter) {
        *n = i32::from(c) << 4;
    }
    let mut gain = 1 << 30;
    for k in (0..filter.len()).rev() {
        if !(-LIMIT..=LIMIT).contains(&now[k]) {
            return (false, gain);
        }
        let reflection = (now[k] << 15).wrapping_neg();
        let left = (i32::MAX >> 1) - smmul(reflection, reflection);
        gain = smmul(gain, left) << 2;
        if k == 0 {
            break;
        }
        let scale = inverse_q(left, 46);
        let room = (scale.leading_zeros() as i32 - 1).clamp(0, 16);
        let scale = scale << room;
        let before = now;
        for n in 0..k {
            let c = before[n].wrapping_sub(smmul(before[k - n - 1], reflection) << 1);
            now[n] = smmul(c, scale) << (16 - room);
        }
    }
    (true, gain)
}

/// `signal` through the all-pole filter `a` in place; `past` holds its outputs (Q14), the
/// newest first.
pub fn synthesize(signal: &mut [i16], a: &[i16], past: &mut [i32]) {
    for s in signal {
        let predicted = past.iter().zip(a).fold(0, |sum, (&p, &c)| smlawb(sum, p, i32::from(c)));
        let out = predicted.saturating_add(i32::from(*s) << 10);
        *s = sat16(round(out, 10));
        past.rotate_right(1);
        past[0] = shl_sat(out, 4);
    }
}

/// `input` less what `filter` (Q12) predicts of it, nothing taken to come before it
/// (`SKP_Silk_MA_Prediction`).
pub fn whiten(input: &[i16], filter: &[i16], out: &mut [i16]) {
    for (i, o) in out.iter_mut().enumerate() {
        let predicted = filter.iter().zip(input[..i].iter().rev()).fold(0i32, |sum, (&a, &x)| sum.wrapping_add(i32::from(x) * i32::from(a)));
        *o = sat16(round((i32::from(input[i]) << 12).wrapping_sub(predicted), 12));
    }
}

/// `value · gain` (Q10 · Q16), back to 16 bits.
#[inline]
pub fn scaled(value_q10: i32, gain_q16: i32) -> i16 {
    sat16(round(smulww(value_q10, gain_q16), 10))
}

/// The quieter of two halves: whether `first` has less energy than `second`.
pub fn quieter(first: &[i16], second: &[i16]) -> bool {
    let ((e1, s1), (e2, s2)) = (energy(first), energy(second));
    (e1 >> s2.min(31)) < (e2 >> s1.min(31))
}
