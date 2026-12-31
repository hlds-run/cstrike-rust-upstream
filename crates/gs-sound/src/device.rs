//! The output device (the `SNDDMA_*` side): a cpal stream fed from a queue of 22050 Hz stereo
//! 16-bit frames, linearly resampled to the device rate. The callback counts the 22050 Hz
//! frames it consumed; that count is `soundtime` for [`crate::SoundSystem::update`]. The music
//! driver ([`crate::music`]) is pulled here too, frame for frame, as an independent stream: it
//! keeps playing when the engine queue runs dry, and the two are summed and clipped only at the
//! end, like the OS mixing two device streams. Streams of an extension's own ([`Stream`], not
//! in the original) are pulled at the device rate and summed the same way.
//!
//! A device lost while it plays (a headset unplugged, a format changed in the system's settings)
//! gives way to the default one of then, looked for on a thread of its own ([`keep`]). In the
//! meantime everything plays on in the same time, nowhere ([`play_nowhere`]): the engine's clock
//! runs, and a sound due while there is no device is over, not late.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::mixer::OUTPUT_RATE;
use crate::music::{MusicHandle, MusicOutput};

/// How a lost device is told and looked for: tried once in `retry` at the most, and lost without a
/// word once it asks for nothing for `stall` (longer than a wireless one takes to start).
struct Pace {
    retry: Duration,
    stall: Duration,
}

const PACE: Pace = Pace { retry: Duration::from_secs(1), stall: Duration::from_secs(5) };

/// What plays nowhere does so in steps of 20 ms, whole frames at the usual rates; later than this
/// (the system slept: a stall is told sooner), it goes on from now.
const STEPS: u32 = 50;
const STEP: Duration = Duration::from_millis(20);
const LATE: Duration = Duration::from_secs(15);

/// A stream of an extension's own sounds (not in the original): stereo frames at the device's
/// rate ([`Device::rate`]), pulled by the device's callback and summed with the engine's and
/// the music before the clip.
pub trait Stream: Send {
    /// Writes the next `out.len()` frames over `out`.
    fn fill(&mut self, out: &mut [[f32; 2]]);
}

#[derive(Default)]
struct Shared {
    queue: Mutex<VecDeque<[i16; 2]>>,
    /// 22050 Hz frames consumed.
    consumed: AtomicU64,
    /// The callbacks so far.
    pulls: AtomicU64,
    music: MusicHandle,
    streams: Mutex<Vec<(StreamId, Box<dyn Stream>)>>,
    /// The streams there have been.
    stream_count: AtomicU64,
}

/// A stream added to the device ([`Device::add_stream`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamId(u64);

impl Shared {
    /// A step of everything played nowhere: `scratch.len()` frames of the streams, as much time of
    /// the music and of the engine's sounds, whose clock goes on by it whatever of them is queued.
    fn skip(&self, scratch: &mut [[f32; 2]]) {
        if let Ok(mut streams) = self.streams.lock() {
            for (_, s) in streams.iter_mut() {
                s.fill(scratch);
            }
        }
        let frames = OUTPUT_RATE / STEPS;
        if let Ok(mut q) = self.queue.lock() {
            let queued = q.len().min(frames as usize);
            q.drain(..queued);
        }
        let mut music = self.music.lock().unwrap_or_else(PoisonError::into_inner);
        for _ in 0..frames {
            music.next_frame();
        }
        self.consumed.fetch_add(u64::from(frames), Ordering::Relaxed);
    }
}

/// Linear resampling state of the callback.
struct Resampler {
    shared: Arc<Shared>,
    /// 22050 / device rate.
    step: f64,
    frac: f64,
    /// The music frames around the current position.
    music: [[i16; 2]; 2],
    /// The extension streams' frames of this callback, summed, and one stream's.
    extra: Vec<[f32; 2]>,
    scratch: Vec<[f32; 2]>,
}

impl Resampler {
    /// The next output frame as -1..1 floats, `extra` (the extension streams') added.
    fn next(&mut self, q: &mut VecDeque<[i16; 2]>, music: &mut MusicOutput, extra: [f32; 2]) -> [f32; 2] {
        let t = self.frac as f32;
        let lerp = |a: [i16; 2], b: [i16; 2]| [0, 1].map(|c| f32::from(a[c]) + (f32::from(b[c]) - f32::from(a[c])) * t);
        let engine = match q.front() {
            Some(&a) => lerp(a, q.get(1).copied().unwrap_or(a)),
            None => [0.0; 2],
        };
        let m = lerp(self.music[0], self.music[1]);
        let out = [0, 1].map(|c| ((engine[c] + m[c]) / 32768.0 + extra[c]).clamp(-1.0, 1.0));
        self.frac += self.step;
        while self.frac >= 1.0 {
            self.frac -= 1.0;
            self.music = [self.music[1], music.next_frame()];
            if q.pop_front().is_some() {
                self.shared.consumed.fetch_add(1, Ordering::Relaxed);
            }
        }
        out
    }

