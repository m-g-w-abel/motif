//! YouTube Music (#374): rustypipe searches and looks up songs, albums and
//! artists; yt-dlp plays them (rustypipe's own streams need a PO token now,
//! see docs/PLAN.md, "Streaming spike"). Stream URLs expire, so a song is
//! found when it is opened, which the engine does for the next song while
//! this one plays, and fetched whole into a file right away: after hours
//! paused, the next song is already here.

use std::{
    future::Future,
    io,
    ops::Range,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use engine::{Opened, audio::decoder::Decoder};
use protocol::{ReleaseSection, SourceKind, SourceStatus};
use rustypipe::{
    client::{ClientType, RustyPipe},
    model::{
        AlbumItem, AlbumType, ArtistId, ArtistItem, MusicItem, Thumbnail, TrackItem, TrackType,
    },
};
use serde::Deserialize;
use tokio::sync::watch;

use crate::{
    Album, Artist, Fetched, Item, Playlist, PlaylistLink, SignedIn, Source, Switch, Track,
    youtube_playlist,
    ytdlp::{self, Download, Fetches, SignIn, YtDlp},
};

/// The switch that skips the parts of music videos that aren't music.
pub const SKIP_OFF_TOPIC: &str = "skip_off_topic";

const UNREACHABLE: &str = "can't reach YouTube Music: check the internet connection";

pub struct YouTube {
    client: OnceLock<Result<Client, String>>,
    /// Songs being fetched, and the parts of each to skip.
    fetches: Fetches<Skip>,
}

/// [`SKIP_OFF_TOPIC`], which pasted YouTube links follow too (#409).
static SKIPS_OFF_TOPIC: AtomicBool = AtomicBool::new(true);

/// Where a song isn't music (SponsorBlock's `music_offtopic`), in order.
pub(crate) type Skip = Vec<Range<Duration>>;

struct Client {
    runtime: tokio::runtime::Runtime,
    pipe: RustyPipe,
}

impl YouTube {
    /// Fetches songs into `dir`, emptied first (a crash leaves files there).
    pub fn new(dir: PathBuf) -> Self {
        Self {
            client: OnceLock::new(),
            fetches: Fetches::new(dir),
        }
    }

    fn client(&self) -> Result<&Client, String> {
        let client = self.client.get_or_init(|| {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .thread_name("youtube")
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            let pipe = RustyPipe::builder()
                .no_storage()
                // Its reports go to the folder Motif was started from, with the
                // search's words and YouTube's visitor id.
                .no_reporter()
                // Bot-check solvers (PO tokens) aren't run: search needs none.
                .no_botguard()
                .build()
                .map_err(|e| e.to_string())?;
            Ok(Client { runtime, pipe })
        });
        client.as_ref().map_err(Clone::clone)
    }

    /// Runs `task` on the source's own runtime and waits for it: callers
    /// may be on any thread, in a runtime or not.
    fn run<T: Send + 'static>(
        &self,
        task: impl FnOnce(&Client) -> std::pin::Pin<Box<dyn Future<Output = T> + Send>>,
    ) -> Result<T, String> {
        let client = self.client()?;
        let (done, result) = std::sync::mpsc::channel();
        let task = task(client);
        client.runtime.spawn(async move {
            let _ = done.send(task.await);
        });
        result
            .recv()
            // rustypipe panics when its first request fails; the next call starts afresh.
            .map_err(|_| UNREACHABLE.into())
    }

    /// Song `id` being fetched, or fetched from now, and where to skip in it.
    fn song(&self, id: &str, secret: Option<&str>) -> io::Result<(Arc<Download>, Skip)> {
        self.fetches.get(id, |file| {
            let ytdlp = YtDlp::find().map_err(|status| io::Error::other(format!("{status:?}")))?;
            let ytdlp = ytdlp.signed_in(secret.and_then(|s| SignIn::parse(s).ok()));
            let url = format!("https://music.youtube.com/watch?v={id}");
            // Opus first (YouTube's best audio), then AAC.
            off_topic_while(id, || {
                ytdlp.fetch(&url, "251/bestaudio[acodec=opus]/140/bestaudio", file)
            })
        })
    }
}

/// Runs `fetch` for video `id` while SponsorBlock is asked where it isn't
/// music, as yt-dlp takes seconds; nothing is skipped with the switch off.
pub(crate) fn off_topic_while<T>(
    id: &str,
    fetch: impl FnOnce() -> io::Result<T>,
) -> io::Result<(T, Skip)> {
    let skip = SKIPS_OFF_TOPIC
        .load(Ordering::Relaxed)
        .then(|| off_topic(id));
    let fetched = fetch()?;
    let skip = skip.map(|s| s.recv().unwrap_or_default());
    Ok((fetched, skip.unwrap_or_default()))
}

