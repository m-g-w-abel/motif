//! Keeps the audio output in step with the [`Player`]: loads what it should
//! be playing, preloads what comes next, follows seeks, pause and volume, and
//! reports back what the listener actually hears.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use protocol::{ListenSync, PlaybackStatus, ReplayGain};
use tokio::sync::mpsc::UnboundedSender;

use crate::{
    Playable, Player, Resolver, Source, StreamState,
    audio::{Audio, AudioEvent, decoder::Plugin},
    follow::{Follower, Step, Target},
};

/// Larger differences between the player's clock and the audio output are
/// corrected (and published).
const MAX_DRIFT: Duration = Duration::from_millis(150);

/// The volume factor while ducked: about -13 dB on the cubic volume curve.
const DUCKED: f32 = 0.6;

pub struct Output {
    /// Opened on first use and dropped if the device fails.
    audio: Option<Audio>,
    /// The device `audio` was opened on.
    device: Option<String>,
    events: UnboundedSender<AudioEvent>,
    /// Shared with the decode thread, which reads it for every file it opens.
    plugins: Arc<Mutex<Vec<&'static Plugin>>>,
    /// Token, queue item and ReplayGain factor of what is loaded.
    loaded: Option<(u64, u64, f32)>,
    /// What is preloaded to follow it.
    preloaded: Option<Preloaded>,
    /// The player's seek count when the output last followed it.
    seeks: u64,
    underruns: u64,
    /// Whether a visualiser wants [`Output::bands`].
    tap: bool,
    /// Whether another app is talking over us ([`crate::Engine::duck`]).
    ducked: bool,
    /// Keeping in step with another engine ([`crate::Engine::follow`]).
    follower: Option<Follower>,
    /// The speed the audio was last told; `None`: as the files are.
    speed: Option<f64>,
}

struct Preloaded {
    token: u64,
    item: u64,
    path: Source,
    tags: ReplayGain,
    gain: f32,
}

/// A ReplayGain adjustment as a linear factor.
fn factor(db: Option<f32>) -> f32 {
    db.map_or(1.0, |db| 10f32.powf(db / 20.0))
}

impl Output {
    pub fn new(events: UnboundedSender<AudioEvent>) -> Self {
        Self {
            audio: None,
            device: None,
            events,
            plugins: Arc::default(),
            loaded: None,
            preloaded: None,
            seeks: 0,
            underruns: 0,
            tap: false,
            ducked: false,
            follower: None,
            speed: None,
        }
    }

    /// Follows `target` (`None`: stops following). Returns whether the
    /// target's entry is new.
    pub fn follow(&mut self, target: Option<Target>, now: Instant) -> bool {
        let Some(target) = target else {
            self.follower = None;
            return false;
        };
        let follower = self.follower.get_or_insert_default();
        let new = follower.target().is_none_or(|t| t.entry != target.entry);
        follower.retarget(target, now);
        new
    }

    /// Whether it is paused here while the engine followed plays on.
    pub fn held(&self) -> bool {
        self.follower.as_ref().is_some_and(Follower::held)
    }

    /// While following: playback here went from `before` to `after` at the
    /// user's word, so a pause holds here (the other engine plays on) and
    /// playing again rejoins it.
    pub fn transport_changed(&mut self, before: PlaybackStatus, after: PlaybackStatus) {
        let Some(follower) = &mut self.follower else {
            return;
        };
        let playing = |s| s == PlaybackStatus::Playing;
        if playing(before) != playing(after) {
            follower.hold(!playing(after));
        }
    }

    /// Whether it follows an engine that is paused.
    pub fn follows_paused(&self) -> bool {
        let target = self.follower.as_ref().and_then(Follower::target);
        target.is_some_and(|t| !t.playing)
    }

    /// How in step it is with what it follows, while following.
    pub fn sync(&self, now: Instant) -> Option<ListenSync> {
        let heard = self.heard(now).map(|(position, _)| position);
        Some(self.follower.as_ref()?.sync(heard, now))
    }

    /// What the listener hears now of the loaded track, and the output
    /// latency the device reports.
    pub fn heard(&self, now: Instant) -> Option<(Duration, Duration)> {
        let (audio, (token, _, _)) = (self.audio.as_ref()?, self.loaded?);
        let (head, latency) = audio.heard_at(now)?;
        (head.token == token).then_some((head.position, latency))
    }

