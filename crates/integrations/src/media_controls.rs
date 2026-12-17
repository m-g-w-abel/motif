//! OS media controls: MPRIS on Linux, the System Media Transport Controls on
//! Windows, Now Playing on macOS. Media keys, the lock screen and desktop
//! widgets show what plays and control the engine.

use std::{ffi::c_void, sync::Arc, sync::mpsc, time::Duration};

use engine::Engine;
use library::Library;
use protocol::{Command, LibraryQuery, PlaybackStatus, QueryResult, TrackRef};
use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
    SeekDirection,
};

/// How far the seek buttons jump.
const SEEK_STEP: Duration = Duration::from_secs(10);

/// Fetches the picture a streamed song's art key names (blocking), as the
/// sources host does for search results: `None` if it knows no such key.
pub type FetchArt = Arc<dyn Fn(&str) -> Option<Result<Vec<u8>, String>> + Send + Sync>;

/// What the media controls show. Android's shell gets these as JSON
/// (`MediaPlugin.kt`); desktop maps them onto souvlaki.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Update {
    Metadata {
        title: Option<String>,
        artist: Option<String>,
        album: Option<String>,
        duration_ms: Option<u64>,
        /// A `file://` URL of the artwork.
        cover: Option<String>,
    },
    /// Sent on every engine state change; the position is current as of sending.
    Playback {
        status: PlaybackStatus,
        position_ms: u64,
    },
}

/// Starts mirroring `engine` in the OS media controls, on a thread of its
/// own. `hwnd` is the app window, required on Windows.
// shortcut: only exercised on Linux (MPRIS); Windows and macOS compile in CI but are untested, check them when those builds get real use.
pub fn start(engine: Engine, library: Option<Library>, fetch: FetchArt, hwnd: Option<*mut c_void>) {
    let (updates, rx) = mpsc::channel();
    let runtime = tokio::runtime::Handle::current();
    // Raw pointers aren't Send; the window handle only travels to the thread.
    let hwnd = hwnd.map(|h| h as usize);
    let commands = engine.clone();
    let spawned = std::thread::Builder::new()
        .name("media-controls".into())
        .spawn(move || {
            controls_thread(rx, hwnd, move |command| {
                let engine = commands.clone();
                runtime.spawn(async move {
                    if let Err(err) = engine.send(command).await {
                        tracing::debug!(%err, "media control command rejected");
                    }
                });
            })
        });
    if let Err(err) = spawned {
        tracing::warn!(%err, "can't start media controls");
        return;
    }
    tokio::spawn(follow(engine, library, fetch, updates));
}

fn controls_thread(
    updates: mpsc::Receiver<Update>,
    hwnd: Option<usize>,
    send: impl Fn(Command) + Send + 'static,
) {
    let config = PlatformConfig {
        display_name: "Motif",
        dbus_name: "motif",
        hwnd: hwnd.map(|h| h as *mut c_void),
    };
    let mut controls = match MediaControls::new(config) {
        Ok(controls) => controls,
        Err(err) => {
            tracing::warn!(?err, "no OS media controls");
            return;
        }
    };
    // Remember the position so relative seeks know where they start from.
    let position = std::sync::Arc::new(std::sync::Mutex::new(Duration::ZERO));
    let seek_from = position.clone();
    let attached = controls.attach(move |event| {
        let from = *seek_from.lock().unwrap_or_else(|e| e.into_inner());
        let seek = |forward: bool, by: Duration| Command::Seek {
            position_ms: if forward {
                from + by
            } else {
                from.saturating_sub(by)
            }
            .as_millis() as u64,
        };
        let command = match event {
            MediaControlEvent::Play => Command::Play,
            MediaControlEvent::Pause => Command::Pause,
            MediaControlEvent::Toggle => Command::TogglePlayback,
            MediaControlEvent::Next => Command::Next,
            MediaControlEvent::Previous => Command::Previous,
            MediaControlEvent::Stop => Command::Stop,
            MediaControlEvent::Seek(direction) => {
                seek(direction == SeekDirection::Forward, SEEK_STEP)
            }
            MediaControlEvent::SeekBy(direction, by) => {
                seek(direction == SeekDirection::Forward, by)
            }
            MediaControlEvent::SetPosition(MediaPosition(at)) => Command::Seek {
                position_ms: at.as_millis() as u64,
            },
            MediaControlEvent::SetVolume(volume) => Command::SetVolume {
                volume: volume.clamp(0.0, 1.0) as f32,
            },
            _ => return,
        };
        send(command);
    });
    if let Err(err) = attached {
        tracing::warn!(?err, "can't receive media control events");
    }
    for update in updates {
        let result = match update {
            Update::Metadata {
                title,
                artist,
                album,
                duration_ms,
                cover,
            } => controls.set_metadata(MediaMetadata {
                title: title.as_deref(),
                artist: artist.as_deref(),
                album: album.as_deref(),
                duration: duration_ms.map(Duration::from_millis),
                cover_url: cover.as_deref(),
            }),
            Update::Playback {
                status,
                position_ms,
            } => {
                let at = Duration::from_millis(position_ms);
                *position.lock().unwrap_or_else(|e| e.into_inner()) = at;
                let progress = Some(MediaPosition(at));
                controls.set_playback(match status {
                    PlaybackStatus::Playing => MediaPlayback::Playing { progress },
                    PlaybackStatus::Paused => MediaPlayback::Paused { progress },
                    PlaybackStatus::Stopped => MediaPlayback::Stopped,
                })
            }
        };
        if let Err(err) = result {
            tracing::debug!(?err, "media controls update failed");
        }
    }
}

