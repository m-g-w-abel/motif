//! Listen-along (#333): jam guests play what the host plays, in step with
//! it. On the guest's `/ws` (jam.rs) the host answers [`ClientMessage::Clock`]
//! pings at once, so the guest learns the offset between their clocks
//! NTP-style ([`Clock`]), and, once the guest asks to listen, sends
//! [`Event::Listen`]: the entry, its position heard there and when, on its
//! clock, on every change and every second. The guest's engine plays the
//! song from the host (`motif/files/1`, which lets listening guests in:
//! originals on the LAN, Opus 256 direct, Opus 128 through the relay) so
//! that each position sounds at the same moment ([`engine::Engine::follow`]).
//!
//! The clocks are the monotonic ones the audio plays by, never wall clocks
//! (#328: Node's ran 17.9 ms off the system's).
//!
//! [`ClientMessage::Clock`]: protocol::ClientMessage::Clock
//! [`Event::Listen`]: protocol::Event::Listen

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::LazyLock,
    time::{Duration, Instant},
};

use engine::{Engine, Follow};
use futures_util::{SinkExt, StreamExt};
use library::Library;
use protocol::{
    ClientMessage, Event, JamJoined, JamTicket, LibraryQuery, LibraryTrack, ListenNow,
    ListenStatus, ListenSync, Listening, QueryResult, ServerMessage, TrackRef,
};
use tokio::{io::AsyncWriteExt, sync::mpsc};
use tokio_tungstenite::tungstenite::Message;

use crate::{
    Pairing,
    files::{Outgoing, Song},
};

/// Listeners the host takes through the public relay: it carries about
/// 1 Mbit/s of the host's upload, ~6 guests at Opus 128 (#328, #336). An
/// own relay takes the full 32.
pub(crate) const RELAY_LISTENERS: usize = 5;
/// How often the host tells where it is, between changes.
const TELL_EVERY: Duration = Duration::from_secs(1);
/// How long the host's own audio takes to start after a change (decoding,
/// the device's latency): till then what it hears is still the gap before.
const STARTING: Duration = Duration::from_millis(300);
/// Clock pings: a burst to start with, then a few now and then, keeping
/// the latest [`SAMPLES`] and trusting the [`BEST`] quickest.
const FIRST_PINGS: usize = 40;
const PINGS: usize = 5;
const PING_GAP: Duration = Duration::from_millis(25);
const PINGS_EVERY: Duration = Duration::from_secs(2);
const SAMPLES: usize = 40;
const BEST: usize = 5;
/// How soon playing along is tried again after the host was lost.
const RETRY: Duration = Duration::from_secs(3);

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

/// `at` on the clock listen-along runs by: µs since the engine started.
pub(crate) fn clock_us(at: Instant) -> u64 {
    at.saturating_duration_since(*EPOCH).as_micros() as u64
}

fn instant(us: i64) -> Instant {
    let since = Duration::from_micros(us.unsigned_abs());
    match us >= 0 {
        true => *EPOCH + since,
        false => EPOCH.checked_sub(since).unwrap_or(*EPOCH),
    }
}

/// The offset between another engine's clock and this one's, from pings:
/// each one's round trip and the other clock's time when it answered.
#[derive(Debug, Default)]
pub(crate) struct Clock {
    /// Round trip and offset (µs) of each, newest last.
    samples: VecDeque<(u64, i64)>,
}

impl Clock {
    /// A ping sent at `sent` and answered at `back` (this clock), which
    /// the other clock answered at `there`.
    pub(crate) fn add(&mut self, sent: u64, there: u64, back: u64) {
        let Some(trip) = back.checked_sub(sent) else {
            return;
        };
        // Halfway there, if the way is as long both ways.
        let offset = there as i64 - (sent + trip / 2) as i64;
        if self.samples.len() == SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back((trip, offset));
    }

    /// How far the other clock is ahead of this one (µs): the median of
    /// the quickest answers, which waited least on the way.
    pub(crate) fn offset(&self) -> Option<i64> {
        if self.samples.len() < BEST {
            return None;
        }
        let mut quickest: Vec<_> = self.samples.iter().copied().collect();
        quickest.sort_unstable_by_key(|&(trip, _)| trip);
        let mut offsets: Vec<i64> = quickest[..BEST].iter().map(|&(_, o)| o).collect();
        offsets.sort_unstable();
        Some(offsets[BEST / 2])
    }
}

// The host.

