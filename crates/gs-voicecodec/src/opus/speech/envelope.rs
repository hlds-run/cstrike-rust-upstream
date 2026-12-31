//! The speech layer's spectral envelope: line spectral frequencies out of their codebook, made
//! into the prediction filter, and the filter kept stable.

use super::ORDER_MAX;
use super::tables::Envelopes;
use crate::silk::lpc::{Filter, polynomial, stabilize};
use crate::silk::math::{inverse_q, round, smlawb, smmul, smulbb, smulww};
use crate::silk::tables::LSF_COS_Q12;

/// By vector `which` of `book` and coefficient: where its residual's distribution starts, and
/// its predictor (Q8).
pub fn unpack(book: &Envelopes, which: usize, order: usize) -> impl Iterator<Item = (usize, i32)> {
    let select = &book.select[which * order / 2..][..order / 2];
    (0..order).map(move |i| {
        let entry = usize::from(select[i / 2]) >> (4 * (i % 2));
        (9 * (entry >> 1 & 7), i32::from(*book.predictors_q8.get(i + (entry & 1) * (order - 1)).unwrap_or(&0)))
    })
}

/// The envelope of vector `which` and its `residuals` (`silk_NLSF_decode`), Q15.
pub fn envelope(book: &Envelopes, which: usize, residuals: &[i32]) -> [i32; ORDER_MAX] {
    let order = residuals.len();
    let mut predictors = [0i32; ORDER_MAX];
    predictors.iter_mut().zip(unpack(book, which, order)).for_each(|(p, (_, q8))| *p = q8);
    let mut nlsf = [0i32; ORDER_MAX];
    let mut last = 0i32;
    for i in (0..order).rev() {
        let predicted = smulbb(last, predictors[i]) >> 8;
        // A tenth of a step nearer to 0.
        let value = (residuals[i] << 10) - residuals[i].signum() * 102;
        last = smlawb(predicted, value, book.step_q16);
        let (vector, weight) = (book.vectors_q8[which * order + i], book.weights_q9[which * order + i]);
        nlsf[i] = ((i32::from(last as i16) << 14) / i32::from(weight) + (i32::from(vector) << 7)).clamp(0, 0x7FFF);
    }
    stabilize(&mut nlsf[..order], book.min_distance, false);
    nlsf
}

/// The prediction filter (Q12) of the envelope `nlsf`, made stable (`silk_NLSF2A`).
pub fn prediction(nlsf: &[i32]) -> Filter {
    /// The order the frequencies are multiplied in.
    const ORDER_16: [usize; 16] = [0, 15, 8, 7, 4, 11, 12, 3, 2, 13, 10, 5, 6, 9, 14, 1];
    const ORDER_10: [usize; 10] = [0, 9, 6, 3, 4, 5, 8, 1, 2, 7];
    let order = nlsf.len();
    let places: &[usize] = if order == 16 { &ORDER_16 } else { &ORDER_10 };
    let mut cos = [0i32; ORDER_MAX];
    for (&place, &f) in places.iter().zip(nlsf) {
        let f = f.clamp(0, 0x7FFF);
        let (at, rest) = ((f >> 8) as usize, f & 0xFF);
        cos[place] = round((LSF_COS_Q12[at] << 8) + (LSF_COS_Q12[at + 1] - LSF_COS_Q12[at]) * rest, 4);
    }
    let (p, q) = (polynomial(&cos[..order], 16), polynomial(&cos[1..order], 16));
    // Q17.
    let mut a = [0i32; ORDER_MAX];
    for k in 0..order / 2 {
        let (sum, difference) = (p[k + 1].wrapping_add(p[k]), q[k + 1].wrapping_sub(q[k]));
        a[k] = difference.wrapping_neg().wrapping_sub(sum);
        a[order - k - 1] = difference.wrapping_sub(sum);
    }
    let a = &mut a[..order];
    let mut filter = fitted(a);
    for i in 0..16 {
        if inverse_gain(&filter[..order]) != 0 {
            break;
        }
        widen(a, 65536 - (2 << i));
        filter.iter_mut().zip(&*a).for_each(|(f, &c)| *f = round(c, 5) as i16);
    }
    filter
}

/// The coefficients `a` (Q17) as 16-bit Q12 ones, their resonances widened until they fit.
fn fitted(a: &mut [i32]) -> Filter {
    let mut fits = false;
    for _ in 0..10 {
        let (mut most, mut at) = (0, 0);
        for (k, c) in a.iter().enumerate() {
            if c.wrapping_abs() > most {
                (most, at) = (c.wrapping_abs(), k as i32);
            }
        }
        let most = round(most, 5);
        fits = most <= i32::from(i16::MAX);
        if fits {
            break;
        }
        let most = most.min(163_838);
        widen(a, 65470 - ((most - i32::from(i16::MAX)) << 14) / ((most * (at + 1)) >> 2));
    }
    let mut filter = [0i16; ORDER_MAX];
    for (f, c) in filter.iter_mut().zip(a) {
        let rounded = round(*c, 5);
        *f = if fits { rounded as i16 } else { crate::silk::math::sat16(rounded) };
        if !fits {
            *c = i32::from(*f) << 5;
        }
    }
    filter
}

/// `silk_bwexpander_32`.
fn widen(a: &mut [i32], chirp: i32) {
    let (mut factor, step) = (chirp, chirp - 65536);
    for c in a {
        *c = smulww(factor, *c);
        factor = factor.wrapping_add(round(factor.wrapping_mul(step), 16));
    }
}

/// The inverse of a filter's power gain (Q30), 0 for one that is unstable or amplifies too much
/// (`silk_LPC_inverse_pred_gain`).
pub fn inverse_gain(filter: &[i16]) -> i32 {
    /// 0.99975 (Q24), and 1 / 10000 (Q30).
    const LIMIT: i32 = 16_773_022;
    const LEAST: i32 = 107_374;
    let product = |a: i32, b: i32, q: u32| (((i64::from(a) * i64::from(b)) >> (q - 1)) + 1) >> 1;
    if filter.iter().map(|&c| i32::from(c)).sum::<i32>() >= 4096 {
        return 0;
    }
    let mut a = [0i32; ORDER_MAX];
    a.iter_mut().zip(filter).for_each(|(a, &c)| *a = i32::from(c) << 12);
    let mut gain = 1 << 30;
    for k in (0..filter.len()).rev() {
        if !(-LIMIT..=LIMIT).contains(&a[k]) {
            return 0;
        }
        let reflection = (a[k] << 7).wrapping_neg();
        let left = (1 << 30) - smmul(reflection, reflection);
        gain = smmul(gain, left) << 2;
        if gain < LEAST {
            return 0;
        }
        let q = 32 - left.unsigned_abs().leading_zeros();
        let scale = inverse_q(left, q as i32 + 30);
        for n in 0..k.div_ceil(2) {
            let (one, other) = (a[n], a[k - n - 1]);
            let scaled = |x: i32, y: i32| i32::try_from(product(x.saturating_sub(product(y, reflection, 31) as i32), scale, q));
            let (Ok(first), Ok(second)) = (scaled(one, other), scaled(other, one)) else { return 0 };
            a[n] = first;
            a[k - n - 1] = second;
        }
    }
    gain
}