    /// Makes the output match the player after it changed.
    pub fn reconcile(&mut self, player: &mut Player, resolver: &dyn Resolver, now: Instant) {
        if let Ok(mut plugins) = self.plugins.lock() {
            *plugins = player.decoders();
        }
        if self.audio.is_some() && self.device.as_deref() != player.output() {
            // Switch devices: reopen below and carry on from the current position.
            self.audio = None;
            self.loaded = None;
            self.preloaded = None;
        }
        let wanted = match (player.current_item(), player.playable()) {
            (Some(item), Some(Playable::File(path, tags)))
                if player.status() != PlaybackStatus::Stopped =>
            {
                Some((item.id, path.clone(), factor(player.gain_db(tags, false))))
            }
            _ => None,
        };
        let Some((item, mut path, gain)) = wanted else {
            if let Some(audio) = &mut self.audio {
                if self.loaded.take().is_some() {
                    audio.stop();
                }
                // Stopped or ended: a running stream would keep waking the device (#254).
                audio.set_playing(false);
            }
            self.preloaded = None;
            return;
        };

        if self.audio.is_none() {
            let device = player.output().map(str::to_string);
            let started = Instant::now();
            let opened = Audio::open(device.clone(), self.events.clone(), self.plugins.clone());
            tracing::debug!(took = ?started.elapsed(), "audio open");
            match opened {
                Ok(mut audio) => {
                    audio.set_tap(self.tap);
                    self.audio = Some(audio);
                    self.device = device;
                    // A new output plays as the files are till told otherwise.
                    self.speed = None;
                }
                Err(reason) => {
                    player.no_output(item, format!("no audio output: {reason}"), now);
                    return;
                }
            }
        }
        let Some(audio) = &mut self.audio else { return };
        let speed = self.follower.as_ref().map(|_| self.speed.unwrap_or(1.0));
        if speed.is_some() != self.speed.is_some() {
            audio.set_speed(speed);
            self.speed = speed;
        }
        let start = match &mut self.follower {
            Some(follower) if player.status() == PlaybackStatus::Playing => follower.start(now),
            _ => None,
        };
        if let Some((position, _)) = start {
            player.sync_position(position, now);
        }

        if self.loaded.map(|(_, i, _)| i) != Some(item) {
            // Skipped to the preloaded track: its stream, connected and knowing how it comes.
            if let Some(next) = self
                .preloaded
                .take_if(|next| next.item == item && next.path == path)
            {
                path = next.path.clone();
                player.preloaded(item, Playable::File(next.path, next.tags));
            }
            let at = start.map(|(_, at)| at);
            let token = audio.load(item, path, (player.position(now), at), gain);
            self.loaded = Some((token, item, gain));
            self.preloaded = None;
            self.seeks = player.seeks();
        } else if let Some((position, at)) = start {
            audio.seek(position, Some(at));
            self.seeks = player.seeks();
        } else if self.seeks != player.seeks() {
            audio.seek(player.position(now), None);
            self.seeks = player.seeks();
        }
        if let Some((token, _, sent)) = &mut self.loaded
            && *sent != gain
        {
            audio.set_gain(*token, gain);
            *sent = gain;
        }
        audio.set_playing(player.status() == PlaybackStatus::Playing);
        // On Android the volume is the system media volume (`apps/desktop/src/media.rs`), so no gain of our own.
        let volume = if cfg!(target_os = "android") {
            1.0
        } else {
            player.volume()
        };
        audio.set_volume(if self.ducked { volume * DUCKED } else { volume });

        let upcoming = player
            .upcoming()
            .and_then(|next| match resolver.resolve(&next.track) {
                Ok(Playable::File(path, tags)) => {
                    if player.measures() && tags.track_gain.is_none() {
                        // Measured before it starts; the engine re-resolves once it is.
                        resolver.measure(std::slice::from_ref(&next.track));
                    }
                    Some((next.id, path, tags, factor(player.gain_db(&tags, true))))
                }
                _ => None,
            });
        match upcoming {
            Some((item, path, tags, gain)) => match &mut self.preloaded {
                Some(next) if next.item == item && next.path == path => {
                    // Measured since it was preloaded: the player takes these tags when it starts.
                    next.tags = tags;
                    if next.gain != gain {
                        audio.set_gain(next.token, gain);
                        next.gain = gain;
                    }
                }
                _ => {
                    let token = audio.preload(item, path.clone(), gain);
                    self.preloaded = Some(Preloaded {
                        token,
                        item,
                        path,
                        tags,
                        gain,
                    });
                }
            },
            None => {
                if self.preloaded.take().is_some() {
                    audio.clear_preload();
                }
            }
        }
    }

