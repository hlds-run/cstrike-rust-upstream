//! Opus, the voice of Steam's clients: libopus 1.5.2 in Rust, as much of it as that takes. Its
//! licence is in `LICENSE-OPUS`. The decoder is of one channel at the 12 kHz this crate decodes
//! at, sample for sample the same on every stream; it takes any player's bytes. The encoder
//! ([`Encoder`]) is the player's own.
//!
//! A packet is up to 48 frames of 2.5 to 60 ms (RFC 6716): speech ([`speech`]), any sound
//! ([`celt`]), or speech with the bands above 8 kHz over it. Not here: two channels (no voice
//! of the game's has them; such a packet does not decode) and the spare copies of lost frames.

mod celt;
mod range;
mod speech;
mod writer;

pub use celt::encoder::{Encoder, FRAME};

use celt::Celt;
use range::Range;
use speech::Speech;

/// Samples at 12 kHz of 2.5, 5, 10 and 20 ms.
const F2_5: usize = 30;
const F5: usize = 60;
const F10: usize = 120;
const F20: usize = 240;
/// The most samples of one packet, 120 ms.
pub const PACKET_MAX: usize = 1440;
/// The longest frame, in bytes.
const FRAME_BYTES_MAX: usize = 1275;
/// The most frames of one packet.
const FRAMES_MAX: usize = 48;
/// The first band over the speech layer.
const OVER_SPEECH: usize = 17;

/// Which layers a frame has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Speech,
    Both,
    Sound,
}

/// What a packet's first byte says of its frames.
#[derive(Debug, Clone, Copy)]
struct Shape {
    mode: Mode,
    /// The speech layer's rate.
    khz: i32,
    /// The bands of the transform layer.
    bands: usize,
    /// A frame's samples.
    frame: usize,
}

impl Shape {
    fn of(byte: u8) -> Self {
        let configuration = usize::from(byte >> 3);
        // Narrow, medium, wide, super-wide and full band.
        const BANDS: [usize; 5] = [13, 17, 17, 19, 21];
        match configuration {
            0..12 => {
                let band = configuration / 4;
                Self { mode: Mode::Speech, khz: [8, 12, 16][band], bands: BANDS[band], frame: [F10, F20, 2 * F20, 3 * F20][configuration % 4] }
            }
            12..16 => Self { mode: Mode::Both, khz: 16, bands: BANDS[configuration / 2 - 3], frame: [F10, F20][configuration % 2] },
            _ => {
                let band = [0, 2, 3, 4][(configuration - 16) / 4];
                Self { mode: Mode::Sound, khz: 16, bands: BANDS[band], frame: F2_5 << (configuration % 4) }
            }
        }
    }
}

/// One talker's decoder.
#[derive(Debug)]
pub struct Decoder {
    speech: Speech,
    celt: Celt,
    /// The last packet's shape, and the speech layer's rate in the last that had one.
    shape: Shape,
    khz: i32,
    /// The last frame's layers, `None` before the first; and whether it ended in a frame of
    /// sound that covers the change to the next.
    last: Option<Mode>,
    covered: bool,
    /// The soft clip's curve at the last frame's end.
    clip: f32,
}

impl Default for Decoder {
    fn default() -> Self {
        Self { speech: Speech::default(), celt: Celt::default(), shape: Shape { mode: Mode::Speech, khz: 0, bands: 21, frame: F2_5 }, khz: 0, last: None, covered: false, clip: 0.0 }
    }
}

impl Decoder {
    /// One packet decoded onto the end of `out`; `None` for one that is not Opus' or is broken.
    pub fn decode(&mut self, packet: &[u8], out: &mut Vec<i16>) -> Option<()> {
        let (&first, rest) = packet.split_first()?;
        let two_channels = first & 4 != 0;
        if two_channels {
            return None;
        }
        let shape = Shape::of(first);
        let mut frames = [&[][..]; FRAMES_MAX];
        let count = split(first & 3, rest, PACKET_MAX / shape.frame, &mut frames)?;
        self.shape = shape;
        let mut pcm = [0f32; PACKET_MAX];
        let pcm = &mut pcm[..count * shape.frame];
        for (frame, pcm) in frames[..count].iter().zip(pcm.chunks_exact_mut(shape.frame)) {
            self.frame(Some(frame), pcm)?;
        }
        soft_clip(pcm, &mut self.clip);
        out.extend(pcm.iter().map(|&x| sample(x)));
        Some(())
    }

