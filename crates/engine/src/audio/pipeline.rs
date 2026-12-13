//! Turns decoders into a continuous stream in the output's format, and keeps
//! track of which track and position each output frame belongs to. Nothing
//! here touches the audio device, so it is tested directly.

use std::{collections::VecDeque, time::Duration};

use rubato::{
    Adjustable, Async, Fft, FixedAsync, FixedSync, Indexing, Resampler,
    SincInterpolationParameters, WindowFunction, audioadapter_buffers::direct::InterleavedSlice,
};

/// Builds the continuous output stream from decoded blocks: maps channels and
/// resamples to the output rate. One resampler carries on across tracks that
/// share a sample rate, so they join without the ringing a resampler adds at
/// the edges of a stream. While following another engine (#333) it always
/// resamples, at a speed that can change as it plays.
pub struct Stream {
    out_rate: u32,
    out_channels: usize,
    /// Input rate and resampler, when the input isn't at the output rate.
    resample: Option<(u32, Resample)>,
    /// Output frame where the current run of same-rate input started.
    base: u64,
    /// Output frames the input pushed in that run fills, at the speeds it
    /// was pushed at.
    elapsed: f64,
    rate: u32,
    mapped: Vec<f32>,
    /// Seconds of input per second of output; `Some` while following.
    speed: Option<f64>,
    /// The frame of the last reset, and the frames made since.
    reset_at: u64,
    made: u64,
}

impl Stream {
    pub fn new(out_rate: u32, out_channels: usize) -> Self {
        Self {
            out_rate,
            out_channels,
            resample: None,
            base: 0,
            elapsed: 0.0,
            rate: out_rate,
            mapped: Vec::new(),
            speed: None,
            reset_at: 0,
            made: 0,
        }
    }

    /// The frame after the last one made: where the stream ends once
    /// [`Stream::finish`]ed, exactly (`next_frame` may be a frame off after
    /// speed changes).
    pub fn end_frame(&self) -> u64 {
        self.reset_at + self.made
    }

    /// Starts over at output frame `frame`, e.g. after a flush or seek.
    pub fn reset(&mut self, frame: u64) {
        self.resample = None;
        self.base = frame;
        self.reset_at = frame;
        self.made = 0;
        self.elapsed = 0.0;
        self.rate = self.out_rate;
    }

    /// Plays at `speed` (seconds of input a second) from the next input on,
    /// `None` at the file's own. Turning it on or off takes effect at the
    /// next [`Stream::reset`]; changing it, at once.
    pub fn set_speed(&mut self, speed: Option<f64>) {
        self.speed = speed;
        if let Some((_, resample)) = &mut self.resample {
            resample.set_speed(speed.unwrap_or(1.0));
        }
    }

    /// The speed the next input plays at.
    pub fn speed(&self) -> f64 {
        match &self.resample {
            Some((_, resample)) if !resample.adjustable => 1.0,
            _ => self.speed.unwrap_or(1.0),
        }
    }

    /// The output frame where the next input sample will be heard: where a
    /// track that starts now begins.
    pub fn next_frame(&self) -> u64 {
        self.base + self.elapsed.round() as u64
    }

    /// Converts `samples` (interleaved, `channels` wide, at `rate`) and
    /// appends the result to `out`.
    pub fn push(
        &mut self,
        rate: u32,
        channels: usize,
        samples: &[f32],
        out: &mut Vec<f32>,
    ) -> Result<(), String> {
        if rate != self.rate || (self.speed.is_some() && self.resample.is_none()) {
            // A new run: flush the old resampler's tail first.
            let next = self.next_frame();
            self.finish(out)?;
            self.base = next;
            self.elapsed = 0.0;
            self.rate = rate;
            if rate != self.out_rate || self.speed.is_some() {
                let resample = Resample::new(rate, self.out_rate, self.out_channels, self.speed)?;
                self.resample = Some((rate, resample));
            }
        }
        self.mapped.clear();
        map_channels(samples, channels, self.out_channels, &mut self.mapped);
        let frames = (samples.len() / channels) as f64;
        self.elapsed += frames * f64::from(self.out_rate) / f64::from(rate) / self.speed();
        let before = out.len();
        let pushed = match &mut self.resample {
            Some((_, resample)) => resample.push(&self.mapped, out),
            None => {
                out.extend_from_slice(&self.mapped);
                Ok(())
            }
        };
        self.made += ((out.len() - before) / self.out_channels) as u64;
        pushed
    }

