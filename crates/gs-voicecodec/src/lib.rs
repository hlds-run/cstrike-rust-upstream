//! Voice in Steam's wire format. hl.exe always runs under Steam, whose `ISteamUser` records,
//! encodes and decodes voice (`gs-steam`); this client also runs without one, and then speaks
//! the format itself, so servers and other players see no difference (docs/deviations.md):
//! Steam's packet ([`packet`]) carrying Opus frames like Steam's (24 kHz, 20 ms, sequence
//! numbers for loss concealment), sent from the default input device.
//!
//! What other players say is decoded here in either case ([`HeardHere`]): Opus from Steam
//! clients and the SILK that ReVoice transcodes old Speex clients' voice into, per talker, the
//! way ReVoice decodes them. A server passes on any bytes as a voice, so what reads them is
//! this crate's own, in safe Rust ([`opus`], [`silk`]).

mod capture;
mod opus;
mod packet;
#[cfg(test)]
mod recorded;
pub mod resample;
mod silk;

use std::collections::HashMap;

use gs_sound::voice::{Microphone, VoiceCodec};

use crate::capture::Capture;
use crate::opus::FRAME;
use crate::packet::Payload;
use crate::resample::{Resampler, to_i16};

/// Steam's Opus voice rate (Xash3D's `GS_DEFAULT_SAMPLE_RATE`).
const ENCODE_RATE: u16 = 24000;
/// The bytes of a 20 ms frame, 48 kbit/s: what [`opus::Encoder`] needs to be as like the voice
/// as the original's at Steam's 32 [measured: PESQ 4.45 both, 4.1 at 32].
const FRAME_BYTES: usize = 120;
/// The SteamID ReVoice writes into the packets it builds (there is no Steam account here).
const STEAM_ID: u64 = 0x0110_0001_0000_0011;
/// ReVoice's `MAX_OPUS_DATA_LEN`: it drops longer packets (and within it never rate-limits).
const MAX_PACKET: usize = 960;
/// A frame in the payload: its length and sequence number, 2 bytes each, before it.
const FRAME_ROOM: usize = 4 + FRAME_BYTES;
/// The engine's voice rate (`g_VoiceSampleFormat`).
const VOICE_RATE: u32 = 11025;
/// Received voice decodes at 12 kHz (the codecs filter it) and is resampled to 11025 Hz.
const DECODE_RATE: u32 = 12000;
/// 20 ms at the decode rate.
const DECODE_FRAME: usize = 240;
/// The most samples one packet decodes to (Xash3D's `GS_MAX_DECOMPRESSED_SAMPLES`).
const MAX_DECODED: usize = 32768;
/// ReVoice's `MAX_PACKET_LOSS`: lost frames concealed at most.
const MAX_LOSS: u16 = 10;
/// The `0xFFFF` frame length that ends a stream.
const END: u16 = 0xFFFF;

/// One talker's decoders (Steam's `DecompressVoice` keeps them per sender too).
struct Talker {
    opus: opus::Decoder,
    silk: silk::Decoder,
    /// `m_nDecodeSeq`: the Opus sequence number expected next.
    seq: u16,
    /// The last `PLT_SamplingRate` (silence counts are in its samples).
    rate: u16,
    to_voice: Resampler,
    /// Decoded samples at the decode rate.
    pcm: Vec<i16>,
}

impl Talker {
    fn new() -> Self {
        Self {
            opus: opus::Decoder::default(),
            silk: silk::Decoder::default(),
            seq: 0,
            rate: ENCODE_RATE,
            to_voice: Resampler::new(DECODE_RATE, VOICE_RATE),
            pcm: Vec::new(),
        }
    }

    /// Whether the packet may still decode to `n` more samples.
    fn room(&self, n: usize) -> bool {
        self.pcm.len() + n <= MAX_DECODED
    }

    /// `n` samples of silence, as many as there is room for.
    fn silence(&mut self, n: usize) {
        self.pcm.resize((self.pcm.len() + n).min(MAX_DECODED), 0);
    }