    /// Follows what the listener hears: gapless moves to the next track, the
    /// end of the queue, and clock drift. Returns whether the player changed.
    pub fn poll(&mut self, player: &mut Player, now: Instant) -> bool {
        let (Some(audio), Some((token, _, _))) = (&self.audio, self.loaded) else {
            return false;
        };
        let Some(head) = audio.playhead() else {
            return false;
        };
        let underruns = audio.underruns();
        if underruns > self.underruns && !head.ended {
            tracing::warn!(
                count = underruns - self.underruns,
                "audio underrun: decoding fell behind"
            );
        }
        self.underruns = underruns;
        match heard(
            head.token,
            token,
            self.preloaded.as_ref().map(|next| next.token),
        ) {
            Heard::Loaded => {}
            Heard::Draining => return false,
            Heard::Preloaded => {
                let Some(next) = self.preloaded.take() else {
                    return false;
                };
                self.loaded = Some((next.token, next.item, next.gain));
                if player.moved_to(next.item, Playable::File(next.path, next.tags), now) {
                    player.sync_position(head.position, now);
                }
                return true;
            }
            Heard::Stale => {
                // A preload the queue no longer wants was already spliced in:
                // reload what the player says is playing.
                self.loaded = None;
                self.preloaded = None;
                return true;
            }
        }
        if player.loading() && head.cut == audio.cut() {
            // The song, or where it was sought to, is heard: the clock starts.
            return player.started(head.position, now);
        }
        if head.ended {
            self.loaded = None;
            player.track_ended(now);
            return true;
        }
        if let Some(follower) = &mut self.follower
            && player.status() == PlaybackStatus::Playing
        {
            match follower.step(head.position, now) {
                Step::Wait => {}
                Step::Start(position, at) => {
                    audio.seek(position, Some(at));
                    player.sync_position(position, now);
                    return true;
                }
                Step::Speed(speed) => {
                    if self.speed != Some(speed) {
                        audio.set_speed(Some(speed));
                        self.speed = Some(speed);
                    }
                }
            }
        }
        if player.position(now).abs_diff(head.position) > MAX_DRIFT {
            player.sync_position(head.position, now);
            return true;
        }
        false
    }

    /// Lowers the output while ducked; applied on the next [`Output::reconcile`].
    pub fn duck(&mut self, ducked: bool) {
        self.ducked = ducked;
    }

    /// Starts or stops collecting audio for [`Output::bands`].
    pub fn set_tap(&mut self, on: bool) {
        self.tap = on;
        if let Some(audio) = &mut self.audio {
            audio.set_tap(on);
        }
    }

    /// Spectrum bands of the audio played since the last call, if any.
    pub fn bands(&mut self) -> Option<Vec<u8>> {
        self.audio.as_mut()?.bands()
    }

    pub fn handle(&mut self, event: AudioEvent, player: &mut Player, now: Instant) {
        match event {
            AudioEvent::Failed { item, reason } => {
                // The current track's stream or the preload's, if it says its device is gone.
                let current = (player.current_item().map(|i| i.id) == Some(item))
                    .then(|| player.playable())
                    .flatten();
                let preloaded = self.preloaded.as_ref().filter(|next| next.item == item);
                let unreachable = current
                    .and_then(|playable| match playable {
                        Playable::File(source, _) => unreachable(source),
                        Playable::Simulated => None,
                    })
                    .or_else(|| preloaded.and_then(|next| unreachable(&next.path)));
                if self.loaded.is_some_and(|(_, i, _)| i == item) {
                    self.loaded = None;
                }
                if self
                    .preloaded
                    .as_ref()
                    .is_some_and(|next| next.item == item)
                {
                    self.preloaded = None;
                }
                match unreachable {
                    Some(from) => player.unreachable(item, from, now),
                    None => player.fail(item, reason, now),
                }
            }
            AudioEvent::Decoded {
                item,
                format,
                skipped,
            } => player.decoded(item, format, skipped),
            AudioEvent::Title { item, title } => player.live_title(item, title),
            AudioEvent::DeviceLost(reason) => {
                tracing::warn!(%reason, "audio output lost");
                // Reopened (perhaps on another device) when playback resumes.
                self.audio = None;
                self.loaded = None;
                self.preloaded = None;
                let _ = player.apply(protocol::Command::Pause, now);
            }
        }
    }
}

/// The device a stream's source says it couldn't reach.
fn unreachable(source: &Source) -> Option<String> {
    match source {
        Source::Stream { streamed, .. } => match &*streamed.borrow() {
            Some(StreamState::Unreachable(from)) => Some(from.clone()),
            _ => None,
        },
        Source::File(_) => None,
    }
}

/// What the audible audio is, judged by its token.
#[derive(Debug, PartialEq)]
enum Heard {
    /// What was loaded.
    Loaded,
    /// The preload, spliced in after the loaded track: a gapless move.
    Preloaded,
    /// Audio from before the last load, still draining.
    Draining,
    /// A preload that has since been replaced or dropped.
    Stale,
}

/// Tokens only grow, so older ones are draining audio and newer ones are a
/// preload, wanted or not.
fn heard(audible: u64, loaded: u64, preloaded: Option<u64>) -> Heard {
    if audible == loaded {
        Heard::Loaded
    } else if Some(audible) == preloaded {
        Heard::Preloaded
    } else if audible < loaded {
        Heard::Draining
    } else {
        Heard::Stale
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audible_tokens_are_judged_by_age() {
        assert_eq!(heard(5, 5, Some(6)), Heard::Loaded);
        assert_eq!(heard(6, 5, Some(6)), Heard::Preloaded);
        assert_eq!(heard(3, 5, Some(6)), Heard::Draining);
        // The next track was removed (no preload) or replaced (7) after it was spliced in.
        assert_eq!(heard(6, 5, None), Heard::Stale);
        assert_eq!(heard(6, 5, Some(7)), Heard::Stale);
    }
}