/// Asks SponsorBlock where video `id` isn't music; none if it can't say.
fn off_topic(id: &str) -> std::sync::mpsc::Receiver<Skip> {
    let (tell, told) = std::sync::mpsc::channel();
    let id = id.to_owned();
    let asked = std::thread::Builder::new()
        .name("sponsorblock".into())
        .spawn(move || {
            let url = reqwest::Url::parse_with_params(
                "https://sponsor.ajay.app/api/skipSegments",
                [("videoID", id.as_str()), ("category", "music_offtopic")],
            );
            let answer = crate::online::client().and_then(|http| {
                http.get(url.map_err(|e| e.to_string())?)
                    .send()
                    .map_err(|e| e.to_string())
            });
            // 404: none.
            let body = match answer {
                Ok(answer) if answer.status().is_success() => answer.text().ok(),
                Ok(_) => None,
                Err(err) => {
                    tracing::debug!(%err, "can't ask SponsorBlock");
                    None
                }
            };
            let _ = tell.send(body.map(|b| segments(&b)).unwrap_or_default());
        });
    if let Err(err) = asked {
        tracing::debug!(%err, "can't ask SponsorBlock");
    }
    told
}

impl Source for YouTube {
    fn id(&self) -> &'static str {
        "youtube"
    }

    fn name(&self) -> &'static str {
        "YouTube Music"
    }

    fn kind(&self) -> SourceKind {
        SourceKind::YouTube
    }

    fn status(&self) -> SourceStatus {
        match YtDlp::find() {
            Ok(ytdlp) if !ytdlp.has_js() => SourceStatus::NeedsJsRuntime,
            Ok(_) if ytdlp::bot_checked() => SourceStatus::BotCheck,
            Ok(_) => SourceStatus::Working,
            Err(status) => status,
        }
    }

    fn sign_in_kind(&self) -> Option<protocol::SignInKind> {
        let browsers = ytdlp::browsers().into_iter().map(Into::into).collect();
        Some(protocol::SignInKind::YouTube { browsers })
    }

    /// Only for yt-dlp: search and look-ups (rustypipe) pass no bot check.
    /// A browser's sign-in is checked by reading its cookies once.
    fn sign_in(&self, credential: &str) -> Result<SignedIn, String> {
        let sign_in = SignIn::parse(credential)?;
        if let SignIn::Browser(browser) = &sign_in {
            let ytdlp = YtDlp::find().map_err(|_| "get yt-dlp first (below)".to_string())?;
            let jar = self.fetches.scratch().map_err(|e| e.to_string())?;
            ytdlp.check_browser(browser, &jar)?;
        }
        ytdlp::forget_bot_check();
        Ok(SignedIn {
            user: sign_in.user(),
            secret: sign_in.secret(),
        })
    }

    fn switches(&self) -> &'static [Switch] {
        &[Switch {
            id: SKIP_OFF_TOPIC,
            label: "Skip the parts of music videos that aren't music (SponsorBlock)",
            on: true,
        }]
    }

    fn set_switch(&self, id: &str, on: bool) {
        if id == SKIP_OFF_TOPIC {
            SKIPS_OFF_TOPIC.store(on, Ordering::Relaxed);
        }
    }

    fn search(&self, query: &str, _: Option<&str>) -> Result<Vec<Item>, String> {
        let query = query.to_owned();
        let (songs, all) = self.run(move |client| {
            let pipe = client.pipe.clone();
            Box::pin(async move {
                let ask = pipe.query();
                tokio::join!(
                    ask.music_search_tracks(&query),
                    ask.music_search_main(&query)
                )
            })
        })?;
        let songs = songs.map_err(|e| e.to_string())?.items.items;
        // The songs are the point; the rest only adds to them.
        let all = all.map(|r| r.items.items).unwrap_or_default();
        let found = songs
            .into_iter()
            .filter_map(found_track)
            .chain(all.into_iter().filter_map(found_item));
        Ok(ordered(found))
    }

    fn track(&self, id: &str, _: Option<&str>) -> Result<Track, String> {
        let id = id.to_owned();
        let details = self.run(move |client| {
            let pipe = client.pipe.clone();
            Box::pin(async move { pipe.query().music_details(&id).await })
        })?;
        Ok(track(details.map_err(|e| e.to_string())?.track))
    }

    fn album(&self, id: &str, _: Option<&str>) -> Result<Album, String> {
        let id = id.to_owned();
        let album = self.run(move |client| {
            let pipe = client.pipe.clone();
            Box::pin(async move { pipe.query().music_album(&id).await })
        })?;
        let album = album.map_err(|e| e.to_string())?;
        let title = album.name;
        Ok(Album {
            id: album.id,
            year: album.year,
            art: biggest(&album.cover),
            artist: artists(&album.artists),
            tracks: (album.tracks.into_iter())
                .map(|t| Track {
                    album: Some(title.clone()),
                    ..track(t)
                })
                .collect(),
            title,
            ..Default::default()
        })
    }

    fn artist(&self, id: &str, _: Option<&str>) -> Result<Artist, String> {
        let id = id.to_owned();
        let artist = self.run(move |client| {
            let pipe = client.pipe.clone();
            Box::pin(async move { pipe.query().music_artist(&id, false).await })
        })?;
        let artist = artist.map_err(|e| e.to_string())?;
        Ok(Artist {
            id: artist.id,
            name: artist.name,
            albums: artist.albums.into_iter().map(album).collect(),
            popular: artist.tracks.into_iter().map(track).collect(),
            picture: (artist.header_image.iter())
                .max_by_key(|c| c.width * c.height)
                .map(|c| c.url.clone()),
            about: artist.description,
        })
    }

    fn playlist_link(&self, link: &str) -> Option<PlaylistLink> {
        youtube_playlist::link(link)
    }

    fn playlist(&self, id: &str, _: Option<&str>) -> Result<Playlist, String> {
        youtube_playlist::read(id, |next| {
            let body = match next {
                None => serde_json::json!({"browseId": format!("VL{id}")}),
                Some(token) => serde_json::json!({"continuation": token}),
            };
            let page = self.run(move |client| {
                let pipe = client.pipe.clone();
                Box::pin(async move {
                    (pipe.query())
                        .raw(ClientType::DesktopMusic, "browse", &body)
                        .await
                })
            })?;
            let page = page.map_err(|err| {
                tracing::warn!(%err, "can't read a YouTube playlist");
                match err {
                    rustypipe::error::Error::HttpStatus(status, _) => {
                        format!("YouTube Music refused to answer ({status}): try again later")
                    }
                    _ => UNREACHABLE.to_owned(),
                }
            })?;
            serde_json::from_str(&page).map_err(|_| youtube_playlist::CHANGED.into())
        })
    }

    fn open(&self, id: &str, secret: Option<&str>) -> io::Result<Opened> {
        let (download, skip) = self.song(id, secret)?;
        skipping(download, skip)
    }

    fn fetched(&self, id: &str) -> Option<Fetched> {
        fetched(&self.fetches, id)
    }
}