    /// Flushes what the resampler still holds, at the end of the stream.
    pub fn finish(&mut self, out: &mut Vec<f32>) -> Result<(), String> {
        let before = out.len();
        let finished = match self.resample.take() {
            Some((_, mut resample)) => resample.finish(out),
            None => Ok(()),
        };
        // The last chunk's overshoot is cut, perhaps into what came before.
        let change = (out.len() as i64 - before as i64) / self.out_channels as i64;
        self.made = self.made.saturating_add_signed(change);
        finished
    }
}

/// Resampling that trims the resampler's start-up delay and flushes its
/// tail, so output length matches input length exactly (in time) and tracks
/// join without a gap or overlap. Fixed-ratio FFT normally; rubato's `Async`
/// sinc while following, whose ratio can change smoothly (#328: −138 dB
/// THD+N at ±0.5 %, no clicks).
struct Resample {
    inner: Box<dyn Resampler<f32>>,
    adjustable: bool,
    channels: usize,
    /// Output frames a frame of input makes now, and at the file's speed.
    ratio: f64,
    nominal: f64,
    /// Input waiting for a full chunk.
    input: Vec<f32>,
    output: Vec<f32>,
    /// Output frames the input pushed makes, at the ratios it was pushed at.
    expected: f64,
    out_frames: u64,
    delay_left: usize,
}

const CHUNK: usize = 1024;
/// How far the speed may stray from the file's own while following.
pub const MAX_SPEED_CHANGE: f64 = 0.01;

impl Resample {
    fn new(from: u32, to: u32, channels: usize, speed: Option<f64>) -> Result<Self, String> {
        let ratio = f64::from(to) / f64::from(from);
        let inner: Box<dyn Resampler<f32>> = match speed {
            None => Box::new(
                Fft::new(
                    from as usize,
                    to as usize,
                    CHUNK,
                    channels,
                    FixedSync::Input,
                )
                .map_err(|e| e.to_string())?,
            ),
            Some(speed) => {
                let sinc = SincInterpolationParameters::new(128, WindowFunction::BlackmanHarris2);
                let mut sinc = Async::new_sinc(
                    ratio,
                    1.0 + MAX_SPEED_CHANGE * 1.1,
                    &sinc,
                    CHUNK,
                    channels,
                    FixedAsync::Input,
                )
                .map_err(|e| e.to_string())?;
                sinc.set_resample_ratio_relative(1.0 / speed, false)
                    .map_err(|e| e.to_string())?;
                Box::new(sinc)
            }
        };
        let output = vec![0.0; inner.output_frames_max() * channels];
        let delay_left = inner.output_delay();
        Ok(Self {
            adjustable: inner.is_adjustable(),
            inner,
            channels,
            ratio: ratio / speed.unwrap_or(1.0),
            nominal: ratio,
            input: Vec::new(),
            output,
            expected: 0.0,
            out_frames: 0,
            delay_left,
        })
    }

    /// Changes the speed, ramping to it over the next chunk.
    fn set_speed(&mut self, speed: f64) {
        let Some(adjustable) = self.inner.as_adjustable() else {
            return;
        };
        if adjustable
            .set_resample_ratio_relative(1.0 / speed, true)
            .is_ok()
        {
            self.ratio = self.nominal / speed;
        }
    }

    fn push(&mut self, samples: &[f32], out: &mut Vec<f32>) -> Result<(), String> {
        self.expected += (samples.len() / self.channels) as f64 * self.ratio;
        self.input.extend_from_slice(samples);
        let chunk = self.inner.input_frames_next() * self.channels;
        let mut offset = 0;
        while self.input.len() - offset >= chunk {
            self.process(offset, None, out)?;
            offset += chunk;
        }
        self.input.drain(..offset);
        Ok(())
    }

