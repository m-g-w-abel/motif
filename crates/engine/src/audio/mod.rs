//! Audio output. A decode thread runs decoders through the [`pipeline`] into a
//! lock-free ring buffer, and the device callback only copies from it, so a
//! slow disk or a busy CPU never blocks the audio device. Position comes from
//! the frames the callback has actually played. While a visualiser listens,
//! the callback also copies what it plays into a second ring buffer for
//! [`bands`]. Each track's ReplayGain factor is applied as it enters the
//! ring buffer, so it changes at the exact sample a gapless track starts.

pub mod bands;
pub mod decoder;
pub mod ogg;
pub mod pipeline;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use cpal::{
    FromSample, SampleFormat, SizedSample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use rtrb::{Consumer, Producer, RingBuffer};
use tokio::sync::mpsc::UnboundedSender;

use bands::Analyser;
use decoder::{Decoder, Plugin};
use pipeline::{Playhead, Stream, Timeline};

use crate::{Observed, Source, Watch};

/// Reported by the audio threads to the engine.
#[derive(Debug)]
pub enum AudioEvent {
    /// Queue item `item` could not be opened or decoded.
    Failed { item: u64, reason: String },
    /// The output device failed (e.g. unplugged).
    DeviceLost(String),
    /// Queue item `item` was opened and decodes `format` (#402).
    Decoded { item: u64, format: decoder::Format },
}

/// State shared with the device callback. Atomics only: the callback must
/// never wait on a lock.
struct Shared {
    playing: AtomicBool,
    /// Gain as `f32` bits.
    gain: AtomicU32,
    /// Frames of real audio the device has played.
    played: AtomicU64,
    /// Callbacks that ran out of audio while playing.
    underruns: AtomicU64,
    /// Underruns only count once audio has arrived after a flush; an empty
    /// buffer right after a load or seek is expected.
    armed: AtomicBool,
    /// The callback copies what it plays into the tap buffer.
    tap: AtomicBool,
    /// Flushed while paused: the paused device still holds audio from
    /// before, which it would play first on resuming.
    stale: AtomicBool,
    /// When the next audio in the buffer is to be heard ([`instant_bits`]),
    /// or 0: until then the callback plays silence, and past it it skips
    /// what is late (#333).
    start_at: AtomicU64,
    /// The last callback with audio's: when what it played is heard.
    stamp: Mutex<Option<Stamp>>,
}

/// When a callback's audio is heard, which turns a moment into the frame
/// heard then.
#[derive(Debug, Clone, Copy)]
struct Stamp {
    /// [`Shared::played`] before its audio.
    played: u64,
    /// Silent frames before its audio.
    lead: u64,
    /// Frames of audio it played.
    took: u64,
    /// When its first frame is heard: the call plus the output latency.
    at: Instant,
    latency: Duration,
}

/// The process's clock start, which [`Shared::start_at`] counts from.
static EPOCH: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);

/// `at` as nanoseconds from [`EPOCH`], never 0.
fn instant_bits(at: Instant) -> u64 {
    at.saturating_duration_since(*EPOCH).as_nanos() as u64 + 1
}

/// Frames of `rate` from `from` to `to`, negative if `to` comes first.
fn frames_between(from: Instant, to: Instant, rate: u32) -> i64 {
    let secs = match to.checked_duration_since(from) {
        Some(ahead) => ahead.as_secs_f64(),
        None => -from.duration_since(to).as_secs_f64(),
    };
    (secs * f64::from(rate)).round() as i64
}

impl Shared {
    fn new() -> Self {
        Self {
            playing: AtomicBool::new(false),
            gain: AtomicU32::new(1.0f32.to_bits()),
            played: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            armed: AtomicBool::new(false),
            tap: AtomicBool::new(false),
            stale: AtomicBool::new(false),
            start_at: AtomicU64::new(0),
            stamp: Mutex::new(None),
        }
    }

    /// The frames of real audio heard by `at`, as far as the last callback
    /// tells; what is played since it was buffered by then.
    fn heard(&self, at: Instant, rate: u32) -> u64 {
        let played = self.played.load(Ordering::Acquire);
        let Some(stamp) = self.stamp.lock().ok().and_then(|s| *s) else {
            return played;
        };
        // Before its first frame: the callbacks before it, full of audio
        // or the silence before a start, where the timeline counts nothing.
        let into = frames_between(stamp.at, at, rate) - stamp.lead as i64;
        let heard = stamp.played as i64 + into.min(stamp.took as i64);
        // A seek since may have moved `played` on; never past it.
        (heard.max(0) as u64).min(played)
    }
}

enum Command {
    Load {
        token: u64,
        item: u64,
        path: Source,
        start: Duration,
        gain: f32,
        /// When `start` is to be heard, if it matters.
        at: Option<Instant>,
        /// Numbers this load ([`Timeline::cut`]).
        cut: u64,
    },
    Preload {
        token: u64,
        item: u64,
        path: Source,
        gain: f32,
    },
    /// Changes the ReplayGain factor of the loaded or preloaded `token`.
    Gain {
        token: u64,
        gain: f32,
    },
    ClearPreload,
    /// Where to, when it is to be heard if that matters, and its number
    /// ([`Timeline::cut`]).
    Seek(Duration, Option<Instant>, u64),
    /// Plays at this speed from now on, `None` as the files are ([`Stream::set_speed`]).
    Speed(Option<f64>),
    Stop,
    /// Playback resumed: the decode thread, idle while paused, fills again.
    Wake,
}

/// A handle to an open output device.
pub struct Audio {
    commands: mpsc::Sender<Command>,
    shared: Arc<Shared>,
    timeline: Arc<Mutex<Timeline>>,
    next_token: u64,
    /// The latest load or seek's number.
    cuts: AtomicU64,
    tap: Consumer<f32>,
    channels: usize,
    analyser: Analyser,
    /// Starts (`true`) or pauses the stream. Dropping it stops the output
    /// thread and closes the device.
    output: mpsc::Sender<bool>,
    playing: bool,
    rate: u32,
}