    fn fill<T: Copy>(&mut self, data: &mut [T], channels: usize, convert: impl Fn(f32) -> T) {
        let shared = self.shared.clone();
        shared.pulls.fetch_add(1, Ordering::Relaxed);
        let frames = data.len() / channels.max(1);
        self.extra.clear();
        self.extra.resize(frames, [0.0; 2]);
        if let Ok(mut streams) = shared.streams.lock() {
            self.scratch.resize(frames, [0.0; 2]);
            for (_, s) in streams.iter_mut() {
                s.fill(&mut self.scratch[..frames]);
                for (sum, f) in self.extra.iter_mut().zip(&self.scratch) {
                    *sum = [sum[0] + f[0], sum[1] + f[1]];
                }
            }
        }
        let Ok(mut q) = shared.queue.lock() else { return };
        let mut music = shared.music.lock().unwrap_or_else(PoisonError::into_inner);
        for (i, frame) in data.chunks_mut(channels.max(1)).enumerate() {
            let s = self.next(&mut q, &mut music, self.extra.get(i).copied().unwrap_or_default());
            for (c, out) in frame.iter_mut().enumerate() {
                *out = convert(speaker(s, channels, c));
            }
        }
    }
}

/// What speaker `c` of a device with `channels` plays of stereo frame `s`: front left and
/// right the frame's sides, a mono device their mix, the other speakers (centre, LFE,
/// surrounds) nothing, as for any stereo source. A virtual surround headset spatializes every
/// speaker it is given: one side copied onto the others is heard again from each of them.
fn speaker(s: [f32; 2], channels: usize, c: usize) -> f32 {
    match (channels, c) {
        (1, _) => (s[0] + s[1]) * 0.5,
        (_, 0 | 1) => s[c],
        _ => 0.0,
    }
}

/// What the thread that keeps the device open hears.
enum Event {
    /// The stream ended: its device is gone, or has another format.
    Lost,
    /// The [`Device`] is dropped.
    Close,
}

/// A stream of `shared` on the default output device, not started yet, and its rate: `rate`, or
/// without one the device's own. The streams, their filters and the HRTF are made for the rate of
/// the first device; the system converts it to a later one's (WASAPI's shared mode does).
fn open_stream(shared: &Arc<Shared>, events: &Sender<Event>, rate: Option<u32>) -> Result<(cpal::Stream, u32), String> {
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or("no audio output device")?;
    let config = device.default_output_config().map_err(|e| e.to_string())?;
    let channels = usize::from(config.channels());
    let rate = rate.unwrap_or(config.sample_rate());
    let mut rs = Resampler { shared: shared.clone(), step: f64::from(OUTPUT_RATE) / f64::from(rate), frac: 0.0, music: [[0; 2]; 2], extra: Vec::new(), scratch: Vec::new() };
    let events = events.clone();
    let err = move |e: cpal::StreamError| {
        log::warn!("audio stream: {e}");
        // (An underrun is over as it is told. Nobody listens any more once the game closes.)
        if !matches!(e, cpal::StreamError::BufferUnderrun) {
            let _ = events.send(Event::Lost);
        }
    };
    let stream_config = cpal::StreamConfig { sample_rate: rate, ..config.config() };
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => device.build_output_stream(&stream_config, move |d: &mut [f32], _| rs.fill(d, channels, |s| s), err, None),
        cpal::SampleFormat::I16 => device.build_output_stream(&stream_config, move |d: &mut [i16], _| rs.fill(d, channels, |s| (s * 32767.0) as i16), err, None),
        cpal::SampleFormat::U16 => {
            device.build_output_stream(&stream_config, move |d: &mut [u16], _| rs.fill(d, channels, |s| ((s * 32767.0) as i32 + 32768) as u16), err, None)
        }
        other => return Err(format!("unsupported sample format {other}")),
    }
    .map_err(|e| e.to_string())?;
    log::info!("audio: {rate} Hz, {channels} channels");
    Ok((stream, rate))
}

/// Waits for as long as the stream plays: since when it does not, or `None` once the [`Device`]
/// closes.
fn lost(events: &Receiver<Event>, shared: &Shared, stall: Duration) -> Option<Instant> {
    let mut pulls = shared.pulls.load(Ordering::Relaxed);
    loop {
        match events.recv_timeout(stall) {
            Ok(Event::Lost) => return Some(Instant::now()),
            Ok(Event::Close) | Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => {
                let before = std::mem::replace(&mut pulls, shared.pulls.load(Ordering::Relaxed));
                if before == pulls {
                    log::warn!("audio stream: it asks for nothing");
                    // It may have stopped right after the look before.
                    let now = Instant::now();
                    return Some(now.checked_sub(stall * 2).unwrap_or(now));
                }
            }
        }
    }
}