/// Tells a listening guest what plays here, through `out`, on every change
/// and every [`TELL_EVERY`], until `out` closes.
pub(crate) async fn tell(
    engine: Engine,
    library: Option<Library>,
    pairing: Pairing,
    out: mpsc::Sender<ServerMessage>,
) {
    let mut states = engine.subscribe();
    let mut every = tokio::time::interval(TELL_EVERY);
    // The entry whose file was looked up: its id and library details.
    let mut file: Option<(u64, Option<OwnFile>)> = None;
    loop {
        let changed = tokio::select! {
            _ = every.tick() => false,
            changed = states.changed() => if changed.is_err() { return } else { true },
        };
        let Ok(mut heard) = engine.heard().await else {
            return;
        };
        // Moved and playing: told once it is heard there, so the guests
        // start where it really is (a pause is told at once).
        if changed && heard.as_ref().is_some_and(|h| h.playing) {
            tokio::time::sleep(STARTING).await;
            states.mark_unchanged();
            every.reset();
            let Ok(now) = engine.heard().await else {
                return;
            };
            heard = now;
        }
        let now = match heard {
            Some(heard) => {
                let entry = heard.entry.id;
                if file.as_ref().is_none_or(|(e, _)| *e != entry) {
                    let track = heard.entry.track.clone();
                    file = Some((
                        entry,
                        own_file(library.clone(), pairing.store(), track).await,
                    ));
                }
                let own = file.as_ref().and_then(|(_, own)| own.clone());
                if let Some((id, _)) = own {
                    pairing.jam_told(id);
                }
                Some(ListenNow {
                    entry,
                    track: heard.entry.track,
                    file: own.as_ref().map(|(id, _)| *id),
                    details: own.and_then(|(_, details)| details),
                    position_us: heard.position.as_micros() as u64,
                    at_us: clock_us(heard.at),
                    playing: heard.playing,
                })
            }
            None => None,
        };
        let event = Event::Listen { now };
        if out.send(ServerMessage::Event { event }).await.is_err() {
            return;
        }
    }
}

/// A song's library id here, and its details.
type OwnFile = (i64, Option<LibraryTrack>);

/// This engine's library id of `track`, if it plays it from its own files,
/// a linked engine's (passed on from its copy fetched here, #360) or a
/// streaming source (relayed as Opus, #383), and its details.
pub(crate) async fn own_file(
    library: Option<Library>,
    store: crate::files::Store,
    track: TrackRef,
) -> Option<OwnFile> {
    let library = library?;
    tokio::task::spawn_blocking(move || {
        let path = PathBuf::from(&track.id);
        let own = match track.source == "local" && path.is_file() {
            true => Some(path),
            false => library.find(&track),
        };
        let (id, path) = match own.and_then(|path| Some((library.own_id(&path)?, path))) {
            Some((id, path)) => (id, path.to_string_lossy().into_owned()),
            None => match library.copies(&track).into_iter().next() {
                Some((key, id)) => {
                    let path = format!("remote:{key}:{id}");
                    (library.linked_id(&path)?, path)
                }
                // Streamed from a source here (#383), maybe a library song (its id is its path).
                None => {
                    let id = store.stream_id(&library, &track)?;
                    let path = match track.id.starts_with("stream:") {
                        true => track.id.clone(),
                        false => format!("stream:{}:{}", track.source, track.id),
                    };
                    (id, path)
                }
            },
        };
        let paths = vec![path];
        let details = match library.query(LibraryQuery::Lookup { paths }) {
            Ok(QueryResult::Tracks { tracks, .. }) => tracks.into_iter().next(),
            _ => None,
        };
        Some((id, details))
    })
    .await
    .ok()
    .flatten()
}

/// Kinds of a browser guest's audio messages ([`ClientMessage::ListenAudio`]).
const AUDIO_START: u8 = 0;
const AUDIO_PACKETS: u8 = 1;
/// A browser guest's bitrate: Opus 256 as on the LAN or a direct path,
/// 128 through the relay, which carries little (#336).
const fn browser_kbps(relayed: bool) -> u32 {
    if relayed { 128 } else { 256 }
}