impl Audio {
    /// Opens the default output device. Each file is opened with the first of
    /// `plugins` (as they are at the time) that can.
    pub fn open(
        device: Option<String>,
        events: UnboundedSender<AudioEvent>,
        plugins: Arc<Mutex<Vec<&'static Plugin>>>,
    ) -> Result<Self, String> {
        let shared = Arc::new(Shared::new());
        let (ready_tx, ready_rx) = mpsc::channel();
        let (output, output_rx) = mpsc::channel::<bool>();
        {
            let shared = shared.clone();
            let events = events.clone();
            thread::Builder::new()
                .name("audio-output".into())
                .spawn(move || {
                    match open_stream(device.as_deref(), shared.clone(), events.clone()) {
                        Ok((stream, rebuild, producer, consumer, tap, rate, channels)) => {
                            let mut stream = Some(stream);
                            let _ = ready_tx.send(Ok((producer, consumer, tap, rate, channels)));
                            // The stream lives until the handle is dropped. Paused,
                            // it stops calling back, so the device stops waking the
                            // app every buffer (#254).
                            while let Ok(playing) = output_rx.recv() {
                                if playing {
                                    // What the paused device holds is from before a
                                    // load, seek or stop: a new stream starts empty.
                                    if shared.stale.swap(false, Ordering::Relaxed) {
                                        tracing::debug!(
                                            "audio: a new stream, without what the paused one held"
                                        );
                                        stream = None;
                                        match rebuild() {
                                            Ok(new) => stream = Some(new),
                                            Err(err) => {
                                                let _ = events.send(AudioEvent::DeviceLost(err));
                                            }
                                        }
                                    }
                                    let Some(stream) = &stream else { continue };
                                    // Again here: a pause queued before this one cleared it.
                                    shared.playing.store(true, Ordering::Relaxed);
                                    if let Err(err) = stream.play() {
                                        let _ =
                                            events.send(AudioEvent::DeviceLost(err.to_string()));
                                    }
                                } else if let Some(stream) = &stream {
                                    // Paused before the flag, so the device keeps the
                                    // audio it holds and resumes without a gap. A device
                                    // that can't pause plays silence instead.
                                    if let Err(err) = stream.pause() {
                                        tracing::debug!(%err, "cannot pause the output stream");
                                    }
                                    shared.playing.store(false, Ordering::Relaxed);
                                }
                            }
                        }
                        Err(err) => {
                            let _ = ready_tx.send(Err(err));
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
        }
        let (producer, consumer, tap, rate, channels) =
            ready_rx.recv().map_err(|e| e.to_string())??;
        tracing::info!(rate, channels, "audio output open");

        let timeline = Arc::new(Mutex::new(Timeline::new(rate)));
        let (commands, commands_rx) = mpsc::channel();
        let feeder = Feeder {
            commands: commands_rx,
            // Apart, so a slow preload never holds up a track asked for.
            loader: opener("audio-load")?,
            preloader: opener("audio-preload")?,
            producer,
            consumer,
            shared: shared.clone(),
            timeline: timeline.clone(),
            rate,
            channels,
            events,
            plugins,
            drift: std::env::var(DRIFT)
                .ok()
                .and_then(|d| d.parse::<f64>().ok())
                .map_or(1.0, |d| 1.0 + d),
        };
        thread::Builder::new()
            .name("audio-decode".into())
            .spawn(move || feeder.run())
            .map_err(|e| e.to_string())?;
        Ok(Self {
            commands,
            shared,
            timeline,
            next_token: 1,
            cuts: AtomicU64::new(0),
            tap,
            channels,
            analyser: Analyser::new(rate),
            output,
            playing: false,
            rate,
        })
    }

    /// Starts decoding queue item `item` from `start`, replacing whatever was
    /// playing, at ReplayGain factor `gain`, heard at `at` if given (else as
    /// soon as it can be). Returns the token that [`Playhead::token`] reports
    /// while it is audible.
    pub fn load(
        &mut self,
        item: u64,
        path: Source,
        (start, at): (Duration, Option<Instant>),
        gain: f32,
    ) -> u64 {
        cut(&self.shared, self.playing);
        let token = self.token();
        let _ = self.commands.send(Command::Load {
            token,
            item,
            path,
            start,
            gain,
            at,
            cut: self.cuts.fetch_add(1, Ordering::Relaxed) + 1,
        });
        token
    }

    /// Prepares `item` to follow the current track without a gap.
    pub fn preload(&mut self, item: u64, path: Source, gain: f32) -> u64 {
        let token = self.token();
        let _ = self.commands.send(Command::Preload {
            token,
            item,
            path,
            gain,
        });
        token
    }

    /// Changes the ReplayGain factor of a loaded or preloaded track. It is
    /// heard once the buffered audio has played.
    pub fn set_gain(&self, token: u64, gain: f32) {
        let _ = self.commands.send(Command::Gain { token, gain });
    }

    pub fn clear_preload(&self) {
        let _ = self.commands.send(Command::ClearPreload);
    }

    /// Moves to `to`, heard at `at` if given.
    pub fn seek(&self, to: Duration, at: Option<Instant>) {
        cut(&self.shared, self.playing);
        let cut = self.cuts.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.commands.send(Command::Seek(to, at, cut));
    }

    /// The latest load or seek's number: a [`Playhead`] with it is heard
    /// after it.
    pub fn cut(&self) -> u64 {
        self.cuts.load(Ordering::Relaxed)
    }

    /// Plays at `speed` (seconds of the track a second) from what is decoded
    /// next, `None` as the files are; on or off from the next load or seek.
    pub fn set_speed(&self, speed: Option<f64>) {
        let _ = self.commands.send(Command::Speed(speed));
    }

    /// What the listener hears at `at` (about now: the last moments are
    /// known), and the output latency the device reports.
    pub fn heard_at(&self, at: Instant) -> Option<(Playhead, Duration)> {
        let heard = self.shared.heard(at, self.rate);
        let latency = self.shared.stamp.lock().ok()?.map(|s| s.latency);
        let head = self.timeline.lock().ok()?.playhead(heard)?;
        Some((head, latency.unwrap_or_default()))
    }

    /// Always followed by `set_playing(false)`.
    pub fn stop(&self) {
        cut(&self.shared, false);
        let _ = self.commands.send(Command::Stop);
    }

    pub fn set_playing(&mut self, playing: bool) {
        if self.playing == playing {
            return;
        }
        self.playing = playing;
        if playing {
            self.shared.playing.store(true, Ordering::Relaxed);
            let _ = self.commands.send(Command::Wake);
        }
        let _ = self.output.send(playing);
    }

    /// `volume` in `0.0..=1.0`, on a cubic curve so the slider feels even.
    pub fn set_volume(&self, volume: f32) {
        self.shared
            .gain
            .store(volume.powi(3).to_bits(), Ordering::Relaxed);
    }

    /// How many times the device ran out of audio while playing (including
    /// at the end of the queue).
    pub fn underruns(&self) -> u64 {
        self.shared.underruns.load(Ordering::Relaxed)
    }

    /// What the listener is hearing now.
    pub fn playhead(&self) -> Option<Playhead> {
        self.heard_at(Instant::now()).map(|(head, _)| head)
    }

    /// Starts or stops copying played audio for [`Audio::bands`].
    pub fn set_tap(&mut self, on: bool) {
        // Drop what was left from the last time the tap was on, so the first
        // frame after turning it back on shows only fresh audio.
        if on && !self.shared.tap.load(Ordering::Relaxed) {
            if let Ok(stale) = self.tap.read_chunk(self.tap.slots()) {
                stale.commit_all();
            }
            self.analyser.reset();
        }
        self.shared.tap.store(on, Ordering::Relaxed);
    }

    /// Spectrum bands of what was played since the last call, or `None` if
    /// nothing was (paused, stopped, or the tap is off).
    pub fn bands(&mut self) -> Option<Vec<u8>> {
        let chunk = self.tap.read_chunk(self.tap.slots()).ok()?;
        if chunk.is_empty() {
            return None;
        }
        let (a, b) = chunk.as_slices();
        self.analyser.push(a, self.channels);
        self.analyser.push(b, self.channels);
        chunk.commit_all();
        Some(self.analyser.bands())
    }

    fn token(&mut self) -> u64 {
        self.next_token += 1;
        self.next_token
    }
}

/// Notes a cut in what plays (a load, seek or stop): made while paused,
/// the audio the paused device holds is from before it ([`Shared::stale`]).
/// Decided here, in the order the commands are sent, not when the decode
/// thread flushes: by then a play sent just after may have resumed it.
fn cut(shared: &Shared, playing: bool) {
    if !playing {
        shared.stale.store(true, Ordering::Relaxed);
    }
}

type Opened = (
    cpal::Stream,
    // A new stream on the same buffers.
    Box<dyn Fn() -> Result<cpal::Stream, String>>,
    Producer<f32>,
    Arc<Mutex<Consumer<f32>>>,
    Consumer<f32>,
    u32,
    usize,
);

/// The output devices worth offering. ALSA lists every plugin and alias
/// for every card; only the sound servers, the default and one entry per
/// physical output are kept.
pub fn outputs() -> Vec<protocol::OutputDevice> {
    let Ok(devices) = cpal::default_host().output_devices() else {
        return Vec::new();
    };
    let all = devices.filter_map(|device| {
        Some(protocol::OutputDevice {
            id: device.id().ok()?.to_string(),
            name: device.to_string(),
        })
    });
    let mut kept: Vec<protocol::OutputDevice> = Vec::new();
    for device in all {
        let useful = match device.id.strip_prefix("alsa:") {
            Some(alsa) => {
                matches!(alsa, "default" | "pipewire" | "pulse")
                    || ["sysdefault:", "front:", "hdmi:"]
                        .iter()
                        .any(|p| alsa.starts_with(p))
            }
            None => true,
        };
        if useful && !kept.iter().any(|k| k.name == device.name) {
            kept.push(device);
        }
    }
    kept
}

fn open_stream(
    device: Option<&str>,
    shared: Arc<Shared>,
    events: UnboundedSender<AudioEvent>,
) -> Result<Opened, String> {
    let host = cpal::default_host();
    // A chosen device that has gone away falls back to the default.
    let chosen = device.and_then(|id| host.device_by_id(&id.parse().ok()?));
    if device.is_some() && chosen.is_none() {
        tracing::warn!(?device, "output device not found, using the default");
    }
    let device = chosen
        .or_else(|| host.default_output_device())
        .ok_or("no audio output device")?;
    let supported = device.default_output_config().map_err(|e| e.to_string())?;
    let rate = supported.sample_rate();
    let channels = usize::from(supported.channels());
    // Half a second: enough to ride out disk hiccups, short enough that
    // queue changes reach the speakers quickly.
    let (producer, consumer) = RingBuffer::new(rate as usize * channels / 2);
    // Shared so the decode thread can flush it while the stream is paused.
    let consumer = Arc::new(Mutex::new(consumer));
    // A quarter second: the engine reads it 30 times a second.
    let (tap, tapped) = RingBuffer::new(rate as usize * channels / 4);
    let tap = Arc::new(Mutex::new(tap));
    let config = supported.config();
    let format = supported.sample_format();
    let shared_consumer = consumer.clone();
    let rebuild = move || {
        let (consumer, tap) = (shared_consumer.clone(), tap.clone());
        let (shared, events) = (shared.clone(), events.clone());
        match format {
            SampleFormat::F32 => build::<f32>(&device, &config, consumer, tap, shared, events),
            SampleFormat::I16 => build::<i16>(&device, &config, consumer, tap, shared, events),
            SampleFormat::U16 => build::<u16>(&device, &config, consumer, tap, shared, events),
            SampleFormat::I32 => build::<i32>(&device, &config, consumer, tap, shared, events),
            other => Err(format!("unsupported output sample format {other}")),
        }
    };
    let stream = rebuild()?;
    // Started by the first `set_playing(true)`.
    Ok((
        stream,
        Box::new(rebuild),
        producer,
        consumer,
        tapped,
        rate,
        channels,
    ))
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    consumer: Arc<Mutex<Consumer<f32>>>,
    tap: Arc<Mutex<Producer<f32>>>,
    shared: Arc<Shared>,
    events: UnboundedSender<AudioEvent>,
) -> Result<cpal::Stream, String> {
    let channels = usize::from(config.channels);
    let rate = config.sample_rate;
    // Volume changes ramp over ~10 ms to avoid clicks.
    let ramp = 1.0 / (config.sample_rate as f32 * 0.01);
    let mut gain = f32::from_bits(shared.gain.load(Ordering::Relaxed));
    device
        .build_output_stream(
            *config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                let silence = T::from_sample(0.0f32);
                // Never waits: only a flush holds the lock, and a flush is a cut anyway.
                let Ok(mut consumer) = consumer.try_lock() else {
                    data.fill(silence);
                    return;
                };
                if !shared.playing.load(Ordering::Relaxed) {
                    data.fill(silence);
                    return;
                }
                let stamp = info.timestamp();
                let latency = stamp.playback.checked_duration_since(stamp.callback);
                let latency = latency.unwrap_or_default();
                let at = Instant::now() + latency;
                let frames = data.len() / channels;
                // Silent frames before the audio, while it is to start later.
                let mut lead = 0;
                let start = shared.start_at.load(Ordering::Relaxed);
                if start != 0 {
                    let start = *EPOCH + Duration::from_nanos(start - 1);
                    let ahead = frames_between(at, start, rate);
                    if ahead > 0 {
                        lead = (ahead as usize).min(frames);
                    } else {
                        // Late: skip what should have been heard by now.
                        let late = ahead.unsigned_abs() as usize;
                        let skip = late.min(consumer.slots() / channels);
                        if let Ok(chunk) = consumer.read_chunk(skip * channels) {
                            chunk.commit_all();
                        }
                        shared.played.fetch_add(skip as u64, Ordering::Release);
                        if skip < late {
                            lead = frames;
                        }
                    }
                }
                let target = f32::from_bits(shared.gain.load(Ordering::Relaxed));
                let available = consumer.slots() / channels * channels;
                let take = available.min(data.len() - lead * channels);
                if let Ok(chunk) = consumer.read_chunk(take) {
                    let (a, b) = chunk.as_slices();
                    // Before the gain, so a visualiser still moves at volume 0.
                    // Wait-free and allocation-free; whole frames, dropped if the engine falls behind.
                    // Only a stream being replaced shares it: then skipped.
                    if shared.tap.load(Ordering::Relaxed)
                        && let Ok(mut tap) = tap.try_lock()
                    {
                        let room = tap.slots() / channels * channels;
                        if let Ok(copy) = tap.write_chunk_uninit(room.min(take)) {
                            copy.fill_from_iter(a.iter().chain(b).copied());
                        }
                    }
                    let out = &mut data[lead * channels..];
                    for (i, (out, sample)) in out.iter_mut().zip(a.iter().chain(b)).enumerate() {
                        if i % channels == 0 {
                            gain += (target - gain).clamp(-ramp, ramp);
                        }
                        *out = T::from_sample(sample * gain);
                    }
                    chunk.commit_all();
                }
                if take > 0 {
                    // Started: the gate is done with.
                    shared.start_at.store(0, Ordering::Relaxed);
                }
                if lead == 0 && take < data.len() && shared.armed.load(Ordering::Relaxed) {
                    shared.underruns.fetch_add(1, Ordering::Relaxed);
                }
                data[..lead * channels].fill(silence);
                data[lead * channels + take..].fill(silence);
                let took = (take / channels) as u64;
                let played = shared.played.fetch_add(took, Ordering::Release);
                if let Ok(mut last) = shared.stamp.try_lock() {
                    match &mut *last {
                        // Silence only: the last audio is still the one to go by.
                        Some(last) if took == 0 => last.latency = latency,
                        last => {
                            *last = Some(Stamp {
                                played,
                                lead: lead as u64,
                                took,
                                at,
                                latency,
                            });
                        }
                    }
                }
            },
            move |err| {
                let _ = events.send(AudioEvent::DeviceLost(err.to_string()));
            },
            None,
        )
        .map_err(|e| e.to_string())
}

/// The decode thread: keeps the ring buffer full from the current track and
/// splices the preloaded one in at the exact sample when it ends.
struct Feeder {
    commands: mpsc::Receiver<Command>,
    loader: mpsc::Sender<OpenRequest>,
    preloader: mpsc::Sender<OpenRequest>,
    producer: Producer<f32>,
    consumer: Arc<Mutex<Consumer<f32>>>,
    shared: Arc<Shared>,
    timeline: Arc<Mutex<Timeline>>,
    rate: u32,
    channels: usize,
    events: UnboundedSender<AudioEvent>,
    plugins: Arc<Mutex<Vec<&'static Plugin>>>,
    /// The speed a test makes this engine's audio run at, as a device whose
    /// clock is off would, while following ([`DRIFT`]).
    drift: f64,
}

/// Makes a following engine play this much fast (`0.002`: 0.2 %), to test
/// that it keeps in step anyway (scripts/listen.mjs).
const DRIFT: &str = "MOTIF_TEST_DRIFT";

struct Loaded {
    token: u64,
    item: u64,
    gain: f32,
    decoder: Box<dyn Decoder>,
    /// Its source's observer, for a decode from the start not yet seeked.
    watch: Option<Watching>,
}

/// A [`Watch`] on one decode; dropped before the end (skipped, stopped,
/// seeked, failed), it hears that the decode wasn't whole.
struct Watching(Option<Watch>);

impl Watching {
    fn samples(&mut self, rate: u32, channels: usize, samples: &[f32]) {
        if let Some(watch) = &mut self.0 {
            watch(Observed::Samples {
                rate,
                channels,
                samples,
            });
        }
    }

    /// The song decoded to its end.
    fn whole(mut self) {
        if let Some(mut watch) = self.0.take() {
            watch(Observed::End { whole: true });
        }
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        if let Some(mut watch) = self.0.take() {
            watch(Observed::End { whole: false });
        }
    }
}

/// A decoder and the position it was moved to, or why it couldn't open.
type Decoded = Result<(Box<dyn Decoder>, Duration), String>;

/// A decoder for an [`opener`] thread to open at `start`.
struct OpenRequest {
    source: Source,
    plugins: Vec<&'static Plugin>,
    start: Duration,
    /// Skipped once no longer wanted.
    wanted: Arc<AtomicBool>,
    done: mpsc::Sender<Decoded>,
}

/// A thread that opens decoders and moves them to their start, as opening
/// may wait on a slow disk or a linked engine for seconds and the decode
/// thread must go on playing and taking commands. Long-lived: a thread for
/// each would leave decoder buffers spread over a malloc arena each, and
/// memory growing.
fn opener(name: &str) -> Result<mpsc::Sender<OpenRequest>, String> {
    let (opener, requests) = mpsc::channel::<OpenRequest>();
    thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            for request in requests {
                if !request.wanted.load(Ordering::Relaxed) {
                    continue;
                }
                let opened = decoder::open(&request.source, &request.plugins).and_then(|mut d| {
                    let reached = match request.start.is_zero() {
                        true => Duration::ZERO,
                        false => d.seek(request.start)?,
                    };
                    Ok((d, reached))
                });
                let _ = request.done.send(opened);
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(opener)
}

/// A track being opened by [`Feeder::open_aside`]; dropped, it is no
/// longer wanted.
struct Opening {
    token: u64,
    item: u64,
    gain: f32,
    source: Source,
    opened: mpsc::Receiver<Decoded>,
    wanted: Arc<AtomicBool>,
}

impl Drop for Opening {
    fn drop(&mut self) {
        self.wanted.store(false, Ordering::Relaxed);
    }
}

/// How long a gapless move waits for the next track still opening. Then the
/// track ends instead, and the engine loads the next one.
const GAPLESS_WAIT: Duration = Duration::from_millis(100);

impl Feeder {
    fn run(mut self) {
        let mut current: Option<Loaded> = None;
        let mut next: Option<Loaded> = None;
        // A preload waits to be opened until the buffer is full, then opens
        // on the preloader, so opening a file (slow on a busy disk, or from a
        // linked engine) never starves the current track.
        let mut next_request: Option<(u64, u64, Source, f32)> = None;
        let mut opening: Option<Opening> = None;
        // The track asked for, opening on the loader.
        let mut loading: Option<Opening> = None;
        let mut stream = Stream::new(self.rate, self.channels);
        stream.reset(self.shared.played.load(Ordering::Acquire));
        let mut decoded = Vec::new();
        // Converted audio not yet in the ring buffer.
        let mut pending: Vec<f32> = Vec::new();
        let mut sent = 0;
        let mut level = Level::new(self.rate);
        // When the position asked for is to be heard, and that position.
        let mut aim: Option<(Instant, Duration)> = None;

        loop {
            let full = self.producer.slots() < self.channels * 256;
            if full {
                // Filled since the last flush: from now on running dry is an underrun.
                self.shared.armed.store(true, Ordering::Relaxed);
                if let Some((token, item, path, gain)) = next_request.take() {
                    let request = (token, item, path, gain);
                    opening = Some(self.open_aside(&self.preloader, request, Duration::ZERO));
                }
            }
            if let Some(open) = &opening {
                match open.opened.try_recv() {
                    Ok(opened) => {
                        next = self.loaded(open, opened).map(|(loaded, _)| loaded);
                        opening = None;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => opening = None,
                }
            }
            if let Some(open) = &loading {
                match open.opened.try_recv() {
                    Ok(opened) => {
                        if let Some((loaded, reached)) = self.loaded(open, opened) {
                            let (token, item) = (loaded.token, loaded.item);
                            self.lock().start(stream.next_frame(), token, item, reached);
                            self.aim(aim.take(), reached);
                            current = Some(loaded);
                        }
                        loading = None;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => loading = None,
                }
            }
            let busy = current.is_some() || sent < pending.len();
            // Paused and full, nothing changes until a command (or `Wake`).
            let paused = full && !self.shared.playing.load(Ordering::Relaxed);
            let command = if (!busy && loading.is_none()) || paused {
                match self.commands.recv() {
                    Ok(command) => Some(command),
                    Err(_) => return,
                }
            } else if full || !busy {
                // Full, or waiting for the track asked for to open.
                match self.commands.recv_timeout(Duration::from_millis(10)) {
                    Ok(command) => Some(command),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            } else {
                match self.commands.try_recv() {
                    Ok(command) => Some(command),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(mpsc::TryRecvError::Disconnected) => return,
                }
            };

            match command {
                Some(Command::Load {
                    token,
                    item,
                    path,
                    start,
                    gain,
                    at,
                    cut,
                }) => {
                    self.lock().cut = cut;
                    self.flush(&mut stream, &mut pending, &mut sent, at);
                    aim = at.map(|at| (at, start));
                    current = None;
                    next = None;
                    next_request = None;
                    opening = None;
                    level.jump(gain);
                    let request = (token, item, path, gain);
                    loading = Some(self.open_aside(&self.loader, request, start));
                }
                Some(Command::Preload {
                    token,
                    item,
                    path,
                    gain,
                }) => {
                    next = None;
                    opening = None;
                    next_request = Some((token, item, path, gain));
                }
                Some(Command::Gain { token, gain }) => {
                    if current.as_ref().is_some_and(|loaded| loaded.token == token) {
                        level.fade(gain);
                    }
                    for loaded in [&mut current, &mut next].into_iter().flatten() {
                        if loaded.token == token {
                            loaded.gain = gain;
                        }
                    }
                    if let Some(request) = &mut next_request
                        && request.0 == token
                    {
                        request.3 = gain;
                    }
                    for open in [&mut opening, &mut loading].into_iter().flatten() {
                        if open.token == token {
                            open.gain = gain;
                        }
                    }
                }
                Some(Command::ClearPreload) => {
                    next = None;
                    next_request = None;
                    opening = None;
                }
                Some(Command::Speed(speed)) => {
                    stream.set_speed(speed.map(|s| s * self.drift));
                    self.lock().pace(stream.next_frame(), stream.speed());
                }
                Some(Command::Seek(to, at, cut)) => {
                    self.lock().cut = cut;
                    aim = at.map(|at| (at, to));
                    // Still opening: opened again, to start there.
                    if let Some(open) = loading.take() {
                        let request = (open.token, open.item, open.source.clone(), open.gain);
                        loading = Some(self.open_aside(&self.loader, request, to));
                        self.aim(aim, to);
                    }
                    if let Some(loaded) = &mut current {
                        // Played in part, or parts twice: no longer the whole song.
                        loaded.watch = None;
                        self.flush(&mut stream, &mut pending, &mut sent, at);
                        level.settle(loaded.gain);
                        match loaded.decoder.seek(to) {
                            Ok(reached) => {
                                let (token, item) = (loaded.token, loaded.item);
                                self.lock().start(stream.next_frame(), token, item, reached);
                                self.aim(aim.take(), reached);
                            }
                            Err(reason) => {
                                self.fail(loaded.item, reason);
                                current = None;
                            }
                        }
                    }
                }
                Some(Command::Stop) => {
                    self.flush(&mut stream, &mut pending, &mut sent, None);
                    current = None;
                    next = None;
                    next_request = None;
                    opening = None;
                    loading = None;
                }
                Some(Command::Wake) | None => {}
            }

            // Decode more once the previous block is in the buffer.
            if sent == pending.len()
                && let Some(loaded) = &mut current
            {
                pending.clear();
                sent = 0;
                decoded.clear();
                let gain = loaded.gain;
                let frame = stream.next_frame();
                let result = loaded.decoder.decode(&mut decoded).and_then(|more| {
                    let (rate, channels) =
                        (loaded.decoder.sample_rate(), loaded.decoder.channels());
                    stream
                        .push(rate, channels, &decoded, &mut pending)
                        .map(|()| more)
                });
                // A decoder that skipped a part itself: count from where it went.
                if result.is_ok()
                    && let Some(to) = loaded.decoder.moved()
                {
                    let (token, item) = (loaded.token, loaded.item);
                    self.lock().start(frame, token, item, to);
                }
                if result.is_ok()
                    && let Some(watch) = &mut loaded.watch
                {
                    let (rate, channels) =
                        (loaded.decoder.sample_rate(), loaded.decoder.channels());
                    watch.samples(rate, channels, &decoded);
                }
                match result {
                    Ok(true) => {}
                    Ok(false) => {
                        if let Some(watch) = loaded.watch.take() {
                            watch.whole();
                        }
                        // Track done: the preloaded one starts on the very next frame.
                        if let Some((token, item, path, gain)) = next_request.take() {
                            let request = (token, item, path, gain);
                            opening =
                                Some(self.open_aside(&self.preloader, request, Duration::ZERO));
                        }
                        if let Some(open) = opening.take()
                            && let Ok(opened) = open.opened.recv_timeout(GAPLESS_WAIT)
                        {
                            next = self.loaded(&open, opened).map(|(loaded, _)| loaded);
                        }
                        current = next.take();
                        level.next_track();
                        match &current {
                            Some(n) => self.lock().start(
                                stream.next_frame(),
                                n.token,
                                n.item,
                                Duration::ZERO,
                            ),
                            None => {
                                if let Err(reason) = stream.finish(&mut pending) {
                                    tracing::warn!(%reason, "resampler flush failed");
                                }
                                self.lock().end(stream.end_frame());
                            }
                        }
                    }
                    Err(reason) => {
                        self.fail(loaded.item, reason);
                        self.lock().end(stream.end_frame());
                        current = None;
                    }
                }
                level.apply(&mut pending, self.channels, gain);
            }

            // Move pending audio into the ring buffer, whole frames at a time.
            let room =
                (self.producer.slots() / self.channels * self.channels).min(pending.len() - sent);
            if room > 0
                && let Ok(mut chunk) = self.producer.write_chunk(room)
            {
                let (a, b) = chunk.as_mut_slices();
                a.copy_from_slice(&pending[sent..sent + a.len()]);
                b.copy_from_slice(&pending[sent + a.len()..sent + room]);
                chunk.commit_all();
                sent += room;
            }
        }
    }

    /// Opens `source` on `opener`, at `start`.
    fn open_aside(
        &self,
        opener: &mpsc::Sender<OpenRequest>,
        (token, item, source, gain): (u64, u64, Source, f32),
        start: Duration,
    ) -> Opening {
        let plugins = self.plugins.lock().map(|p| p.clone()).unwrap_or_default();
        let (done, opened) = mpsc::channel();
        let wanted = Arc::new(AtomicBool::new(true));
        let _ = opener.send(OpenRequest {
            source: source.clone(),
            plugins,
            start,
            wanted: wanted.clone(),
            done,
        });
        Opening {
            token,
            item,
            gain,
            source,
            opened,
            wanted,
        }
    }

    /// Times the start for what a seek `reached`, which may be a little
    /// off what was asked for, `aim` (heard when, and where).
    fn aim(&self, aim: Option<(Instant, Duration)>, reached: Duration) {
        let Some((at, asked)) = aim else { return };
        let at = match reached.checked_sub(asked) {
            Some(later) => at + later,
            None => at.checked_sub(asked - reached).unwrap_or(at),
        };
        tracing::debug!(?asked, ?reached, "audio: start timed");
        self.shared
            .start_at
            .store(instant_bits(at), Ordering::Relaxed);
    }

    /// What `open` opened, with where it starts; a failure is reported.
    fn loaded(&self, open: &Opening, opened: Decoded) -> Option<(Loaded, Duration)> {
        opened
            .map(|(decoder, reached)| {
                if let Some(format) = decoder.format() {
                    let item = open.item;
                    let _ = self.events.send(AudioEvent::Decoded { item, format });
                }
                let watch = match &open.source {
                    Source::Stream {
                        observe: Some(observe),
                        ..
                    } if reached.is_zero() => observe().map(|w| Watching(Some(w))),
                    _ => None,
                };
                let loaded = Loaded {
                    token: open.token,
                    item: open.item,
                    gain: open.gain,
                    decoder,
                    watch,
                };
                (loaded, reached)
            })
            .map_err(|reason| self.fail(open.item, reason))
            .ok()
    }

    fn fail(&self, item: u64, reason: String) {
        tracing::warn!(item, %reason, "cannot play");
        let _ = self.events.send(AudioEvent::Failed { item, reason });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Timeline> {
        self.timeline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Discards everything buffered and restarts the stream at the frame the
    /// device plays next, heard at `at` if given.
    fn flush(
        &mut self,
        stream: &mut Stream,
        pending: &mut Vec<f32>,
        sent: &mut usize,
        at: Option<Instant>,
    ) {
        pending.clear();
        *sent = 0;
        self.shared.armed.store(false, Ordering::Relaxed);
        // Held to the end: the callback can't play anything meanwhile, so
        // `played` is final.
        let mut consumer = self
            .consumer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let stale = consumer.slots();
        if let Ok(chunk) = consumer.read_chunk(stale) {
            chunk.commit_all();
        }
        self.shared
            .start_at
            .store(at.map_or(0, instant_bits), Ordering::Relaxed);
        self.lock().clear();
        stream.reset(self.shared.played.load(Ordering::Acquire));
        let speed = stream.speed();
        self.lock().pace(stream.next_frame(), speed);
    }
}

/// How long a mid-track change of ReplayGain (a measurement finishing after
/// the track started, #224) takes to reach the new level.
const MEASURED_FADE: Duration = Duration::from_millis(1500);

/// The ReplayGain factor as applied, ramped to each track's over ~10 ms, or
/// faded over [`MEASURED_FADE`] when it changes mid-track.
struct Level {
    applied: f32,
    step: f32,
    rate: f32,
}

impl Level {
    fn new(rate: u32) -> Self {
        Self {
            applied: 1.0,
            step: 0.0,
            rate: rate as f32,
        }
    }

    /// A track loaded from scratch: its gain at once.
    fn jump(&mut self, gain: f32) {
        self.applied = gain;
        self.next_track();
    }

    /// The next track starts gaplessly: ramp to its gain quickly.
    fn next_track(&mut self) {
        self.step = 1.0 / (self.rate * 0.01);
    }

    /// The playing track's gain changed to `gain`: fade to it.
    fn fade(&mut self, gain: f32) {
        self.step = (gain - self.applied).abs() / (self.rate * MEASURED_FADE.as_secs_f32());
    }

    /// A seek is a cut anyway: no fade left to hear.
    fn settle(&mut self, gain: f32) {
        self.applied = gain;
    }

    /// Scales `samples` by `target`, moving towards it by at most a step per
    /// frame so a change of gain doesn't click.
    fn apply(&mut self, samples: &mut [f32], channels: usize, target: f32) {
        if self.applied == target && target == 1.0 {
            return;
        }
        for frame in samples.chunks_mut(channels) {
            self.applied += (target - self.applied).clamp(-self.step, self.step);
            for sample in frame {
                *sample *= self.applied;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_flush_while_paused_empties_the_buffer_at_once() {
        // Paused, the stream is stopped: no callback runs to drain anything.
        let (mut producer, consumer) = RingBuffer::new(64);
        producer
            .write_chunk_uninit(32)
            .unwrap()
            .fill_from_iter(std::iter::repeat(0.5));
        let consumer = Arc::new(Mutex::new(consumer));
        let mut feeder = Feeder {
            commands: mpsc::channel().1,
            loader: mpsc::channel().0,
            preloader: mpsc::channel().0,
            producer,
            consumer: consumer.clone(),
            shared: Arc::new(Shared::new()),
            timeline: Arc::new(Mutex::new(Timeline::new(1000))),
            rate: 1000,
            channels: 2,
            events: tokio::sync::mpsc::unbounded_channel().0,
            plugins: Arc::default(),
            drift: 1.0,
        };
        let started = Instant::now();
        feeder.flush(&mut Stream::new(1000, 2), &mut Vec::new(), &mut 0, None);
        assert!(started.elapsed() < Duration::from_millis(100), "no waiting");
        assert_eq!(consumer.lock().unwrap().slots(), 0, "stale audio gone");
    }

    /// `blocks` blocks of 100 mono frames at 1 kHz.
    struct Blocks(u32);

    impl Decoder for Blocks {
        fn sample_rate(&self) -> u32 {
            1000
        }
        fn channels(&self) -> usize {
            1
        }
        fn decode(&mut self, out: &mut Vec<f32>) -> Result<bool, String> {
            if self.0 == 0 {
                return Ok(false);
            }
            self.0 -= 1;
            out.extend(std::iter::repeat_n(0.25, 100));
            Ok(true)
        }
        fn seek(&mut self, _: Duration) -> Result<Duration, String> {
            Ok(Duration::ZERO)
        }
    }

    /// What a watch heard: frames, then how it ended.
    #[derive(Debug, Default, PartialEq)]
    struct Heard {
        frames: usize,
        whole: Option<bool>,
    }

    /// A feeder with no device, and a song of `blocks` blocks loaded,
    /// watched. `drain` plays what the feeder buffered.
    fn watched(blocks: u32) -> (mpsc::Sender<Command>, Arc<Mutex<Heard>>, impl Fn()) {
        let heard = Arc::new(Mutex::new(Heard::default()));
        let into = heard.clone();
        let observe: crate::Observer = Arc::new(move || {
            let into = into.clone();
            Some(Box::new(move |seen: Observed| {
                let mut heard = into.lock().unwrap();
                match seen {
                    Observed::Samples {
                        samples, channels, ..
                    } => heard.frames += samples.len() / channels,
                    Observed::End { whole } => heard.whole = Some(whole),
                }
            }) as Watch)
        });
        let (commands, _, drain) = feeding(move || Box::new(Blocks(blocks)), Some(observe));
        (commands, heard, move || {
            drain();
        })
    }

    /// A feeder with no device, and the song `song` makes loaded. `drain`
    /// plays what the feeder buffered and returns the frames played so far.
    fn feeding(
        song: impl Fn() -> Box<dyn Decoder> + Send + Sync + 'static,
        observe: Option<crate::Observer>,
    ) -> (
        mpsc::Sender<Command>,
        Arc<Mutex<Timeline>>,
        impl Fn() -> u64,
    ) {
        let (producer, consumer) = RingBuffer::new(512);
        let consumer = Arc::new(Mutex::new(consumer));
        let shared = Arc::new(Shared::new());
        shared.playing.store(true, Ordering::Relaxed);
        let (commands, receiver) = mpsc::channel();
        let timeline = Arc::new(Mutex::new(Timeline::new(1000)));
        let feeder = Feeder {
            commands: receiver,
            loader: opener("test-loader").unwrap(),
            preloader: opener("test-preloader").unwrap(),
            producer,
            consumer: consumer.clone(),
            shared,
            timeline: timeline.clone(),
            rate: 1000,
            channels: 1,
            events: tokio::sync::mpsc::unbounded_channel().0,
            plugins: Arc::default(),
            drift: 1.0,
        };
        thread::spawn(move || feeder.run());
        let source = Source::Stream {
            name: "song".into(),
            open: Arc::new(move || Ok(crate::Opened::Decoded(song()))),
            streamed: tokio::sync::watch::channel(None).1,
            observe,
        };
        let load = Command::Load {
            token: 1,
            item: 1,
            path: source,
            start: Duration::ZERO,
            gain: 1.0,
            at: None,
            cut: 1,
        };
        commands.send(load).unwrap();
        let played = std::sync::atomic::AtomicU64::new(0);
        let drain = move || {
            let mut consumer = consumer.lock().unwrap();
            let slots = consumer.slots();
            if let Ok(chunk) = consumer.read_chunk(slots) {
                chunk.commit_all();
            }
            played.fetch_add(slots as u64, Ordering::Relaxed) + slots as u64
        };
        (commands, timeline, drain)
    }

    /// A 2 s song at 1 kHz in blocks of 100 ms whose decoder skips an intro
    /// (to 0.5 s) and an outro (from 1.5 s) itself, as a source's may.
    struct Skips {
        at: Duration,
        moved: Option<Duration>,
    }

    impl Decoder for Skips {
        fn sample_rate(&self) -> u32 {
            1000
        }
        fn channels(&self) -> usize {
            1
        }
        fn decode(&mut self, out: &mut Vec<f32>) -> Result<bool, String> {
            let ms = Duration::from_millis;
            if self.at < ms(500) {
                (self.at, self.moved) = (ms(500), Some(ms(500)));
            }
            if self.at >= ms(1500) {
                self.moved = Some(ms(2000));
                return Ok(false);
            }
            out.extend(std::iter::repeat_n(0.25, 100));
            self.at += ms(100);
            Ok(true)
        }
        fn seek(&mut self, to: Duration) -> Result<Duration, String> {
            self.at = to;
            Ok(to)
        }
        fn moved(&mut self) -> Option<Duration> {
            self.moved.take()
        }
    }

    fn skips() -> Box<dyn Decoder> {
        Box::new(Skips {
            at: Duration::ZERO,
            moved: None,
        })
    }

    #[test]
    fn a_decoder_that_skips_parts_itself_sets_the_position() {
        let ms = Duration::from_millis;
        let (_commands, timeline, drain) = feeding(skips, None);
        let at = |played| timeline.lock().unwrap().playhead(played);
        until(
            "after the intro",
            || at(0).is_some_and(|h| h.position == ms(500)),
            &|| {},
        );
        assert_eq!(at(300).unwrap().position, ms(800), "moves with the audio");
        let played = std::cell::Cell::new(0);
        until(
            "the end",
            || at(played.get()).is_some_and(|head| head.ended),
            &|| played.set(drain()),
        );
        let end = at(played.get()).unwrap();
        assert_eq!(end.position, ms(2000), "ends with the bar at the end");
    }

    #[test]
    fn a_seek_into_a_part_a_decoder_skips_lands_after_it() {
        let ms = Duration::from_millis;
        let (commands, timeline, _drain) = feeding(skips, None);
        let at = |played| timeline.lock().unwrap().playhead(played);
        until("loaded", || at(0).is_some(), &|| {});
        // Nothing drained: the buffer holds 512 frames and the song plays on.
        // A flush restarts the frame count here (no device counts frames).
        commands.send(Command::Seek(ms(200), None, 2)).unwrap();
        let landed = |cut, to| at(0).is_some_and(|h| h.cut == cut && h.position == to);
        until("after the intro", || landed(2, ms(500)), &|| {});
        commands.send(Command::Seek(ms(1000), None, 3)).unwrap();
        until("where clicked", || landed(3, ms(1000)), &|| {});
    }

    fn until(what: &str, done: impl Fn() -> bool, drain: &impl Fn()) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(5), "{what}");
            drain();
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_watched_song_played_to_its_end_is_heard_whole() {
        let (_commands, heard, drain) = watched(20);
        until("the end", || heard.lock().unwrap().whole.is_some(), &drain);
        let heard = heard.lock().unwrap();
        assert_eq!(
            *heard,
            Heard {
                frames: 2000,
                whole: Some(true)
            }
        );
    }

    #[test]
    fn a_watched_song_stopped_or_seeked_is_not_whole() {
        for command in [
            Command::Stop,
            Command::Seek(Duration::from_millis(500), None, 2),
        ] {
            // Too long to finish before the command: the buffer holds 512 frames.
            let (commands, heard, drain) = watched(1_000);
            until("decoding", || heard.lock().unwrap().frames > 0, &|| {});
            commands.send(command).unwrap();
            until("the end", || heard.lock().unwrap().whole.is_some(), &drain);
            assert_eq!(heard.lock().unwrap().whole, Some(false));
        }
    }

    #[test]
    fn a_cut_while_paused_leaves_the_devices_audio_stale() {
        // Paused, the device still holds audio from before the load: it is
        // dropped when playing starts again, not played first (a snippet of
        // the last song before the next).
        let shared = Shared::new();
        cut(&shared, false);
        assert!(shared.stale.load(Ordering::Relaxed));
        let shared = Shared::new();
        cut(&shared, true);
        assert!(
            !shared.stale.load(Ordering::Relaxed),
            "playing, it plays on into the new audio"
        );
    }

    /// Applies `target` to `frames` mono frames of 1.0, returning each frame's level.
    fn run(level: &mut Level, frames: usize, target: f32) -> Vec<f32> {
        let mut samples = vec![1.0; frames];
        level.apply(&mut samples, 1, target);
        samples
    }

    #[test]
    fn a_new_track_ramps_quickly_to_its_gain() {
        // 1000 Hz: the ramp moves 0.1 a frame (a whole 1.0 in 10 ms).
        let mut level = Level::new(1000);
        level.jump(1.0);
        level.next_track();
        let heard = run(&mut level, 12, 0.5);
        assert!((heard[1] - 0.8).abs() < 1e-6, "{heard:?}");
        assert_eq!(heard[4..], [0.5; 8]);
    }

    #[test]
    fn a_measured_gain_fades_in_over_the_fade_length() {
        let mut level = Level::new(1000);
        level.jump(1.0);
        level.fade(0.5);
        let frames = MEASURED_FADE.as_millis() as usize;
        let heard = run(&mut level, frames + 10, 0.5);
        let steps = heard.windows(2).map(|w| (w[1] - w[0]).abs());
        assert!(
            steps.fold(0.0, f32::max) <= 0.5 / frames as f32 + 1e-6,
            "no jumps"
        );
        assert!(
            (heard[frames / 2 - 1] - 0.75).abs() < 0.01,
            "linear: {}",
            heard[frames / 2 - 1]
        );
        assert!(heard[frames - 2] > 0.5, "still fading just before the end");
        // Within a frame of the length: the steps add up in floating point.
        assert_eq!(heard[frames..], [0.5; 10], "then holds the measured level");
    }

    #[test]
    fn a_new_track_or_seek_mid_fade_ends_the_fade() {
        let mut level = Level::new(1000);
        level.jump(1.0);
        level.fade(0.5);
        run(&mut level, 100, 0.5);
        level.jump(0.8);
        assert_eq!(
            run(&mut level, 3, 0.8),
            [0.8; 3],
            "a loaded track starts at its gain"
        );

        level.fade(0.4);
        run(&mut level, 100, 0.4);
        level.settle(0.4);
        assert_eq!(
            run(&mut level, 3, 0.4),
            [0.4; 3],
            "a seek lands on the target"
        );

        level.fade(1.0);
        run(&mut level, 100, 1.0);
        level.next_track();
        let heard = run(&mut level, 12, 0.6);
        assert_eq!(
            heard[9..],
            [0.6; 3],
            "the next track ramps quickly from where the fade was"
        );
    }
}