/// Waits until `at`; whether the [`Device`] closed by then. (What a stream already given up says
/// is nothing new.)
fn closed(events: &Receiver<Event>, at: Instant) -> bool {
    loop {
        match events.recv_timeout(at.saturating_duration_since(Instant::now())) {
            Ok(Event::Lost) => {}
            Ok(Event::Close) | Err(RecvTimeoutError::Disconnected) => return true,
            Err(RecvTimeoutError::Timeout) => return false,
        }
    }
}

/// Everything of `shared` played nowhere from `since` on, in the time a device at `rate` takes,
/// until the sender of `found` is gone.
fn play_nowhere(shared: &Shared, rate: u32, since: Instant, found: &Receiver<()>) {
    let mut scratch = vec![[0.0; 2]; (rate / STEPS) as usize];
    let mut due = since + STEP;
    loop {
        let wait = due.saturating_duration_since(Instant::now());
        let over = !matches!(found.recv_timeout(wait), Err(RecvTimeoutError::Timeout));
        let now = Instant::now();
        if now.saturating_duration_since(due) > LATE {
            due = now;
        }
        while due <= now {
            shared.skip(&mut scratch);
            due += STEP;
        }
        if over {
            return;
        }
    }
}

/// Keeps `shared` playing until the [`Device`] closes: once `stream` is lost, `open` is asked for
/// another, at once and then once in `pace.retry`, and `play` starts it. For a thread of its own:
/// opening a device takes up to tenths of a second, a broken one's end as long as its driver likes.
fn keep<S>(mut stream: S, events: &Receiver<Event>, shared: &Shared, rate: u32, pace: &Pace, mut open: impl FnMut() -> Result<S, String>, play: impl Fn(&S)) {
    let mut tried: Option<Instant> = None;
    while let Some(since) = lost(events, shared, pace.stall) {
        let next = std::thread::scope(|scope| {
            // (Dropped on the way out, which ends what plays nowhere before the next stream starts.)
            let (_looking, found) = channel::<()>();
            let nowhere = std::thread::Builder::new().name("audio nowhere".to_owned()).spawn_scoped(scope, move || play_nowhere(shared, rate, since, &found));
            if let Err(e) = nowhere {
                log::warn!("audio: what is due without a device will be late: {e}");
            }
            drop(stream);
            let mut said = String::new();
            loop {
                if closed(events, tried.map_or_else(Instant::now, |t| t + pace.retry)) {
                    return None;
                }
                let opened = open();
                tried = Some(Instant::now());
                match opened {
                    Ok(next) => return Some(next),
                    Err(e) if e != said => {
                        log::warn!("no sound for now: {e}");
                        said = e;
                    }
                    Err(_) => {}
                }
            }
        });
        let Some(next) = next else { return };
        play(&next);
        stream = next;
    }
}

/// The default output device, kept open: another one takes the place of one that is lost.
pub struct Device {
    /// The thread the stream lives on ([`keep`]), and what it is told by.
    keeper: Option<JoinHandle<()>>,
    events: Sender<Event>,
    shared: Arc<Shared>,
    rate: u32,
}

impl Drop for Device {
    /// The stream ends before what it plays goes.
    fn drop(&mut self) {
        // (A thread that ended has closed its stream.)
        let _ = self.events.send(Event::Close);
        if let Some(keeper) = self.keeper.take() {
            let _ = keeper.join();
        }
    }
}