/// Song `id` of `fetches` for [`Source::fetched`]: what [`skipping`] plays of it.
pub(crate) fn fetched(fetches: &Fetches<Skip>, id: &str) -> Option<Fetched> {
    let wait = fetches.fetched(id)?;
    Some(Box::new(move || {
        let (download, skip) = wait()?;
        Some(Arc::new(move || skipping(download.clone(), skip.clone())))
    }))
}

/// `download` as the engine opens it, with `skip` skipped.
pub(crate) fn skipping(download: Arc<Download>, skip: Skip) -> io::Result<Opened> {
    if skip.is_empty() {
        return Ok(Opened::Bytes(Box::new(download.reader())));
    }
    let stream = engine::Source::Stream {
        name: "skipping".into(),
        open: Arc::new(move || Ok(Opened::Bytes(Box::new(download.reader())))),
        streamed: watch::channel(None).1,
        observe: None,
    };
    let plugins = engine::audio::decoder::all();
    let inner = engine::audio::decoder::open(&stream, &plugins).map_err(io::Error::other)?;
    Ok(Opened::Decoded(Box::new(Skipping::new(inner, skip))))
}

/// The video a YouTube link plays, if it is one.
pub(crate) fn video_id(url: &str) -> Option<String> {
    let url = reqwest::Url::parse(url).ok()?;
    let host = url.host_str()?;
    let id = if host == "youtu.be" || host.ends_with(".youtu.be") {
        url.path_segments()?.next()?.to_owned()
    } else if ytdlp::is_youtube(url.as_str()) {
        match url.path_segments()?.collect::<Vec<_>>()[..] {
            ["watch"] => url.query_pairs().find(|(k, _)| k == "v")?.1.into_owned(),
            ["shorts" | "live" | "embed", id, ..] => id.to_owned(),
            _ => return None,
        }
    } else {
        return None;
    };
    let fits =
        id.len() == 11 && (id.bytes()).all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    fits.then_some(id)
}

/// What a search found, before it is put in order.
#[derive(Debug, Clone, PartialEq)]
enum Found {
    Song(Track),
    /// A music video: the song with pictures, often with a talking intro.
    Video(Track),
    Album(Album),
    Artist(Artist),
}

