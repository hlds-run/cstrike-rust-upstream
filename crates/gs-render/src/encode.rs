//! A frame's commands given to the driver on several threads. A pass recorded is but a list of its
//! draws: the driver takes them as the encoder is finished, longer than all the recording. So a
//! frame drawn by plugins is cut into stretches, each finished on another thread while the next
//! is recorded, and submitted together, in their order. What the GPU is done with is let go
//! there too, not as the next frame is submitted.

use std::ops::{Deref, DerefMut};
use std::sync::mpsc::{Receiver, SendError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};

/// The threads finishing stretches beside the one recording.
const THREADS: usize = 2;

type Stretch<T> = (usize, T);

enum Job {
    Finish(Stretch<wgpu::CommandEncoder>),
    /// Let go what the frames the GPU has drawn took.
    Tidy(wgpu::Device),
}

pub(crate) struct Finishers {
    /// How many there are, and what whichever of them is free takes next.
    threads: usize,
    jobs: Sender<Job>,
    finished: Receiver<Stretch<wgpu::CommandBuffer>>,
}

impl Finishers {
    pub(crate) fn new() -> Finishers {
        let (jobs, take) = channel();
        let (done, finished) = channel();
        let take = Arc::new(Mutex::new(take));
        let start = |_: &usize| {
            let (take, done) = (Arc::clone(&take), done.clone());
            let work = move || {
                loop {
                    let next = take.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    match next {
                        Ok(Job::Finish((n, encoder))) => {
                            if done.send((n, encoder.finish())).is_err() {
                                return;
                            }
                        }
                        // (A lost device is told of by whatever is asked of it next.)
                        Ok(Job::Tidy(device)) => _ = device.poll(wgpu::PollType::Poll),
                        Err(_) => return,
                    }
                }
            };
            std::thread::Builder::new().name("encode".into()).spawn(work).map_err(|e| log::warn!("no thread to encode frames: {e}")).is_ok()
        };
        Finishers { threads: (0..THREADS).filter(start).count(), jobs, finished }
    }
}

/// A frame being recorded: the stretch at hand.
pub(crate) struct FrameEncoder {
    device: wgpu::Device,
    finishers: Finishers,
    encoder: wgpu::CommandEncoder,
    /// How many stretches went before it.
    cut: usize,
}

fn encoder(device: &wgpu::Device) -> wgpu::CommandEncoder {
    device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") })
}

impl FrameEncoder {
    pub(crate) fn new(device: &wgpu::Device, finishers: Finishers) -> FrameEncoder {
        FrameEncoder { device: device.clone(), finishers, encoder: encoder(device), cut: 0 }
    }

    /// What was recorded so far, no pass of it open, is a stretch: another begins.
    pub(crate) fn cut(&mut self) {
        if self.finishers.threads == 0 {
            return;
        }
        let whole = std::mem::replace(&mut self.encoder, encoder(&self.device));
        match self.finishers.jobs.send(Job::Finish((self.cut, whole))) {
            Err(SendError(Job::Finish((_, whole)))) => self.encoder = whole,
            _ => self.cut += 1,
        }
    }

    /// The frame submitted whole; its threads back, for the next.
    pub(crate) fn submit(self, queue: &wgpu::Queue) -> Finishers {
        let last = self.encoder.finish();
        let mut stretches: Vec<Stretch<wgpu::CommandBuffer>> = self.finishers.finished.iter().take(self.cut).collect();
        stretches.sort_by_key(|(n, _)| *n);
        queue.submit(stretches.into_iter().map(|(_, buffer)| buffer).chain([last]));
        if self.cut > 0 {
            let _ = self.finishers.jobs.send(Job::Tidy(self.device));
        }
        self.finishers
    }
}

impl Deref for FrameEncoder {
    type Target = wgpu::CommandEncoder;

    fn deref(&self) -> &wgpu::CommandEncoder {
        &self.encoder
    }
}

impl DerefMut for FrameEncoder {
    fn deref_mut(&mut self) -> &mut wgpu::CommandEncoder {
        &mut self.encoder
    }
}
