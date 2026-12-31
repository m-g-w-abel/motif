//! Search online (#375): MusicBrainz first, then each source searched for
//! each recording it found, the sources' own results merged in.
//!
//! MusicBrainz allows one request a second and, when busy, turns most away
//! with a 503 for minutes (spike #371): every search shares one client that
//! keeps the spacing, caches answers and backs off, and a 503 is waited out,
//! never taken for "nothing found". The sources answer first, so their
//! results show while MusicBrainz is slow.

use std::{
    cell::RefCell,
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use protocol::{
    MusicBrainzStatus, OnlineAlbum, OnlineArtist, OnlineAt, OnlinePlaylist, OnlinePlaylistSong,
    OnlineResults, OnlineSong, SourceKind, SourceRef, StreamedSong, TrackRef,
};
use serde_json::Value;

use crate::{Item, PlaylistLink, Source, Sources, Track, apple_playlist};

const API: &str = "https://musicbrainz.org/ws/2/";
/// Covers of MusicBrainz releases; not MusicBrainz's host, so not paced.
pub(crate) const COVER_ART: &str = "https://coverartarchive.org/";
/// MusicBrainz asks for one request a second; a little more keeps clear of it.
const SPACING: Duration = Duration::from_millis(1100);
/// How many recordings are looked for on the sources.
const RECORDINGS: usize = 8;

/// Why a request got no answer.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Refused {
    /// 503: too many requests; try again after the wait, if it said one.
    Busy(Option<Duration>),
    Failed(String),
}

pub(crate) type Fetch = Box<dyn Fn(&str) -> Result<String, Refused> + Send + Sync>;

/// Gives the web page at an address, or why it can't.
type Page = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// The MusicBrainz web service, shared by every search on this device.
pub struct MusicBrainz {
    fetch: Fetch,
    spacing: Duration,
    slot: Mutex<Slot>,
    cache: Mutex<HashMap<String, Value>>,
    /// Whether a cover exists at a URL (asked before showing one).
    pub(crate) covers: Box<dyn Fn(&str) -> bool + Send + Sync>,
    /// An Apple Music playlist's page, by its address.
    pub(crate) apple: Page,
}

#[derive(Default)]
struct Slot {
    /// When the last answer came: from then, not from asking, as a search that
    /// stalls between taking its turn and sending would otherwise send just after
    /// the next one.
    last: Option<Instant>,
    /// A request is out; the next waits for its answer.
    asking: bool,
    /// Asked to wait (503) until then.
    until: Option<Instant>,
    /// The next wait when none is given; doubles while it stays busy.
    backoff: Duration,
}

/// What [`MusicBrainz::get`] got instead of an answer.
pub(crate) enum Missed {
    Unwanted,
    Busy(Duration),
    Failed(String),
}

impl MusicBrainz {
    /// Over HTTPS, as Motif with its User-Agent, as MusicBrainz asks.
    pub fn online() -> Self {
        Self::new(Box::new(http), SPACING)
    }

    /// Every request fails.
    pub(crate) fn offline() -> Self {
        let offline = Box::new(|_: &str| Err(Refused::Failed("offline".into())));
        Self {
            apple: Box::new(|_| Err("offline".into())),
            ..Self::new(offline, SPACING)
        }
    }

    pub(crate) fn new(fetch: Fetch, spacing: Duration) -> Self {
        Self {
            fetch,
            spacing,
            slot: Mutex::default(),
            cache: Mutex::default(),
            covers: Box::new(|url| {
                client().is_ok_and(|c| c.head(url).send().is_ok_and(|r| r.status().is_success()))
            }),
            apple: Box::new(apple_playlist::fetch),
        }
    }

    /// `path` (after `ws/2/`) with `params`, as JSON: from the cache, else
    /// once its turn comes, while `wanted`.
    pub(crate) fn get(
        &self,
        path: &str,
        params: &[(&str, &str)],
        wanted: &dyn Fn() -> bool,
    ) -> Result<Value, Missed> {
        let url = reqwest::Url::parse_with_params(&format!("{API}{path}"), params)
            .map_err(|e| Missed::Failed(e.to_string()))?;
        let mut url = url.to_string();
        url += "&fmt=json";
        loop {
            if let Some(hit) = self
                .cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&url)
            {
                return Ok(hit.clone());
            }
            if !wanted() {
                return Err(Missed::Unwanted);
            }
            let now = Instant::now();
            let wait = {
                let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
                if slot.asking {
                    Some(self.spacing)
                } else {
                    let next = [slot.last.map(|l| l + self.spacing), slot.until]
                        .into_iter()
                        .flatten()
                        .max()
                        .unwrap_or(now);
                    if next <= now {
                        slot.asking = true;
                        None
                    } else {
                        Some(next - now)
                    }
                }
            };
            match wait {
                // Short steps, so a search let go of stops soon.
                Some(wait) => std::thread::sleep(wait.min(Duration::from_millis(100))),
                None => break,
            }
        }
        let answer = (self.fetch)(&url);
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        (slot.asking, slot.last) = (false, Some(Instant::now()));
        match answer {
            Ok(body) => {
                slot.backoff = Duration::ZERO;
                let value: Value = serde_json::from_str(&body)
                    .map_err(|e| Missed::Failed(format!("MusicBrainz sent {e}")))?;
                let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                // shortcut: forgets everything at 256 answers; an LRU if searches repeat across that.
                if cache.len() >= 256 {
                    cache.clear();
                }
                cache.insert(url, value.clone());
                Ok(value)
            }
            Err(Refused::Busy(said)) => {
                slot.backoff =
                    (slot.backoff * 2).clamp(Duration::from_secs(2), Duration::from_secs(64));
                let wait = said.unwrap_or(slot.backoff);
                slot.until = Some(Instant::now() + wait);
                Err(Missed::Busy(wait))
            }
            Err(Refused::Failed(why)) => Err(Missed::Failed(why)),
        }
    }

    /// A JSON answer from MusicBrainz, waiting out its 503s for up to half
    /// a minute.
    pub(crate) fn ask(&self, path: &str, params: &[(&str, &str)]) -> Result<Value, String> {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            match self.get(path, params, &|| Instant::now() < until) {
                Ok(found) => return Ok(found),
                Err(Missed::Busy(_)) => {}
                Err(Missed::Unwanted) => return Err("MusicBrainz is busy".into()),
                Err(Missed::Failed(why)) => return Err(why),
            }
        }
    }

    /// A JSON answer from another site (Wikidata): not paced, not cached.
    pub(crate) fn other(&self, url: &str) -> Result<Value, String> {
        let body = (self.fetch)(url).map_err(|refused| match refused {
            Refused::Busy(_) => "busy".to_owned(),
            Refused::Failed(why) => why,
        })?;
        serde_json::from_str(&body).map_err(|e| e.to_string())
    }
}

fn http(url: &str) -> Result<String, Refused> {
    let response = client()
        .map_err(Refused::Failed)?
        .get(url)
        .send()
        .map_err(|e| Refused::Failed(e.to_string()))?;
    let status = response.status();
    if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
        return Err(Refused::Busy(retry_after(&response)));
    }
    if !status.is_success() {
        return Err(Refused::Failed(format!("MusicBrainz answered {status}")));
    }
    response.text().map_err(|e| Refused::Failed(e.to_string()))
}

pub(crate) fn retry_after(response: &reqwest::blocking::Response) -> Option<Duration> {
    let said = response.headers().get(reqwest::header::RETRY_AFTER)?;
    said.to_str().ok()?.parse().ok().map(Duration::from_secs)
}

/// The most bytes read of a picture.
const MAX_ART: u64 = 8 << 20;

/// Why [`Sources::fetch_picture`] has no picture.
#[derive(Debug, Clone, PartialEq)]
pub enum NoPicture {
    /// Its service says there is none.
    Missing,
    /// It couldn't be had now (no answer, a busy service); asking again may do.
    Failed(String),
}

impl std::fmt::Display for NoPicture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => f.write_str("no such picture"),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

/// The longest a picture service's Retry-After is kept to.
pub(crate) const MAX_REST: Duration = Duration::from_secs(10 * 60);

pub(crate) fn client() -> Result<&'static reqwest::blocking::Client, String> {
    use std::sync::OnceLock;
    static CLIENT: OnceLock<Result<reqwest::blocking::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| client_builder().build().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(Clone::clone)
}

pub(crate) fn client_builder() -> reqwest::blocking::ClientBuilder {
    // Fails harmlessly once a provider is installed.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let builder = reqwest::blocking::Client::builder()
        .user_agent(concat!(
            "Motif/",
            env!("CARGO_PKG_VERSION"),
            " ( https://github.com/m-g-w-abel/motif )"
        ))
        .timeout(Duration::from_secs(15));
    match library::tls_roots() {
        Some(roots) => builder.tls_certs_only(roots),
        None => builder,
    }
}

/// What MusicBrainz knows a radio's "first - second" to be.
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    /// The station sends "Title - Artist": `first` was the title.
    pub swapped: bool,
    pub artist: String,
    pub title: String,
    /// The release's front cover (an art key), if it has one.
    pub art: Option<String>,
}

impl Sources {
    /// The recording a radio's "`first` - `second`" is, in the order the
    /// station sends it (`known`, learned from an earlier match) or, not yet
    /// known, either way round. At most one MusicBrainz request an order;
    /// `None` if it knows neither, is busy, or `wanted` turns false.
    pub fn recording_of(
        &self,
        first: &str,
        second: &str,
        known: Option<bool>,
        wanted: &dyn Fn() -> bool,
    ) -> Option<Recording> {
        let orders: &[bool] = match known {
            Some(true) => &[true],
            Some(false) => &[false],
            None => &[false, true],
        };
        let quoted = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        for &swapped in orders {
            let (artist, title) = if swapped {
                (second, first)
            } else {
                (first, second)
            };
            // "A and B" matches no credit as a phrase: ask by the lead artist.
            let lead = [" and ", " & ", " feat. ", " ft. ", ", "]
                .iter()
                .filter_map(|sep| artist.split_once(sep).map(|(a, _)| a))
                .min_by_key(|a| a.len())
                .unwrap_or(artist);
            let query = format!(
                "recording:\"{}\" AND artist:\"{}\"",
                quoted(title),
                quoted(lead)
            );
            let params = [("query", query.as_str()), ("limit", "10")];
            // MusicBrainz turns away a share of everyone when it is overloaded (x-ratelimit-zone: global),
            // each busy answer asking for a second or so: keep at it for a while, as a song lasts minutes.
            let found = (0..20).find_map(|_| {
                match self.0.musicbrainz.get("recording", &params, wanted) {
                    Err(Missed::Busy(_)) => None,
                    other => Some(other),
                }
            })?;
            let found = found.ok()?;
            for found in list(&found, "recordings") {
                let credit = credit(found);
                if !overlaps(&credit.names, artist) || !title_ok(title, &text(found, "title")) {
                    continue;
                }
                let art = credit.release_id.and_then(|id| {
                    let cover = format!("{COVER_ART}release/{id}/front-1200");
                    let probe = format!("{COVER_ART}release/{id}/front-500");
                    (self.0.musicbrainz.covers)(&probe).then(|| self.art_key(cover))
                });
                return Some(Recording {
                    swapped,
                    artist: credit.shown,
                    title: text(found, "title"),
                    art,
                });
            }
        }
        None
    }

    /// Searches online for `search`, calling `publish` with everything found
    /// so far whenever it finds more, until done or no longer `wanted`
    /// (checked before every request). `owned` gives a song as the library
    /// has it, asked for a playlist's songs before the sources are. Blocks on
    /// the network.
    pub fn search_online(
        &self,
        search: &str,
        owned: &dyn Fn(&TrackRef) -> Option<TrackRef>,
        wanted: &dyn Fn() -> bool,
        publish: &mut dyn FnMut(&OnlineResults),
    ) {
        let mut run = Search {
            host: self,
            wanted,
            publish,
            results: OnlineResults {
                search: search.to_owned(),
                ..Default::default()
            },
            recordings: Vec::new(),
            owned,
            unasked: &RefCell::default(),
            nearest: None,
        };
        run.go(search);
    }