/// Search results in the order shown: songs (YouTube Music's own audio
/// tracks), then albums and artists, then music videos; each once.
fn ordered(found: impl IntoIterator<Item = Found>) -> Vec<Item> {
    let mut found: Vec<Found> = found.into_iter().collect();
    found.sort_by_key(|f| match f {
        Found::Song(_) => 0,
        Found::Album(_) => 1,
        Found::Artist(_) => 2,
        Found::Video(_) => 3,
    });
    let mut seen = std::collections::HashSet::new();
    found
        .into_iter()
        .map(|f| match f {
            Found::Song(t) | Found::Video(t) => Item::Track(t),
            Found::Album(a) => Item::Album(a),
            Found::Artist(a) => Item::Artist(a),
        })
        .filter(|item| {
            let id = match item {
                Item::Track(t) => &t.id,
                Item::Album(a) => &a.id,
                Item::Artist(a) => &a.id,
            };
            seen.insert(id.clone())
        })
        .collect()
}

fn found_track(t: TrackItem) -> Option<Found> {
    match t.track_type {
        TrackType::Track => Some(Found::Song(track(t))),
        TrackType::Video => Some(Found::Video(track(t))),
        TrackType::Episode => None,
    }
}

fn found_item(item: MusicItem) -> Option<Found> {
    match item {
        MusicItem::Track(t) => found_track(t),
        MusicItem::Album(a) => Some(Found::Album(album(a))),
        MusicItem::Artist(a) => Some(Found::Artist(artist(a))),
        MusicItem::Playlist(_) | MusicItem::User(_) => None,
    }
}

fn track(t: TrackItem) -> Track {
    Track {
        artist: artists(&t.artists),
        album: t.album.map(|a| a.name),
        duration_ms: t.duration.map(|s| u64::from(s) * 1000),
        art: biggest(&t.cover),
        id: t.id,
        title: t.name,
    }
}

/// The biggest of `covers`, at a size worth showing.
fn biggest(covers: &[Thumbnail]) -> Option<String> {
    (covers.iter())
        .max_by_key(|c| c.width * c.height)
        .map(|c| big_cover(&c.url))
}

/// YouTube Music's covers are tiny (120 px at most); Google's image host
/// makes any size the URL's tail asks for.
pub(crate) fn big_cover(url: &str) -> String {
    match url.rsplit_once("=w") {
        Some((head, _)) if url.contains(".googleusercontent.com/") => {
            format!("{head}=w1200-h1200-l90-rj")
        }
        _ => url.to_owned(),
    }
}

fn album(a: AlbumItem) -> Album {
    Album {
        artist: artists(&a.artists),
        id: a.id,
        title: a.name,
        year: a.year,
        art: biggest(&a.cover),
        section: match a.album_type {
            AlbumType::Ep | AlbumType::Single => ReleaseSection::Singles,
            _ => ReleaseSection::Albums,
        },
        tracks: Vec::new(),
    }
}

fn artist(a: ArtistItem) -> Artist {
    Artist {
        id: a.id,
        name: a.name,
        ..Default::default()
    }
}

fn artists(list: &[ArtistId]) -> String {
    let names: Vec<&str> = list.iter().map(|a| a.name.as_str()).collect();
    names.join(", ")
}

/// The parts to skip in SponsorBlock's answer, in order.
fn segments(answer: &str) -> Skip {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Segment {
        segment: (f64, f64),
        #[serde(default)]
        action_type: Option<String>,
    }
    let list: Vec<Segment> = serde_json::from_str(answer).unwrap_or_default();
    let mut skip: Skip = list
        .into_iter()
        .filter(|s| s.action_type.as_deref().is_none_or(|a| a == "skip"))
        .filter(|s| s.segment.0.is_finite() && s.segment.1 > s.segment.0.max(0.0))
        .map(|s| {
            Duration::from_secs_f64(s.segment.0.max(0.0))..Duration::from_secs_f64(s.segment.1)
        })
        .collect();
    skip.sort_by_key(|r| r.start);
    // Overlapping or touching parts, as one.
    skip.dedup_by(|next, kept| {
        let joins = next.start <= kept.end;
        if joins {
            kept.end = kept.end.max(next.end);
        }
        joins
    });
    skip
}

/// A song with parts skipped: whenever it reaches one, it moves to its end.
/// Its time leaves them out (#409): it decodes and seeks in the song's time,
/// mapped to the video's.
struct Skipping {
    inner: Box<dyn Decoder>,
    /// In order, apart.
    skip: Skip,
    /// Where in the video it was last moved to, and the frames decoded since.
    from: Duration,
    frames: u64,
}