/// Sends `updates` what to show whenever the engine changes, until the
/// receiver is dropped.
pub async fn follow(
    engine: Engine,
    library: Option<Library>,
    fetch: FetchArt,
    updates: mpsc::Sender<Update>,
) {
    let mut states = engine.subscribe();
    let mut shown: Option<(u64, Option<u64>)> = None;
    loop {
        let state = states.borrow_and_update().clone();
        let current = state.current.clone();
        // Again once it knows a part is skipped, shortening it (#409).
        let showing = current
            .as_ref()
            .map(|item| (item.id, item.track.duration_ms));
        if showing != shown {
            shown = showing;
            let track = current.map(|item| item.track).unwrap_or_default();
            let cover = match &library {
                Some(library) => cover_url(library.clone(), &track).await,
                None => None,
            };
            let late = match (&cover, &library, &track.art) {
                (None, Some(library), Some(art)) => Some((library.clone(), art.clone())),
                _ => None,
            };
            let update = Update::Metadata {
                title: track.title,
                artist: track.artist,
                album: track.album,
                duration_ms: track.duration_ms,
                cover,
            };
            // A streamed cover not stored yet: shown as soon as it is fetched, not waited for.
            if let (Some((library, art)), Some(id)) = (late, shown) {
                tokio::spawn(late_cover(
                    engine.clone(),
                    library,
                    art,
                    fetch.clone(),
                    id,
                    update.clone(),
                    updates.clone(),
                ));
            }
            if updates.send(update).is_err() {
                return;
            }
        }
        // Where playback is now, counting time since the snapshot was taken.
        let elapsed = engine::wall_clock_ms().saturating_sub(state.sampled_at_ms);
        let playback = Update::Playback {
            status: state.status,
            position_ms: state.position_ms
                + match state.status {
                    PlaybackStatus::Playing => elapsed,
                    _ => 0,
                },
        };
        if updates.send(playback).is_err() || states.changed().await.is_err() {
            return;
        }
    }
}

/// A `file://` URL of the track's artwork in the library's cache: its
/// library row's, or else the art key it carries (a streamed song's).
async fn cover_url(library: Library, track: &TrackRef) -> Option<String> {
    let (path, carried) = (track.id.clone(), track.art.clone());
    tokio::task::spawn_blocking(move || {
        let art = match library.query(LibraryQuery::Lookup { paths: vec![path] }) {
            Ok(QueryResult::Tracks { tracks, .. }) => tracks.into_iter().next().and_then(|t| t.art),
            _ => None,
        }
        .or(carried)?;
        let file = library.art(&art, Some(512)).ok()?;
        Some(file_url(&file.to_string_lossy()))
    })
    .await
    .ok()
    .flatten()
}

/// Fetches streamed cover `art`, stores it and, if song `id` still plays,
/// sends `update` again with the cover.
async fn late_cover(
    engine: Engine,
    library: Library,
    art: String,
    fetch: FetchArt,
    id: u64,
    update: Update,
    updates: mpsc::Sender<Update>,
) {
    let cover = tokio::task::spawn_blocking(move || {
        let bytes = fetch(&art)?
            .inspect_err(|err| tracing::debug!(%err, "can't fetch a streamed cover"))
            .ok()?;
        library.save_remote_art(&art, &bytes).ok()?;
        let file = library.art(&art, Some(512)).ok()?;
        Some(file_url(&file.to_string_lossy()))
    })
    .await
    .ok()
    .flatten();
    let still_playing = engine.subscribe().borrow().current.as_ref().map(|i| i.id) == Some(id);
    if let (
        Some(cover),
        Update::Metadata {
            title,
            artist,
            album,
            duration_ms,
            ..
        },
        true,
    ) = (cover, update, still_playing)
    {
        let cover = Some(cover);
        let _ = updates.send(Update::Metadata {
            title,
            artist,
            album,
            duration_ms,
            cover,
        });
    }
}