impl Device {
    /// The default output device at its default rate.
    pub fn open() -> Result<Self, String> {
        let shared = Arc::new(Shared::default());
        let (events, told) = channel();
        let (stream, rate) = open_stream(&shared, &events, None)?;
        stream.play().map_err(|e| e.to_string())?;
        let (on, failures) = (shared.clone(), events.clone());
        let keeper = std::thread::Builder::new()
            .name("audio device".to_owned())
            .spawn(move || {
                let open = || open_stream(&on, &failures, Some(rate)).map(|(stream, _)| stream);
                let play = |stream: &cpal::Stream| {
                    if let Err(e) = stream.play() {
                        log::warn!("audio stream: {e}");
                    }
                };
                keep(stream, &told, &on, rate, &PACE, open, play);
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { keeper: Some(keeper), events, shared, rate })
    }

    /// `soundtime`: 22050 Hz frames played so far.
    pub fn consumed(&self) -> u64 {
        self.shared.consumed.load(Ordering::Relaxed)
    }

    /// `shm`'s ring as `soundinfo` prints it: the DirectSound buffer's size in 16-bit samples
    /// (64 KB) and a non-zero buffer id.
    pub fn dma_info(&self) -> (u32, u32) {
        (0x10000 / 2, Arc::as_ptr(&self.shared) as usize as u32)
    }

    /// The music driver this device plays.
    pub fn music(&self) -> MusicHandle {
        self.shared.music.clone()
    }

    /// The output rate, which [`Stream`]s play at: the first device's, whichever plays.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Adds a stream of an extension's own, pulled from now on.
    pub fn add_stream(&self, stream: Box<dyn Stream>) -> StreamId {
        let id = StreamId(self.shared.stream_count.fetch_add(1, Ordering::Relaxed));
        if let Ok(mut streams) = self.shared.streams.lock() {
            streams.push((id, stream));
        }
        id
    }

    /// The stream is pulled no more.
    pub fn remove_stream(&self, id: StreamId) {
        let gone = self.shared.streams.lock().ok().and_then(|mut streams| {
            let at = streams.iter().position(|(k, _)| *k == id)?;
            Some(streams.remove(at))
        });
        // (Dropped with the lock let go: its end is not the device's to wait for.)
        drop(gone);
    }

    /// Queues freshly painted frames.
    pub fn push(&self, frames: &[[i16; 2]]) {
        if let Ok(mut q) = self.shared.queue.lock() {
            q.extend(frames);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn stereo_plays_on_the_front_pair_alone() {
        let s = [0.5, -0.25];
        let surround: Vec<f32> = (0..8).map(|c| speaker(s, 8, c)).collect();
        assert_eq!(surround, [0.5, -0.25, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], "no side copied onto the centre, LFE or surrounds");
        assert_eq!([speaker(s, 2, 0), speaker(s, 2, 1)], [0.5, -0.25]);
        assert_eq!(speaker(s, 1, 0), 0.125, "mono: both sides");
    }

    /// An extension's stream that counts the frames asked of it.
    struct Counted(Arc<AtomicU64>);

    impl Stream for Counted {
        fn fill(&mut self, out: &mut [[f32; 2]]) {
            self.0.fetch_add(out.len() as u64, Ordering::Relaxed);
        }
    }

    fn counted() -> (Shared, Arc<AtomicU64>) {
        let (shared, asked) = (Shared::default(), Arc::new(AtomicU64::new(0)));
        shared.streams.lock().unwrap().push((StreamId(0), Box::new(Counted(asked.clone()))));
        (shared, asked)
    }

    #[test]
    fn a_second_played_nowhere_is_a_second_of_everything() {
        let (shared, asked) = counted();
        shared.queue.lock().unwrap().resize(2205, [1; 2]);
        for _ in 0..STEPS {
            shared.skip(&mut [[0.0; 2]; 960]);
        }
        assert_eq!(asked.load(Ordering::Relaxed), 48000);
        assert_eq!(shared.consumed.load(Ordering::Relaxed), u64::from(OUTPUT_RATE), "the engine's clock, with a tenth of it queued");
        assert!(shared.queue.lock().unwrap().is_empty());
    }

    /// Two tries without a device, then one that is lost at once, then another; the streams are
    /// asked for the time between as it passes.
    #[test]
    fn a_lost_device_is_looked_for_until_there_is_one() {
        let (shared, asked) = counted();
        let pace = Pace { retry: Duration::from_millis(50), stall: Duration::from_secs(60) };
        let (tell, events) = channel();
        tell.send(Event::Lost).unwrap();
        let (mut tries, plays) = (Vec::new(), Cell::new(0));
        let open = || {
            tries.push(Instant::now());
            if tries.len() < 3 { Err("none".to_owned()) } else { Ok(()) }
        };
        let play = |(): &()| {
            plays.set(plays.get() + 1);
            tell.send(if plays.get() == 1 { Event::Lost } else { Event::Close }).unwrap();
        };
        keep((), &events, &shared, 48000, &pace, open, play);
        assert_eq!((tries.len(), plays.get()), (4, 2));
        assert!(tries.windows(2).all(|t| t[1] - t[0] >= pace.retry), "no sooner after one that opened either");
        // A hundred milliseconds before the first, fifty before the second, in whole steps.
        assert!(asked.load(Ordering::Relaxed) >= 6 * 960, "{asked:?}");
    }

    /// A stream that stops asking without an error is lost too; what it missed is skipped.
    #[test]
    fn a_device_that_asks_for_nothing_is_lost() {
        let (shared, asked) = counted();
        let pace = Pace { retry: Duration::ZERO, stall: Duration::from_millis(30) };
        let (tell, events) = channel();
        keep((), &events, &shared, 48000, &pace, || Ok(()), |(): &()| tell.send(Event::Close).unwrap());
        assert!(asked.load(Ordering::Relaxed) >= 3 * 960, "{asked:?}");
    }
}