    /// The songs of album `title` by `artist` as the first source that has
    /// it streams them, in album order, named as asked (so added to the
    /// library they join that album): one of `on`, where it is known to be,
    /// else one whose search finds it. Empty if none has it, an error if a
    /// source that might couldn't be asked. Blocks on the network.
    pub fn album_online(
        &self,
        artist: &str,
        title: &str,
        on: &[SourceRef],
    ) -> Result<Vec<StreamedSong>, String> {
        let sources: Vec<_> = (self.0.sources.iter())
            .filter(|s| self.ready(s.as_ref()).is_ok())
            .collect();
        let mut failed = None;
        let mut failing = |source: &dyn Source, why| {
            failed = Some(format!("{}: {why}", source.name()));
        };
        for source in &sources {
            let Some(at) = on.iter().find(|at| at.source == source.id()) else {
                continue;
            };
            match self.album_songs(source.id(), &at.id, artist, title) {
                Ok(songs) if songs.is_empty() => {}
                Ok(songs) => return Ok(songs),
                Err(why) => failing(source.as_ref(), why),
            }
        }
        // An album that is only itself is no other source's of that title.
        if self.only_itself(on) {
            return failed.map_or(Ok(Vec::new()), Err);
        }
        let wanted = [artist.to_owned()];
        for source in sources.iter().filter(|s| s.stands_in()) {
            let id = source.id();
            let items = match self.call(id, |s, secret| {
                s.search(&format!("{artist} {title}"), secret)
            }) {
                Ok(items) => items,
                Err(why) => {
                    failing(source.as_ref(), why);
                    continue;
                }
            };
            // How close each album's title is: the same title, then the same but
            // for brackets, then one only containing it ("Hits" in "Hits Live").
            let closeness = |got: &str| {
                if norm(got) == norm(title) {
                    Some(0)
                } else if core(got) == core(title) {
                    Some(1)
                } else {
                    title_ok(title, got).then_some(2)
                }
            };
            let mut albums: Vec<_> = (items.into_iter())
                .filter_map(|item| match item {
                    Item::Album(a) if overlaps(&wanted, &a.artist) => {
                        Some((closeness(&a.title)?, a))
                    }
                    _ => None,
                })
                .collect();
            // Stable: the source's own order among albums as close.
            albums.sort_by_key(|(close, _)| *close);
            for (_, found) in albums {
                match self.album_songs(id, &found.id, artist, title) {
                    Ok(songs) if songs.is_empty() => {}
                    Ok(songs) => return Ok(songs),
                    Err(why) => failing(source.as_ref(), why),
                }
            }
        }
        failed.map_or(Ok(Vec::new()), Err)
    }

    /// Whether an album known to be `on` these is one that only
    /// [stands for itself](Source::stands_in).
    pub(crate) fn only_itself(&self, on: &[SourceRef]) -> bool {
        (on.iter()).any(|at| self.find(&at.source).is_some_and(|s| !s.stands_in()))
    }

    /// The songs of source `source`'s album `id`, as [`Sources::album_online`]
    /// has them.
    fn album_songs(
        &self,
        source: &str,
        id: &str,
        artist: &str,
        title: &str,
    ) -> Result<Vec<StreamedSong>, String> {
        let found = self.call(source, |s, secret| s.album(id, secret))?;
        // An album's songs on a source may have no picture of their own.
        let cover = found.art.map(|url| self.art_key(url));
        Ok((found.tracks.into_iter().enumerate())
            .map(|(i, t)| StreamedSong {
                track: TrackRef {
                    source: source.into(),
                    id: t.id,
                    title: Some(t.title),
                    artist: Some(t.artist),
                    album: Some(title.to_owned()),
                    duration_ms: t.duration_ms,
                    art: t.art.map(|url| self.art_key(url)).or_else(|| cover.clone()),
                    ..Default::default()
                },
                album_artist: Some(artist.to_owned()),
                track_no: Some(i as u32 + 1),
            })
            .collect())
    }

    /// The URL of picture `key` from a search online, if one showed it.
    pub fn online_art(&self, key: &str) -> Option<String> {
        let server = self.0.servers.as_ref().and_then(|s| s.cover_url(key));
        server.or_else(|| self.0.online_art.lock().unwrap().get(key).cloned())
    }

    /// [`Sources::fetch_picture`], for who only shows why it failed.
    pub fn fetch_online_art(&self, key: &str) -> Option<Result<Vec<u8>, String>> {
        Some(self.fetch_picture(key)?.map_err(|e| e.to_string()))
    }

    /// Fetches picture `key` from a search online: `None` if no search
    /// showed it. One its service doesn't have is forgotten, so it isn't
    /// asked for again. Blocks on the network.
    pub fn fetch_picture(&self, key: &str) -> Option<Result<Vec<u8>, NoPicture>> {
        let url = self.online_art(key)?;
        let mut fetched = self.fetch(&url);
        // Not every release has a 1200 px cover; most have a 500 px one.
        if let (Err(first), Some(base)) = (&fetched, url.strip_suffix("/front-1200")) {
            fetched = match (first, self.fetch(&format!("{base}/front-500"))) {
                (NoPicture::Failed(_), Err(NoPicture::Missing)) => Err(first.clone()),
                (_, smaller) => smaller,
            };
        }
        if fetched == Err(NoPicture::Missing) {
            self.0.online_art.lock().unwrap().remove(key);
        }
        Some(fetched)
    }

    fn fetch(&self, url: &str) -> Result<Vec<u8>, NoPicture> {
        use std::io::Read;
        let failed = |why: String| NoPicture::Failed(why);
        let host = reqwest::Url::parse(url).map_err(|e| failed(e.to_string()))?;
        let host = host.authority().to_owned();
        let rests = self.0.art_rests.lock().unwrap().get(&host).copied();
        if rests.is_some_and(|until| Instant::now() < until) {
            return Err(failed("asked to wait".into()));
        }
        // Without the URL: a media server's cover URL holds its token.
        let response = (client().map_err(failed)?.get(url).send())
            .map_err(|e| failed(e.without_url().to_string()))?;
        let status = response.status();
        if matches!(status.as_u16(), 404 | 410) {
            return Err(NoPicture::Missing);
        }
        if !status.is_success() {
            if let Some(wait) = retry_after(&response) {
                let until = Instant::now() + wait.min(MAX_REST);
                self.0.art_rests.lock().unwrap().insert(host, until);
            }
            return Err(failed(format!("answered {status}")));
        }
        let mut bytes = Vec::new();
        (response.take(MAX_ART).read_to_end(&mut bytes)).map_err(|e| failed(e.to_string()))?;
        Ok(bytes)
    }

    /// The art key picture `url` is served by.
    pub(crate) fn art_key(&self, url: String) -> String {
        let key = blake3::hash(url.as_bytes()).to_hex()[..32].to_owned();
        let mut known = self.0.online_art.lock().unwrap();
        // shortcut: forgets all at once when full; an LRU if long sessions need it.
        if known.len() >= 4096 {
            known.clear();
        }
        known.insert(key.clone(), url);
        key
    }
}

/// Who a MusicBrainz result credits, for telling whether a source's
/// result is by them: names, sort names and, fetched only when needed,
/// aliases (上海アリス幻樂団 is Team Shanghai Alice).
#[derive(Default)]
pub(crate) struct Credit {
    pub(crate) shown: String,
    pub(crate) names: Vec<String>,
    ids: Vec<String>,
    aliased: bool,
    /// The first release it is on, for searching by album.
    release: Option<String>,
    /// That release's MusicBrainz id, for its cover.
    release_id: Option<String>,
}

struct Search<'a> {
    host: &'a Sources,
    wanted: &'a dyn Fn() -> bool,
    publish: &'a mut dyn FnMut(&OnlineResults),
    /// Songs, albums and artists. A shown song keeps its place: new ones
    /// go below, and a source's song found to be a recording becomes it.
    results: OnlineResults,
    /// MusicBrainz's recordings not shown yet, with who credits them.
    recordings: Vec<(OnlineSong, Credit)>,
    owned: &'a dyn Fn(&TrackRef) -> Option<TrackRef>,
    /// Why a source couldn't be asked for a song ([`Search::ask`]).
    unasked: &'a RefCell<Option<String>>,
    /// The song asked for, but of another length ([`Search::near`]).
    nearest: Option<Nearest>,
}

/// A song `source` has, by how far it is from the one wanted: whether its
/// title has more to it, then its length.
struct Nearest {
    off: (bool, u64),
    source: &'static str,
    track: Track,
}

