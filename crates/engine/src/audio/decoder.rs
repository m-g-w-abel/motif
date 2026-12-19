//! Decoder plugins. Every decoder is compiled in and implements [`Decoder`];
//! for each file the engine tries them in order and uses the first that
//! opens it.

use std::{
    io::Read,
    ops::Range,
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    time::Duration,
};

use super::ogg::Said;
use crate::{Opened, Source};
use symphonia::core::{
    codecs::{
        CodecParameters,
        audio::{AudioCodecParameters, AudioDecoder, well_known::CODEC_ID_OPUS},
    },
    errors::Error as SymError,
    formats::{FormatReader, SeekMode, SeekTo, TrackType, probe::Hint},
    io::MediaSourceStream,
    packet::Packet,
    units::Time,
};

/// What a decoder decodes, for the file info of a song with no library tags (#402).
#[derive(Debug, Clone, PartialEq)]
pub struct Format {
    /// The codec, upper case: "AAC", "OPUS".
    pub codec: String,
    pub sample_rate: u32,
    /// The bitrate the source said it picked.
    pub kbps: Option<u32>,
    /// The stream's size, for its average bitrate.
    pub bytes: Option<u64>,
}

/// A decoded audio stream.
pub trait Decoder: Send {
    fn sample_rate(&self) -> u32;
    /// What it decodes, where it knows.
    fn format(&self) -> Option<Format> {
        None
    }
    fn channels(&self) -> usize;
    /// Appends the next block of interleaved samples to `out`. Returns false
    /// at the end of the stream.
    fn decode(&mut self, out: &mut Vec<f32>) -> Result<bool, String>;
    /// Moves to `to` and returns the position actually reached.
    fn seek(&mut self, to: Duration) -> Result<Duration, String>;
    /// The parts of its source it leaves out, in order (#409): its own time,
    /// which it decodes and seeks in, runs with them taken out, and so does
    /// the song's length.
    fn skipped(&self) -> &[Range<Duration>] {
        &[]
    }
    /// What a live stream says it is playing now (radio's "artist - title").
    fn title(&self) -> Option<Live> {
        None
    }
}

/// `listed`, the length of a source, with `skipped` (in order, apart) taken out.
pub fn shortened(listed: Duration, skipped: &[Range<Duration>]) -> Duration {
    // Lengths are listed in whole seconds: a part ending in the last one runs to the end.
    let end = |r: &Range<Duration>| match r.end + Duration::from_secs(1) > listed {
        true => listed,
        false => r.end,
    };
    let cut: Duration = (skipped.iter())
        .map(|r| end(r).saturating_sub(r.start))
        .sum();
    listed.saturating_sub(cut)
}

/// A decoder implementation the engine can pick for a file.
pub struct Plugin {
    pub name: &'static str,
    pub open: fn(&Source) -> Result<Box<dyn Decoder>, String>,
}

pub const SYMPHONIA: Plugin = Plugin {
    name: "symphonia",
    open: |path| Ok(Box::new(Symphonia::open(path)?)),
};

pub const OPUS: Plugin = Plugin {
    name: "libopus",
    open: |path| Ok(Box::new(Opus::open(path)?)),
};

pub const FFMPEG: Plugin = Plugin {
    name: "ffmpeg",
    open: |source| match source {
        Source::File(path) => Ok(Box::new(Ffmpeg::open(path)?)),
        // shortcut: FFmpeg reads files only; feed it a stream on stdin if a format only it plays must stream.
        Source::Stream { .. } => Err("plays files on this device only".into()),
    },
};

/// Every plugin built for this platform, in the default order: specialised
/// decoders first, FFmpeg last as the catch-all.
pub fn all() -> Vec<&'static Plugin> {
    let mut plugins = vec![&OPUS, &SYMPHONIA];
    // Android can't run a separate FFmpeg program.
    if cfg!(not(target_os = "android")) {
        plugins.push(&FFMPEG);
    }
    plugins
}

/// Opens `source` with the first plugin in `plugins` that can, unless it
/// comes decoded. The error lists why each one couldn't.
pub fn open(source: &Source, plugins: &[&Plugin]) -> Result<Box<dyn Decoder>, String> {
    if let Source::Stream { open, .. } = source
        && let Opened::Decoded(decoder) = open().map_err(|e| e.to_string())?
    {
        return Ok(decoder);
    }
    let mut reasons = Vec::new();
    for plugin in plugins {
        match (plugin.open)(source) {
            Ok(decoder) => return Ok(decoder),
            Err(reason) => reasons.push(format!("{}: {reason}", plugin.name)),
        }
    }
    Err(reasons.join("; "))
}

