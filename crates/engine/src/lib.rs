//! The playback engine.
//!
//! [`Engine::spawn`] starts an actor task that owns all player state. Clients
//! talk to it through a cloneable [`Engine`] handle: commands go in over a
//! channel, and state snapshots come out through `watch` channels: one for
//! the transport, one for the queue and one for the context (the list played
//! from), which change rarely but can be big.
//!
//! [`Player`] is the context, queue and transport state machine; [`output`] keeps the
//! audio device in step with it.

pub mod audio;
pub mod follow;
mod output;
mod player;
mod resolve;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use protocol::{Command, ContextKind, PlaybackStatus, PlayerState, QueueItem, TrackRef};
use tokio::sync::{mpsc, oneshot, watch};

use output::Output;

pub use player::{Playback, Player};
pub use resolve::{
    ByteSource, LocalFiles, Observed, Observer, Opened, Opener, Playable, Resolver, Source,
    StreamState, Watch,
};

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum EngineError {
    #[error("no queue item with id {0}")]
    UnknownItem(u64),
    #[error("queue index {0} is out of range")]
    IndexOutOfRange(u32),
    #[error("volume must be between 0 and 1, got {0}")]
    InvalidVolume(f32),
    #[error("unknown or repeated decoder {0:?}")]
    BadDecoder(String),
    #[error("the engine has shut down")]
    Stopped,
}

enum Request {
    Command {
        command: Command,
        reply: oneshot::Sender<Result<(), EngineError>>,
    },
    Playback(oneshot::Sender<Playback>),
    Restore(Box<Playback>),
    Duck(bool),
    Follow(Option<Box<Follow>>),
    Heard(oneshot::Sender<Option<Heard>>),
}

/// Another engine's playback to play in step with ([`Engine::follow`]):
/// its entry `entry`, `track` here, is heard at `position` at `at` (this
/// engine's clock, output latency and any offset taken into account).
#[derive(Debug, Clone, PartialEq)]
pub struct Follow {
    pub entry: u64,
    pub track: TrackRef,
    pub position: std::time::Duration,
    pub at: Instant,
    pub playing: bool,
}

/// What this engine's listener hears at `at` ([`Engine::heard`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Heard {
    pub entry: QueueItem,
    pub position: std::time::Duration,
    pub at: Instant,
    pub playing: bool,
    /// How long audio takes from the engine to the ear, as the device says.
    pub latency: std::time::Duration,
    /// How in step it is with what it follows ([`Engine::follow`]), if it does.
    pub following: Option<protocol::ListenSync>,
}

/// Handle to a running engine. Cheap to clone.
#[derive(Clone)]
pub struct Engine {
    requests: mpsc::Sender<Request>,
    state: watch::Receiver<PlayerState>,
    queue: watch::Receiver<Vec<QueueItem>>,
    context: watch::Receiver<ContextWindow>,
    bands: watch::Sender<Vec<u8>>,
}

/// The part of the context published to clients (see [`Player::context_window`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContextWindow {
    pub offset: u32,
    pub items: Vec<QueueItem>,
}

/// How often the engine follows the audio output (track changes, drift).
const TICK: Duration = Duration::from_millis(100);
/// Handling a change for longer than this is logged (at debug): it holds up the published state.
const SLOW: Duration = Duration::from_millis(50);
/// How often visualiser bands are published while anyone subscribes.
const BANDS_TICK: Duration = Duration::from_millis(33);

