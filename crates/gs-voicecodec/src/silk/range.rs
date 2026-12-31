//! SILK's range decoder: symbols out of the payload by their distributions. A payload that is no
//! SILK's sets [`Range::error`], and every symbol after that is 0.

/// The longest payload the SDK takes (`MAX_ARITHM_BYTES`).
pub const MAX_PAYLOAD: usize = 1024;

#[derive(Debug, Default)]
pub struct Range {
    bytes: Vec<u8>,
    /// Bytes shifted in after the first four.
    next: usize,
    base: u32,
    range: u32,
    pub error: bool,
}

impl Range {
    /// A payload's start; `bytes` holds at most [`MAX_PAYLOAD`].
    pub fn start(&mut self, bytes: &[u8]) {
        self.bytes.clear();
        self.bytes.extend_from_slice(bytes);
        self.next = 0;
        self.base = (0..4).fold(0, |base, i| base << 8 | u32::from(self.byte(i)));
        self.range = 0xFFFF;
        self.error = false;
    }

    fn byte(&self, at: usize) -> u8 {
        self.bytes.get(at).copied().unwrap_or(0)
    }

    /// Shifts the next byte in; past the payload's length (which the four first ones do not
    /// count towards, as in the SDK), zeros.
    fn shift(&mut self) {
        self.base <<= 8;
        if self.next < self.bytes.len() {
            self.base |= u32::from(self.byte(self.next + 4));
            self.next += 1;
        }
    }

    /// The next symbol by its cumulative distribution (from 0 to 65535), the search started at
    /// `middle`.
    pub fn symbol(&mut self, cdf: &[u16], middle: usize) -> usize {
        self.try_symbol(cdf, middle).unwrap_or_else(|| {
            self.error = true;
            0
        })
    }

    fn try_symbol(&mut self, cdf: &[u16], middle: usize) -> Option<usize> {
        if self.error {
            return None;
        }
        let start = |i: usize| cdf.get(i).map(|&p| u32::from(p));
        let above = |p: u32| self.range.wrapping_mul(p) > self.base;
        let mut at = middle;
        let mut high = start(at)?;
        let mut low;
        if above(high) {
            loop {
                at = at.checked_sub(1)?;
                low = start(at)?;
                if !above(low) {
                    break;
                }
                high = low;
                if high == 0 {
                    return None;
                }
            }
        } else {
            loop {
                low = high;
                high = start(at + 1)?;
                if above(high) {
                    break;
                }
                at += 1;
                if high == 0xFFFF {
                    return None;
                }
            }
        }
        let base = self.base.wrapping_sub(self.range.wrapping_mul(low));
        let range = self.range.wrapping_mul(high.wrapping_sub(low));
        // The range back to 16 bits, one or two bytes shifted in.
        let (range, bytes) = if range & 0xFF00_0000 != 0 {
            (range >> 16, 0)
        } else if range & 0xFFFF_0000 != 0 {
            (range >> 8, 1)
        } else {
            (range, 2)
        };
        if (bytes == 1 && base >> 24 != 0) || (bytes == 2 && base >> 16 != 0) || range == 0 {
            return None;
        }
        (self.base, self.range) = (base, range);
        for _ in 0..bytes {
            self.shift();
        }
        Some(at)
    }

    /// The bits read so far.
    fn bits(&self) -> i32 {
        ((self.next as i32) << 3) + self.range.wrapping_sub(1).leading_zeros() as i32 - 14
    }

    /// The payload's bytes the frames so far left, negative when they ran past it.
    pub fn bytes_left(&self) -> i32 {
        self.bytes.len() as i32 - ((self.bits() + 7) >> 3)
    }

    /// Whether the last byte's unread bits are ones, as an encoder leaves them.
    pub fn ends_whole(&self) -> bool {
        let bits = self.bits();
        let Ok(last) = usize::try_from(((bits + 7) >> 3) - 1) else { return bits & 7 == 0 };
        let mask = 0xFFu8 >> (bits & 7);
        last < self.bytes.len() && (bits & 7 == 0 || self.byte(last) & mask == mask)
    }
}