/// Song `file` as Opus from `from_ms`, as the binary messages of
/// [`ClientMessage::ListenAudio`] tagged `id`, for a browser guest
/// listening along (through the relay if `relayed`); `Err` if it can't start. Encoded as it is taken, on a
/// thread that stops when the receiver is dropped.
pub(crate) async fn audio(
    library: Library,
    store: crate::files::Store,
    id: u32,
    file: i64,
    from_ms: u64,
    relayed: bool,
) -> Result<mpsc::Receiver<Vec<u8>>, String> {
    let opened = tokio::task::spawn_blocking(move || {
        let song = Song::find(&library, &store, file).ok_or("not in the host's library")?;
        let from = Duration::from_millis(from_ms);
        // shortcut: one the host has as Opus goes at its bitrate, 256 through the relay too; re-encode it if relayed guests stutter.
        Outgoing::open(song, from, browser_kbps(relayed))
    });
    let mut encode = opened.await.map_err(|e| e.to_string())??;
    let (out, messages) = mpsc::channel(2);
    let head = move |kind| [&id.to_be_bytes()[..], &[kind]].concat();
    let mut start = head(AUDIO_START);
    start.push(encode.channels() as u8);
    start.extend_from_slice(&encode.pre_skip().to_be_bytes());
    start.extend_from_slice(&(encode.reached().as_millis() as u32).to_be_bytes());
    tokio::task::spawn_blocking(move || {
        if out.blocking_send(start).is_err() {
            return;
        }
        loop {
            let mut batch = head(AUDIO_PACKETS);
            let ended = match crate::files::fill(&mut encode, &mut batch) {
                Ok(ended) => ended,
                Err(err) => {
                    tracing::debug!(%err, "listen-along: encoding stopped");
                    true
                }
            };
            if out.blocking_send(batch).is_err() || ended {
                return;
            }
        }
    });
    Ok(messages)
}

// The guest.

/// Playing along with another engine's jam, as asked
/// ([`protocol::PairingCommand::ListenAlong`]).
#[derive(Debug, Clone)]
pub(crate) struct Along {
    pub ticket: JamTicket,
    name: String,
    pub offset_ms: i32,
    /// The app's guest token, to join in its place.
    pub token: Option<String>,
    pub status: ListenStatus,
    /// The host's details of the song played along to, as a `jam` track.
    pub details: Option<LibraryTrack>,
}

impl Along {
    pub(crate) fn new(
        ticket: JamTicket,
        name: String,
        offset_ms: i32,
        token: Option<String>,
    ) -> Self {
        Self {
            ticket,
            name,
            offset_ms,
            token,
            status: ListenStatus::Joining,
            details: None,
        }
    }

    pub(crate) fn state(&self) -> Listening {
        Listening {
            host: self.ticket.engine_key.clone(),
            offset_ms: self.offset_ms,
            status: self.status.clone(),
        }
    }

    /// Where the host can be dialled, as its ticket says.
    pub(crate) fn address(&self) -> net::PeerAddr {
        net::PeerAddr {
            direct: self
                .ticket
                .direct
                .iter()
                .filter_map(|a| a.parse().ok())
                .collect(),
            relay: self.ticket.relay.clone(),
        }
    }
}

/// Plays along whenever this engine is asked to, and gives back what it
/// played before when it stops. Never ends.
pub(crate) async fn run(engine: Engine, pairing: Pairing) {
    // The clock starts with the server: anything heard is later.
    LazyLock::force(&EPOCH);
    let mut states = pairing.subscribe();
    loop {
        let Some(along) = pairing.along() else {
            if states.changed().await.is_err() {
                return;
            }
            continue;
        };
        let before = engine.playback().await.ok();
        let ticket = along.ticket.clone();
        let stopped = async {
            while states.changed().await.is_ok() {
                if pairing.along().is_none_or(|a| a.ticket != ticket) {
                    return;
                }
            }
        };
        tokio::pin!(stopped);
        loop {
            tokio::select! {
                result = follow(&engine, &pairing, &along) => {
                    let problem = result.err().unwrap_or_else(|| "the host went".into());
                    tracing::info!(problem, "listen-along: lost the host");
                    pairing.set_along(ListenStatus::Failed { problem });
                    let _ = engine.follow(None).await;
                    let _ = engine.send(protocol::Command::Pause).await;
                }
                () = &mut stopped => break,
            }
            tokio::select! {
                () = tokio::time::sleep(RETRY) => {}
                () = &mut stopped => break,
            }
        }
        let _ = engine.follow(None).await;
        if let Some(before) = before {
            let _ = engine.restore(before).await;
        }
    }
}