impl Engine {
    /// Starts the engine on the current Tokio runtime. `resolver` decides what
    /// on this device plays each queue entry.
    // shortcut: resolving runs on the engine task, fine for local files (it can wait a few seconds for a loudness measurement, #84); streaming sources (phase 8) need it async.
    pub fn spawn(resolver: impl Resolver) -> Self {
        let (requests, mut rx) = mpsc::channel::<Request>(64);
        let mut player = Player::default();
        let (state_tx, state) = watch::channel(snapshot(&player));
        let (queue_tx, queue) = watch::channel(Vec::new());
        let (context_tx, context) = watch::channel(ContextWindow::default());
        let (bands, _) = watch::channel(Vec::new());
        let bands_tx = bands.clone();

        let (audio_tx, mut audio_events) = mpsc::unbounded_channel();
        let mut output = Output::new(audio_tx);

        tokio::spawn(async move {
            let mut tick = tokio::time::interval(TICK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut bands_tick = tokio::time::interval(BANDS_TICK);
            bands_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut tapping = false;
            // The current track's, while it streams: its route changes mid-track.
            let mut streamed: Option<watch::Receiver<_>> = None;
            loop {
                let now = Instant::now();
                let changed = tokio::select! {
                    request = rx.recv() => {
                        match request {
                            None => break,
                            Some(Request::Command { command, reply }) => {
                                tracing::debug!(?command, "engine command");
                                let result = command_now(&mut player, &mut output, command, now);
                                let changed = result.is_ok();
                                let _ = reply.send(result);
                                changed
                            }
                            Some(Request::Playback(reply)) => {
                                let _ = reply.send(player.playback(now));
                                false
                            }
                            Some(Request::Restore(saved)) => {
                                player.restore(*saved, &resolver);
                                true
                            }
                            Some(Request::Duck(ducked)) => {
                                output.duck(ducked);
                                true
                            }
                            Some(Request::Follow(follow)) => {
                                follow_now(&mut player, &mut output, follow.map(|f| *f), now);
                                true
                            }
                            Some(Request::Heard(reply)) => {
                                let now = Instant::now();
                                let heard = player.current_item().map(|entry| {
                                    let (position, latency) = output
                                        .heard(now)
                                        .unwrap_or((player.position(now), Duration::ZERO));
                                    Heard {
                                        entry: entry.clone(),
                                        position,
                                        at: now,
                                        playing: player.status() == PlaybackStatus::Playing,
                                        latency,
                                        following: output.sync(now),
                                    }
                                });
                                let _ = reply.send(heard);
                                false
                            }
                        }
                    }
                    Some(event) = audio_events.recv() => {
                        output.handle(event, &mut player, now);
                        true
                    }
                    _ = tick.tick() => {
                        // `now` was taken before waiting for the tick: following needs it exact.
                        let now = Instant::now();
                        // Subscribers are noticed within a tick; the tap costs nothing without them.
                        let wanted = bands_tx.receiver_count() > 0;
                        if wanted != tapping {
                            tapping = wanted;
                            output.set_tap(wanted);
                            bands_tick.reset();
                        }
                        let measured = resolver.measured();
                        if measured {
                            player.refresh_gain(&resolver);
                        }
                        player.tick(now) | output.poll(&mut player, now) | measured
                    }
                    heard = async { streamed.as_mut()?.changed().await.ok() }, if streamed.is_some() => {
                        if heard.is_none() {
                            streamed = None;
                        }
                        heard.is_some()
                    }
                    _ = bands_tick.tick(), if tapping => {
                        if let Some(bands) = output.bands() {
                            bands_tx.send_replace(bands);
                        }
                        false
                    }
                };
                if changed {
                    // Repeat while a failure moves playback on to another entry;
                    // `fail` stops once every entry has failed.
                    let started = Instant::now();
                    loop {
                        player.resolve_current(&resolver, now);
                        let resolved = started.elapsed();
                        let current = player.current_item().map(|item| item.id);
                        output.reconcile(&mut player, &resolver, now);
                        if started.elapsed() > SLOW {
                            tracing::debug!(?resolved, reconciled = ?started.elapsed(), "slow change");
                        }
                        if player.current_item().map(|item| item.id) == current {
                            break;
                        }
                    }
                    // Entries first, so a state never points into a queue
                    // or context subscribers haven't seen.
                    context_tx.send_if_modified(|window| {
                        let (offset, items) = player.context_window();
                        let modified =
                            window.offset as usize != offset || window.items.as_slice() != items;
                        if modified {
                            *window = ContextWindow {
                                offset: offset as u32,
                                items: items.to_vec(),
                            };
                        }
                        modified
                    });
                    queue_tx.send_if_modified(|queue| {
                        let modified = queue.as_slice() != player.queue();
                        if modified {
                            *queue = player.queue().to_vec();
                        }
                        modified
                    });
                    match player.streamed() {
                        Some(now) if !streamed.as_ref().is_some_and(|s| s.same_channel(now)) => {
                            let mut now = now.clone();
                            now.mark_unchanged();
                            streamed = Some(now);
                        }
                        Some(_) => {}
                        None => streamed = None,
                    }
                    state_tx.send_replace(snapshot(&player));
                }
            }
            tracing::debug!("engine stopped");
        });

        Self {
            requests,
            state,
            queue,
            context,
            bands,
        }
    }

    /// Applies a command and waits for the engine to accept or reject it.
    pub async fn send(&self, command: Command) -> Result<(), EngineError> {
        let (reply, response) = oneshot::channel();
        self.request(Request::Command { command, reply }).await?;
        response.await.map_err(|_| EngineError::Stopped)?
    }

    /// Where playback is, to save for [`Self::restore`].
    pub async fn playback(&self) -> Result<Playback, EngineError> {
        let (reply, response) = oneshot::channel();
        self.request(Request::Playback(reply)).await?;
        response.await.map_err(|_| EngineError::Stopped)
    }

    /// Goes back to saved playback, paused (see [`Player::restore`]).
    pub async fn restore(&self, saved: Playback) -> Result<(), EngineError> {
        self.request(Request::Restore(Box::new(saved))).await
    }

    /// Lowers the output while another app talks over it (Android's
    /// navigation prompts). The state's volume, the user's, doesn't change.
    pub async fn duck(&self, ducked: bool) -> Result<(), EngineError> {
        self.request(Request::Duck(ducked)).await
    }

    /// Plays in step with another engine (listen-along, #333): its track, at
    /// its position, paused or playing as it is, with the speed nudged to
    /// stay within milliseconds of it. Repeat it whenever the other engine
    /// is heard of; `None` stops following and leaves playback as it is.
    pub async fn follow(&self, follow: Option<Follow>) -> Result<(), EngineError> {
        self.request(Request::Follow(follow.map(Box::new))).await
    }

    /// What the listener hears now, and when that is, to the millisecond.
    pub async fn heard(&self) -> Result<Option<Heard>, EngineError> {
        let (reply, response) = oneshot::channel();
        self.request(Request::Heard(reply)).await?;
        response.await.map_err(|_| EngineError::Stopped)
    }

    async fn request(&self, request: Request) -> Result<(), EngineError> {
        self.requests
            .send(request)
            .await
            .map_err(|_| EngineError::Stopped)
    }

    /// The most recent state snapshot.
    pub fn state(&self) -> PlayerState {
        self.state.borrow().clone()
    }

    /// A receiver that is notified on every state change.
    pub fn subscribe(&self) -> watch::Receiver<PlayerState> {
        self.state.clone()
    }

    /// A receiver that is notified when the queue changes.
    pub fn subscribe_queue(&self) -> watch::Receiver<Vec<QueueItem>> {
        self.queue.clone()
    }

    /// A receiver that is notified when the published part of the context changes.
    pub fn subscribe_context(&self) -> watch::Receiver<ContextWindow> {
        self.context.clone()
    }

    /// Spectrum bands of what is playing (see [`audio::bands`]), about 30
    /// times a second while playing. They are only computed while a receiver
    /// is alive, so drop it when the visualiser hides.
    pub fn subscribe_bands(&self) -> watch::Receiver<Vec<u8>> {
        self.bands.subscribe()
    }
}

/// Applies a command of the user's. While following, a pause holds here
/// only and playing again rejoins (#334).
fn command_now(
    player: &mut Player,
    output: &mut Output,
    command: Command,
    now: Instant,
) -> Result<(), EngineError> {
    let before = player.status();
    player.apply(command, now)?;
    output.transport_changed(before, player.status());
    // The other engine is paused: nothing to play along to till it plays.
    if output.follows_paused() && player.status() == PlaybackStatus::Playing {
        player.apply(Command::Pause, now)?;
    }
    Ok(())
}

/// Makes the player play what is followed: its track as the context, paused
/// or playing, with the output keeping in step.
fn follow_now(player: &mut Player, output: &mut Output, follow: Option<Follow>, now: Instant) {
    let Some(follow) = follow else {
        output.follow(None, now);
        return;
    };
    let target = follow::Target {
        entry: follow.entry,
        position: follow.position,
        at: follow.at,
        playing: follow.playing,
    };
    let new = output.follow(Some(target), now);
    let ended = player.status() == PlaybackStatus::Stopped;
    if new || ended || player.current_item().map(|i| &i.track) != Some(&follow.track) {
        let _ = player.apply(
            Command::SetContext {
                tracks: vec![follow.track],
                start: Some(0),
                kind: ContextKind::List,
                label: None,
            },
            now,
        );
    }
    let playing = player.status() == PlaybackStatus::Playing;
    // Paused here, it stays so while the other engine plays on.
    let wanted = follow.playing && !output.held();
    if wanted != playing {
        let command = if wanted {
            Command::Play
        } else {
            Command::Pause
        };
        let _ = player.apply(command, now);
    }
}

fn snapshot(player: &Player) -> PlayerState {
    player.snapshot(Instant::now(), wall_clock_ms())
}

/// The clock `PlayerState::sampled_at_ms` is measured on (Unix ms).
pub fn wall_clock_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{PlaybackStatus, TrackRef};