impl Search<'_> {
    fn go(&mut self, search: &str) {
        if !(self.wanted)() {
            return;
        }
        // A pasted link is looked up where it can be, and nowhere else.
        let link = is_link(search.trim()).then(|| search.trim());
        let mut search = link.unwrap_or(search);
        // One that names a playlist, by the source it is on (#389).
        let on_playlist = link.and_then(|link| self.host.playlist_link(link));
        let of_song;
        match on_playlist {
            Some((source, PlaylistLink::Playlist(id))) => return self.playlist(source, &id),
            Some((service, PlaylistLink::Listed(page))) => return self.listed(service, &page),
            Some((_, PlaylistLink::Song { link, playlist })) => {
                self.results.in_playlist = playlist;
                of_song = link;
                search = &of_song;
            }
            None => {}
        }
        // The sources first: they answer in about a second, each shown as it does.
        let mut artists = Vec::new();
        let ready = self.ready().into_iter();
        // shortcut: one source after another; in parallel once several are slow.
        for source in ready.filter(|s| link.is_none() || s.takes_links()) {
            if !(self.wanted)() {
                return;
            }
            let at = |id: &str| OnlineAt {
                source: source.id().into(),
                name: source.name().into(),
                id: id.into(),
            };
            match self
                .host
                .call(source.id(), |s, secret| s.search(search, secret))
            {
                Ok(items) => {
                    for item in items {
                        match item {
                            Item::Track(t) => {
                                let mut song = song(&t, vec![at(&t.id)]);
                                song.art = t.art.map(|url| self.host.art_key(url));
                                self.results.songs.push(song);
                            }
                            Item::Album(a) => self.results.albums.push(OnlineAlbum {
                                title: a.title,
                                artist: a.artist,
                                musicbrainz: None,
                                art: a.art.map(|url| self.host.art_key(url)),
                                on: vec![at(&a.id)],
                            }),
                            Item::Artist(a) => artists.push(OnlineArtist {
                                name: a.name,
                                about: None,
                                musicbrainz: None,
                                on: vec![at(&a.id)],
                            }),
                        }
                    }
                }
                Err(err) => self
                    .results
                    .failed
                    .push(format!("{}: {err}", source.name())),
            }
            self.results.artists.clone_from(&artists);
            self.show();
        }
        if link.is_some() {
            self.results.musicbrainz = MusicBrainzStatus::Done;
            self.results.done = true;
        }
        self.show();
        if link.is_some() {
            return;
        }

        if let Some(found) = self.musicbrainz(
            "recording",
            &[("query", search), ("dismax", "true"), ("limit", "25")],
        ) {
            self.recordings(&found);
            for (want, credit) in std::mem::take(&mut self.recordings) {
                self.find(want, credit);
                if !(self.wanted)() {
                    return;
                }
            }
        }
        if let Some(found) = self.musicbrainz(
            "release-group",
            &[("query", search), ("dismax", "true"), ("limit", "8")],
        ) {
            for found in list(&found, "release-groups") {
                self.find_album(found);
                if !(self.wanted)() {
                    return;
                }
            }
        }
        if let Some(found) = self.musicbrainz(
            "artist",
            &[("query", search), ("dismax", "true"), ("limit", "8")],
        ) {
            self.results.artists = artists_of(&found, artists);
        }
        if !(self.wanted)() {
            return;
        }
        if !matches!(self.results.musicbrainz, MusicBrainzStatus::Failed { .. }) {
            self.results.musicbrainz = MusicBrainzStatus::Done;
        }
        self.results.done = true;
        self.show();
    }

    /// Shows playlist `id` of `source`, a pasted link's.
    fn playlist(&mut self, source: &str, id: &str) {
        match self.host.call(source, |s, secret| s.playlist(id, secret)) {
            Ok(found) => {
                let track = |t: Track| TrackRef {
                    source: source.into(),
                    id: t.id,
                    title: Some(t.title),
                    artist: Some(t.artist),
                    album: t.album,
                    duration_ms: t.duration_ms,
                    art: t.art.map(|url| self.host.art_key(url)),
                    ..Default::default()
                };
                self.results.playlist = Some(OnlinePlaylist {
                    source: source.into(),
                    id: found.id,
                    name: found.name,
                    songs: (found.songs.into_iter())
                        .map(|(t, left_out)| OnlinePlaylistSong {
                            track: track(t),
                            left_out: left_out.map(Into::into),
                            other_length: None,
                            listed_as: None,
                        })
                        .collect(),
                    hidden: found.hidden,
                    looking: 0,
                });
            }
            Err(why) => self.results.failed.push(why),
        }
        self.results.musicbrainz = MusicBrainzStatus::Done;
        self.results.done = true;
        self.show();
    }

    /// Shows the playlist at `page` of `service`, which plays nothing here:
    /// each song as the library has it, else as the first source in the
    /// user's order streams it, shown as it is found.
    fn listed(&mut self, service: &str, page: &str) {
        self.results.musicbrainz = MusicBrainzStatus::Done;
        let page = (self.host.0.musicbrainz.apple)(page);
        let found = match page.and_then(|page| apple_playlist::read(&page)) {
            Ok(found) => found,
            Err(why) => {
                self.results.failed.push(why);
                self.results.done = true;
                return self.show();
            }
        };
        if found.cut {
            self.results.failed.push(format!(
                "This playlist goes on, but Apple Music's page shows only its first {} songs: the rest can't be added",
                found.songs.len()
            ));
        }
        // One lacking its add-on is asked too, after the others: its songs
        // play once it has it, or on a linked engine.
        let host = &self.host.0;
        let mut sources = host.sources.clone();
        sources.retain(|s| s.stands_in() && self.host.usable(&**s).is_ok());
        let order = self.host.ranking().order;
        sources.sort_by_cached_key(|s| {
            let ready = self.host.ready(&**s);
            let late = ready.is_err();
            self.results.failed.extend(ready.err());
            (late, order.iter().position(|k| *k == s.kind()))
        });
        let mut playlist = OnlinePlaylist {
            source: service.into(),
            id: found.id,
            name: found.name,
            songs: Vec::new(),
            hidden: found.hidden,
            looking: found.songs.len() as u32,
        };
        self.results.playlist = Some(playlist.clone());
        self.show();
        let mut unanswered = 0;
        for song in found.songs {
            if !(self.wanted)() {
                return;
            }
            let listed_as = Some(song.id.clone());
            let (track, left_out) = self.play_listed(service, song, &sources);
            let nearest = self.nearest.take().filter(|_| left_out.is_some());
            let other_length = nearest.map(|n| TrackRef {
                source: n.source.into(),
                id: n.track.id,
                title: Some(n.track.title),
                artist: Some(n.track.artist),
                album: n.track.album,
                duration_ms: n.track.duration_ms,
                art: n.track.art.map(|url| self.host.art_key(url)),
                ..Default::default()
            });
            if !(self.wanted)() {
                return;
            }
            match self.unasked.take().filter(|_| left_out.is_some()) {
                // One song can fail alone; in a row, the source is out of reach.
                Some(why) if unanswered == 2 => {
                    self.results.failed.push(format!(
                        "Stopped looking for this playlist's songs: try its link again later. {why}"
                    ));
                    break;
                }
                Some(_) => unanswered += 1,
                None => unanswered = 0,
            }
            playlist.looking -= 1;
            playlist.songs.push(OnlinePlaylistSong {
                track,
                left_out,
                other_length,
                listed_as,
            });
            self.results.done = playlist.looking == 0;
            self.results.playlist = Some(playlist.clone());
            self.show();
        }
        if !self.results.done {
            self.results.done = true;
            self.show();
        }
    }

    /// What plays `song` of a playlist of `service`, named as it is there,
    /// or why nothing does.
    fn play_listed(
        &mut self,
        service: &str,
        song: apple_playlist::Song,
        sources: &[std::sync::Arc<dyn Source>],
    ) -> (TrackRef, Option<String>) {
        let track = TrackRef {
            source: service.into(),
            id: song.id,
            title: Some(song.title.clone()),
            artist: Some(song.artist.clone()),
            album: song.album.clone(),
            duration_ms: song.duration_ms,
            ..Default::default()
        };
        if let Some(held) = (self.owned)(&track) {
            return (held, None);
        }
        let want = OnlineSong {
            title: song.title,
            artist: song.artist.clone(),
            duration_ms: song.duration_ms,
            ..Default::default()
        };
        let mut credit = Credit {
            names: song.artists.into_iter().chain([song.artist]).collect(),
            release: song.album,
            ..Default::default()
        };
        self.unasked.take();
        self.nearest = None;
        for source in sources {
            if let Some(found) = self.ask(source.as_ref(), &want, &mut credit) {
                let track = TrackRef {
                    source: source.id().into(),
                    id: found.id,
                    art: found.art.map(|url| self.host.art_key(url)),
                    ..track
                };
                return (track, None);
            }
        }
        let why = match (&*self.unasked.borrow(), &self.nearest) {
            (Some(why), _) => format!("Couldn’t be looked for. {why}"),
            (None, Some(_)) => "Found only at another length".into(),
            (None, None) => "Not found on any of your sources".into(),
        };
        (track, Some(why))
    }

    fn show(&mut self) {
        (self.publish)(&self.results);
    }

    /// The sources whose songs and albums may be what MusicBrainz knows.
    fn standing_in(&self) -> Vec<std::sync::Arc<dyn crate::Source>> {
        let mut ready = self.ready();
        ready.retain(|s| s.stands_in());
        ready
    }

    fn ready(&self) -> Vec<std::sync::Arc<dyn crate::Source>> {
        let host = &self.host.0;
        host.sources
            .iter()
            .filter(|s| self.host.ready(s.as_ref()).is_ok())
            .cloned()
            .collect()
    }

    /// A MusicBrainz answer, waiting out its 503s; `None` if it failed (the
    /// status says why) or the search is let go of.
    fn musicbrainz(&mut self, path: &str, params: &[(&str, &str)]) -> Option<Value> {
        loop {
            if matches!(self.results.musicbrainz, MusicBrainzStatus::Failed { .. }) {
                return None;
            }
            match self.host.0.musicbrainz.get(path, params, self.wanted) {
                Ok(found) => {
                    self.results.musicbrainz = MusicBrainzStatus::Searching;
                    return Some(found);
                }
                Err(Missed::Unwanted) => return None,
                Err(Missed::Busy(wait)) => {
                    let retry_s = wait.as_secs_f32().ceil() as u32;
                    self.results.musicbrainz = MusicBrainzStatus::Busy { retry_s };
                    self.show();
                }
                Err(Missed::Failed(reason)) => {
                    self.results.musicbrainz = MusicBrainzStatus::Failed { reason };
                    self.show();
                }
            }
        }
    }

    fn recordings(&mut self, found: &Value) {
        for found in list(found, "recordings") {
            let credit = credit(found);
            let song = OnlineSong {
                title: text(found, "title"),
                artist: credit.shown.clone(),
                album: credit.release.clone(),
                duration_ms: found["length"].as_u64(),
                musicbrainz: Some(text(found, "id")),
                isrc: found["isrcs"][0].as_str().map(Into::into),
                plays: Vec::new(),
                art: credit.release_id.as_ref().map(|id| {
                    self.host
                        .art_key(format!("{COVER_ART}release/{id}/front-1200"))
                }),
            };
            // The same song on other releases: shown once.
            let again = self.recordings.iter().any(|(s, _)| {
                core(&s.title) == core(&song.title)
                    && norm(&s.artist) == norm(&song.artist)
                    && close(s.duration_ms, song.duration_ms, 3000)
            });
            if again || self.recordings.len() >= RECORDINGS {
                continue;
            }
            self.recordings.push((song, credit));
        }
    }

    /// Finds what plays recording `want` and shows it there: the shown
    /// row of a source's song it is (named and pictured as MusicBrainz has
    /// it, in place), else a new row below. One nothing plays isn't shown.
    fn find(&mut self, mut want: OnlineSong, mut credit: Credit) {
        let mut mine = None;
        for at in 0..self.results.songs.len() {
            let shown = &self.results.songs[at];
            if shown.musicbrainz.is_some() || !self.host.stands_in(&shown.plays[0].source) {
                continue;
            }
            let (title, artist, length) =
                (shown.title.clone(), shown.artist.clone(), shown.duration_ms);
            let kind = self.host.kind(&shown.plays[0].source);
            if self.same(&want, &mut credit, &title, &artist, length, kind) {
                mine = Some(at);
                break;
            }
        }
        let (mut plays, mut source_art) = match mine {
            Some(at) => (
                self.results.songs[at].plays.clone(),
                self.results.songs[at].art.clone(),
            ),
            None => (Vec::new(), None),
        };
        for source in self.standing_in() {
            if plays.iter().any(|p: &OnlineAt| p.source == source.id()) {
                continue;
            }
            if let Some(track) = self.ask(source.as_ref(), &want, &mut credit) {
                plays.push(OnlineAt {
                    source: source.id().into(),
                    name: source.name().into(),
                    id: track.id,
                });
                if source_art.is_none() {
                    source_art = track.art.map(|url| self.host.art_key(url));
                }
            }
        }
        if plays.is_empty() || !(self.wanted)() {
            return;
        }
        let order = self.host.ranking().order;
        plays.sort_by_key(|p| {
            let kind = self.host.kind(&p.source);
            order.iter().position(|k| Some(*k) == kind)
        });
        // A source's own picture over the release's cover.
        want.art = source_art.or(want.art);
        want.plays = plays;
        // A row already playing it: this recording names it, unless another did.
        let row = mine.or_else(|| {
            let songs = &self.results.songs;
            songs
                .iter()
                .position(|s| s.plays.iter().any(|p| want.plays.contains(p)))
        });
        match row {
            Some(at) if self.results.songs[at].musicbrainz.is_none() => {
                self.results.songs[at] = want;
            }
            Some(_) => return,
            None => self.results.songs.push(want),
        }
        self.show();
    }

    /// Source `source`'s id of `want`: by ISRC where it can, else artist
    /// and title, else its album and then the song on it.
    fn ask(
        &mut self,
        source: &dyn crate::Source,
        want: &OnlineSong,
        credit: &mut Credit,
    ) -> Option<Track> {
        let unasked = self.unasked;
        let search = |query: &str| -> Vec<Item> {
            if !(self.wanted)() {
                return Vec::new();
            }
            self.host
                .call(source.id(), |s, secret| s.search(query, secret))
                .unwrap_or_else(|why| {
                    unasked.replace(Some(format!("{}: {why}", source.name())));
                    Vec::new()
                })
        };
        let mut queries = Vec::new();
        if let (true, Some(isrc)) = (source.searches_isrc(), &want.isrc) {
            queries.push(format!("\"{isrc}\""));
        }
        queries.push(format!("{} {}", want.artist, want.title));
        let kind = Some(source.kind());
        for query in queries {
            for item in search(&query) {
                let Item::Track(t) = item else { continue };
                if self.same(want, credit, &t.title, &t.artist, t.duration_ms, kind) {
                    return Some(t);
                }
                self.near(source.id(), want, credit, t);
            }
        }
        // Game music often goes by another title or credit there: find the album.
        let release = credit.release.clone()?;
        let tolerance = tolerance(kind);
        for item in search(&format!("{} {release}", want.artist)) {
            let Item::Album(album) = item else { continue };
            if !title_ok(&release, &album.title) || !(self.wanted)() {
                continue;
            }
            let Ok(album) = self
                .host
                .call(source.id(), |s, secret| s.album(&album.id, secret))
            else {
                continue;
            };
            for mut t in album.tracks {
                // An album's songs may have no picture of their own.
                t.art = t.art.or_else(|| album.art.clone());
                if title_ok(&want.title, &t.title)
                    && close(want.duration_ms, t.duration_ms, tolerance)
                {
                    return Some(t);
                }
                self.near(source.id(), want, credit, t);
            }
        }
        None
    }

    /// Keeps `track` of `source`, which isn't `want`, if it is that song at
    /// another length and the nearest so far.
    fn near(&mut self, source: &'static str, want: &OnlineSong, credit: &Credit, track: Track) {
        let (Some(wanted), Some(length)) = (want.duration_ms, track.duration_ms) else {
            return;
        };
        if !title_ok(&want.title, &track.title) || !overlaps(&credit.names, &track.artist) {
            return;
        }
        // "Two Hearts" passes for "Two" too: the very title goes first.
        let off = (
            core(&want.title) != core(&track.title),
            wanted.abs_diff(length),
        );
        if self.nearest.as_ref().is_none_or(|n| off < n.off) {
            self.nearest = Some(Nearest { off, source, track });
        }
    }

    /// Whether a source's song is `want`: the title, the length within a
    /// few seconds, and the artist, by any name MusicBrainz knows them by.
    fn same(
        &mut self,
        want: &OnlineSong,
        credit: &mut Credit,
        title: &str,
        artist: &str,
        duration_ms: Option<u64>,
        kind: Option<SourceKind>,
    ) -> bool {
        title_ok(&want.title, title)
            && close(want.duration_ms, duration_ms, tolerance(kind))
            && self.credited(credit, artist)
    }

    fn credited(&mut self, credit: &mut Credit, artist: &str) -> bool {
        if overlaps(&credit.names, artist) {
            return true;
        }
        if credit.aliased {
            return false;
        }
        credit.aliased = true;
        for id in credit.ids.clone() {
            let path = format!("artist/{id}");
            if let Some(found) = self.musicbrainz(&path, &[("inc", "aliases")]) {
                credit.names.extend(aliases(&found));
            }
        }
        overlaps(&credit.names, artist)
    }

    /// Finds which sources have MusicBrainz release group `found` and shows
    /// it there, as for songs: the shown album of a source's that it is,
    /// named as MusicBrainz has it, in place, else a new row below. One no
    /// source has isn't shown.
    fn find_album(&mut self, found: &Value) {
        let mut credit = credit(found);
        let id = text(found, "id");
        let mut want = OnlineAlbum {
            title: text(found, "title"),
            artist: credit.shown.clone(),
            art: Some((self.host).art_key(format!("{COVER_ART}release-group/{id}/front-500"))),
            musicbrainz: Some(id),
            on: Vec::new(),
        };
        let mut mine = None;
        for at in 0..self.results.albums.len() {
            let shown = &self.results.albums[at];
            if shown.musicbrainz.is_some()
                || !self.host.stands_in(&shown.on[0].source)
                || !title_ok(&want.title, &shown.title)
            {
                continue;
            }
            if self.credited(&mut credit, &shown.artist.clone()) {
                mine = Some(at);
                break;
            }
        }
        let mut on = mine.map_or_else(Vec::new, |at| self.results.albums[at].on.clone());
        let query = format!("{} {}", want.artist, want.title);
        for source in self.standing_in() {
            if on.iter().any(|p: &OnlineAt| p.source == source.id()) || !(self.wanted)() {
                continue;
            }
            let found = self
                .host
                .call(source.id(), |s, secret| s.search(&query, secret))
                .unwrap_or_default();
            for item in found {
                if let Item::Album(album) = item
                    && title_ok(&want.title, &album.title)
                    && self.credited(&mut credit, &album.artist)
                {
                    on.push(OnlineAt {
                        source: source.id().into(),
                        name: source.name().into(),
                        id: album.id,
                    });
                    break;
                }
            }
        }
        if on.is_empty() || !(self.wanted)() {
            return;
        }
        want.on = on;
        // An album already shown from a source: this one names it, unless another did.
        let row = mine.or_else(|| {
            let albums = &self.results.albums;
            albums
                .iter()
                .position(|a| a.on.iter().any(|p| want.on.contains(p)))
        });
        match row {
            Some(at) if self.results.albums[at].musicbrainz.is_none() => {
                self.results.albums[at] = want;
            }
            Some(_) => return,
            None => self.results.albums.push(want),
        }
        self.show();
    }
}