    /// `VoiceEncoder_Opus::Decompress` with loss concealment: `[len][seq][frame]` until the
    /// `0xFFFF` end; a gap in the sequence concealed (at most 10 frames), a step back resets.
    fn opus_plc(&mut self, mut data: &[u8]) {
        while let Some((len, rest)) = data.split_first_chunk::<2>() {
            let len = u16::from_le_bytes(*len);
            if len == END {
                self.opus = opus::Decoder::default();
                self.seq = 0;
                return;
            }
            let Some((seq, rest)) = rest.split_first_chunk::<2>() else { return };
            let seq = u16::from_le_bytes(*seq);
            if seq < self.seq {
                self.opus = opus::Decoder::default();
            } else {
                for _ in 0..(seq - self.seq).min(MAX_LOSS) {
                    if !self.room(DECODE_FRAME) {
                        return;
                    }
                    self.opus.conceal(&mut self.pcm);
                }
            }
            self.seq = seq.wrapping_add(1);
            let Some((frame, rest)) = rest.split_at_checked(usize::from(len)) else { return };
            data = rest;
            if frame.is_empty() {
                // A DTX frame.
                self.silence(DECODE_FRAME);
            } else if !self.room(opus::PACKET_MAX) {
                return;
            } else {
                // (A broken one gives nothing.)
                let _ = self.opus.decode(frame, &mut self.pcm);
            }
        }
    }

    /// `VoiceEncoder_Silk::Decompress`: `[len][payload]` until the `0xFFFF` end, a zero length
    /// being 20 ms of silence.
    fn silk(&mut self, mut data: &[u8]) {
        while let Some((len, rest)) = data.split_first_chunk::<2>() {
            let len = u16::from_le_bytes(*len);
            if len == END {
                self.silk = silk::Decoder::default();
                return;
            }
            let Some((payload, rest)) = rest.split_at_checked(usize::from(len)) else { return };
            data = rest;
            if payload.is_empty() {
                self.silence(DECODE_FRAME);
            } else if !self.room(silk::PAYLOAD_MAX) {
                return;
            } else {
                self.silk.decode(payload, &mut self.pcm);
            }
        }
    }

    /// One packet's payloads decoded and resampled into `out` as 16-bit mono at 11025 Hz: the
    /// bytes written.
    fn decode(&mut self, payloads: &[Payload<'_>], out: &mut [u8]) -> usize {
        self.pcm.clear();
        for p in payloads {
            match *p {
                Payload::SampleRate(rate) => self.rate = rate,
                Payload::Silence(n) => {
                    self.silence(usize::from(n) * DECODE_RATE as usize / usize::from(self.rate.max(1)));
                }
                Payload::OpusPlc(data) => self.opus_plc(data),
                Payload::Silk(data) => self.silk(data),
            }
        }
        let mut written = 0;
        let pcm = &self.pcm;
        self.to_voice.process(pcm.iter().map(|&s| f32::from(s)), |y| {
            if let Some(dst) = out.get_mut(written..written + 2) {
                dst.copy_from_slice(&to_i16(y).to_le_bytes());
                written += 2;
            }
        });
        written
    }
}

/// Everyone heard, by the entity they talk as.
#[derive(Default)]
struct Talkers(HashMap<i32, Talker>);

impl Talkers {
    fn decompress(&mut self, sender: i32, data: &[u8], out: &mut [u8]) -> Option<usize> {
        let payloads = packet::parse(data)?;
        Some(self.0.entry(sender).or_insert_with(Talker::new).decode(&payloads, out))
    }
}

/// Another microphone (Steam's), and what other players say decoded here (requested change,
/// "Security": Steam's library is not given what servers pass on).
pub struct HeardHere<M> {
    microphone: M,
    talkers: Talkers,
}

impl<M: Microphone> HeardHere<M> {
    pub fn new(microphone: M) -> Self {
        Self { microphone, talkers: Talkers::default() }
    }
}

impl<M: Microphone> Microphone for HeardHere<M> {
    fn start_recording(&mut self) {
        self.microphone.start_recording();
    }

    fn stop_recording(&mut self) {
        self.microphone.stop_recording();
    }