    /// A lost packet of 20 ms made up onto the end of `out`.
    pub fn conceal(&mut self, out: &mut Vec<i16>) {
        let mut pcm = [0f32; F20];
        for pcm in pcm.chunks_mut(self.shape.frame.min(F20)) {
            self.made_up(pcm);
        }
        out.extend(pcm.iter().map(|&x| sample(x)));
    }

    /// `pcm` (at most one frame of the last packet's) made up.
    fn made_up(&mut self, pcm: &mut [f32]) {
        let mut rest = pcm;
        while !rest.is_empty() {
            let Some(mode) = (if self.covered { Some(Mode::Sound) } else { self.last }) else {
                rest.fill(0.0);
                return;
            };
            // In pieces of the sizes the layers have.
            let n = match rest.len() {
                F20.. => F20,
                F10..F20 => F10,
                F5..F10 if mode != Mode::Speech => F5,
                n => n,
            };
            let (piece, after) = rest.split_at_mut(n);
            // (Nothing made up is broken.)
            let _ = self.layers(None, mode, piece);
            rest = after;
        }
    }

    /// One frame decoded into `pcm`, which is as long (`opus_decode_frame`).
    fn frame(&mut self, frame: Option<&[u8]>, pcm: &mut [f32]) -> Option<()> {
        match frame.filter(|f| f.len() > 1) {
            Some(frame) => self.layers(Some(frame), self.shape.mode, pcm),
            None => {
                self.made_up(pcm);
                Some(())
            }
        }
    }

    fn layers(&mut self, frame: Option<&[u8]>, mode: Mode, pcm: &mut [f32]) -> Option<()> {
        let n = pcm.len();
        // From sound to speech or back without a covering frame: 5 ms of the last carried on,
        // faded into the new.
        let mut change = frame.is_some() && self.last.is_some_and(|last| if mode == Mode::Sound { last != Mode::Sound && !self.covered } else { last == Mode::Sound });
        let mut carried = [0f32; F5];
        if change && mode == Mode::Sound {
            self.made_up(&mut carried[..n.min(F5)]);
        }

        let mut r = frame.map(Range::new);
        let mut len = frame.map_or(0, <[u8]>::len);
        let mut speech = [0i16; 3 * F20];
        if mode != Mode::Sound {
            if self.last == Some(Mode::Sound) {
                self.speech = Speech::default();
            }
            if frame.is_some() {
                self.khz = self.shape.khz;
            }
            let ms = (n / 12).max(10);
            let mut done = 0;
            while done < n {
                done += self.speech.decode(r.as_mut(), done == 0, self.khz, ms, &mut speech[done..]);
            }
        }

        // A 5 ms frame of sound at the end, covering a change of layers: this frame's start's
        // (`leading`) or its end's.
        let (mut cover, mut leading) = (&[][..], false);
        if let (Some(r), Some(frame)) = (&mut r, frame)
            && mode != Mode::Sound
            && r.tell() + 17 + if mode == Mode::Both { 20 } else { 0 } <= 8 * len as i32
            && (mode == Mode::Speech || r.bit(12))
        {
            leading = r.bit(1);
            let bytes = if mode == Mode::Both { r.uniform(256) as usize + 2 } else { len - (r.tell() as usize).div_ceil(8) };
            match len.checked_sub(bytes) {
                Some(left) if left as i32 * 8 >= r.tell() => {
                    (len, cover) = (left, &frame[left..]);
                    r.shorten(bytes);
                }
                _ => len = 0,
            }
        }
        let covers = !cover.is_empty();
        if covers {
            change = false;
        }
        if change && mode != Mode::Sound {
            self.made_up(&mut carried[..n.min(F5)]);
        }
        if frame.is_some() {
            self.celt.end = self.shape.bands;
        }
        let mut covering = [0f32; F5];
        if covers && leading {
            self.celt.start = 0;
            let _ = self.celt.decode(Some((&mut Range::new(cover), cover.len())), &mut covering);
        }

        self.celt.start = if mode == Mode::Sound { 0 } else { OVER_SPEECH };
        let mut good = Some(());
        if mode == Mode::Speech {
            pcm.fill(0.0);
            if self.last == Some(Mode::Both) && !(covers && leading && self.covered) {
                // The high bands' overlap fades out.
                self.celt.start = 0;
                let _ = self.celt.decode(Some((&mut Range::new(&[0xFF; 2]), 2)), &mut pcm[..F2_5]);
            }
        } else {
            if self.last.is_some_and(|last| last != mode) && !self.covered {
                self.celt.reset();
            }
            good = self.celt.decode(r.as_mut().map(|r| (r, len)), &mut pcm[..n.min(F20)]);
        }
        if mode != Mode::Sound {
            pcm.iter_mut().zip(&speech).for_each(|(p, &s)| *p += (1.0 / 32768.0) * f32::from(s));
        }

        if covers && !leading {
            self.celt.reset();
            self.celt.start = 0;
            let _ = self.celt.decode(Some((&mut Range::new(cover), cover.len())), &mut covering);
            fade_into(&mut pcm[n - F2_5..], &covering[F2_5..]);
        }
        if covers && leading && (self.last != Some(Mode::Speech) || self.covered) {
            pcm[..F2_5].copy_from_slice(&covering[..F2_5]);
            fade_from(&covering[F2_5..], &mut pcm[F2_5..]);
        }
        if change {
            if n >= F5 {
                pcm[..F2_5].copy_from_slice(&carried[..F2_5]);
                fade_from(&carried[F2_5..], &mut pcm[F2_5..]);
            } else {
                fade_from(&carried[..F2_5], pcm);
            }
        }
        self.last = Some(mode);
        self.covered = covers && !leading;
        good
    }
}