/// Percent-encodes a path into a `file://` URL.
fn file_url(path: &str) -> String {
    let mut url = String::from("file://");
    if !path.starts_with('/') {
        url.push('/'); // Windows drive paths
    }
    for byte in path.replace('\\', "/").bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~:".contains(&byte) {
            url.push(byte as char);
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    #[test]
    fn file_urls_are_escaped() {
        assert_eq!(
            super::file_url("/home/a b/ü.jpg"),
            "file:///home/a%20b/%C3%BC.jpg"
        );
        assert_eq!(super::file_url("C:\\Art\\x.jpg"), "file:///C:/Art/x.jpg");
    }

    /// Android's `MediaPlugin.kt` reads these field names.
    #[test]
    fn updates_serialize_for_android() {
        let playback = super::Update::Playback {
            status: protocol::PlaybackStatus::Paused,
            position_ms: 1500,
        };
        assert_eq!(
            serde_json::to_value(playback).unwrap(),
            serde_json::json!({"type": "playback", "status": "paused", "position_ms": 1500})
        );
        let metadata = super::Update::Metadata {
            title: Some("T".into()),
            artist: None,
            album: Some("A".into()),
            duration_ms: Some(2000),
            cover: None,
        };
        assert_eq!(
            serde_json::to_value(metadata).unwrap(),
            serde_json::json!({"type": "metadata", "title": "T", "artist": null, "album": "A", "duration_ms": 2000, "cover": null})
        );
    }

    /// A resolver that plays anything, silently.
    struct Silent;
    impl engine::Resolver for Silent {
        fn resolve(&self, _: &protocol::TrackRef) -> Result<engine::Playable, String> {
            Ok(engine::Playable::Simulated)
        }
    }

    /// A valid PNG of one transparent pixel.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x60,
        0x00, 0x02, 0x00, 0x00, 0x05, 0x00, 0x01, 0x7a, 0x5e, 0xab, 0x3f, 0x00, 0x00, 0x00, 0x00,
        0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    const KEY: &str = "0123456789abcdef0123456789abcdef";

    /// What the media controls are told when a streamed song with art `KEY` plays.
    async fn shown_for_streamed(cached: bool, fetch: super::FetchArt) -> Vec<Option<String>> {
        let dir =
            std::env::temp_dir().join(format!("motif-media-art-{}-{cached}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let library = library::Library::open(&dir).unwrap();
        if cached {
            library.save_remote_art(KEY, PNG).unwrap();
        }
        let engine = engine::Engine::spawn(Silent);
        let (tx, rx) = std::sync::mpsc::channel();
        tokio::spawn(super::follow(engine.clone(), Some(library), fetch, tx));
        engine
            .send(protocol::Command::SetContext {
                tracks: vec![protocol::TrackRef {
                    source: "youtube".into(),
                    id: "stream:abc".into(),
                    title: Some("Streamed".into()),
                    art: Some(KEY.into()),
                    ..Default::default()
                }],
                start: Some(0),
                kind: Default::default(),
                label: None,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let covers = rx
            .try_iter()
            .filter_map(|u| match u {
                super::Update::Metadata {
                    cover,
                    title: Some(_),
                    ..
                } => Some(cover),
                _ => None,
            })
            .collect();
        std::fs::remove_dir_all(dir).unwrap();
        covers
    }

    #[tokio::test]
    async fn a_streamed_song_with_cached_art_shows_its_cover() {
        let covers = shown_for_streamed(true, std::sync::Arc::new(|_| None)).await;
        assert_eq!(covers.len(), 1);
        assert!(
            covers[0]
                .as_deref()
                .is_some_and(|c| c.starts_with("file://"))
        );
    }

    #[tokio::test]
    async fn a_streamed_cover_not_cached_yet_arrives_after_the_metadata() {
        let fetch: super::FetchArt = std::sync::Arc::new(|key| {
            assert_eq!(key, KEY);
            std::thread::sleep(Duration::from_millis(300));
            Some(Ok(PNG.to_vec()))
        });
        let covers = shown_for_streamed(false, fetch).await;
        assert_eq!(covers.len(), 2, "metadata at once, again with the cover");
        assert_eq!(covers[0], None);
        assert!(
            covers[1]
                .as_deref()
                .is_some_and(|c| c.starts_with("file://"))
        );
    }
}