    /// Flushes what is left, padding with silence, until the output covers
    /// all the input.
    fn finish(&mut self, out: &mut Vec<f32>) -> Result<(), String> {
        let expected = self.expected.round() as u64;
        let mut partial = self.input.len() / self.channels;
        while self.out_frames < expected {
            self.input
                .resize(self.inner.input_frames_next() * self.channels, 0.0);
            self.process(0, Some(partial), out)?;
            partial = 0;
        }
        // The last chunk overshoots; drop what lies past the real end.
        let extra = (self.out_frames - expected) as usize * self.channels;
        out.truncate(out.len() - extra.min(out.len()));
        self.input.clear();
        Ok(())
    }

    fn process(
        &mut self,
        offset: usize,
        partial: Option<usize>,
        out: &mut Vec<f32>,
    ) -> Result<(), String> {
        let frames_in = self.input.len() / self.channels;
        let input = InterleavedSlice::new(&self.input, self.channels, frames_in)
            .map_err(|e| e.to_string())?;
        let frames_out = self.output.len() / self.channels;
        let mut output = InterleavedSlice::new_mut(&mut self.output, self.channels, frames_out)
            .map_err(|e| e.to_string())?;
        let mut indexing = Indexing::new();
        indexing.input_offset = offset / self.channels;
        indexing.partial_len = partial;
        let (_, produced) = self
            .inner
            .process_into_buffer(&input, &mut output, Some(&indexing))
            .map_err(|e| e.to_string())?;
        let skip = self.delay_left.min(produced);
        self.delay_left -= skip;
        out.extend_from_slice(&self.output[skip * self.channels..produced * self.channels]);
        self.out_frames += (produced - skip) as u64;
        Ok(())
    }
}

/// Maps interleaved audio between channel counts: mono is copied to every
/// output channel; otherwise channels are kept in order, extra input
/// channels dropped and missing ones silent.
// shortcut: drops surround channels instead of downmixing them, add a proper downmix with the DSP work in phase 9.
pub fn map_channels(input: &[f32], from: usize, to: usize, out: &mut Vec<f32>) {
    if from == to {
        out.extend_from_slice(input);
        return;
    }
    for frame in input.chunks_exact(from) {
        for c in 0..to {
            out.push(if from == 1 {
                frame[0]
            } else {
                frame.get(c).copied().unwrap_or(0.0)
            });
        }
    }
}

/// What the listener is hearing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Playhead {
    /// Which load or preload is audible (see [`Timeline::start`]).
    pub token: u64,
    /// The queue item being played.
    pub item: u64,
    pub position: Duration,
    /// Everything queued has been heard and nothing follows.
    pub ended: bool,
    /// The load or seek this is heard after ([`Timeline::cut`]).
    pub cut: u64,
}

#[derive(Debug, Clone, Copy)]
enum Mark {
    Start {
        token: u64,
        item: u64,
        position: Duration,
        /// Seconds of the track a second of output plays.
        speed: f64,
        cut: u64,
    },
    End,
}

/// Where in the output stream each track starts, and where the speed
/// changes, so a count of frames played becomes a track and a position.
#[derive(Debug)]
pub struct Timeline {
    rate: u32,
    marks: VecDeque<(u64, Mark)>,
    /// The speed of what is pushed now.
    speed: f64,
    /// Numbers the latest load or seek: starts from now on follow it.
    pub cut: u64,
}

impl Timeline {
    pub fn new(rate: u32) -> Self {
        Self {
            rate,
            marks: VecDeque::new(),
            speed: 1.0,
            cut: 0,
        }
    }

    /// From output frame `frame` on, the track plays at `speed`.
    pub fn pace(&mut self, frame: u64, speed: f64) {
        self.speed = speed;
        let Some(&(
            start,
            Mark::Start {
                token,
                item,
                position,
                speed: was,
                cut,
            },
        )) = self.marks.back()
        else {
            return;
        };
        let played = frame.saturating_sub(start) as f64 / f64::from(self.rate) * was;
        let position = position + Duration::from_secs_f64(played);
        self.marks.push_back((
            frame.max(start),
            Mark::Start {
                token,
                item,
                position,
                speed,
                cut,
            },
        ));
    }

    /// Forgets everything, e.g. after the buffer was flushed.
    pub fn clear(&mut self) {
        self.marks.clear();
    }

    /// Output frame `frame` is `position` into queue item `item`.
    pub fn start(&mut self, frame: u64, token: u64, item: u64, position: Duration) {
        self.marks.push_back((
            frame,
            Mark::Start {
                token,
                item,
                position,
                speed: self.speed,
                cut: self.cut,
            },
        ));
    }