/// Joins the host's jam and follows it until the connection ends.
async fn follow(engine: &Engine, pairing: &Pairing, along: &Along) -> Result<(), String> {
    let net = loop {
        if let Some(net) = pairing.net() {
            break net;
        }
        // Started for this, it comes up in a moment.
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let ticket = &along.ticket;
    let conn = net
        .connect(&ticket.engine_key, &along.address(), net::Alpn::Jam)
        .await
        .map_err(|e| format!("can't reach the host: {e}"))?;
    // In the app's place (its token may be new since); the host also knows
    // this device by its key, which the app shares when it joined over iroh.
    let token = pairing.along().and_then(|a| a.token);
    let joined = join(&conn, ticket, &along.name, token).await?;
    let (send, recv) = proven(&conn, &ticket.secret).await?;
    let url = format!("ws://motif/ws?token={}", joined.token);
    let (ws, _) = tokio_tungstenite::client_async(&url, tokio::io::join(recv, send))
        .await
        .map_err(|e| e.to_string())?;
    let (mut sink, mut stream) = ws.split();
    let send = |message: ClientMessage| {
        Message::Text(serde_json::to_string(&message).unwrap_or_default().into())
    };
    sink.send(send(ClientMessage::Listen {
        id: 1,
        listen: true,
    }))
    .await
    .map_err(|e| e.to_string())?;

    let mut clock = Clock::default();
    let (mut pings, mut next_ping) = (FIRST_PINGS, tokio::time::Instant::now());
    let mut ping_id = 1;
    let mut last: Option<ListenNow> = None;
    loop {
        let message = tokio::select! {
            () = tokio::time::sleep_until(next_ping) => {
                ping_id += 1;
                let ping = ClientMessage::Clock { id: ping_id, clock: clock_us(Instant::now()) };
                sink.send(send(ping)).await.map_err(|e| e.to_string())?;
                pings -= 1;
                if pings == 0 {
                    pings = PINGS;
                    next_ping += PINGS_EVERY;
                } else {
                    next_ping += PING_GAP;
                }
                continue;
            }
            message = stream.next() => message,
        };
        let back = clock_us(Instant::now());
        let text = match message {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Close(_)) | Err(_)) | None => return Ok(()),
            _ => continue,
        };
        let Ok(message) = serde_json::from_str::<ServerMessage>(&text) else {
            continue;
        };
        match message {
            ServerMessage::Clock {
                clock: sent,
                host_us,
                ..
            } => {
                let first = clock.offset().is_none();
                clock.add(sent, host_us, back);
                // The clock is known now: what was heard can be followed.
                if first && clock.offset().is_some() {
                    apply(engine, pairing, &ticket.engine_key, last.as_ref(), &clock).await?;
                }
            }
            ServerMessage::Response {
                id: 1,
                error: Some(refused),
            } => return Err(refused),
            ServerMessage::Event {
                event: Event::Listen { now },
            } => {
                last = now;
                apply(engine, pairing, &ticket.engine_key, last.as_ref(), &clock).await?;
            }
            _ => {}
        }
    }
}

/// Follows what the host plays now, once the clocks are matched.
async fn apply(
    engine: &Engine,
    pairing: &Pairing,
    host: &str,
    now: Option<&ListenNow>,
    clock: &Clock,
) -> Result<(), String> {
    let Some(offset) = clock.offset() else {
        return Ok(());
    };
    let Some(now) = now else {
        // Nothing plays there: nothing to be out of step with.
        pairing.set_along(ListenStatus::Along {
            sync: ListenSync::InSync,
        });
        let _ = engine.follow(None).await;
        let _ = engine.send(protocol::Command::Pause).await;
        return Ok(());
    };
    let Some(file) = now.file else {
        pairing.set_along(ListenStatus::Failed {
            problem: "the host plays a song it can't send".into(),
        });
        let _ = engine.follow(None).await;
        let _ = engine.send(protocol::Command::Pause).await;
        return Ok(());
    };
    let manual = pairing.along().map_or(0, |a| a.offset_ms);
    let at = instant(heard_here(now.at_us, offset, manual));
    let track = TrackRef {
        source: "jam".into(),
        id: format!("{host}:{file}"),
        ..now.track.clone()
    };
    let details = now.details.clone().map(|d| LibraryTrack {
        track: track.clone(),
        ..d
    });
    pairing.set_along_details(details);
    let follow = Follow {
        entry: now.entry,
        track,
        position: Duration::from_micros(now.position_us),
        at,
        playing: now.playing,
    };
    engine
        .follow(Some(follow))
        .await
        .map_err(|e| e.to_string())?;
    let heard = engine.heard().await.map_err(|e| e.to_string())?;
    let sync = heard.and_then(|h| h.following);
    pairing.set_along(ListenStatus::Along {
        sync: sync.unwrap_or(ListenSync::Buffering),
    });
    Ok(())
}