impl Skipping {
    fn new(inner: Box<dyn Decoder>, skip: Skip) -> Self {
        Self {
            inner,
            skip,
            from: Duration::ZERO,
            frames: 0,
        }
    }

    /// Where in the video it is.
    fn at(&self) -> Duration {
        self.from + Duration::from_secs_f64(self.frames as f64 / f64::from(self.sample_rate()))
    }

    /// Where song time `song` is in the video.
    fn video(&self, song: Duration) -> Duration {
        (self.skip.iter()).fold(song, |at, r| match r.start <= at {
            true => at + (r.end - r.start),
            false => at,
        })
    }

    /// Where video time `video` is in the song; in a skipped part, where it ends.
    fn song(&self, video: Duration) -> Duration {
        let cut: Duration = (self.skip.iter())
            .map(|r| r.end.min(video).saturating_sub(r.start))
            .sum();
        video.saturating_sub(cut)
    }
}

impl Decoder for Skipping {
    fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    fn format(&self) -> Option<engine::audio::decoder::Format> {
        self.inner.format()
    }

    fn channels(&self) -> usize {
        self.inner.channels()
    }

    fn decode(&mut self, out: &mut Vec<f32>) -> Result<bool, String> {
        let at = self.at();
        if let Some(i) = self.skip.iter().position(|r| r.contains(&at)) {
            match self.inner.seek(self.skip[i].end) {
                // Never back into it, if the decoder lands a little short.
                Ok(reached) => (self.from, self.frames) = (reached.max(self.skip[i].end), 0),
                // An outro marked to the end, or past it (decoders won't
                // seek there): the song is over.
                Err(_) if i + 1 == self.skip.len() => return Ok(false),
                Err(err) => return Err(err),
            }
        }
        let before = out.len();
        let more = self.inner.decode(out)?;
        self.frames += ((out.len() - before) / self.channels().max(1)) as u64;
        Ok(more)
    }

    fn seek(&mut self, to: Duration) -> Result<Duration, String> {
        let video = self.video(to);
        let reached = match self.inner.seek(video) {
            Ok(reached) => reached,
            // Into an outro marked past the end: there, where it ends.
            Err(_) if self.skip.last().is_some_and(|r| r.contains(&video)) => video,
            Err(err) => return Err(err),
        };
        (self.from, self.frames) = (reached, 0);
        Ok(self.song(reached))
    }

    fn skipped(&self) -> &[Range<Duration>] {
        &self.skip
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(id: &str) -> Track {
        Track {
            id: id.into(),
            title: id.into(),
            ..Default::default()
        }
    }

    fn ids(items: &[Item]) -> Vec<&str> {
        items
            .iter()
            .map(|i| match i {
                Item::Track(t) => t.id.as_str(),
                Item::Album(a) => a.id.as_str(),
                Item::Artist(a) => a.id.as_str(),
            })
            .collect()
    }

    #[test]
    fn songs_come_before_albums_artists_and_music_videos_each_once() {
        let found = [
            Found::Video(song("video")),
            Found::Artist(Artist {
                id: "artist".into(),
                ..Default::default()
            }),
            Found::Song(song("a")),
            Found::Album(Album {
                id: "album".into(),
                ..Default::default()
            }),
            Found::Song(song("b")),
            Found::Song(song("a")),
        ];
        assert_eq!(ids(&ordered(found)), ["a", "b", "album", "artist", "video"]);
    }

    #[test]
    fn rustypipes_items_map_to_songs_videos_and_no_episodes() {
        let item = |kind: &str| -> TrackItem {
            serde_json::from_value(serde_json::json!({
                "id": "x", "name": "Song", "duration": 200,
                "cover": [
                    {"url": "https://lh3.googleusercontent.com/a=w120-h120-l90-rj", "width": 120, "height": 120},
                    {"url": "https://lh3.googleusercontent.com/a=w60-h60-l90-rj", "width": 60, "height": 60}
                ],
                "artists": [{"id": null, "name": "A"}, {"id": null, "name": "B"}],
                "artist_id": null, "album": {"id": "al", "name": "Album"},
                "view_count": null, "track_type": kind, "track_nr": null, "by_va": false
            }))
            .unwrap()
        };
        let Some(Found::Song(t)) = found_track(item("track")) else {
            panic!("a song");
        };
        assert_eq!(
            (t.artist.as_str(), t.album.as_deref(), t.duration_ms),
            ("A, B", Some("Album"), Some(200_000))
        );
        assert_eq!(
            t.art.as_deref(),
            Some("https://lh3.googleusercontent.com/a=w1200-h1200-l90-rj"),
            "the largest, asked for big"
        );
        assert!(matches!(found_track(item("video")), Some(Found::Video(_))));
        assert_eq!(found_track(item("episode")), None);
    }

    #[test]
    fn googles_covers_are_asked_for_at_1200_pixels_others_left_alone() {
        assert_eq!(
            big_cover("https://lh3.googleusercontent.com/x=w-y=w120-h120-l90-rj"),
            "https://lh3.googleusercontent.com/x=w-y=w1200-h1200-l90-rj"
        );
        assert_eq!(
            big_cover("https://yt3.googleusercontent.com/x=s120"),
            "https://yt3.googleusercontent.com/x=s120",
            "no size to change"
        );
        let ytimg = "https://i.ytimg.com/vi/x/hqdefault.jpg?sqp=a=w120";
        assert_eq!(big_cover(ytimg), ytimg);
    }

    #[test]
    fn sponsorblock_segments_to_skip_in_order() {
        let answer = r#"[
            {"segment": [180.5, 200.0], "category": "music_offtopic", "actionType": "skip"},
            {"segment": [0, 12.25], "category": "music_offtopic", "actionType": "skip"},
            {"segment": [10, 20], "category": "music_offtopic", "actionType": "skip"},
            {"segment": [20, 21], "category": "music_offtopic", "actionType": "skip"},
            {"segment": [15, 16], "category": "music_offtopic", "actionType": "skip"},
            {"segment": [50, 60], "category": "music_offtopic", "actionType": "mute"},
            {"segment": [70, 70], "category": "music_offtopic", "actionType": "skip"}
        ]"#;
        let secs = Duration::from_secs_f64;
        assert_eq!(
            segments(answer),
            [secs(0.0)..secs(21.0), secs(180.5)..secs(200.0)],
            "overlapping ones as one"
        );
        assert_eq!(segments("Not Found"), []);
    }