/// The frames of a packet after its first byte, whose low two bits are `code`, into `frames`;
/// how many, at most `most` (`opus_packet_parse`).
fn split<'a>(code: u8, rest: &'a [u8], most: usize, frames: &mut [&'a [u8]; FRAMES_MAX]) -> Option<usize> {
    let mut rest = rest;
    let (count, sized) = match code {
        0 => (1, false),
        1 => (2, false),
        2 => (2, true),
        _ => {
            let (&byte, after) = rest.split_first()?;
            rest = after;
            if byte & 0x40 != 0 {
                // Padding, its length in bytes of which 255 says 254 and more to come.
                let mut padding = 0usize;
                loop {
                    let (&more, after) = rest.split_first()?;
                    rest = after;
                    padding += usize::from(more).min(254);
                    if more != 255 {
                        break;
                    }
                }
                rest = &rest[..rest.len().checked_sub(padding)?];
            }
            (usize::from(byte & 0x3F), byte & 0x80 != 0)
        }
    };
    if count == 0 || count > most.min(FRAMES_MAX) {
        return None;
    }
    let mut sizes = [0usize; FRAMES_MAX];
    if sized {
        let mut total = 0;
        for size in &mut sizes[..count - 1] {
            let (&low, after) = rest.split_first()?;
            rest = after;
            *size = usize::from(low);
            if low >= 252 {
                let (&high, after) = rest.split_first()?;
                rest = after;
                *size += 4 * usize::from(high);
            }
            total += *size;
        }
        sizes[count - 1] = rest.len().checked_sub(total)?;
    } else {
        if !rest.len().is_multiple_of(count) {
            return None;
        }
        sizes[..count].fill(rest.len() / count);
    }
    if sizes[count - 1] > FRAME_BYTES_MAX {
        return None;
    }
    for (frame, &size) in frames.iter_mut().zip(&sizes[..count]) {
        (*frame, rest) = rest.split_at_checked(size)?;
    }
    Some(count)
}

/// The end `pcm` of a frame faded into `next` over 2.5 ms.
fn fade_into(pcm: &mut [f32], next: &[f32]) {
    fade(pcm, next, |pcm, next, w| w * next + (1.0 - w) * pcm);
}