/// Pure-Rust decoding of FLAC, MP3, AAC/ALAC, Vorbis, WAV/AIFF/CAF and ADPCM.
pub struct Symphonia {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    rate: u32,
    channels: usize,
    scratch: Vec<f32>,
    format: Option<Format>,
    /// Set for a live stream: it can't seek, and says what plays.
    live: Option<Title>,
}

/// What a live stream says it is playing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Live {
    /// Radio's "artist - title".
    pub text: String,
    /// Its picture's art key, once one is found.
    pub art: Option<String>,
}

/// What a live stream's reader last heard it was playing.
pub type Title = std::sync::Arc<std::sync::Mutex<Option<Live>>>;

/// Opens `source` with Symphonia's container readers and returns the reader,
/// its default audio track, that track's parameters and what a stream said.
type Demuxed = (
    Box<dyn FormatReader>,
    u32,
    AudioCodecParameters,
    Option<Said>,
);

fn demux(source: &Source) -> Result<Demuxed, String> {
    let (file, said) = super::ogg::opened(source).map_err(|e| e.to_string())?;
    let mut hint = Hint::new();
    // A stream has no extension: the probe goes by its content.
    if let Source::File(path) = source
        && let Some(ext) = path.extension().and_then(|e| e.to_str())
    {
        hint.with_extension(ext);
    }
    probe(MediaSourceStream::new(file, Default::default()), hint, said)
}

fn probe(
    stream: MediaSourceStream<'static>,
    hint: Hint,
    said: Option<Said>,
) -> Result<Demuxed, String> {
    let reader = symphonia::default::get_probe()
        .probe(&hint, stream, Default::default(), Default::default())
        .map_err(|e| e.to_string())?;
    let track = reader
        .default_track(TrackType::Audio)
        .ok_or("no audio track")?;
    let Some(CodecParameters::Audio(params)) = &track.codec_params else {
        return Err("no audio codec parameters".into());
    };
    let (id, params) = (track.id, params.clone());
    Ok((reader, id, params, said))
}

/// A stream's [`Format`]; a file has its library's tags instead.
fn format(codec: &str, sample_rate: u32, said: Option<Said>) -> Option<Format> {
    let (bytes, kbps) = said?;
    Some(Format {
        // Symphonia names PCM by its sample layout ("pcm_s16le").
        codec: if codec.starts_with("pcm") {
            "PCM".into()
        } else {
            codec.to_uppercase()
        },
        sample_rate,
        kbps,
        bytes: Some(bytes).filter(|&b| b > 0),
    })
}

/// The next packet of `track_id`, or `None` at the end.
fn next_packet(reader: &mut dyn FormatReader, track_id: u32) -> Result<Option<Packet>, String> {
    loop {
        match reader.next_packet() {
            Ok(Some(packet)) if packet.track_id == track_id => return Ok(Some(packet)),
            Ok(Some(_)) => {}
            Ok(None) => return Ok(None),
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Ok(None);
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Seeks `reader` and returns the position reached.
fn seek_reader(
    reader: &mut dyn FormatReader,
    track_id: u32,
    to: Duration,
) -> Result<Duration, String> {
    let time = Time::try_from_secs_f64(to.as_secs_f64()).ok_or("bad seek time")?;
    let seeked = reader
        .seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time,
                track_id: Some(track_id),
            },
        )
        .map_err(|e| e.to_string())?;
    let time_base = reader
        .tracks()
        .iter()
        .find(|t| t.id == track_id)
        .and_then(|t| t.time_base);
    Ok(time_base
        .and_then(|tb| tb.calc_time(seeked.actual_ts))
        .map_or(to, |t| Duration::from_secs_f64(t.as_secs_f64().max(0.0))))
}

impl Symphonia {
    pub fn open(source: &Source) -> Result<Self, String> {
        Self::new(demux(source)?, None)
    }

    fn new((reader, track_id, params, said): Demuxed, live: Option<Title>) -> Result<Self, String> {
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&params, &Default::default())
            .map_err(|e| e.to_string())?;
        let rate = params.sample_rate.ok_or("unknown sample rate")?;
        let channels = params.channels.as_ref().map_or(0, |c| c.count());
        if channels == 0 {
            return Err("unknown channel layout".into());
        }
        let format = format(decoder.codec_info().short_name, rate, said);
        Ok(Self {
            reader,
            decoder,
            track_id,
            rate,
            channels,
            scratch: Vec::new(),
            format,
            live,
        })
    }
}

/// A reader that can't go back: a radio stream.
struct Endless<R>(R);