    /// A song of `seconds` at 10 frames a second, mono: each block is a
    /// tenth of a second, its samples saying where they are.
    struct Counting {
        frame: u64,
        end: u64,
    }

    impl Decoder for Counting {
        fn sample_rate(&self) -> u32 {
            10
        }
        fn channels(&self) -> usize {
            1
        }
        fn decode(&mut self, out: &mut Vec<f32>) -> Result<bool, String> {
            if self.frame >= self.end {
                return Ok(false);
            }
            out.push(self.frame as f32);
            self.frame += 1;
            Ok(true)
        }
        fn seek(&mut self, to: Duration) -> Result<Duration, String> {
            self.frame = (to.as_millis() / 100) as u64;
            Ok(Duration::from_millis(self.frame * 100))
        }
    }

    fn played(skip: Skip, seek: Option<u64>) -> Vec<f32> {
        let inner = Box::new(Counting { frame: 0, end: 20 });
        let mut song = Skipping::new(inner, skip);
        if let Some(to) = seek {
            song.seek(Duration::from_millis(to)).unwrap();
        }
        let mut out = Vec::new();
        while song.decode(&mut out).unwrap() {}
        out
    }

    #[test]
    fn an_intro_and_an_outro_that_arent_music_are_skipped() {
        let s = Duration::from_millis;
        let heard = played(vec![s(0)..s(500), s(1500)..s(2000)], None);
        let want: Vec<f32> = (5..15).map(|f| f as f32).collect();
        assert_eq!(heard, want);
    }

    #[test]
    fn its_time_leaves_the_skipped_parts_out_and_seeks_in_it() {
        let s = Duration::from_millis;
        let frames = |from: u64, to: u64| (from..to).map(|f| f as f32).collect::<Vec<_>>();
        // 2 s; 0.9 s left: 0.5–0.8 and 0.9–1.5.
        let skip = vec![s(0)..s(500), s(800)..s(900), s(1500)..s(9000)];
        let inner = Box::new(Counting { frame: 0, end: 20 });
        let mut song = Skipping::new(inner, skip.clone());
        assert_eq!(song.skipped(), skip);
        // The song's 0.4 s is the video's 1 s.
        assert_eq!(song.seek(s(400)).unwrap(), s(400));
        let mut out = Vec::new();
        while song.decode(&mut out).unwrap() {}
        assert_eq!(out, frames(10, 15));
        // At the start, and at the end of a part: after it.
        for (to, from) in [(0, 5), (300, 9)] {
            assert_eq!(song.seek(s(to)).unwrap(), s(to));
            out.clear();
            while song.decode(&mut out).unwrap() {}
            assert_eq!(out.first(), Some(&(from as f32)), "from {to} ms");
        }
        // Past the end: nothing left.
        assert_eq!(song.seek(s(5000)).unwrap(), s(5000));
        out.clear();
        while song.decode(&mut out).unwrap() {}
        assert!(out.is_empty());
    }

