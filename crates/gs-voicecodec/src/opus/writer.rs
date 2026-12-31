//! Opus' range encoder (`entenc.c`), the other end of [`super::range`]: symbols into a frame's
//! front, raw bits into its back.

use super::range::{BOTTOM, fine, width};

/// The bits of `value` that are still open.
const OPEN: u32 = 0x7FFF_FFFF;

#[derive(Debug)]
pub struct Writer<'a> {
    bytes: &'a mut [u8],
    /// Bytes written into the front and into the back.
    front: usize,
    back: usize,
    /// Raw bits not written yet, and how many.
    window: u32,
    held: u32,
    /// Bits written, whole.
    total: i32,
    range: u32,
    value: u32,
    /// The last byte, kept while a carry may reach it, and how many of 0xFF come after it.
    last: Option<u8>,
    full: usize,
}

impl<'a> Writer<'a> {
    /// A frame of all of `bytes`.
    pub fn new(bytes: &'a mut [u8]) -> Self {
        bytes.fill(0);
        Self { bytes, front: 0, back: 0, window: 0, held: 0, total: 33, range: 1 << 31, value: 0, last: None, full: 0 }
    }

    /// The bits written so far.
    pub fn tell(&self) -> i32 {
        self.total - width(self.range)
    }

    /// The same in 1/8 bits.
    pub fn tell_fine(&self) -> i32 {
        fine(self.total, self.range)
    }

    /// The code words' last range: the decoder's at the same place is the same.
    #[cfg(test)]
    pub fn seed(&self) -> u32 {
        self.range
    }

    fn put(&mut self, byte: u8) {
        if self.front + self.back < self.bytes.len() {
            self.bytes[self.front] = byte;
            self.front += 1;
        }
    }

    fn put_back(&mut self, byte: u8) {
        if self.front + self.back < self.bytes.len() {
            self.back += 1;
            let at = self.bytes.len() - self.back;
            self.bytes[at] = byte;
        }
    }

    /// The next byte with its carry, once no later one can reach it.
    fn out(&mut self, byte: u32) {
        if byte == 0xFF {
            self.full += 1;
            return;
        }
        let carry = (byte >> 8) as u8;
        if let Some(last) = self.last {
            self.put(last.wrapping_add(carry));
        }
        for _ in 0..std::mem::take(&mut self.full) {
            self.put(0xFF_u8.wrapping_add(carry));
        }
        self.last = Some(byte as u8);
    }

    fn normalize(&mut self) {
        while self.range <= BOTTOM {
            self.out(self.value >> 23);
            self.value = (self.value << 8) & OPEN;
            self.range <<= 8;
            self.total += 8;
        }
    }

    /// The symbol that is the parts `low..high` of `total`, a part being `unit` of the range.
    fn part(&mut self, unit: u32, low: u32, high: u32, total: u32) {
        if low > 0 {
            self.value += self.range - unit * (total - low);
            self.range = unit * (high - low);
        } else {
            self.range -= unit * (total - high);
        }
        self.normalize();
    }

    /// The symbol that is the parts `low..high` of `total`.
    pub fn put_part(&mut self, low: u32, high: u32, total: u32) {
        self.part(self.range / total, low, high, total);
    }

    /// The same of `1 << bits` parts.
    pub fn put_part_of_power(&mut self, low: u32, high: u32, bits: u32) {
        self.part(self.range >> bits, low, high, 1 << bits);
    }

    /// A bit that is 1 with the probability `1 / (1 << log)`.
    pub fn bit(&mut self, set: bool, log: u32) {
        let part = self.range >> log;
        if set {
            self.value += self.range - part;
            self.range = part;
        } else {
            self.range -= part;
        }
        self.normalize();
    }

    /// Symbol `s` of an inverse distribution of `1 << bits`.
    pub fn symbol(&mut self, s: usize, inverse: &[u8], bits: u32) {
        let total = 1 << bits;
        let low = if s > 0 { total - u32::from(inverse[s - 1]) } else { 0 };
        self.put_part_of_power(low, total - u32::from(inverse[s]), bits);
    }

    /// `value` of `total` (2 or more) alike.
    pub fn uniform(&mut self, value: u32, total: u32) {
        let most = total - 1;
        let bits = width(most);
        if bits <= 8 {
            return self.put_part(value, value + 1, total);
        }
        // The top 8 bits as a symbol, the rest raw.
        let low = bits as u32 - 8;
        let top = value >> low;
        self.put_part(top, top + 1, (most >> low) + 1);
        self.raw(value & ((1 << low) - 1), low);
    }

    /// `bits` (at most 25) raw bits.
    pub fn raw(&mut self, value: u32, bits: u32) {
        if self.held + bits > 32 {
            self.flush();
        }
        self.window |= value << self.held;
        self.held += bits;
        self.total += bits as i32;
    }

    fn flush(&mut self) {
        while self.held >= 8 {
            self.put_back(self.window as u8);
            self.window >>= 8;
            self.held -= 8;
        }
    }

    /// The frame ended: what is still held is written, with the fewest bits that say it.
    pub fn finish(mut self) {
        let mut left = 32 - width(self.range);
        let mut mask = OPEN >> left;
        let mut end = (self.value + mask) & !mask;
        if end | mask >= self.value + self.range {
            left += 1;
            mask >>= 1;
            end = (self.value + mask) & !mask;
        }
        while left > 0 {
            self.out(end >> 23);
            end = (end << 8) & OPEN;
            left -= 8;
        }
        if self.last.is_some() || self.full > 0 {
            self.out(0);
        }
        self.flush();
        if self.held > 0
            && let Some(at) = self.bytes.len().checked_sub(self.back + 1)
        {
            self.bytes[at] |= self.window as u8;
        }
    }
}