impl<R: Read> Read for Endless<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl<R> std::io::Seek for Endless<R> {
    fn seek(&mut self, _: std::io::SeekFrom) -> std::io::Result<u64> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

impl<R: Read + Send + Sync> symphonia::core::io::MediaSource for Endless<R> {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

/// Decodes a live stream (internet radio) read from `stream`, which has no
/// end and no way back: it can't seek. `title` is where the reader keeps
/// what the station says it plays; `kbps` the bitrate it announced.
pub fn live(
    stream: impl Read + Send + Sync + 'static,
    title: Title,
    kbps: Option<u32>,
) -> Result<Box<dyn Decoder>, String> {
    let stream = MediaSourceStream::new(Box::new(Endless(stream)), Default::default());
    let demuxed = probe(stream, Hint::new(), Some((0, kbps)))?;
    Ok(Box::new(Symphonia::new(demuxed, Some(title))?))
}

impl Decoder for Symphonia {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn format(&self) -> Option<Format> {
        self.format.clone()
    }

    fn channels(&self) -> usize {
        self.channels
    }

    fn decode(&mut self, out: &mut Vec<f32>) -> Result<bool, String> {
        loop {
            let Some(packet) = next_packet(self.reader.as_mut(), self.track_id)? else {
                return Ok(false);
            };
            match self.decoder.decode(&packet) {
                Ok(buffer) => {
                    buffer.copy_to_vec_interleaved(&mut self.scratch);
                    out.extend_from_slice(&self.scratch);
                    return Ok(true);
                }
                // A damaged packet costs a few milliseconds of audio, not the track.
                Err(SymError::DecodeError(err)) => tracing::debug!(err, "skipping bad packet"),
                Err(e) => return Err(e.to_string()),
            }
        }
    }

    fn seek(&mut self, to: Duration) -> Result<Duration, String> {
        // No way back on air: a restored or seeked station carries on from now.
        if self.live.is_some() {
            return Ok(Duration::ZERO);
        }
        let reached = seek_reader(self.reader.as_mut(), self.track_id, to)?;
        self.decoder.reset();
        Ok(reached)
    }

    fn title(&self) -> Option<Live> {
        self.live.as_ref()?.lock().ok()?.clone()
    }
}

/// Opus in Ogg: Symphonia's Ogg reader (which knows Opus pre-skip and end
/// trimming) feeding libopus.
pub struct Opus {
    reader: Box<dyn FormatReader>,
    decoder: opus::Decoder,
    track_id: u32,
    channels: usize,
    buffer: Vec<f32>,
    /// Frames still to drop from the start (the stream's pre-skip).
    skip: usize,
    format: Option<Format>,
}

/// Opus always decodes at 48 kHz.
const OPUS_RATE: u32 = 48_000;
/// The longest Opus packet: 120 ms.
const OPUS_MAX_FRAMES: usize = 5760;

impl Opus {
    pub fn open(source: &Source) -> Result<Self, String> {
        let (reader, track_id, params, said) = demux(source)?;
        if params.codec != CODEC_ID_OPUS {
            return Err("not Opus".into());
        }
        let channels = params.channels.as_ref().map_or(0, |c| c.count());
        let layout = match channels {
            1 => opus::Channels::Mono,
            2 => opus::Channels::Stereo,
            // shortcut: surround Opus needs libopus's multistream decoder, FFmpeg plays it until then.
            n => return Err(format!("{n}-channel Opus is not supported")),
        };
        let decoder = opus::Decoder::new(OPUS_RATE, layout).map_err(|e| e.to_string())?;
        // The Ogg reader trims end padding per packet but leaves pre-skip to the decoder.
        let skip = reader
            .tracks()
            .iter()
            .find(|t| t.id == track_id)
            .and_then(|t| t.delay)
            .unwrap_or(0);
        Ok(Self {
            reader,
            decoder,
            track_id,
            channels,
            buffer: vec![0.0; OPUS_MAX_FRAMES * channels],
            skip: skip as usize,
            format: format("opus", OPUS_RATE, said),
        })
    }
}

impl Decoder for Opus {
    fn sample_rate(&self) -> u32 {
        OPUS_RATE
    }

    fn format(&self) -> Option<Format> {
        self.format.clone()
    }

    fn channels(&self) -> usize {
        self.channels
    }

    fn decode(&mut self, out: &mut Vec<f32>) -> Result<bool, String> {
        let Some(packet) = next_packet(self.reader.as_mut(), self.track_id)? else {
            return Ok(false);
        };
        let frames = self
            .decoder
            .decode_float(&packet.data, &mut self.buffer, false)
            .map_err(|e| e.to_string())?;
        let end = frames.saturating_sub(packet.trim_end.get() as usize);
        let start = self.skip.min(end);
        self.skip -= start;
        out.extend_from_slice(&self.buffer[start * self.channels..end * self.channels]);
        Ok(true)
    }