/// When the host's `at_us` is to be heard here, on this clock (µs): the
/// host's clock is `offset` µs ahead, and the manual offset (Output delay)
/// moves the sound later where positive.
fn heard_here(at_us: u64, offset: i64, manual_ms: i32) -> i64 {
    at_us as i64 - offset + i64::from(manual_ms) * 1000
}

/// A new stream on the jam connection, the secret sent first.
async fn proven(
    conn: &net::Connection,
    secret: &str,
) -> Result<(net::SendStream, net::RecvStream), String> {
    let (mut send, recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
    send.write_all(secret.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    Ok((send, recv))
}

/// `POST /jam` on the host: joins as `name`.
async fn join(
    conn: &net::Connection,
    ticket: &JamTicket,
    name: &str,
    token: Option<String>,
) -> Result<JamJoined, String> {
    let (send, recv) = proven(conn, &ticket.secret).await?;
    let mut stream = tokio::io::join(recv, send);
    let body = serde_json::to_string(&protocol::JamJoin {
        secret: ticket.secret.clone(),
        name: name.to_owned(),
        token,
    })
    .map_err(|e| e.to_string())?;
    let request = format!(
        "POST /jam HTTP/1.1\r\nHost: motif\r\nConnection: close\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let mut response = Vec::new();
    let mut limited = tokio::io::AsyncReadExt::take(stream, 64 << 10);
    let read = tokio::io::AsyncReadExt::read_to_end(&mut limited, &mut response);
    tokio::time::timeout(Duration::from_secs(10), read)
        .await
        .map_err(|_| "the host didn't answer")?
        .map_err(|e| e.to_string())?;
    let response = String::from_utf8_lossy(&response);
    let (head, body) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
    if !head.starts_with("HTTP/1.1 200") {
        return Err(match body.is_empty() {
            true => head.lines().next().unwrap_or("refused").to_owned(),
            false => body.to_owned(),
        });
    }
    serde_json::from_str(body).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quickest_pings_say_the_offset() {
        let mut clock = Clock::default();
        assert_eq!(clock.offset(), None);
        // The other clock is 1 s ahead. Quick pings, symmetric: exact.
        for i in 0..5u64 {
            let sent = i * 100_000;
            clock.add(sent, sent + 1_000_000 + 500, sent + 1_000);
        }
        // Slow ones, held up one way only, would say otherwise.
        for i in 5..20u64 {
            let sent = i * 100_000;
            clock.add(sent, sent + 1_000_000 + 30_000, sent + 31_000);
        }
        assert_eq!(clock.offset(), Some(1_000_000));
    }

    #[test]
    fn old_pings_make_way_for_new_ones() {
        let mut clock = Clock::default();
        for i in 0..SAMPLES as u64 {
            clock.add(i * 1000, i * 1000 + 500, i * 1000 + 1000);
        }
        assert_eq!(clock.offset(), Some(0));
        // The other clock moved on by 2 ms (drift, or it restarted).
        for i in 0..SAMPLES as u64 {
            let sent = 1_000_000 + i * 1000;
            clock.add(sent, sent + 2_500, sent + 1000);
        }
        assert_eq!(clock.offset(), Some(2000));
    }

    /// Past 5 listeners through the public relay the next is refused,
    /// with what to do; an own relay, or the LAN, takes more.
    #[test]
    fn the_public_relay_takes_five_listeners() {
        let pairing = Pairing::in_memory();
        pairing.command(protocol::PairingCommand::StartJam).unwrap();
        for c in 0..RELAY_LISTENERS as u32 {
            pairing.jam_listen(c, Some(&format!("k{c}")), true).unwrap();
        }
        let refused = pairing.jam_listen(10, Some("k10"), true).unwrap_err();
        assert!(refused.contains("own relay"), "{refused}");
        assert!(!pairing.jam_listening("k10"));
        pairing.jam_listen(11, Some("k11"), false).unwrap();
        // Only the songs told, the one playing and the one before.
        for told in [1, 2, 3] {
            pairing.jam_told(told);
        }
        assert!(pairing.jam_may_fetch("k11", 3) && pairing.jam_may_fetch("k11", 2));
        assert!(!pairing.jam_may_fetch("k11", 1) && !pairing.jam_may_fetch("k10", 3));
        // Asking again takes no second place.
        pairing.jam_listen(0, Some("k0"), true).unwrap();
        pairing.jam_unlisten(1);
        pairing.jam_listen(10, Some("k10"), true).unwrap();
        assert!(pairing.jam_listening("k10") && !pairing.jam_listening("k1"));

        let relay = Some("https://relay.example.com".to_owned());
        pairing
            .command(protocol::PairingCommand::SetRelay { url: relay })
            .unwrap();
        pairing.jam_listen(12, Some("k12"), true).unwrap();
        // Listeners fetch songs only while the jam is on.
        pairing.command(protocol::PairingCommand::EndJam).unwrap();
        assert!(!pairing.jam_listening("k10"));
    }

    /// A browser guest's song comes as a start message, then packets, all
    /// tagged with its request's id; a song not in the library is refused.
    #[tokio::test]
    async fn browser_guests_get_the_song_as_opus_from_a_point() {
        let wav = crate::files::tests::wav(2);
        let (library, dir) = crate::files::tests::library("audio", &[("a.wav", wav)]).await;
        let file = crate::files::tests::ids(&library)[0];
        assert!(
            audio(
                library.clone(),
                crate::files::tests::test_store(),
                7,
                9999,
                0,
                false
            )
            .await
            .is_err()
        );

        let mut messages = audio(
            library,
            crate::files::tests::test_store(),
            7,
            file,
            500,
            false,
        )
        .await
        .unwrap();
        let start = messages.recv().await.unwrap();
        assert_eq!(
            start[..6],
            [0, 0, 0, 7, AUDIO_START, 2],
            "id, kind, channels"
        );
        let pre_skip = u16::from_be_bytes([start[6], start[7]]);
        let from_ms = u32::from_be_bytes(start[8..12].try_into().unwrap());
        assert!(
            pre_skip > 0 && (450..=500).contains(&from_ms),
            "{pre_skip} {from_ms}"
        );
        let mut frames = 0u32;
        while let Some(message) = messages.recv().await {
            assert_eq!(message[..5], [0, 0, 0, 7, AUDIO_PACKETS]);
            let mut rest = &message[5..];
            while !rest.is_empty() {
                let len = u16::from_be_bytes([rest[0], rest[1]]) as usize;
                frames += u32::from(u16::from_be_bytes([rest[2], rest[3]]));
                rest = &rest[4 + len..];
            }
        }
        // The rest of the song at 48 kHz, and the encoder's priming.
        let rest = (2000 - from_ms) * 48;
        assert!(
            (rest..=rest + 960 + u32::from(pre_skip)).contains(&frames),
            "{frames}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Browser guests through the relay get Opus 128, which it can carry
    /// for 5 of them; the rest get 256 (#336).
    #[tokio::test]
    async fn relayed_browser_guests_get_opus_128() {
        let wav = crate::files::tests::wav(2);
        let (library, dir) = crate::files::tests::library("audio128", &[("a.wav", wav)]).await;
        let file = crate::files::tests::ids(&library)[0];
        let mut bytes = Vec::new();
        for relayed in [false, true] {
            let mut messages = audio(
                library.clone(),
                crate::files::tests::test_store(),
                7,
                file,
                0,
                relayed,
            )
            .await
            .unwrap();
            let mut sum = 0;
            while let Some(message) = messages.recv().await {
                sum += message.len();
            }
            bytes.push(sum as f64);
        }
        // Two seconds of noise fill the bitrate: 64 kB at 256, 32 kB at 128.
        let ratio = bytes[1] / bytes[0];
        assert!((0.4..0.6).contains(&ratio), "{bytes:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Output delay moves this device's sound later where positive, as
    /// Settings says (it moved it earlier before #348).
    #[test]
    fn output_delay_moves_the_sound_later() {
        // The host's clock is 1 s ahead: its 5 s is 4 s here.
        assert_eq!(heard_here(5_000_000, 1_000_000, 0), 4_000_000);
        assert_eq!(heard_here(5_000_000, 1_000_000, 30), 4_030_000);
        assert_eq!(heard_here(5_000_000, 1_000_000, -30), 3_970_000);
    }

    #[test]
    fn clock_times_go_back_and_forth_to_instants() {
        LazyLock::force(&EPOCH);
        let now = Instant::now();
        let us = clock_us(now) as i64;
        let back = instant(us);
        assert!(back.max(now) - back.min(now) <= Duration::from_micros(1));
        assert!(instant(us - 1_000) < now);
    }
}