    /// Nothing follows output frame `frame`.
    pub fn end(&mut self, frame: u64) {
        self.marks.push_back((frame, Mark::End));
    }

    /// What is audible once `played` frames have been heard.
    pub fn playhead(&mut self, played: u64) -> Option<Playhead> {
        // Drop starts that a later, already-reached start replaces.
        while self.marks.len() > 1
            && self.marks[1].0 <= played
            && matches!(self.marks[1].1, Mark::Start { .. })
        {
            self.marks.pop_front();
        }
        let (
            start,
            Mark::Start {
                token,
                item,
                position,
                speed,
                cut,
            },
        ) = *self.marks.front()?
        else {
            return None;
        };
        let end = self
            .marks
            .get(1)
            .filter(|(_, m)| matches!(m, Mark::End))
            .map(|(f, _)| *f);
        let heard = played.min(end.unwrap_or(u64::MAX)).saturating_sub(start);
        Some(Playhead {
            token,
            item,
            position: position
                + Duration::from_secs_f64(heard as f64 / f64::from(self.rate) * speed),
            ended: end.is_some_and(|end| played >= end),
            cut,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::decoder::Decoder;

    /// A sine wave split across decoders, for continuity checks.
    struct Sine {
        rate: u32,
        next: u64,
        end: u64,
    }

    impl Decoder for Sine {
        fn sample_rate(&self) -> u32 {
            self.rate
        }
        fn channels(&self) -> usize {
            1
        }
        fn decode(&mut self, out: &mut Vec<f32>) -> Result<bool, String> {
            let n = (self.end - self.next).min(4096);
            for i in self.next..self.next + n {
                out.push((i as f32 * 440.0 * std::f32::consts::TAU / self.rate as f32).sin() * 0.5);
            }
            self.next += n;
            Ok(self.next < self.end)
        }
        fn seek(&mut self, to: Duration) -> Result<Duration, String> {
            self.next = (to.as_secs_f64() * f64::from(self.rate)) as u64;
            Ok(to)
        }
    }

    /// Runs decoders back to back through one stream, as the decode thread does.
    fn play(decoders: Vec<Sine>, out_rate: u32, out_channels: usize) -> (Vec<f32>, Vec<u64>) {
        let mut stream = Stream::new(out_rate, out_channels);
        let (mut out, mut starts, mut block) = (Vec::new(), Vec::new(), Vec::new());
        for mut decoder in decoders {
            starts.push(stream.next_frame());
            loop {
                block.clear();
                let more = decoder.decode(&mut block).unwrap();
                stream
                    .push(decoder.sample_rate(), decoder.channels(), &block, &mut out)
                    .unwrap();
                if !more {
                    break;
                }
            }
        }
        stream.finish(&mut out).unwrap();
        (out, starts)
    }

    #[test]
    fn resampling_keeps_length_exact() {
        let (out, _) = play(
            vec![Sine {
                rate: 44_100,
                next: 0,
                end: 44_100,
            }],
            48_000,
            2,
        );
        assert_eq!(out.len(), 48_000 * 2);
    }

    #[test]
    fn halves_of_a_sine_join_without_a_click() {
        for rate in [48_000, 44_100] {
            let halves = vec![
                Sine {
                    rate,
                    next: 0,
                    end: 30_000,
                },
                Sine {
                    rate,
                    next: 30_000,
                    end: 60_000,
                },
            ];
            let (out, starts) = play(halves, 48_000, 1);
            let boundary = starts[1] as usize;
            assert_eq!(
                boundary,
                (30_000.0 * 48_000.0 / f64::from(rate)).round() as usize
            );
            // A clean 440 Hz sine at 0.5 amplitude never steps more than this per sample.
            let max_step = 0.5 * 440.0 * std::f32::consts::TAU / 48_000.0 * 1.2;
            for i in boundary - 64..boundary + 64 {
                let step = (out[i + 1] - out[i]).abs();
                assert!(
                    step < max_step,
                    "rate {rate}: step {step} at {i} (boundary {boundary})"
                );
            }
        }
    }

    /// Following (#333): the speed changes as it plays, smoothly, and the
    /// timeline still says which position each output frame is.
    #[test]
    fn a_changing_speed_keeps_positions_exact_and_joins_smoothly() {
        for rate in [48_000, 44_100] {
            let mut stream = Stream::new(48_000, 1);
            stream.set_speed(Some(1.0));
            let mut timeline = Timeline::new(48_000);
            timeline.pace(0, stream.speed());
            timeline.start(stream.next_frame(), 1, 1, Duration::ZERO);
            let mut sine = Sine {
                rate,
                next: 0,
                end: u64::from(rate) * 3,
            };
            let (mut out, mut block) = (Vec::new(), Vec::new());
            let mut changes = Vec::new();
            for (i, speed) in [1.0, 1.005, 0.995, 1.0].into_iter().enumerate() {
                // Each speed for 3/4 of a second of input.
                while sine.next < u64::from(rate) * 3 / 4 * (i as u64 + 1) {
                    block.clear();
                    sine.decode(&mut block).unwrap();
                    stream.push(rate, 1, &block, &mut out).unwrap();
                }
                stream.set_speed(Some(speed));
                timeline.pace(stream.next_frame(), stream.speed());
                changes.push(stream.next_frame() as usize);
            }
            stream.finish(&mut out).unwrap();
            let made = out.len() as i64;
            assert!(
                (made - stream.next_frame() as i64).abs() <= 2,
                "rate {rate}: {made} frames made, {} counted",
                stream.next_frame()
            );
            assert_eq!(stream.end_frame(), out.len() as u64, "the end is exact");
            // The input was 3 s: the last frame is heard at 3 s.
            let end = timeline.playhead(out.len() as u64).unwrap().position;
            assert!(
                end.abs_diff(Duration::from_secs(3)) < Duration::from_micros(200),
                "rate {rate}: ends at {end:?}"
            );
            // Faster for a while: fewer frames than at the file's speed.
            let plain = 3.0 * 48_000.0;
            assert!((made as f64 - plain).abs() < plain * 0.001, "{made}");
            let max_step = 0.5 * 440.0 * std::f32::consts::TAU / 48_000.0 * 1.2;
            for &at in &changes[..3] {
                for i in at - 2000..at + 2000 {
                    let step = (out[i + 1] - out[i]).abs();
                    assert!(step < max_step, "rate {rate}: step {step} at {i}");
                }
            }
        }
    }

    #[test]
    fn channels_map_up_and_down() {
        let mut out = Vec::new();
        map_channels(&[0.1, 0.2], 1, 2, &mut out);
        assert_eq!(out, [0.1, 0.1, 0.2, 0.2]);
        out.clear();
        map_channels(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 6, 2, &mut out);
        assert_eq!(out, [1.0, 2.0]);
    }

    #[test]
    fn timeline_follows_tracks_and_the_end() {
        let mut t = Timeline::new(1000);
        t.start(0, 1, 10, Duration::ZERO);
        t.start(500, 2, 11, Duration::ZERO);
        t.end(800);
        let at = |t: &mut Timeline, played| t.playhead(played).unwrap();
        assert_eq!(at(&mut t, 250).item, 10);
        assert_eq!(at(&mut t, 250).position, Duration::from_millis(250));
        assert_eq!(at(&mut t, 600).token, 2);
        assert_eq!(at(&mut t, 600).position, Duration::from_millis(100));
        assert!(!at(&mut t, 799).ended);
        let end = at(&mut t, 900);
        assert!(end.ended);
        assert_eq!(end.position, Duration::from_millis(300));
    }

    #[test]
    fn the_playhead_says_which_load_or_seek_it_follows() {
        let mut t = Timeline::new(1000);
        t.start(0, 1, 10, Duration::ZERO);
        assert_eq!(t.playhead(100).unwrap().cut, 0);
        t.cut = 3;
        assert_eq!(t.playhead(100).unwrap().cut, 0, "not started there yet");
        t.start(200, 1, 10, Duration::from_secs(60));
        assert_eq!(t.playhead(300).unwrap().cut, 3);
        t.pace(400, 2.0);
        let head = t.playhead(500).unwrap();
        assert_eq!(
            (head.cut, head.position),
            (3, Duration::from_millis(60_400))
        );
    }
}
