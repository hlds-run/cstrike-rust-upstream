//! The fixed-point arithmetic SILK is written in: 32-bit words that wrap, 16-bit factors, and
//! its approximate divisions, exact to the bit.

/// `a · b` with `b`'s low 16 bits, down 16 (`SKP_SMULWB`).
#[inline]
pub fn smulwb(a: i32, b: i32) -> i32 {
    let b = i32::from(b as i16);
    (a >> 16).wrapping_mul(b).wrapping_add(((a & 0xFFFF).wrapping_mul(b)) >> 16)
}

/// `a + smulwb(b, c)`.
#[inline]
pub fn smlawb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulwb(b, c))
}

/// The low 16 bits of both multiplied.
#[inline]
pub fn smulbb(a: i32, b: i32) -> i32 {
    i32::from(a as i16).wrapping_mul(i32::from(b as i16))
}

/// `a · b` down 16, rounded as SILK rounds it (`SKP_SMULWW`).
#[inline]
pub fn smulww(a: i32, b: i32) -> i32 {
    smulwb(a, b).wrapping_add(a.wrapping_mul(round(b, 16)))
}

/// The high word of `a · b`.
#[inline]
pub fn smmul(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 32) as i32
}

/// `a` down by `shift` (2 or more), rounded (`SKP_RSHIFT_ROUND`).
#[inline]
pub fn round(a: i32, shift: u32) -> i32 {
    (a >> (shift - 1)).wrapping_add(1) >> 1
}

#[inline]
pub fn sat16(a: i32) -> i16 {
    a.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// `a` up by `shift`, held at the ends of the range.
#[inline]
pub fn shl_sat(a: i32, shift: u32) -> i32 {
    a.clamp(i32::MIN >> shift, i32::MAX >> shift) << shift
}

/// The next of the linear congruential numbers (`SKP_RAND`).
#[inline]
pub fn rand(seed: i32) -> i32 {
    seed.wrapping_mul(196_314_165).wrapping_add(907_633_515)
}

/// `value` of Q-domain `q` brought to the one asked for: down by `by`, or up when negative.
fn to_domain(value: i32, by: i32) -> i32 {
    match by {
        ..=0 => shl_sat(value, by.unsigned_abs().min(31)),
        1..32 => value >> by,
        _ => 0,
    }
}

/// `a` shifted up until one sign bit is left, and by how much.
fn normalized(a: i32) -> (i32, i32) {
    let room = (a.unsigned_abs().leading_zeros() as i32 - 1).max(0);
    (a << room, room)
}

/// About `(a << q) / b` (`SKP_DIV32_varQ`).
pub fn div_q(a: i32, b: i32, q: i32) -> i32 {
    let ((a, a_room), (b, b_room)) = (normalized(a), normalized(b));
    let inverse = (i32::MAX >> 2) / nonzero(b >> 16);
    let first = smulwb(a, inverse);
    let rest = a.wrapping_sub(smmul(b, first) << 3);
    to_domain(smlawb(first, rest, inverse), 29 + a_room - b_room - q)
}

/// About `(1 << q) / b` (`SKP_INVERSE32_varQ`).
pub fn inverse_q(b: i32, q: i32) -> i32 {
    let (b, room) = normalized(b);
    let inverse = (i32::MAX >> 2) / nonzero(b >> 16);
    let error = smulwb(b, inverse).wrapping_neg() << 3;
    let refined = smlawb(inverse << 16, error, inverse).wrapping_add(error.wrapping_mul(round(inverse, 16)));
    to_domain(refined, 61 - room - q)
}

fn nonzero(a: i32) -> i32 {
    if a == 0 { 1 } else { a }
}

/// The leading zeros of `a` and the 7 bits after its leading one.
fn leading(a: i32) -> (i32, i32) {
    let zeros = a.leading_zeros() as i32;
    (zeros, ((a as u32).rotate_right((24 - zeros).rem_euclid(32) as u32) & 0x7F) as i32)
}

/// About `√a` (`SKP_Silk_SQRT_APPROX`).
pub fn sqrt(a: i32) -> i32 {
    if a <= 0 {
        return 0;
    }
    let (zeros, fraction) = leading(a);
    let y = if zeros & 1 != 0 { 32768 } else { 46214 } >> (zeros >> 1);
    smlawb(y, y, smulbb(213, fraction))
}

/// About `2^(log / 128)` (`SKP_Silk_log2lin`).
pub fn log2lin(log: i32) -> i32 {
    if log < 0 {
        return 0;
    }
    if log >= 31 << 7 {
        return i32::MAX;
    }
    let whole = 1i32 << (log >> 7);
    let fraction = log & 0x7F;
    let curve = smlawb(fraction, fraction * (128 - fraction), -174);
    if log < 2048 { whole.wrapping_add(whole.wrapping_mul(curve) >> 7) } else { whole.wrapping_add((whole >> 7).wrapping_mul(curve)) }
}

/// The energy of `x`, down by the shift that makes it fit with two leading zeros.
pub fn energy(x: &[i16]) -> (i32, u32) {
    let square = |s: i16| i32::from(s) * i32::from(s);
    let (pairs, odd) = x.as_chunks::<2>();
    let (mut sum, mut shift) = (0i32, 0u32);
    for pair in pairs {
        // Before the first shift the sum goes in whole; the pairs after it go in shifted.
        let pair = square(pair[0]).wrapping_add(square(pair[1])) as u32;
        sum = (sum as u32).wrapping_add(pair >> shift) as i32;
        if sum < 0 {
            sum = (sum as u32 >> 2) as i32;
            shift += 2;
        }
    }
    if let [last] = *odd {
        sum = (sum as u32).wrapping_add(square(last) as u32 >> shift) as i32;
    }
    if sum as u32 & 0xC000_0000 != 0 {
        sum = (sum as u32 >> 2) as i32;
        shift += 2;
    }
    (sum, shift)
}