/// MusicBrainz's artists, with the sources' artists of the same name (or
/// alias), then the rest of the sources'.
fn artists_of(found: &Value, direct: Vec<OnlineArtist>) -> Vec<OnlineArtist> {
    let mut artists = Vec::new();
    let mut names = Vec::new();
    for found in list(found, "artists") {
        let about = text(found, "disambiguation");
        artists.push(OnlineArtist {
            name: text(found, "name"),
            about: (!about.is_empty()).then_some(about),
            musicbrainz: Some(text(found, "id")),
            on: Vec::new(),
        });
        let mut known = vec![text(found, "name"), text(found, "sort-name")];
        known.extend(aliases(found));
        names.push(known.iter().map(|n| norm(n)).collect::<Vec<_>>());
    }
    let mut rest = Vec::new();
    for artist in direct {
        // Whole names only: ZUN isn't ZUNTATA.
        match names
            .iter()
            .position(|known| known.contains(&norm(&artist.name)))
        {
            Some(at) => artists[at].on.extend(artist.on),
            None => rest.push(artist),
        }
    }
    artists.extend(rest);
    artists
}

/// Whether `search` is a web link rather than words.
pub fn is_link(search: &str) -> bool {
    (search.starts_with("https://") || search.starts_with("http://"))
        && !search.contains(char::is_whitespace)
}

fn song(track: &Track, plays: Vec<OnlineAt>) -> OnlineSong {
    OnlineSong {
        title: track.title.clone(),
        artist: track.artist.clone(),
        album: track.album.clone(),
        duration_ms: track.duration_ms,
        plays,
        ..Default::default()
    }
}

pub(crate) fn list<'v>(found: &'v Value, key: &str) -> impl Iterator<Item = &'v Value> {
    found[key].as_array().into_iter().flatten()
}

pub(crate) fn text(found: &Value, key: &str) -> String {
    found[key].as_str().unwrap_or_default().to_owned()
}

pub(crate) fn aliases(found: &Value) -> Vec<String> {
    list(found, "aliases")
        .flat_map(|a| [text(a, "name"), text(a, "sort-name")])
        .collect()
}

pub(crate) fn credit(found: &Value) -> Credit {
    let mut credit = Credit {
        release: found["releases"][0]["title"].as_str().map(Into::into),
        release_id: found["releases"][0]["id"].as_str().map(Into::into),
        ..Default::default()
    };
    for part in list(found, "artist-credit") {
        credit.shown += &text(part, "name");
        credit.shown += &text(part, "joinphrase");
        let artist = &part["artist"];
        credit.names.extend([
            text(part, "name"),
            text(artist, "name"),
            text(artist, "sort-name"),
        ]);
        credit.names.extend(aliases(artist));
        credit.ids.push(text(artist, "id"));
    }
    credit.ids.retain(|id| !id.is_empty());
    credit
}

/// How far a source's length may be from MusicBrainz's: YouTube's uploads
/// carry a little silence or an intro more often (spike #371).
fn tolerance(kind: Option<SourceKind>) -> u64 {
    match kind {
        Some(SourceKind::YouTube) => 5000,
        _ => 3000,
    }
}

fn close(a: Option<u64>, b: Option<u64>, tolerance: u64) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.abs_diff(b) <= tolerance,
        // Unknown on one side: the title and artist decide.
        _ => true,
    }
}