    fn get_voice(&mut self, out: &mut [u8], uncompressed: Option<&mut [u8]>) -> (usize, usize) {
        self.microphone.get_voice(out, uncompressed)
    }
}

impl<M: Microphone> VoiceCodec for HeardHere<M> {
    fn decompress(&mut self, sender: i32, data: &[u8], out: &mut [u8]) -> Option<usize> {
        self.talkers.decompress(sender, data, out)
    }
}

/// The voice codec without Steam.
pub struct SteamFormatVoice {
    encoder: opus::Encoder,
    /// `OPUS_PLC` sequence number of the next frame.
    seq: u16,
    /// The microphone while recording, and its samples: as taken, at 24 kHz not yet encoded,
    /// and the converters to 24 kHz and to the 11025 Hz `voice_recordtofile` copy.
    capture: Option<Capture>,
    raw: Vec<f32>,
    pending: Vec<i16>,
    to_encode: Resampler,
    to_record: Resampler,
    talkers: Talkers,
}

impl Default for SteamFormatVoice {
    fn default() -> Self {
        Self {
            encoder: opus::Encoder::default(),
            seq: 0,
            capture: None,
            raw: Vec::new(),
            pending: Vec::new(),
            to_encode: Resampler::new(u32::from(ENCODE_RATE), u32::from(ENCODE_RATE)),
            to_record: Resampler::new(u32::from(ENCODE_RATE), VOICE_RATE),
            talkers: Talkers::default(),
        }
    }
}

impl SteamFormatVoice {
    /// 24 kHz samples queued for encoding (what the microphone delivers, resampled).
    fn queue(&mut self, samples: impl IntoIterator<Item = f32>, uncompressed: Option<&mut [u8]>) -> usize {
        let start = self.pending.len();
        let pending = &mut self.pending;
        self.to_encode.process(samples, |y| pending.push(to_i16(y)));
        // At most a second waits; a stalled caller loses the oldest.
        let excess = self.pending.len().saturating_sub(usize::from(ENCODE_RATE));
        self.pending.drain(..excess);
        let Some(u) = uncompressed else { return 0 };
        let mut written = 0;
        let fresh = self.pending[start.saturating_sub(excess)..].iter().map(|&s| f32::from(s));
        self.to_record.process(fresh, |y| {
            if let Some(dst) = u.get_mut(written..written + 2) {
                dst.copy_from_slice(&to_i16(y).to_le_bytes());
                written += 2;
            }
        });
        written
    }

    /// The whole 20 ms frames of `pending` that fit, encoded into a packet in `out`: its length
    /// (0 without a frame). Digital silence is skipped, like Xash3D's encoder.
    fn encode(&mut self, out: &mut [u8]) -> usize {
        let cap = out.len().min(MAX_PACKET);
        if cap < packet::OVERHEAD + FRAME_ROOM {
            return 0;
        }
        let payload = &mut out[packet::PAYLOAD_AT..cap - 4];
        let (mut len, mut used) = (0, 0);
        while let Some(frame) = self.pending[used..].first_chunk::<FRAME>()
            && let Some(room) = payload.get_mut(len..len + FRAME_ROOM)
        {
            used += FRAME;
            if frame.iter().all(|&s| s == 0) {
                continue;
            }
            let (head, body) = room.split_at_mut(4);
            head[..2].copy_from_slice(&(FRAME_BYTES as u16).to_le_bytes());
            head[2..].copy_from_slice(&self.seq.to_le_bytes());
            self.encoder.encode(frame, body);
            self.seq = self.seq.wrapping_add(1);
            len += FRAME_ROOM;
        }
        self.pending.drain(..used);
        if len == 0 {
            return 0;
        }
        packet::finish(out, STEAM_ID, ENCODE_RATE, len as u16)
    }

    /// The encoder restarted at sequence 0 (which resets the receivers' decoders), nothing queued.
    fn restart(&mut self) {
        self.encoder = opus::Encoder::default();
        self.seq = 0;
        self.pending.clear();
        self.raw.clear();
    }

    /// 24 kHz samples queued for encoding as the microphone's are (a plugin's speech, with no
    /// microphone open): [`Microphone::get_voice`] sends them, a second of them at most waiting.
    pub fn speak(&mut self, pcm: &[i16]) {
        self.pending.extend_from_slice(pcm);
    }
}

impl Microphone for SteamFormatVoice {
    /// The encoder restarted and the microphone opened.
    fn start_recording(&mut self) {
        self.restart();
        self.capture = match Capture::open() {
            Ok(c) => {
                self.to_encode = Resampler::new(c.rate, u32::from(ENCODE_RATE));
                Some(c)
            }
            Err(e) => {
                log::warn!("voice capture: {e}");
                None
            }
        };
    }

    fn stop_recording(&mut self) {
        self.capture = None;
    }

