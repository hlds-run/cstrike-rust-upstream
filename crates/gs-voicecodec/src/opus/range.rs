//! Opus' range decoder (`entdec.c`): symbols from a frame's front, raw bits from its back. Past
//! the frame's end both read zeros, so any bytes decode to something; [`Range::tell`] says when
//! more was read than there is.

/// Fine counts of bits are in `1 / (1 << FINE)`.
pub const FINE: u32 = 3;

/// A code word's range is kept above this.
pub const BOTTOM: u32 = 1 << 23;

#[derive(Debug, Clone)]
pub struct Range<'a> {
    bytes: &'a [u8],
    /// Bytes read from the front and from the back.
    front: usize,
    back: usize,
    /// Raw bits read ahead, and how many.
    window: u32,
    ahead: u32,
    /// Bits read, whole.
    total: i32,
    range: u32,
    value: u32,
    /// The last byte read, its low bit not used yet.
    last: u32,
    /// The range's part of one unit of [`Range::below`]'s total.
    unit: u32,
}

/// The bits `v` takes.
pub fn width(v: u32) -> i32 {
    32 - v.leading_zeros() as i32
}

/// The 1/8 bits used, `total` whole ones being read or written with `range` left of the last.
pub fn fine(total: i32, range: u32) -> i32 {
    const STEPS: [u32; 8] = [35733, 38967, 42495, 46340, 50535, 55109, 60097, 65535];
    let bits = width(range);
    let top = range >> (bits - 16);
    let step = (top >> 12) - 8;
    let step = step + u32::from(top > STEPS[step as usize & 7]);
    (total << FINE) - ((bits << FINE) + step as i32)
}

impl<'a> Range<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        let mut r = Self { bytes, front: 0, back: 0, window: 0, ahead: 0, total: 9, range: 128, value: 0, last: 0, unit: 0 };
        r.last = r.byte();
        r.value = 127 - (r.last >> 1);
        r.normalize();
        r
    }

    /// The frame's bits, whole.
    pub fn bits_in(&self) -> i32 {
        self.bytes.len() as i32 * 8
    }

    /// Drops the frame's last `n` bytes.
    pub fn shorten(&mut self, n: usize) {
        self.bytes = &self.bytes[..self.bytes.len().saturating_sub(n)];
    }

    fn byte(&mut self) -> u32 {
        let byte = self.bytes.get(self.front).copied();
        self.front += usize::from(byte.is_some());
        u32::from(byte.unwrap_or(0))
    }

    fn normalize(&mut self) {
        while self.range <= BOTTOM {
            self.total += 8;
            self.range <<= 8;
            let before = self.last;
            self.last = self.byte();
            let symbol = (before << 8 | self.last) >> 1;
            self.value = ((self.value << 8) + (0xFF & !symbol)) & 0x7FFF_FFFF;
        }
    }

    /// The bits read so far.
    pub fn tell(&self) -> i32 {
        self.total - width(self.range)
    }

    /// The same in 1/8 bits.
    pub fn tell_fine(&self) -> i32 {
        fine(self.total, self.range)
    }

    /// Everything counted as read.
    pub fn finish(&mut self) {
        self.total += self.bits_in() - self.tell();
    }

    /// The code words' last range, which seeds the noise.
    pub fn seed(&self) -> u32 {
        self.range
    }

    /// Where of `total` parts the next symbol is; [`Range::take`] reads it.
    pub fn below(&mut self, total: u32) -> u32 {
        self.unit = self.range / total;
        total - (self.value / self.unit + 1).min(total)
    }

    /// The same of `1 << bits` parts.
    pub fn below_power(&mut self, bits: u32) -> u32 {
        self.unit = self.range >> bits;
        (1 << bits) - (self.value / self.unit + 1).min(1 << bits)
    }

    /// Reads the symbol that is the parts `low..high` of `total`.
    pub fn take(&mut self, low: u32, high: u32, total: u32) {
        let above = self.unit.wrapping_mul(total - high);
        self.value = self.value.wrapping_sub(above);
        self.range = if low > 0 { self.unit.wrapping_mul(high - low) } else { self.range.wrapping_sub(above) };
        self.normalize();
    }

    /// A bit that is 1 with the probability `1 / (1 << log)`.
    pub fn bit(&mut self, log: u32) -> bool {
        let part = self.range >> log;
        let set = self.value < part;
        if set {
            self.range = part;
        } else {
            self.value -= part;
            self.range -= part;
        }
        self.normalize();
        set
    }

    /// A symbol by its inverse distribution of `1 << bits`, which ends in 0.
    pub fn symbol(&mut self, inverse: &[u8], bits: u32) -> usize {
        let unit = self.range >> bits;
        let mut above = self.range;
        for (i, &p) in inverse.iter().enumerate() {
            let part = unit * u32::from(p);
            if self.value >= part {
                self.value -= part;
                self.range = above - part;
                self.normalize();
                return i;
            }
            above = part;
        }
        0
    }

    /// A symbol by its inverse distribution of 256.
    pub fn icdf(&mut self, inverse: &[u8]) -> usize {
        self.symbol(inverse, 8)
    }

    /// One of `total` (2 or more) alike.
    pub fn uniform(&mut self, total: u32) -> u32 {
        let most = total - 1;
        let bits = width(most);
        if bits <= 8 {
            let at = self.below(total);
            self.take(at, at + 1, total);
            return at;
        }
        // The top 8 bits as a symbol, the rest raw.
        let low = bits as u32 - 8;
        let top = (most >> low) + 1;
        let at = self.below(top);
        self.take(at, at + 1, top);
        (at << low | self.raw(low)).min(most)
    }

    /// `bits` (at most 25) raw bits.
    pub fn raw(&mut self, bits: u32) -> u32 {
        if self.ahead < bits {
            while self.ahead <= 24 {
                let byte = self.bytes.len().checked_sub(self.back + 1).map(|at| self.bytes[at]);
                self.back += usize::from(byte.is_some());
                self.window |= u32::from(byte.unwrap_or(0)) << self.ahead;
                self.ahead += 8;
            }
        }
        let out = self.window & ((1 << bits) - 1);
        self.window >>= bits;
        self.ahead -= bits;
        self.total += bits as i32;
        out
    }
}