/// Lowercase words, punctuation dropped.
// shortcut: no NFKC, so full-width letters don't match their ASCII; add unicode-normalization if that shows up.
pub(crate) fn norm(s: &str) -> String {
    let lower = s.to_lowercase();
    let kept: String = lower
        .chars()
        .filter(|c| !"‘’“”\"'`".contains(*c))
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A title without its bracketed parts or "feat." tail.
pub(crate) fn core(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for c in s.chars() {
        match c {
            '(' | '[' | '（' | '【' | '「' => depth += 1,
            ')' | ']' | '）' | '】' | '」' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    let lower = out.to_lowercase();
    let cut = [" feat.", " feat ", " ft.", " ft "]
        .iter()
        .filter_map(|tail| lower.find(tail))
        .min()
        .unwrap_or(lower.len());
    let core = norm(&lower[..cut]);
    // A title that is all brackets, like "[Radiator]".
    if core.is_empty() { norm(s) } else { core }
}

/// A title as songs and albums are told apart by across sites: [`core`],
/// without a leading "the" or "and", parts spelt alike ("Pts. Two & Three"
/// and "Pts. 2 & 3" are "pt 2 3").
pub(crate) fn title_key(s: &str) -> String {
    const NUMBERS: [&str; 12] = [
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven",
        "twelve",
    ];
    let core = core(s);
    let mut words: Vec<String> = Vec::new();
    let mut after_part = false;
    for word in core.split(' ') {
        let part = matches!(word, "pt" | "pts" | "part" | "parts");
        let word = match NUMBERS.iter().position(|n| *n == word) {
            // "Two-Headed Boy" keeps its two: only a part's number is one.
            Some(at) if after_part => (at + 1).to_string(),
            _ if part => "pt".to_owned(),
            _ => word.to_owned(),
        };
        after_part = part || (after_part && (word == "and" || word.parse::<u32>().is_ok()));
        if word == "and" || (words.is_empty() && word == "the") {
            continue;
        }
        words.push(word);
    }
    words.join(" ")
}

fn title_ok(want: &str, got: &str) -> bool {
    let (w, g) = (core(want), core(got));
    !w.is_empty()
        && (w == g
            || norm(got).contains(&w)
            || g == norm(want)
            || w.replace(' ', "") == g.replace(' ', ""))
}

pub(crate) fn overlaps(names: &[String], artist: &str) -> bool {
    let got = norm(artist);
    !got.is_empty()
        && names
            .iter()
            .map(|n| norm(n))
            .any(|n| !n.is_empty() && (got.contains(&n) || n.contains(&got)))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        io,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };

    use engine::Opened;
    use protocol::SourceStatus;

    use super::*;
    use crate::{Album, Artist, Playlist};

    type Log = Arc<Mutex<Vec<(Instant, String)>>>;

    /// MusicBrainz answering `answers` (a part of the URL, the JSON) in
    /// turn; `busy` 503s come first. Every request is logged.
    pub(crate) fn musicbrainz(
        answers: &[(&str, Value)],
        busy: usize,
        spacing_ms: u64,
    ) -> (MusicBrainz, Log) {
        let log = Log::default();
        let (seen, answers) = (
            log.clone(),
            answers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<Vec<_>>(),
        );
        let fetch = move |url: &str| {
            let mut seen = seen.lock().unwrap();
            seen.push((Instant::now(), url.to_owned()));
            if seen.len() <= busy {
                return Err(Refused::Busy(Some(Duration::from_millis(30))));
            }
            let found = answers.iter().find(|(k, _)| url.contains(k.as_str()));
            Ok(found.map_or_else(|| "{}".to_owned(), |(_, v)| v.clone()))
        };
        (
            MusicBrainz::new(Box::new(fetch), Duration::from_millis(spacing_ms)),
            log,
        )
    }

    #[derive(Default)]
    pub(crate) struct Fake {
        pub(crate) id: &'static str,
        pub(crate) kind: Option<SourceKind>,
        pub(crate) isrc: bool,
        pub(crate) links: bool,
        pub(crate) answers: HashMap<String, Vec<Item>>,
        pub(crate) albums: HashMap<String, Album>,
        pub(crate) artists: HashMap<String, Artist>,
        pub(crate) tracks: HashMap<String, Track>,
        /// By id: `…?list=<id>` links to one, `…/song?list=<id>` to a song in it.
        pub(crate) playlists: HashMap<String, Playlist>,
        pub(crate) asked: Mutex<Vec<String>>,
        /// Its site can't be reached.
        pub(crate) down: bool,
        /// It can't play now.
        pub(crate) broken: bool,
        /// Its songs are only themselves.
        pub(crate) itself: bool,
    }

    impl Source for Fake {
        fn id(&self) -> &'static str {
            self.id
        }
        fn name(&self) -> &'static str {
            "Fake"
        }
        fn kind(&self) -> SourceKind {
            self.kind.unwrap_or(SourceKind::OtherWeb)
        }
        fn status(&self) -> SourceStatus {
            match self.broken {
                true => SourceStatus::Broken {
                    reason: "broken".into(),
                },
                false => SourceStatus::Working,
            }
        }
        fn stands_in(&self) -> bool {
            !self.itself
        }
        fn searches_isrc(&self) -> bool {
            self.isrc
        }
        fn takes_links(&self) -> bool {
            self.links
        }
        fn search(&self, query: &str, _: Option<&str>) -> Result<Vec<Item>, String> {
            self.asked.lock().unwrap().push(query.to_owned());
            if self.down {
                return Err("offline".into());
            }
            Ok(self.answers.get(query).cloned().unwrap_or_default())
        }
        fn album(&self, id: &str, _: Option<&str>) -> Result<Album, String> {
            self.asked.lock().unwrap().push(format!("album {id}"));
            self.albums.get(id).cloned().ok_or("no album".into())
        }
        fn artist(&self, id: &str, _: Option<&str>) -> Result<Artist, String> {
            self.artists.get(id).cloned().ok_or("no artist".into())
        }
        fn track(&self, id: &str, _: Option<&str>) -> Result<Track, String> {
            self.tracks.get(id).cloned().ok_or("no track".into())
        }
        fn playlist_link(&self, link: &str) -> Option<PlaylistLink> {
            let (link, id) = link.split_once("?list=")?;
            (!self.playlists.is_empty()).then(|| match link.ends_with("/song") {
                true => PlaylistLink::Song {
                    link: link.into(),
                    playlist: Some(format!("https://fake/?list={id}")),
                },
                false => PlaylistLink::Playlist(id.into()),
            })
        }
        fn playlist(&self, id: &str, _: Option<&str>) -> Result<Playlist, String> {
            let found = self.playlists.get(id).cloned();
            found.ok_or("the playlist is private".into())
        }
        fn open(&self, _: &str, _: Option<&str>) -> io::Result<Opened> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    pub(crate) fn song(id: &str, title: &str, artist: &str, seconds: f64) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: None,
            duration_ms: Some((seconds * 1000.0) as u64),
            ..Default::default()
        }
    }

    pub(crate) fn answer(query: &str, items: Vec<Item>) -> (String, Vec<Item>) {
        (query.to_owned(), items)
    }

    /// Bad Apple!! by Team Shanghai Alice (219 s), on 東方幻想郷.
    fn recordings() -> (&'static str, Value) {
        (
            "recording?",
            serde_json::json!({"recordings": [{
                "id": "rec-1", "title": "Bad Apple!!", "length": 219_000, "isrcs": ["JPXX01"],
                "artist-credit": [{"name": "Team Shanghai Alice",
                    "artist": {"id": "art-1", "name": "Team Shanghai Alice", "sort-name": "Team Shanghai Alice"}}],
                "releases": [{"id": "rel-1", "title": "東方幻想郷"}]
            }]}),
        )
    }

    fn aliases() -> (&'static str, Value) {
        (
            "artist/art-1?",
            serde_json::json!({"aliases": [{"name": "上海アリス幻樂団", "sort-name": "Shanghai Alice Gengakudan"}]}),
        )
    }

    pub(crate) fn host(fakes: &[Arc<Fake>], musicbrainz: MusicBrainz) -> Sources {
        let list = fakes.iter().map(|f| f.clone() as Arc<dyn Source>).collect();
        Sources::build(None, list, musicbrainz, None)
    }

    fn run(sources: &Sources, search: &str) -> Vec<OnlineResults> {
        let mut seen = Vec::new();
        sources.search_online(search, &|_| None, &|| true, &mut |r| seen.push(r.clone()));
        seen
    }

    fn plays(song: &OnlineSong) -> Vec<String> {
        let mut plays: Vec<_> = song
            .plays
            .iter()
            .map(|p| format!("{}:{}", p.source, p.id))
            .collect();
        plays.sort();
        plays
    }

    pub(crate) fn album(id: &str, title: &str, artist: &str, tracks: Vec<Track>) -> Album {
        Album {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            tracks,
            ..Default::default()
        }
    }

    #[test]
    fn an_album_online_is_the_first_one_of_that_title_and_artist_in_album_order() {
        let tracks = vec![
            song("t1", "One", "Band", 100.0),
            song("t2", "Two", "Band feat. X", 90.0),
        ];
        let fake = Arc::new(Fake {
            id: "direct",
            answers: HashMap::from([answer(
                "Band Hits",
                vec![
                    Item::Album(album("other", "Hits", "Someone Else", vec![])),
                    Item::Album(album("al", "Hits (Deluxe)", "Band", vec![])),
                ],
            )]),
            albums: HashMap::from([(
                "al".to_owned(),
                album("al", "Hits (Deluxe)", "Band", tracks),
            )]),
            ..Default::default()
        });
        let (musicbrainz, _) = musicbrainz(&[], 0, 1);
        let sources = host(&[fake], musicbrainz);
        let songs = sources.album_online("Band", "Hits", &[]).unwrap();
        let got: Vec<_> = songs
            .iter()
            .map(|s| {
                (
                    s.track.source.as_str(),
                    s.track.id.as_str(),
                    s.track.artist.as_deref(),
                    s.track_no,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("direct", "t1", Some("Band"), Some(1)),
                ("direct", "t2", Some("Band feat. X"), Some(2))
            ]
        );
        // Named as asked, so they join the library's album.
        assert!(
            songs
                .iter()
                .all(|s| s.track.album.as_deref() == Some("Hits")
                    && s.album_artist.as_deref() == Some("Band"))
        );
        assert_eq!(
            sources.album_online("Band", "Nothing Like It", &[]),
            Ok(vec![])
        );
    }

    #[test]
    fn an_album_online_of_exactly_that_title_wins_over_one_that_only_contains_it() {
        let fake = Arc::new(Fake {
            id: "direct",
            answers: HashMap::from(["Band Hits", "Band Hits (Deluxe)"].map(|q| {
                answer(
                    q,
                    vec![
                        Item::Album(album("live", "Hits Live", "Band", vec![])),
                        Item::Album(album("bracketed", "Hits (Deluxe)", "Band", vec![])),
                        Item::Album(album("hits", "Hits", "Band", vec![])),
                    ],
                )
            })),
            albums: HashMap::from([
                (
                    "live".to_owned(),
                    album(
                        "live",
                        "Hits Live",
                        "Band",
                        vec![song("l1", "One (Live)", "Band", 100.0)],
                    ),
                ),
                (
                    "bracketed".to_owned(),
                    album(
                        "bracketed",
                        "Hits (Deluxe)",
                        "Band",
                        vec![song("b1", "One", "Band", 100.0)],
                    ),
                ),
                (
                    "hits".to_owned(),
                    album(
                        "hits",
                        "Hits",
                        "Band",
                        vec![song("t1", "One", "Band", 100.0)],
                    ),
                ),
            ]),
            ..Default::default()
        });
        let (musicbrainz, _) = musicbrainz(&[], 0, 1);
        let sources = host(&[fake], musicbrainz);
        let ids = |artist, title| -> Vec<String> {
            sources
                .album_online(artist, title, &[])
                .unwrap()
                .into_iter()
                .map(|s| s.track.id)
                .collect()
        };
        assert_eq!(ids("Band", "Hits"), ["t1"]);
        assert_eq!(ids("Band", "Hits (Deluxe)"), ["b1"]);
    }

    pub(crate) fn at(source: &str, id: &str) -> SourceRef {
        SourceRef {
            source: source.into(),
            id: id.into(),
        }
    }

    /// A source whose search finds `found` for "Band Hits" and which has
    /// Band's album "Hits" as `al`, of song `t1`.
    fn with_hits(id: &'static str, found: &[&str]) -> Fake {
        let found = found
            .iter()
            .map(|id| Item::Album(album(id, "Hits", "Band", vec![])));
        let songs = vec![song("t1", "One", "Band", 100.0)];
        Fake {
            id,
            answers: HashMap::from([answer("Band Hits", found.collect())]),
            albums: HashMap::from([("al".to_owned(), album("al", "Hits - Single", "Band", songs))]),
            ..Default::default()
        }
    }

    fn found(fakes: &[Arc<Fake>], on: &[SourceRef]) -> Result<Vec<String>, String> {
        let sources = host(fakes, musicbrainz(&[], 0, 1).0);
        let songs = sources.album_online("Band", "Hits", on)?;
        Ok((songs.into_iter())
            .map(|s| format!("{}:{}", s.track.source, s.track.id))
            .collect())
    }

    #[test]
    fn an_album_known_to_be_on_a_source_is_opened_there_though_its_search_misses_it() {
        let fake = Arc::new(with_hits("direct", &[]));
        assert_eq!(found(std::slice::from_ref(&fake), &[]), Ok(vec![]));
        let got = found(std::slice::from_ref(&fake), &[at("direct", "al")]);
        assert_eq!(got, Ok(vec!["direct:t1".into()]));
        // Before a source the search would have asked first.
        let other = Arc::new(with_hits("other", &["al"]));
        let got = found(&[other.clone(), fake], &[at("direct", "al")]);
        assert_eq!(got, Ok(vec!["direct:t1".into()]));
        assert!(other.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn an_album_no_longer_where_it_was_known_to_be_is_searched_for() {
        let mut fake = with_hits("direct", &["al"]);
        fake.albums
            .insert("empty".into(), album("empty", "Hits", "Band", vec![]));
        let fake = Arc::new(fake);
        for id in ["gone", "empty"] {
            let got = found(std::slice::from_ref(&fake), &[at("direct", id)]);
            assert_eq!(got, Ok(vec!["direct:t1".into()]), "{id}");
        }
    }

    #[test]
    fn a_source_of_live_recordings_shows_its_albums_but_is_never_taken_for_the_studios() {
        let mut tapes = with_hits("tapes", &["al"]);
        (tapes.itself, tapes.kind) = (true, Some(SourceKind::LosslessWeb));
        let albums = tapes.answers["Band Hits"].clone();
        tapes.answers.insert("hits".into(), albums.clone());
        let mut studio = with_hits("studio", &["al"]);
        studio.answers.insert("hits".into(), albums);
        let (tapes, studio) = (Arc::new(tapes), Arc::new(studio));
        let group = serde_json::json!({"release-groups": [{"id": "rg-1", "title": "Hits",
            "artist-credit": [{"name": "Band", "artist": {"id": "b", "name": "Band"}}]}]});
        let (musicbrainz, _) = musicbrainz(&[("release-group?", group)], 0, 1);
        let sources = host(&[tapes.clone(), studio], musicbrainz);
        let mut seen = run(&sources, "hits");
        assert_eq!(seen[0].albums.len(), 1, "shown before the next one answers");
        let last = seen.pop().unwrap();
        let on: Vec<_> = (last.albums.iter())
            .map(|a| {
                (
                    a.musicbrainz.as_deref(),
                    a.on[0].source.as_str(),
                    a.on.len(),
                )
            })
            .collect();
        assert_eq!(on, [(None, "tapes", 1), (Some("rg-1"), "studio", 1)]);
        assert_eq!(
            *tapes.asked.lock().unwrap(),
            ["hits"],
            "only what was typed"
        );

        // Looked for by title it is passed over; opened as itself it is no other's.
        let songs = |on: &[SourceRef]| sources.album_online("Band", "Hits", on).unwrap();
        assert!(songs(&[]).iter().all(|s| s.track.source == "studio"));
        assert!(!songs(&[]).is_empty());
        assert!(
            songs(&[at("tapes", "al")])
                .iter()
                .all(|s| s.track.source == "tapes")
        );
        assert!(
            sources
                .album_online("Band", "Hits", &[at("tapes", "gone")])
                .is_err()
        );
        let page = sources.album_page("Band", "Hits", None, None, &[], &[at("tapes", "al")]);
        assert_eq!(page.musicbrainz, None);
        assert!(!page.tracks.is_empty());
    }

    #[test]
    fn only_a_source_here_that_can_play_is_asked_for_an_album() {
        let broken = Arc::new(Fake {
            broken: true,
            ..with_hits("broken", &["al"])
        });
        let works = Arc::new(with_hits("direct", &["al"]));
        let on = [at("nobody", "al"), at("broken", "al")];
        let got = found(&[broken.clone(), works], &on);
        assert_eq!(got, Ok(vec!["direct:t1".into()]));
        assert!(broken.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn a_source_that_cant_be_reached_isnt_one_without_the_album() {
        let down = Arc::new(Fake {
            down: true,
            ..with_hits("down", &[])
        });
        let lacks = Arc::new(with_hits("direct", &[]));
        let got = found(&[down.clone(), lacks], &[]);
        assert_eq!(got, Err("Fake: offline".into()));
        // Media servers have no search to fail.
        let servers = Arc::new(crate::servers::Servers::open(None));
        let sources = Sources::build(None, vec![servers], musicbrainz(&[], 0, 1).0, None);
        assert_eq!(sources.album_online("Band", "Hits", &[]), Ok(vec![]));
        // Another that has it is enough.
        let has = Arc::new(with_hits("direct", &["al"]));
        assert_eq!(found(&[down, has], &[]), Ok(vec!["direct:t1".into()]));
    }

    #[test]
    fn an_albums_songs_have_its_cover_but_for_a_picture_of_their_own() {
        let mut fake = with_hits("direct", &["al"]);
        let hits = fake.albums.get_mut("al").unwrap();
        hits.art = Some("https://pics/album".into());
        hits.tracks.push(Track {
            art: Some("https://pics/song".into()),
            ..song("t2", "Two", "Band", 90.0)
        });
        let sources = host(&[Arc::new(fake)], musicbrainz(&[], 0, 1).0);
        let songs = sources.album_online("Band", "Hits", &[]).unwrap();
        let urls: Vec<_> = (songs.iter())
            .map(|s| sources.online_art(s.track.art.as_ref()?))
            .collect();
        assert_eq!(
            urls,
            [
                Some("https://pics/album".to_owned()),
                Some("https://pics/song".to_owned())
            ]
        );
    }

    #[test]
    fn sources_answer_first_then_musicbrainz_groups_what_plays_it() {
        let direct = Arc::new(Fake {
            id: "direct",
            answers: HashMap::from([answer(
                "bad apple",
                vec![
                    Item::Track(song("a1", "Bad Apple!!", "Team Shanghai Alice", 220.0)),
                    Item::Track(song("n1", "Night of Nights", "COOL&CREATE", 300.0)),
                ],
            )]),
            ..Default::default()
        });
        let (key, mut found) = recordings();
        let unplayed = serde_json::json!({"id": "rec-2", "title": "Lotus Love", "length": 100_000,
            "artist-credit": [{"name": "ZUN", "artist": {"id": "art-2", "name": "ZUN"}}]});
        found["recordings"]
            .as_array_mut()
            .unwrap()
            .insert(0, unplayed);
        let (musicbrainz, _) = musicbrainz(&[(key, found)], 0, 1);
        let seen = run(
            &host(std::slice::from_ref(&direct), musicbrainz),
            "bad apple",
        );

        let first = &seen[0];
        assert_eq!(first.musicbrainz, MusicBrainzStatus::Searching);
        assert_eq!(first.songs.len(), 2, "the source's own results come first");
        assert!(first.songs.iter().all(|s| s.musicbrainz.is_none()));

        let last = seen.last().unwrap();
        assert!(last.done);
        assert_eq!(last.musicbrainz, MusicBrainzStatus::Done);
        let titles: Vec<_> = last.songs.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Bad Apple!!", "Night of Nights"],
            "a recording nothing plays isn't shown"
        );
        let grouped = &last.songs[0];
        assert_eq!(grouped.musicbrainz.as_deref(), Some("rec-1"));
        assert_eq!(grouped.isrc.as_deref(), Some("JPXX01"));
        assert_eq!(plays(grouped), ["direct:a1"]);
        assert_eq!(plays(&last.songs[1]), ["direct:n1"]);
        assert!(
            !direct
                .asked
                .lock()
                .unwrap()
                .iter()
                .any(|q| q.contains("Bad Apple")),
            "a source that already has it isn't asked again"
        );
    }

    /// A source that can't play now (its add-on is missing) with the playlist
    /// `mine`, and one that takes any link.
    fn playlists() -> (Sources, Arc<Fake>, Log) {
        let mine = Playlist {
            id: "mine".into(),
            name: "Mine".into(),
            songs: vec![
                (song("a", "One", "Band", 100.0), None),
                (song("b", "Two", "Band", 90.0), Some("gone")),
            ],
            hidden: 2,
        };
        let site = Arc::new(Fake {
            id: "site",
            playlists: HashMap::from([("mine".to_owned(), mine)]),
            broken: true,
            ..Default::default()
        });
        let song_link = "https://fake/song";
        let links = Arc::new(Fake {
            id: "links",
            links: true,
            answers: HashMap::from([answer(
                song_link,
                vec![Item::Track(song(song_link, "One", "Band", 100.0))],
            )]),
            ..Default::default()
        });
        let (musicbrainz, log) = musicbrainz(&[recordings()], 0, 1);
        (host(&[site, links.clone()], musicbrainz), links, log)
    }

    #[test]
    fn a_playlists_link_shows_it_whole_and_searches_nothing() {
        let (sources, links, log) = playlists();
        let seen = run(&sources, " https://fake/?list=mine ");
        let [last] = &seen[..] else {
            panic!("shown once: {seen:?}");
        };
        assert!(last.done && last.failed.is_empty() && last.songs.is_empty());
        let playlist = last.playlist.as_ref().unwrap();
        assert_eq!(
            (&*playlist.source, &*playlist.id, &*playlist.name),
            ("site", "mine", "Mine")
        );
        assert_eq!(playlist.hidden, 2);
        let songs: Vec<_> = (playlist.songs.iter())
            .map(|s| (&*s.track.source, &*s.track.id, s.left_out.as_deref()))
            .collect();
        assert_eq!(songs, [("site", "a", None), ("site", "b", Some("gone"))]);
        assert!(links.asked.lock().unwrap().is_empty());
        assert!(log.lock().unwrap().is_empty(), "no MusicBrainz");
    }

    #[test]
    fn a_playlist_that_cant_be_read_says_why() {
        let (sources, ..) = playlists();
        let last = run(&sources, "https://fake/?list=other").pop().unwrap();
        assert!(last.done && last.playlist.is_none());
        assert_eq!(last.failed, ["the playlist is private"]);
    }

    const LISTED: &str = "https://music.apple.com/gb/playlist/trip/pl.u-abc";

    /// One, Two and Three by Band on an Apple Music playlist of `page`, and a
    /// source with One and Three.
    fn listed(page: Result<String, String>, down: bool) -> (Sources, Arc<Fake>, Log) {
        let three = song("s3", "Three", "Band", 80.0);
        let hits = Album {
            art: Some("https://covers/hits.jpg".into()),
            ..album("al", "Hits", "Band", vec![three])
        };
        let fake = Arc::new(Fake {
            id: "site",
            answers: HashMap::from([
                answer(
                    "Band One (feat. X) [Mix]",
                    vec![
                        Item::Track(song("cover", "One", "Tribute", 100.0)),
                        Item::Track(song("s1", "One (Official Video)", "BandVEVO", 102.0)),
                    ],
                ),
                // Only its album finds it.
                answer(
                    "Band Hits",
                    vec![Item::Album(album("al", "Hits", "Band", vec![]))],
                ),
            ]),
            albums: HashMap::from([("al".to_owned(), hits)]),
            down,
            ..Default::default()
        });
        let (mut musicbrainz, log) = musicbrainz(&[recordings()], 0, 1);
        musicbrainz.apple = Box::new(move |url| {
            assert_eq!(url, "https://music.apple.com/gb/playlist/pl.u-abc");
            page.clone()
        });
        (host(std::slice::from_ref(&fake), musicbrainz), fake, log)
    }

    fn trip(more: bool) -> Result<String, String> {
        let band: &[&str] = &["Band"];
        Ok(apple_playlist::tests::page(
            &[
                ("11", "One (feat. X) [Mix]", band, 100),
                ("12", "Two", band, 90),
                ("13", "Three", band, 80),
            ],
            3,
            more,
        ))
    }

    /// What plays each song shown, by its id on the playlist.
    fn found_on(results: &OnlineResults) -> Vec<(String, String)> {
        (results.playlist.iter().flat_map(|p| &p.songs))
            .map(|s| {
                let plays = match &s.left_out {
                    Some(_) => "nothing".to_owned(),
                    None => format!("{}:{}", s.track.source, s.track.id),
                };
                (s.listed_as.clone().unwrap(), plays)
            })
            .collect()
    }

    fn pairs(want: &[(&str, &str)]) -> Vec<(String, String)> {
        let own = |(a, b): &(&str, &str)| (a.to_string(), b.to_string());
        want.iter().map(own).collect()
    }

    #[test]
    fn a_playlist_nothing_here_plays_is_shown_as_its_songs_are_found_on_the_sources() {
        let (sources, _, log) = listed(trip(false), false);
        let seen = run(&sources, LISTED);
        let progress: Vec<_> = (seen.iter())
            .map(|r| {
                let playlist = r.playlist.as_ref().unwrap();
                (playlist.songs.len(), playlist.looking, r.done)
            })
            .collect();
        assert_eq!(
            progress,
            [(0, 3, false), (1, 2, false), (2, 1, false), (3, 0, true)]
        );
        let last = seen.last().unwrap();
        assert_eq!(
            found_on(last),
            pairs(&[("11", "site:s1"), ("12", "nothing"), ("13", "site:s3")])
        );
        let playlist = last.playlist.as_ref().unwrap();
        assert_eq!(
            (&*playlist.source, &*playlist.id, &*playlist.name),
            ("apple-music", "pl.u-abc", "Trip")
        );
        let art = playlist.songs[2].track.art.as_ref().unwrap();
        let art = sources.online_art(art);
        assert_eq!(art.as_deref(), Some("https://covers/hits.jpg"));
        // Named as the playlist has it, not as an upload is.
        let one = &playlist.songs[0].track;
        assert_eq!(one.title.as_deref(), Some("One (feat. X) [Mix]"));
        assert_eq!(
            (one.artist.as_deref(), one.album.as_deref(), one.duration_ms),
            (Some("Band"), Some("Hits"), Some(100_000))
        );
        assert!(last.failed.is_empty());
        assert!(log.lock().unwrap().is_empty(), "no MusicBrainz");
    }

    #[test]
    fn a_playlists_song_the_library_has_is_that_one_and_no_source_is_asked() {
        let (sources, fake, _) = listed(trip(false), false);
        let owned = |t: &TrackRef| {
            let held = matches!(t.title.as_deref(), Some("One (feat. X) [Mix]" | "Two"));
            held.then(|| TrackRef {
                source: "local".into(),
                id: "/m/song.flac".into(),
                ..t.clone()
            })
        };
        let mut last = OnlineResults::default();
        sources.search_online(LISTED, &owned, &|| true, &mut |r| last = r.clone());
        assert_eq!(
            found_on(&last),
            pairs(&[
                ("11", "local:/m/song.flac"),
                ("12", "local:/m/song.flac"),
                ("13", "site:s3")
            ])
        );
        assert_eq!(
            *fake.asked.lock().unwrap(),
            ["Band Three", "Band Hits", "album al"]
        );
    }

    #[test]
    fn a_playlists_songs_are_found_on_a_source_that_lacks_its_add_on_but_last() {
        let on = |id, broken: bool, songs: &[(&str, &str)]| {
            let hit = |(query, id): &(&str, &str)| {
                let title = query.strip_prefix("Band ").unwrap();
                answer(
                    query,
                    vec![Item::Track(song(
                        id,
                        title,
                        "Band",
                        if broken { 85.0 } else { 80.0 },
                    ))],
                )
            };
            Arc::new(Fake {
                id,
                // First in the user's order.
                kind: broken.then_some(SourceKind::YouTube),
                broken,
                answers: songs.iter().map(hit).collect(),
                ..Default::default()
            })
        };
        let lacks = on("lacks", true, &[("Band Two", "l2"), ("Band Three", "l3")]);
        let plays = on("plays", false, &[("Band Three", "p3")]);
        let (mut musicbrainz, _) = musicbrainz(&[], 0, 1);
        musicbrainz.apple = Box::new(|_| trip(false));
        let sources = host(&[lacks, plays], musicbrainz);
        let last = run(&sources, LISTED).pop().unwrap();
        assert_eq!(
            found_on(&last),
            pairs(&[("11", "nothing"), ("12", "lacks:l2"), ("13", "plays:p3")])
        );
        assert_eq!(last.failed, ["Fake isn't working: broken"]);
    }

    /// A source answering the title search for Two (90 s, by Band) with `songs`.
    fn with_two(id: &'static str, songs: Vec<Track>) -> Arc<Fake> {
        let songs = songs.into_iter().map(Item::Track).collect();
        Arc::new(Fake {
            id,
            answers: HashMap::from([answer("Band Two", songs)]),
            ..Default::default()
        })
    }

    /// The playlist's Two, as `sources` have it.
    fn two(sources: &[Arc<Fake>]) -> OnlinePlaylistSong {
        let (mut musicbrainz, log) = musicbrainz(&[], 0, 1);
        musicbrainz.apple = Box::new(|_| trip(false));
        let last = run(&host(sources, musicbrainz), LISTED).pop().unwrap();
        assert!(last.done && log.lock().unwrap().is_empty());
        last.playlist.unwrap().songs.swap_remove(1)
    }

    #[test]
    fn a_song_found_only_at_another_length_is_left_out_with_the_nearest_offered() {
        let far = with_two(
            "far",
            vec![
                song("tribute", "Two", "Someone", 96.0),
                song("other", "Three", "Band", 96.0),
                song("live", "Two (Live)", "Band", 290.0),
            ],
        );
        let near = with_two(
            "near",
            vec![
                song("long", "Two", "Band", 130.0),
                song("edit", "Two (Edit)", "Band", 80.0),
                song("longer", "Two", "Band", 101.0),
            ],
        );
        let found = two(&[far.clone(), near]);
        assert!(found.left_out.unwrap().contains("another length"));
        assert_eq!(found.track.source, "apple-music");
        let offered = found.other_length.unwrap();
        assert_eq!((&*offered.source, &*offered.id), ("near", "edit"));
        // As its source names it, so a live version shows.
        assert_eq!(offered.title.as_deref(), Some("Two (Edit)"));
        assert_eq!(offered.duration_ms, Some(80_000));
        // Nothing asked for it that wasn't before.
        let asked = far.asked.lock().unwrap();
        let of_two = asked.iter().filter(|q| q.contains("Two")).count();
        assert_eq!((of_two, asked.len()), (1, 6));
    }

    #[test]
    fn a_song_of_that_very_title_is_offered_before_one_nearer_in_length() {
        let source = with_two(
            "site",
            vec![
                song("another", "Two Hearts", "Band", 96.0),
                song("live", "Two (Live)", "Band", 200.0),
            ],
        );
        assert_eq!(two(&[source]).other_length.unwrap().id, "live");
    }

    #[test]
    fn a_song_of_the_right_length_wins_on_any_source_and_offers_nothing() {
        let first = with_two("first", vec![song("near", "Two", "Band", 96.0)]);
        let second = with_two("second", vec![song("it", "Two", "Band", 91.0)]);
        let found = two(&[first, second]);
        assert_eq!((&*found.track.id, found.left_out), ("it", None));
        assert_eq!(found.other_length, None);
    }

    #[test]
    fn an_albums_song_of_another_length_is_offered_only_if_by_that_artist() {
        let on_album = |artist| {
            let tracks = vec![song("t", "Two", artist, 120.0)];
            let hits = Album {
                art: Some("https://covers/hits.jpg".into()),
                ..album("al", "Hits", "Band", tracks)
            };
            let listed = Item::Album(album("al", "Hits", "Band", vec![]));
            two(&[Arc::new(Fake {
                id: "site",
                answers: HashMap::from([answer("Band Hits", vec![listed])]),
                albums: HashMap::from([("al".to_owned(), hits)]),
                ..Default::default()
            })])
        };
        let offered = on_album("Band").other_length.unwrap();
        assert_eq!(offered.id, "t");
        assert!(offered.art.is_some(), "the album's");
        let found = on_album("Someone");
        assert!(found.other_length.is_none() && found.left_out.is_some());
    }

    #[test]
    fn a_playlist_let_go_of_asks_no_more_and_is_never_done() {
        let (sources, fake, _) = listed(trip(false), false);
        let wanted = AtomicBool::new(true);
        let mut seen = Vec::new();
        sources.search_online(
            LISTED,
            &|_| None,
            &|| wanted.load(Ordering::SeqCst),
            &mut |r| {
                let playlist = r.playlist.as_ref().unwrap();
                seen.push((playlist.looking, r.done));
                wanted.store(playlist.songs.is_empty(), Ordering::SeqCst);
            },
        );
        assert_eq!(seen, [(3, false), (2, false)]);
        assert_eq!(*fake.asked.lock().unwrap(), ["Band One (feat. X) [Mix]"]);
    }

    #[test]
    fn a_playlist_stops_unfinished_when_the_sources_dont_answer() {
        let band: &[&str] = &["Band"];
        let many: Vec<_> = (0..9).map(|_| ("11", "Two", band, 90)).collect();
        let page = apple_playlist::tests::page(&many, 9, false);
        let (sources, fake, _) = listed(Ok(page), true);
        let last = run(&sources, LISTED).pop().unwrap();
        assert!(last.done);
        assert!(last.playlist.unwrap().looking > 0, "not to be imported");
        assert!(last.failed[0].contains("offline"), "{:?}", last.failed);
        // Three songs, each by its title and by its album.
        assert_eq!(fake.asked.lock().unwrap().len(), 6);
    }

    #[test]
    fn a_playlist_longer_than_its_page_says_so() {
        let (sources, ..) = listed(trip(true), false);
        let last = run(&sources, LISTED).pop().unwrap();
        assert!(
            last.failed[0].contains("first 3 songs"),
            "{:?}",
            last.failed
        );
        assert_eq!(last.playlist.unwrap().songs.len(), 3);
    }

    #[test]
    fn a_page_that_cant_be_read_says_why() {
        let (sources, ..) = listed(Err("no answer".into()), false);
        let last = run(&sources, LISTED).pop().unwrap();
        assert!(last.done && last.playlist.is_none());
        assert_eq!(last.failed, ["no answer"]);
    }

    #[test]
    fn a_songs_link_from_a_playlist_is_the_song_and_offers_the_playlist() {
        let (sources, links, _) = playlists();
        let last = run(&sources, "https://fake/song?list=mine").pop().unwrap();
        assert_eq!(plays(&last.songs[0]), ["links:https://fake/song"]);
        assert_eq!(*links.asked.lock().unwrap(), ["https://fake/song"]);
        assert!(last.playlist.is_none());
        assert_eq!(last.in_playlist.as_deref(), Some("https://fake/?list=mine"));
    }

    #[test]
    fn a_pasted_link_goes_only_to_the_sources_that_take_links() {
        let link = "https://www.nicovideo.jp/watch/sm9";
        let links = Arc::new(Fake {
            id: "links",
            links: true,
            answers: HashMap::from([answer(
                link,
                vec![Item::Track(song(
                    link,
                    "Let's Go! Onmyoji",
                    "nakano",
                    320.0,
                ))],
            )]),
            ..Default::default()
        });
        let words = Arc::new(Fake {
            id: "words",
            ..Default::default()
        });
        let (musicbrainz, asked) = musicbrainz(&[], 0, 1);
        let sources = host(&[links.clone(), words.clone()], musicbrainz);
        let last = run(&sources, &format!("  {link} ")).pop().unwrap();
        assert!(last.done);
        assert_eq!(last.songs.len(), 1);
        assert_eq!(plays(&last.songs[0]), [format!("links:{link}")]);
        assert_eq!(*links.asked.lock().unwrap(), [link], "asked once, trimmed");
        assert!(words.asked.lock().unwrap().is_empty());
        assert!(asked.lock().unwrap().is_empty(), "MusicBrainz isn't asked");
        assert_eq!(last.musicbrainz, MusicBrainzStatus::Done);
    }

    #[test]
    fn a_shown_song_keeps_its_place_while_more_arrive() {
        let mut bad_apple = song("a1", "Bad Apple!! (PV)", "Team Shanghai Alice", 220.0);
        bad_apple.art = Some("https://img.example/a1.jpg".into());
        let lotus = || vec![Item::Track(song("l1", "Lotus Love", "ZUN", 100.0))];
        let direct = Arc::new(Fake {
            id: "direct",
            answers: HashMap::from([
                answer(
                    "bad apple",
                    vec![
                        Item::Track(song("n1", "Night of Nights", "COOL&CREATE", 300.0)),
                        Item::Track(bad_apple),
                    ],
                ),
                answer("ZUN Lotus Love", lotus()),
                answer("ZUN & Team Shanghai Alice Lotus Love", lotus()),
            ]),
            ..Default::default()
        });
        let (key, mut found) = recordings();
        let more = [
            serde_json::json!({"id": "rec-2", "title": "Lotus Love", "length": 100_000,
                "artist-credit": [{"name": "ZUN", "artist": {"id": "art-2", "name": "ZUN"}}],
                "releases": [{"id": "rel-2", "title": "Lotus Land Story"}]}),
            // Another recording on the same source's song: still one row.
            serde_json::json!({"id": "rec-3", "title": "Lotus Love", "length": 100_000,
                "artist-credit": [
                    {"name": "ZUN", "joinphrase": " & ", "artist": {"id": "art-2", "name": "ZUN"}},
                    {"name": "Team Shanghai Alice", "artist": {"id": "art-1", "name": "Team Shanghai Alice"}}]}),
            // Nothing plays it: never shown.
            serde_json::json!({"id": "rec-4", "title": "Unplayed", "length": 90_000,
                "artist-credit": [{"name": "ZUN", "artist": {"id": "art-2", "name": "ZUN"}}]}),
        ];
        let list = found["recordings"].as_array_mut().unwrap();
        for (at, recording) in more.into_iter().enumerate() {
            list.insert(at, recording);
        }
        let (musicbrainz, _) = musicbrainz(&[(key, found)], 0, 1);
        let sources = host(std::slice::from_ref(&direct), musicbrainz);
        let seen = run(&sources, "bad apple");

        // A row is the same row while it keeps what plays it.
        for pair in seen.windows(2) {
            let (was, now) = (&pair[0].songs, &pair[1].songs);
            assert!(now.len() >= was.len(), "no shown song goes away");
            for (at, song) in was.iter().enumerate() {
                assert_eq!(song.plays[0], now[at].plays[0], "{} moved", song.title);
            }
        }
        let last = seen.last().unwrap();
        let titles: Vec<_> = last.songs.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Night of Nights", "Bad Apple!!", "Lotus Love"],
            "MusicBrainz names the source's song in place; new ones go below"
        );
        assert_eq!(last.songs[1].musicbrainz.as_deref(), Some("rec-1"));
        assert_eq!(last.songs[2].musicbrainz.as_deref(), Some("rec-2"));
        assert_eq!(plays(&last.songs[2]), ["direct:l1"]);

        // Art: the source's own picture, else the release's front cover.
        let art = |at: usize| sources.online_art(last.songs[at].art.as_deref().unwrap());
        assert_eq!(art(1).as_deref(), Some("https://img.example/a1.jpg"));
        assert_eq!(
            art(2).as_deref(),
            Some("https://coverartarchive.org/release/rel-2/front-1200")
        );
        assert_eq!(last.songs[0].art, None);
        assert_eq!(sources.online_art("0123456789abcdef0123456789abcdef"), None);
    }

    #[test]
    fn each_source_is_searched_by_isrc_where_it_can_else_artist_and_title_near_the_length() {
        let by_name = Arc::new(Fake {
            id: "by-name",
            answers: HashMap::from([answer(
                "Team Shanghai Alice Bad Apple!!",
                vec![
                    Item::Track(song("long", "Bad Apple!!", "Team Shanghai Alice", 223.0)),
                    Item::Track(song("near", "Bad Apple!!", "Team Shanghai Alice", 221.5)),
                ],
            )]),
            ..Default::default()
        });
        let tube = Arc::new(Fake {
            id: "tube",
            kind: Some(SourceKind::YouTube),
            isrc: true,
            answers: HashMap::from([answer(
                "\"JPXX01\"",
                vec![Item::Track(song(
                    "yt",
                    "Bad Apple!! (Official)",
                    "Team Shanghai Alice",
                    223.5,
                ))],
            )]),
            ..Default::default()
        });
        let (musicbrainz, _) = musicbrainz(&[recordings()], 0, 1);
        let seen = run(
            &host(&[by_name.clone(), tube.clone()], musicbrainz),
            "bad apple",
        );
        let song = &seen.last().unwrap().songs[0];
        assert_eq!(
            plays(song),
            ["by-name:near", "tube:yt"],
            "±3 s, and ±5 s for YouTube"
        );
        assert!(
            by_name
                .asked
                .lock()
                .unwrap()
                .contains(&"Team Shanghai Alice Bad Apple!!".into())
        );
        assert_eq!(*tube.asked.lock().unwrap(), ["bad apple", "\"JPXX01\""]);
        assert!(
            seen.iter()
                .all(|r| r.songs.iter().all(|s| !s.plays.is_empty())),
            "shown only once something plays it"
        );
    }

    #[test]
    fn artist_aliases_match_game_music_credits() {
        let source = Arc::new(Fake {
            id: "jp",
            answers: HashMap::from([answer(
                "Team Shanghai Alice Bad Apple!!",
                vec![Item::Track(song(
                    "jp1",
                    "Bad Apple!!",
                    "上海アリス幻樂団",
                    219.0,
                ))],
            )]),
            ..Default::default()
        });
        let (musicbrainz, log) = musicbrainz(&[recordings(), aliases()], 0, 1);
        let seen = run(&host(&[source], musicbrainz), "bad apple");
        assert_eq!(plays(&seen.last().unwrap().songs[0]), ["jp:jp1"]);
        assert!(
            log.lock()
                .unwrap()
                .iter()
                .any(|(_, url)| url.contains("artist/art-1?inc=aliases"))
        );
    }

    #[test]
    fn an_album_is_searched_when_artist_and_title_find_nothing() {
        let source = Arc::new(Fake {
            id: "albums",
            answers: HashMap::from([answer(
                "Team Shanghai Alice 東方幻想郷",
                vec![Item::Album(Album {
                    id: "alb".into(),
                    title: "東方幻想郷 ～ Lotus Land Story".into(),
                    artist: "ZUN".into(),
                    ..Default::default()
                })],
            )]),
            albums: HashMap::from([(
                "alb".to_owned(),
                Album {
                    id: "alb".into(),
                    tracks: vec![
                        song("t1", "幻想郷", "ZUN", 200.0),
                        song("t9", "Bad Apple!!", "ZUN", 218.0),
                    ],
                    ..Default::default()
                },
            )]),
            ..Default::default()
        });
        let (musicbrainz, _) = musicbrainz(&[recordings(), aliases()], 0, 1);
        let seen = run(&host(&[source], musicbrainz), "bad apple");
        assert_eq!(plays(&seen.last().unwrap().songs[0]), ["albums:t9"]);
    }

    #[test]
    fn a_busy_musicbrainz_is_waited_out_not_taken_for_nothing_found() {
        let (musicbrainz, _) = musicbrainz(&[recordings()], 2, 1);
        let source = Arc::new(Fake {
            id: "plays",
            answers: HashMap::from([answer(
                "Team Shanghai Alice Bad Apple!!",
                vec![Item::Track(song(
                    "p1",
                    "Bad Apple!!",
                    "Team Shanghai Alice",
                    219.0,
                ))],
            )]),
            ..Default::default()
        });
        let seen = run(&host(&[source], musicbrainz), "bad apple");
        assert!(
            seen.iter()
                .any(|r| matches!(r.musicbrainz, MusicBrainzStatus::Busy { .. }))
        );
        let last = seen.last().unwrap();
        assert_eq!(last.musicbrainz, MusicBrainzStatus::Done);
        assert_eq!(last.songs[0].musicbrainz.as_deref(), Some("rec-1"));
    }

    #[test]
    fn searches_share_one_pace_and_its_answers() {
        let (musicbrainz, log) = musicbrainz(&[recordings()], 0, 40);
        let sources = host(&[], musicbrainz);
        std::thread::scope(|s| {
            for search in ["bad apple", "bad apple!", "bad apple", "bad apple!"] {
                let sources = &sources;
                s.spawn(move || run(sources, search));
            }
        });
        let log = log.lock().unwrap();
        // Recordings, albums and artists, for each of the two searches.
        assert_eq!(log.len(), 6, "repeats come from the cache: {log:?}");
        for pair in log.windows(2) {
            assert!(pair[1].0 - pair[0].0 >= Duration::from_millis(40));
        }
    }

    #[test]
    fn nothing_is_asked_once_unwanted() {
        let source = Arc::new(Fake {
            id: "quiet",
            ..Default::default()
        });
        let (musicbrainz, log) = musicbrainz(&[recordings()], 0, 1);
        let sources = host(std::slice::from_ref(&source), musicbrainz);
        let mut published = 0;
        sources.search_online("bad apple", &|_| None, &|| false, &mut |_| published += 1);
        assert!(log.lock().unwrap().is_empty());
        assert!(source.asked.lock().unwrap().is_empty());

        // Let go of halfway: after the sources, before MusicBrainz.
        let wanted = AtomicBool::new(true);
        sources.search_online(
            "bad apple",
            &|_| None,
            &|| wanted.load(Ordering::SeqCst),
            &mut |_| wanted.store(false, Ordering::SeqCst),
        );
        assert_eq!(source.asked.lock().unwrap().len(), 1);
        assert!(log.lock().unwrap().is_empty());
    }

    #[test]
    fn albums_and_artists_merge_musicbrainz_with_the_sources() {
        let source = Arc::new(Fake {
            id: "jp",
            answers: HashMap::from([answer(
                "touhou",
                vec![
                    Item::Album(Album {
                        id: "a1".into(),
                        title: "東方幻想郷".into(),
                        artist: "上海アリス幻樂団".into(),
                        ..Default::default()
                    }),
                    Item::Artist(Artist {
                        id: "ar1".into(),
                        name: "上海アリス幻樂団".into(),
                        ..Default::default()
                    }),
                ],
            )]),
            ..Default::default()
        });
        let groups = (
            "release-group?",
            serde_json::json!({"release-groups": [{"id": "rg-1", "title": "東方幻想郷",
                "artist-credit": [{"name": "Team Shanghai Alice", "artist": {"id": "art-1", "name": "Team Shanghai Alice"}}]}]}),
        );
        let artists = (
            "artist?",
            serde_json::json!({"artists": [{"id": "art-1", "name": "Team Shanghai Alice",
                "disambiguation": "doujin circle", "aliases": [{"name": "上海アリス幻樂団"}]}]}),
        );
        let (musicbrainz, _) = musicbrainz(&[groups, artists, aliases()], 0, 1);
        let last = run(&host(&[source], musicbrainz), "touhou").pop().unwrap();
        assert_eq!(last.albums.len(), 1, "{:?}", last.albums);
        assert_eq!(last.albums[0].musicbrainz.as_deref(), Some("rg-1"));
        assert_eq!(last.albums[0].on[0].id, "a1");
        assert_eq!(last.artists.len(), 1, "{:?}", last.artists);
        assert_eq!(last.artists[0].about.as_deref(), Some("doujin circle"));
        assert_eq!(last.artists[0].on[0].id, "ar1");
    }

    #[test]
    fn a_shown_album_keeps_its_place_and_every_one_is_on_a_source() {
        let album = |id: &str, title: &str, artist: &str| {
            Item::Album(Album {
                id: id.into(),
                title: title.into(),
                artist: artist.into(),
                ..Default::default()
            })
        };
        let lotus = || vec![album("l1", "Lotus Land Story", "ZUN")];
        let source = Arc::new(Fake {
            id: "jp",
            answers: HashMap::from([
                answer(
                    "touhou",
                    vec![
                        album("x1", "Touhou Jazz", "Someone Else"),
                        album("a1", "東方幻想郷", "上海アリス幻樂団"),
                    ],
                ),
                answer("ZUN Lotus Land Story", lotus()),
                answer("ZUN & Team Shanghai Alice Lotus Land Story", lotus()),
            ]),
            ..Default::default()
        });
        let credit = |name: &str, id: &str| serde_json::json!({"name": name, "artist": {"id": id, "name": name}});
        let groups = (
            "release-group?",
            serde_json::json!({"release-groups": [
                {"id": "rg-2", "title": "Lotus Land Story", "artist-credit": [credit("ZUN", "art-2")]},
                // Another release group on the same source's album: still one row.
                {"id": "rg-3", "title": "Lotus Land Story", "artist-credit": [
                    {"name": "ZUN", "joinphrase": " & ", "artist": {"id": "art-2", "name": "ZUN"}},
                    credit("Team Shanghai Alice", "art-1")]},
                // No source has it: never shown.
                {"id": "rg-4", "title": "Unheard", "artist-credit": [credit("ZUN", "art-2")]},
                {"id": "rg-1", "title": "東方幻想郷", "artist-credit": [credit("Team Shanghai Alice", "art-1")]},
            ]}),
        );
        let (musicbrainz, _) = musicbrainz(&[groups, aliases()], 0, 1);
        let seen = run(&host(&[source], musicbrainz), "touhou");

        for pair in seen.windows(2) {
            let (was, now) = (&pair[0].albums, &pair[1].albums);
            assert!(now.len() >= was.len(), "no shown album goes away");
            for (at, album) in was.iter().enumerate() {
                assert_eq!(album.on[0], now[at].on[0], "{} moved", album.title);
            }
        }
        let last = seen.last().unwrap();
        let shown: Vec<_> = last
            .albums
            .iter()
            .map(|a| {
                (
                    a.title.as_str(),
                    a.musicbrainz.as_deref(),
                    a.on[0].id.as_str(),
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("Touhou Jazz", None, "x1"),
                ("東方幻想郷", Some("rg-1"), "a1"),
                ("Lotus Land Story", Some("rg-2"), "l1"),
            ],
            "MusicBrainz names the source's album in place; new ones go below"
        );
    }

    /// Bad Apple!! by Team Shanghai Alice, on 東方幻想郷: answered only when
    /// the search names that artist.
    fn apple() -> (&'static str, Value) {
        ("artist%3A%22Team", recordings().1)
    }

    fn radio(first: &str, second: &str, known: Option<bool>) -> (Option<Recording>, usize) {
        let (mb, log) = musicbrainz(&[apple()], 0, 0);
        let host = host(
            &[],
            MusicBrainz {
                covers: Box::new(|_| true),
                ..mb
            },
        );
        let found = host.recording_of(first, second, known, &|| true);
        let asked = log.lock().unwrap().len();
        (found, asked)
    }

    #[test]
    fn a_radio_title_is_matched_the_way_round_it_fits_and_asked_once_that_is_known() {
        let ok = |r: &Option<Recording>| {
            r.as_ref()
                .map(|r| (r.swapped, r.artist.clone(), r.title.clone()))
        };
        let said = (
            false,
            "Team Shanghai Alice".to_owned(),
            "Bad Apple!!".to_owned(),
        );
        // "Artist - Title": the first try fits.
        let (found, asked) = radio("Team Shanghai Alice", "Bad Apple!!", None);
        assert_eq!((ok(&found), asked), (Some(said.clone()), 1));
        // "Title - Artist": only the swapped try fits; named the right way round.
        let (found, asked) = radio("Bad Apple!!", "Team Shanghai Alice", None);
        assert_eq!(
            (ok(&found), asked),
            (Some((true, said.1.clone(), said.2.clone())), 2)
        );
        // Once learned, one request, in that order only.
        let (found, asked) = radio("Bad Apple!!", "Team Shanghai Alice", Some(true));
        assert_eq!((ok(&found).map(|f| f.0), asked), (Some(true), 1));
        let (found, asked) = radio("Bad Apple!!", "Team Shanghai Alice", Some(false));
        assert_eq!((found, asked), (None, 1), "not tried the other way round");
        // Nothing known: neither order fits.
        let (found, asked) = radio("Some", "Jingle", None);
        assert_eq!((found, asked), (None, 2));
        // The artist alone isn't a match: the title must fit too.
        let (found, _) = radio("Team Shanghai Alice", "Another Song", None);
        assert_eq!(found, None);
    }

    #[test]
    fn a_radio_title_waits_out_a_busy_musicbrainz() {
        let (mb, _) = musicbrainz(&[apple()], 2, 0);
        let host = host(&[], mb);
        let found = host.recording_of("Team Shanghai Alice", "Bad Apple!!", None, &|| true);
        assert_eq!(found.map(|r| r.swapped), Some(false));
    }

    #[test]
    fn a_radio_title_naming_two_artists_is_looked_up_by_the_first() {
        // Answered only for the lead artist alone, as MusicBrainz does.
        let exact = ("artist%3A%22Team+Shanghai+Alice%22", recordings().1);
        let (mb, _) = musicbrainz(&[exact], 0, 0);
        let host = host(&[], mb);
        for duo in [
            "Team Shanghai Alice and ZUN",
            "Team Shanghai Alice & ZUN",
            "Team Shanghai Alice feat. ZUN",
            "Team Shanghai Alice ft. ZUN",
            "Team Shanghai Alice, ZUN",
        ] {
            let found = host.recording_of("Bad Apple!!", duo, None, &|| true);
            assert_eq!(found.map(|r| r.swapped), Some(true), "{duo}");
        }
    }

    #[test]
    fn a_radio_title_shows_its_releases_cover_only_where_it_has_one() {
        let art = |cover: bool| {
            let (mb, _) = musicbrainz(&[apple()], 0, 0);
            let mb = MusicBrainz {
                covers: Box::new(move |_| cover),
                ..mb
            };
            let host = host(&[], mb);
            let found = host.recording_of("Team Shanghai Alice", "Bad Apple!!", None, &|| true);
            found.unwrap().art.and_then(|key| host.online_art(&key))
        };
        assert_eq!(
            art(true).as_deref(),
            Some("https://coverartarchive.org/release/rel-1/front-1200")
        );
        assert_eq!(art(false), None);
    }

    #[test]
    fn a_radio_title_isnt_looked_up_once_unwanted() {
        let (mb, log) = musicbrainz(&[apple()], 0, 0);
        let host = host(
            &[],
            MusicBrainz {
                covers: Box::new(|_| true),
                ..mb
            },
        );
        assert_eq!(
            host.recording_of("Team Shanghai Alice", "Bad Apple!!", None, &|| false),
            None
        );
        assert!(log.lock().unwrap().is_empty());
    }

    #[test]
    #[ignore = "asks the real MusicBrainz"]
    fn musicbrainz_finds_a_song() {
        let last = run(&host(&[], MusicBrainz::online()), "zun bad apple")
            .pop()
            .unwrap();
        assert_eq!(last.musicbrainz, MusicBrainzStatus::Done, "{last:?}");
        assert!(
            last.songs.iter().any(|s| s.title.contains("Bad Apple")),
            "{last:?}"
        );
    }

    /// Sources knowing the picture `path` of a server answering as `route`
    /// says, given how many requests came before; its key, and the count.
    fn picture(
        path: &str,
        route: impl Fn(&str, usize) -> (u16, &'static str, Vec<u8>) + Send + Sync + 'static,
    ) -> (Sources, String, Arc<AtomicUsize>) {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let url = crate::servers::tests::serve(move |_, target, _, _| {
            route(target, count.fetch_add(1, Ordering::SeqCst))
        });
        let sources = Sources::offline(Vec::new());
        let key = sources.art_key(format!("{url}/{path}"));
        (sources, key, asked)
    }

    #[test]
    fn a_picture_that_isnt_there_is_not_asked_for_again() {
        let (sources, key, asked) = picture("a", |_, _| (404, "text/plain", Vec::new()));
        assert_eq!(sources.fetch_picture(&key), Some(Err(NoPicture::Missing)));
        assert_eq!(sources.fetch_picture(&key), None);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_picture_its_service_failed_to_give_can_be_asked_for_again() {
        for status in [429, 500, 503] {
            let (sources, key, _) = picture("a", move |_, before| match before {
                0 => (status, "text/plain", Vec::new()),
                _ => (200, "image/png", b"cover".to_vec()),
            });
            let first = sources.fetch_picture(&key);
            assert!(
                matches!(first, Some(Err(NoPicture::Failed(_)))),
                "{first:?}"
            );
            assert_eq!(sources.fetch_picture(&key), Some(Ok(b"cover".to_vec())));
        }
        // Nor does no answer at all say there is none.
        let sources = Sources::offline(Vec::new());
        let key = sources.art_key("http://127.0.0.1:1/a".into());
        for _ in 0..2 {
            let failed = sources.fetch_picture(&key);
            assert!(matches!(failed, Some(Err(NoPicture::Failed(_)))));
        }
    }

    #[test]
    fn a_smaller_cover_stands_in_and_only_both_missing_is_missing() {
        let small = |target: &str, _| match target {
            "/r/front-500" => (200, "image/png", b"small".to_vec()),
            _ => (404, "text/plain", Vec::new()),
        };
        let (sources, key, _) = picture("r/front-1200", small);
        assert_eq!(sources.fetch_picture(&key), Some(Ok(b"small".to_vec())));

        let (sources, key, _) = picture("r/front-1200", |target, _| match target {
            "/r/front-1200" => (500, "text/plain", Vec::new()),
            _ => (404, "text/plain", Vec::new()),
        });
        let failed = sources.fetch_picture(&key);
        assert!(matches!(failed, Some(Err(NoPicture::Failed(_)))));
        assert!(sources.online_art(&key).is_some());
    }

    #[test]
    fn a_service_that_says_when_to_come_back_is_left_alone_till_then() {
        // The mock server writes the type into the head as it is, so it can carry another header.
        let busy = "text/plain\r\nRetry-After: 1";
        let (sources, key, asked) = picture("a", move |_, before| match before {
            0 => (429, busy, Vec::new()),
            _ => (200, "image/png", b"cover".to_vec()),
        });
        for _ in 0..3 {
            let failed = sources.fetch_picture(&key);
            assert!(matches!(failed, Some(Err(NoPicture::Failed(_)))));
        }
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        std::thread::sleep(Duration::from_millis(1100));
        assert_eq!(sources.fetch_picture(&key), Some(Ok(b"cover".to_vec())));
    }
}