    /// A guest's pause while listening along (#334): only this device goes
    /// quiet, the host's music keeps going, and Play rejoins it.
    #[test]
    fn a_pause_while_following_holds_here_till_play() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (mut player, mut output) = (Player::default(), Output::new(tx));
        let t0 = Instant::now();
        let follow = |at: Instant, ms: u64| Follow {
            entry: 7,
            track: TrackRef {
                source: "demo".into(),
                id: "/a.flac".into(),
                ..Default::default()
            },
            position: Duration::from_millis(ms),
            at,
            playing: true,
        };
        follow_now(&mut player, &mut output, Some(follow(t0, 0)), t0);
        assert_eq!(player.status(), PlaybackStatus::Playing);

        command_now(&mut player, &mut output, Command::Pause, t0).unwrap();
        let later = t0 + Duration::from_secs(5);
        // The host is told of again, still playing: this device stays paused.
        follow_now(&mut player, &mut output, Some(follow(later, 5_000)), later);
        assert_eq!(player.status(), PlaybackStatus::Paused);
        assert_eq!(output.sync(later), Some(protocol::ListenSync::PausedHere));

        command_now(&mut player, &mut output, Command::Play, later).unwrap();
        follow_now(&mut player, &mut output, Some(follow(later, 5_000)), later);
        assert_eq!(player.status(), PlaybackStatus::Playing);
        assert_eq!(output.sync(later), Some(protocol::ListenSync::Buffering));
    }

    /// Play while the host is paused: nothing to play along to yet, so it
    /// stays quiet (no stray audio) and starts in step with the host's Play.
    #[test]
    fn play_while_the_host_is_paused_waits_for_the_host() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (mut player, mut output) = (Player::default(), Output::new(tx));
        let t0 = Instant::now();
        let follow = |playing: bool| Follow {
            entry: 7,
            track: TrackRef {
                source: "demo".into(),
                id: "/a.flac".into(),
                ..Default::default()
            },
            position: Duration::from_secs(5),
            at: t0,
            playing,
        };
        follow_now(&mut player, &mut output, Some(follow(true)), t0);
        command_now(&mut player, &mut output, Command::Pause, t0).unwrap();
        follow_now(&mut player, &mut output, Some(follow(false)), t0);
        command_now(&mut player, &mut output, Command::Play, t0).unwrap();
        assert_eq!(player.status(), PlaybackStatus::Paused, "stray audio");
        assert!(!output.held(), "the hold is released");
        follow_now(&mut player, &mut output, Some(follow(true)), t0);
        assert_eq!(player.status(), PlaybackStatus::Playing);
    }

    #[tokio::test]
    async fn commands_update_published_state() {
        let engine = Engine::spawn(LocalFiles);
        let mut updates = engine.subscribe();

        engine
            .send(Command::Enqueue {
                tracks: vec![TrackRef {
                    source: "demo".into(),
                    id: "/a.flac".into(),
                    ..Default::default()
                }],
            })
            .await
            .unwrap();
        engine.send(Command::Play).await.unwrap();

        updates.changed().await.unwrap();
        let state = engine.state();
        assert_eq!(state.status, PlaybackStatus::Playing);
        assert_eq!(state.current.unwrap().track.id, "/a.flac");
        assert!(
            engine.subscribe_queue().borrow().is_empty(),
            "it left the queue to play"
        );
    }

    #[tokio::test]
    async fn queue_is_published_only_when_it_changes() {
        let engine = Engine::spawn(LocalFiles);
        let mut queue = engine.subscribe_queue();
        let mut states = engine.subscribe();
        engine
            .send(Command::Enqueue {
                tracks: vec![TrackRef::default()],
            })
            .await
            .unwrap();
        queue.changed().await.unwrap();
        states.changed().await.unwrap();
        states.mark_unchanged();
        engine
            .send(Command::SetVolume { volume: 0.5 })
            .await
            .unwrap();
        // The state goes out after the queue would have.
        states.changed().await.unwrap();
        assert!(!queue.has_changed().unwrap());
    }

    #[tokio::test]
    async fn rejected_commands_return_errors() {
        let engine = Engine::spawn(LocalFiles);
        assert_eq!(
            engine.send(Command::PlayItem { item_id: 42 }).await,
            Err(EngineError::UnknownItem(42))
        );
    }
}