    fn get_voice(&mut self, out: &mut [u8], uncompressed: Option<&mut [u8]>) -> (usize, usize) {
        let mut raw = std::mem::take(&mut self.raw);
        if let Some(c) = &self.capture {
            c.take(&mut raw);
        }
        let recorded = self.queue(raw.drain(..), uncompressed);
        self.raw = raw;
        (self.encode(out), recorded)
    }
}

impl VoiceCodec for SteamFormatVoice {
    fn decompress(&mut self, sender: i32, data: &[u8], out: &mut [u8]) -> Option<usize> {
        self.talkers.decompress(sender, data, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::tests::revoice_packet;

    /// `seconds` of a 300 Hz tone at `rate`.
    fn tone(rate: u32, seconds: f32) -> Vec<f32> {
        let n = (rate as f32 * seconds) as usize;
        (0..n).map(|i| (i as f32 * 300.0 * std::f32::consts::TAU / rate as f32).sin() * 8000.0).collect()
    }

    fn samples(bytes: &[u8]) -> Vec<i16> {
        bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
    }

    fn rms(s: &[i16]) -> f32 {
        (s.iter().map(|&v| f32::from(v).powi(2)).sum::<f32>() / s.len().max(1) as f32).sqrt()
    }

    #[test]
    fn spoken_frames_round_trip_through_steam_packets_at_11025_hz() {
        let mut tx = SteamFormatVoice::default();
        let mut rx = SteamFormatVoice::default();
        let (mut decoded, mut packets) = (Vec::new(), 0);
        // 1 s of tone fed in 10 ms client frames: a one-frame packet every other call.
        for chunk in tone(24000, 1.0).chunks(240) {
            tx.queue(chunk.iter().copied(), None);
            let mut pkt = [0u8; 2048];
            let n = tx.encode(&mut pkt);
            if n == 0 {
                continue;
            }
            packets += 1;
            let mut pcm = [0u8; 8192];
            let w = rx.decompress(3, &pkt[..n], &mut pcm).unwrap();
            decoded.extend(samples(&pcm[..w]));
        }
        // Each 20 ms frame is 220.5 samples at 11025 Hz.
        assert!(packets >= 49);
        assert!((decoded.len() as f32 - packets as f32 * 220.5).abs() <= 2.0, "{packets} {}", decoded.len());
        // Past the codec's start-up, the tone comes back near its 5657 rms.
        let level = rms(&decoded[2000..]);
        assert!((4000.0..7000.0).contains(&level), "{level}");
    }

    #[test]
    fn a_backlog_is_sent_in_packets_revoice_accepts() {
        let mut tx = SteamFormatVoice::default();
        tx.queue(tone(24000, 0.5), None);
        let mut sizes = Vec::new();
        loop {
            let mut pkt = [0u8; 4096];
            match tx.encode(&mut pkt) {
                0 => break,
                n => sizes.push(n),
            }
        }
        assert!(sizes.len() > 1 && sizes.iter().all(|&n| n <= MAX_PACKET), "{sizes:?}");
        assert!(tx.pending.len() < FRAME);
    }

    #[test]
    fn lost_frames_are_concealed_and_a_restart_resets() {
        let mut tx = SteamFormatVoice::default();
        let mut rx = SteamFormatVoice::default();
        let mut packets = Vec::new();
        for chunk in tone(24000, 0.2).chunks(FRAME) {
            tx.queue(chunk.iter().copied(), None);
            let mut pkt = [0u8; 2048];
            let n = tx.encode(&mut pkt);
            packets.push(pkt[..n].to_vec());
        }
        let mut pcm = [0u8; 8192];
        let one = rx.decompress(1, &packets[0], &mut pcm).unwrap();
        // Frames 1..=3 lost: the next packet brings them back as concealment plus its own.
        let four = rx.decompress(1, &packets[4], &mut pcm).unwrap();
        assert!((four as f32 / one as f32 - 4.0).abs() < 0.05, "{one} {four}");
        // A talker starting over at sequence 0 is decoded afresh, nothing concealed.
        tx.restart();
        tx.queue(tone(24000, 0.02), None);
        let mut pkt = [0u8; 2048];
        let n = tx.encode(&mut pkt);
        let again = rx.decompress(1, &pkt[..n], &mut pcm).unwrap();
        assert!(again.abs_diff(one) <= 2, "{one} {again}");
    }

    #[test]
    fn revoice_silk_from_speex_clients_decodes() {
        // 0.4 s of the tone at 8 kHz as `VoiceEncoder_Silk` packs it (Skype's encoder at
        // 25 kbit/s): [len][payload] for every 20 ms, then the 0xFFFF end.
        let pkt = revoice_packet(16000, packet::SILK, include_bytes!("../tests/data/revoice.bin"));
        let mut rx = SteamFormatVoice::default();
        let mut out = [0u8; 16384];
        let w = rx.decompress(2, &pkt, &mut out).unwrap();
        let decoded = samples(&out[..w]);
        // At 11025 Hz.
        assert!((4405..=4415).contains(&decoded.len()), "{}", decoded.len());
        let level = rms(&decoded[1000..]);
        assert!((3000.0..8000.0).contains(&level), "{level}");
    }
}