    /// h6vj8Ryu0LI as SponsorBlock marks it, at 10 frames a second: a 322.7 s
    /// video (listed as 5:23) whose first 69 s and last 40.7 s aren't music.
    #[test]
    fn a_sing_off_video_plays_as_its_3_33_song() {
        let (s, ms) = (Duration::from_secs, Duration::from_millis);
        let skip = segments(
            r#"[{"segment": [0, 69], "actionType": "skip"},
                {"segment": [282, 322.7], "actionType": "skip"}]"#,
        );
        let open = || {
            let inner = Box::new(Counting {
                frame: 0,
                end: 3227,
            });
            Skipping::new(inner, skip.clone())
        };
        let length = engine::audio::decoder::shortened(ms(323_000), open().skipped());
        assert_eq!(length, s(213), "3:33");
        // From the start: the video's 69 s first, 213 s in all, ending at the end.
        let mut song = open();
        let mut out = Vec::new();
        while song.decode(&mut out).unwrap() {}
        assert_eq!((out.first(), out.last()), (Some(&690.0), Some(&2819.0)));
        assert_eq!(out.len(), 2130);
        // Seeks in the song's time land in the video's.
        for (to, frame) in [(0, 690), (100_000, 1690), (212_900, 2819)] {
            let mut song = open();
            assert_eq!(song.seek(ms(to)).unwrap(), ms(to));
            out.clear();
            while song.decode(&mut out).unwrap() {}
            assert_eq!(out.first(), Some(&(frame as f32)), "seek to {to} ms");
            assert_eq!(out.len() as u64, 2130 - to / 100, "to the end from {to} ms");
        }
    }

    #[test]
    fn youtube_links_name_their_video() {
        for link in [
            "https://www.youtube.com/watch?v=h6vj8Ryu0LI&t=4",
            "https://music.youtube.com/watch?v=h6vj8Ryu0LI",
            "https://youtu.be/h6vj8Ryu0LI?si=x",
            "https://m.youtube.com/shorts/h6vj8Ryu0LI",
        ] {
            assert_eq!(video_id(link).as_deref(), Some("h6vj8Ryu0LI"), "{link}");
        }
        for link in [
            "https://www.youtube.com/playlist?list=PL123",
            "https://www.nicovideo.jp/watch?v=h6vj8Ryu0LI",
            "https://www.youtube.com/watch?v=short",
        ] {
            assert_eq!(video_id(link), None, "{link}");
        }
    }

    #[test]
    fn a_seek_to_where_a_skipped_part_was_lands_after_it() {
        let s = Duration::from_millis;
        // The song's 0.8 s is where the part was.
        let heard = played(vec![s(800)..s(1200)], Some(800));
        let want: Vec<f32> = (12..20).map(|f| f as f32).collect();
        assert_eq!(heard, want);
        assert_eq!(played(Vec::new(), None).len(), 20, "nothing to skip");
    }

    /// YouTube's audio as yt-dlp fetches it (Opus in WebM, format 251),
    /// made by FFmpeg: 4 s of tone.
    fn webm() -> Vec<u8> {
        let out = std::env::temp_dir().join(format!("motif-yt-{}.webm", std::process::id()));
        let made = std::process::Command::new("ffmpeg")
            .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg("sine=frequency=440:duration=4")
            .args(["-c:a", "libopus", "-b:a", "128k"])
            .arg(&out)
            .status()
            .unwrap();
        assert!(made.success());
        let bytes = std::fs::read(&out).unwrap();
        let _ = std::fs::remove_file(out);
        bytes
    }

    struct Bytes(std::io::Cursor<Vec<u8>>);
    impl io::Read for Bytes {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.read(buf)
        }
    }
    impl io::Seek for Bytes {
        fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
            self.0.seek(to)
        }
    }
    impl engine::ByteSource for Bytes {
        fn byte_len(&self) -> u64 {
            self.0.get_ref().len() as u64
        }
    }

    #[test]
    fn youtubes_opus_in_webm_decodes_and_seeks_with_its_intro_skipped() {
        let bytes = webm();
        let stream = engine::Source::Stream {
            name: "webm".into(),
            open: Arc::new(move || {
                Ok(Opened::Bytes(Box::new(Bytes(std::io::Cursor::new(
                    bytes.clone(),
                )))))
            }),
            streamed: watch::channel(None).1,
            observe: None,
        };
        let plugins = engine::audio::decoder::all();
        let inner = engine::audio::decoder::open(&stream, &plugins).unwrap();
        let skip = vec![Duration::ZERO..Duration::from_secs(1)];
        let mut song = Skipping::new(inner, skip);
        let (rate, channels) = (song.sample_rate() as usize, song.channels());
        let mut out = Vec::new();
        while song.decode(&mut out).unwrap() {}
        let seconds = out.len() as f64 / (rate * channels) as f64;
        assert!(
            (2.9..3.1).contains(&seconds),
            "3 s of the 4 heard: {seconds}"
        );

        // An outro to the end, as SponsorBlock marks it (or past it): the song ends.
        for end in [4, 10] {
            let inner = engine::audio::decoder::open(&stream, &plugins).unwrap();
            let skip = vec![Duration::from_secs(3)..Duration::from_secs(end)];
            let mut song = Skipping::new(inner, skip);
            out.clear();
            while song.decode(&mut out).unwrap() {}
            let seconds = out.len() as f64 / (rate * channels) as f64;
            assert!((2.9..3.1).contains(&seconds), "the first 3 s: {seconds}");
        }

        let mut song = Skipping::new(
            engine::audio::decoder::open(&stream, &plugins).unwrap(),
            vec![],
        );
        for _ in 0..5 {
            song.decode(&mut out).unwrap();
        }
        let reached = song.seek(Duration::from_millis(2500)).unwrap();
        assert!(reached.abs_diff(Duration::from_millis(2500)) < Duration::from_millis(100));
        out.clear();
        while song.decode(&mut out).unwrap() {}
        let seconds = out.len() as f64 / (rate * channels) as f64;
        assert!(
            (1.4..1.6).contains(&seconds),
            "1.5 s after the seek: {seconds}"
        );
    }

    /// Searches YouTube Music for real: `cargo test -p sources -- --ignored`.
    #[test]
    #[ignore = "reaches YouTube"]
    fn searching_finds_youtube_music_songs() {
        let source = YouTube::new(std::env::temp_dir().join("motif-youtube-search"));
        let found = source.search("Daft Punk Get Lucky", None).unwrap();
        let Some(Item::Track(first)) = found.first() else {
            panic!("a song first: {found:?}");
        };
        assert!(first.title.contains("Get Lucky"), "{first:?}");
        assert!(first.artist.contains("Daft Punk"), "{first:?}");
        let looked_up = source.track(&first.id, None).unwrap();
        assert_eq!(looked_up.id, first.id);
    }

    /// Plays a music video for real, through yt-dlp on PATH: SponsorBlock
    /// marks its first 21.8 s and last 32.1 s of 282 s as not music.
    #[test]
    #[ignore = "reaches YouTube; needs a recent yt-dlp"]
    fn a_music_videos_intro_and_outro_are_skipped_and_it_seeks() {
        let dir = std::env::temp_dir().join(format!("motif-yt-play-{}", std::process::id()));
        let source = YouTube::new(dir.clone());
        let open = || match source.open("kJQP7kiw5Fk", None).unwrap() {
            Opened::Decoded(song) => song,
            Opened::Bytes(_) => panic!("nothing to skip?"),
        };
        let mut song = open();
        let (rate, channels) = (song.sample_rate() as usize, song.channels());
        let mut out = Vec::new();
        while song.decode(&mut out).unwrap() {}
        let seconds = out.len() as f64 / (rate * channels) as f64;
        assert!((225.0..231.0).contains(&seconds), "228 s heard: {seconds}");

        let mut song = open();
        let reached = song.seek(Duration::from_secs(120)).unwrap();
        assert!(reached.abs_diff(Duration::from_secs(120)) < Duration::from_millis(100));
        out.clear();
        while song.decode(&mut out).unwrap() {}
        let seconds = out.len() as f64 / (rate * channels) as f64;
        assert!(
            (105.0..111.0).contains(&seconds),
            "the song's 120 s (the video's 141.8 s) to 249.9 s: {seconds}"
        );
        assert_eq!(
            source.fetches.count.load(Ordering::Relaxed),
            1,
            "fetched once"
        );
        drop(song);

        // A song with nothing to skip, opened as the engine does: it asks
        // once for a decoder, then each decoder plugin opens it again.
        let source = Arc::new(source);
        let opener = source.clone();
        let stream = engine::Source::Stream {
            name: "youtube:dQw4w9WgXcQ".into(),
            open: Arc::new(move || opener.open("dQw4w9WgXcQ", None)),
            streamed: watch::channel(None).1,
            observe: None,
        };
        let song = engine::audio::decoder::open(&stream, &engine::audio::decoder::all()).unwrap();
        assert_eq!(
            source.fetches.count.load(Ordering::Relaxed),
            2,
            "fetched once more"
        );
        drop((song, stream, source));
        let _ = std::fs::remove_dir_all(dir);
    }
}