/// The first 2.5 ms of `pcm` faded into from `last`.
fn fade_from(last: &[f32], pcm: &mut [f32]) {
    fade(pcm, last, |pcm, last, w| w * pcm + (1.0 - w) * last);
}

fn fade(pcm: &mut [f32], other: &[f32], mixed: impl Fn(f32, f32, f32) -> f32) {
    for (i, (p, &o)) in pcm.iter_mut().zip(other).take(F2_5).enumerate() {
        let w = celt::window(i);
        *p = mixed(*p, o, w * w);
    }
}

/// A sample in 16 bits.
fn sample(x: f32) -> i16 {
    celt::lesser(celt::larger(x * 32768.0, -32768.0), 32767.0).round_ties_even() as i16
}

/// Peaks past full scale bent back smoothly, whole half-waves at once; `last` is the curve
/// carried over between packets (`opus_pcm_soft_clip`).
fn soft_clip(x: &mut [f32], last: &mut f32) {
    let n = x.len();
    for x in x.iter_mut() {
        *x = x.clamp(-2.0, 2.0);
    }
    let mut curve = *last;
    // The curve of a half-wave cut by the packet's end goes on until the signal crosses 0.
    for x in x.iter_mut() {
        if *x * curve >= 0.0 {
            break;
        }
        *x += curve * *x * *x;
    }
    let first = x[0];
    let mut at = 0;
    loop {
        let Some(over) = (at..n).find(|&i| x[i] > 1.0 || x[i] < -1.0) else {
            curve = 0.0;
            break;
        };
        let (mut start, mut end, mut peak) = (over, over, over);
        let mut most = x[over].abs();
        while start > 0 && x[over] * x[start - 1] >= 0.0 {
            start -= 1;
        }
        while end < n && x[over] * x[end] >= 0.0 {
            if x[end].abs() > most {
                (most, peak) = (x[end].abs(), end);
            }
            end += 1;
        }
        let from_start = start == 0 && x[over] * x[0] >= 0.0;
        curve = (most - 1.0) / (most * most);
        curve += curve * 2.4e-7;
        if x[over] > 0.0 {
            curve = -curve;
        }
        for x in &mut x[start..end] {
            *x += curve * *x * *x;
        }
        if from_start && peak >= 2 {
            // Ramped in, so that the packet starts where the last one ended.
            let mut offset = first - x[0];
            let step = offset / peak as f32;
            for x in &mut x[at..peak] {
                offset -= step;
                *x = (*x + offset).clamp(-1.0, 1.0);
            }
        }
        at = end;
        if at == n {
            break;
        }
    }
    *last = curve;
}

#[cfg(test)]
mod tests {
    use super::Decoder;

    #[test]
    fn every_stream_gives_the_originals_samples() {
        let original = [
            (810, 0x59C9_9225_50C5_1542),
            (150, 0x3B59_594D_C1B6_6E82),
            (120, 0x306A_67D6_650A_A508),
            (420, 0xB715_A791_9D40_2E60),
            (1050, 0x657A_ABF8_C522_90A5),
            (3720, 0xF8A2_3389_4258_D20A),
            (540, 0xD39C_38B4_9729_831B),
            (60, 0xA428_3E61_3202_A975),
            (870, 0x9985_0262_B26F_5F99),
            (150, 0x23C6_C31E_299D_2322),
            (480, 0x8C20_CA40_5418_1E49),
            (1920, 0x416C_30ED_44B4_A809),
            (1080, 0x03D3_7D56_9B72_78C2),
            (180, 0xA00D_D62C_40BC_8520),
            (480, 0x34B0_EA3B_3790_AF5A),
            (780, 0x9CAB_F9E5_F5BD_D08F),
            (8640, 0x5D07_A75F_C1B7_A751),
            (3360, 0x2CEA_09EC_9F1A_76BC),
        ];
        crate::recorded::compare(include_bytes!("../../tests/data/opus.bin"), &original, |d: &mut Decoder, packet, out| {
            if packet.is_empty() {
                d.conceal(out);
            } else {
                let _ = d.decode(packet, out);
            }
        });
    }
}