    fn seek(&mut self, to: Duration) -> Result<Duration, String> {
        let reached = seek_reader(self.reader.as_mut(), self.track_id, to)?;
        self.decoder.reset_state().map_err(|e| e.to_string())?;
        // shortcut: no 80 ms pre-roll after a seek, so the first few ms may be slightly off; add it if anyone hears it.
        self.skip = 0;
        Ok(reached)
    }
}

/// Anything else, through an `ffmpeg` process that writes raw samples to a
/// pipe. Its crashes stay in its own process. Seeking restarts it.
pub struct Ffmpeg {
    path: PathBuf,
    rate: u32,
    channels: usize,
    child: Child,
    stdout: ChildStdout,
    /// Bytes read but not yet a whole sample.
    leftover: Vec<u8>,
}

/// `ffmpeg`/`ffprobe` shipped next to Motif's executable, else from the PATH.
fn ffmpeg_tool(name: &str) -> PathBuf {
    let bundled = std::env::current_exe().ok().and_then(|exe| {
        Some(
            exe.parent()?
                .join(name)
                .with_extension(std::env::consts::EXE_EXTENSION),
        )
    });
    bundled
        .filter(|path| path.is_file())
        .unwrap_or_else(|| name.into())
}

fn not_installed(err: std::io::Error) -> String {
    if err.kind() == std::io::ErrorKind::NotFound {
        "FFmpeg is not installed".into()
    } else {
        err.to_string()
    }
}

impl Ffmpeg {
    pub fn open(path: &Path) -> Result<Self, String> {
        let probe = Command::new(ffmpeg_tool("ffprobe"))
            .args([
                "-v",
                "error",
                "-select_streams",
                "a:0",
                "-show_entries",
                "stream=sample_rate,channels",
            ])
            .args(["-of", "csv=p=0"])
            .arg(path)
            .stdin(Stdio::null())
            .output()
            .map_err(not_installed)?;
        let info = String::from_utf8_lossy(&probe.stdout);
        let mut fields = info.trim().split(',');
        let (Some(rate), Some(channels)) = (fields.next(), fields.next()) else {
            let err = String::from_utf8_lossy(&probe.stderr);
            return Err(err
                .lines()
                .last()
                .unwrap_or("no audio stream")
                .trim()
                .to_string());
        };
        let rate: u32 = rate
            .parse()
            .map_err(|_| format!("bad sample rate {rate}"))?;
        let channels: usize = channels
            .parse()
            .map_err(|_| format!("bad channel count {channels}"))?;
        if rate == 0 || channels == 0 {
            return Err("not playable audio".into());
        }
        let (child, stdout) = Self::spawn(path, rate, channels, Duration::ZERO)?;
        Ok(Self {
            path: path.into(),
            rate,
            channels,
            child,
            stdout,
            leftover: Vec::new(),
        })
    }

    fn spawn(
        path: &Path,
        rate: u32,
        channels: usize,
        start: Duration,
    ) -> Result<(Child, ChildStdout), String> {
        let mut child = Command::new(ffmpeg_tool("ffmpeg"))
            .args([
                "-v",
                "error",
                "-nostdin",
                "-ss",
                &format!("{:.3}", start.as_secs_f64()),
                "-i",
            ])
            .arg(path)
            .args([
                "-map",
                "0:a:0",
                "-f",
                "f32le",
                "-ac",
                &channels.to_string(),
                "-ar",
                &rate.to_string(),
                "-",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(not_installed)?;
        let stdout = child.stdout.take().ok_or("no ffmpeg output")?;
        Ok((child, stdout))
    }
}

impl Decoder for Ffmpeg {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn channels(&self) -> usize {
        self.channels
    }

    fn decode(&mut self, out: &mut Vec<f32>) -> Result<bool, String> {
        let mut bytes = std::mem::take(&mut self.leftover);
        let start = bytes.len();
        bytes.resize(start + 64 * 1024, 0);
        let read = self
            .stdout
            .read(&mut bytes[start..])
            .map_err(|e| e.to_string())?;
        bytes.truncate(start + read);
        if read == 0 {
            let status = self.child.wait().map_err(|e| e.to_string())?;
            return if status.success() {
                Ok(false)
            } else {
                Err(format!("ffmpeg failed ({status})"))
            };
        }
        let (samples, rest) = bytes.as_chunks::<4>();
        out.extend(samples.iter().map(|b| f32::from_le_bytes(*b)));
        self.leftover = rest.to_vec();
        Ok(true)
    }

    fn seek(&mut self, to: Duration) -> Result<Duration, String> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        (self.child, self.stdout) = Self::spawn(&self.path, self.rate, self.channels, to)?;
        self.leftover.clear();
        Ok(to)
    }
}

impl Drop for Ffmpeg {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
