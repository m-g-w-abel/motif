//! Streaming sources (#373): built-in Rust sources behind one trait,
//! [`Source`], and [`Sources`], the host that keeps which are on and their
//! sign-ins and turns a source's song into something the engine plays. The
//! engine knows none of this: the server's resolver asks [`Sources::stream`].

mod addon;
mod album;
mod apple_playlist;
mod archive;
mod artist;
mod kept;
mod links;
mod online;
mod radio;
mod ranged;
mod save;
mod servers;
mod tone;
mod youtube;
mod youtube_playlist;
mod ytdlp;

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use engine::Opened;
use integrations::settings::{Secrets, replace};
use protocol::{
    Ranking, SignInKind, SourceChange, SourceInfo, SourceKind, SourceStatus, SourceSwitch,
    SourcesState, TrackRef,
};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

pub use addon::{COMPANION_PAGE, Companion, set_companion};
pub use artist::ArtistFound;
pub use links::Links;
pub use online::{MusicBrainz, NoPicture, is_link};
pub use save::{Fetch, NotSaved, SongFile};
pub use servers::ID as SERVER;
pub use tone::Tone;
pub use youtube::YouTube;

/// Which sources are off and who is signed in, kept in the data directory.
/// The sign-ins' secrets go to the keyring.
const FILE: &str = "sources.json";

/// The sources this build has, with `dir` the data directory: YouTube
/// Music, the Internet Archive, other sites' links, radio, and the test tone
/// in dev builds.
pub fn built_in(dir: &Path) -> Vec<Arc<dyn Source>> {
    addon::init(dir.join("addons").join("yt-dlp"));
    let dir = dir.join("sources");
    let mut sources: Vec<Arc<dyn Source>> = vec![
        Arc::new(YouTube::new(dir.join("youtube"))),
        Arc::new(archive::Archive::online()),
        Arc::new(Links::new(dir.join("links"))),
        Arc::new(radio::Radio::default()),
    ];
    if cfg!(debug_assertions) {
        sources.push(Arc::new(Tone::new("tone", true)));
    }
    sources
}

/// A song, album or artist as a source knows it.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Track(Track),
    Album(Album),
    Artist(Artist),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Track {
    /// The source's own id, what [`Source::open`] takes.
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    /// Its picture's URL (a square-cropped thumbnail), if the source has one.
    pub art: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Album {
    pub id: String,
    pub title: String,
    pub artist: String,
    /// Empty where the source lists albums without their songs (search).
    pub tracks: Vec<Track>,
    pub year: Option<u16>,
    /// Its cover's URL, if the source has one.
    pub art: Option<String>,
    /// Album, single or EP and the like, as the source tells.
    pub section: protocol::ReleaseSection,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Artist {
    pub id: String,
    pub name: String,
    /// Empty where the source lists artists without their albums (search).
    pub albums: Vec<Album>,
    /// Their popular songs, most played first; empty in search.
    pub popular: Vec<Track>,
    /// Their picture's URL, if the source has one.
    pub picture: Option<String>,
    /// What the source says of them.
    pub about: Option<String>,
}

/// A source's playlist, whole.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    /// Each song, in order, and why it can't play, if it can't.
    pub songs: Vec<(Track, Option<&'static str>)>,
    /// Songs it counts but doesn't name.
    pub hidden: u32,
}

/// What a pasted link that names a playlist is of.
#[derive(Debug, Clone, PartialEq)]
pub enum PlaylistLink {
    /// The playlist of this id.
    Playlist(String),
    /// One of a service that plays nothing here, by its page's address: its
    /// songs are looked for on the sources.
    Listed(String),
    /// A song opened from a playlist: the song's own link, and the
    /// playlist's, if others can see it.
    Song {
        link: String,
        playlist: Option<String>,
    },
}

/// A setting a source offers, on or off; `on` is its default.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Switch {
    /// Stable: its key in settings.
    pub id: &'static str,
    pub label: &'static str,
    pub on: bool,
}

/// What signing in to a source keeps.
#[derive(Debug, Clone, PartialEq)]
pub struct SignedIn {
    /// The account, as shown.
    pub user: String,
    /// Kept in the keyring and passed back to the source's calls.
    pub secret: String,
}

/// Waits for a song being fetched whole to be here, without keeping its fetch
/// going: what opens it then, or `None` if that failed or was let go of.
pub type Fetched = Box<dyn FnOnce() -> Option<engine::Opener> + Send>;

/// A place songs stream from. Every call that reaches the site may block on
/// the network; `secret` is the one [`Source::sign_in`] kept, if any.
pub trait Source: Send + Sync + 'static {
    /// Stable: the [`TrackRef::source`] of its songs, and its key in
    /// settings and the keyring.
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;

    /// Where it goes in the order songs play from ([`Ranking`]).
    fn kind(&self) -> SourceKind {
        SourceKind::OtherWeb
    }

    /// Whether it plays only once signed in.
    fn needs_sign_in(&self) -> bool {
        false
    }

    /// Whether its songs may play for a song known from elsewhere, found by
    /// artist and title. Not where live recordings go by the studio's titles:
    /// its songs then play only as themselves, or where the user pins one.
    fn stands_in(&self) -> bool {
        true
    }

    /// The sign-in Settings offers: a password where it
    /// [`Source::needs_sign_in`], by default.
    fn sign_in_kind(&self) -> Option<SignInKind> {
        self.needs_sign_in().then_some(SignInKind::Password)
    }

    /// Whose sign-in its calls get: its own, or another source's.
    fn sign_in_of(&self) -> &'static str {
        self.id()
    }

    /// Checks `credential` with the site.
    fn sign_in(&self, _credential: &str) -> Result<SignedIn, String> {
        Err(format!("{} has no sign-in", self.name()))
    }

    /// Whether it can work, besides being signed in (the host adds that):
    /// an add-on or JS runtime it lacks, a check the site wants the user to
    /// pass. Asked whenever the sources are sent out, so it must be quick.
    fn status(&self) -> SourceStatus {
        SourceStatus::Working
    }

    /// The settings it offers.
    fn switches(&self) -> &'static [Switch] {
        &[]
    }

    /// Sets one of its [`Source::switches`]: told each one the user set
    /// when the host starts, and each change.
    fn set_switch(&self, _id: &str, _on: bool) {}

    /// Whether [`Source::search`] finds a song by its ISRC, given in quotes.
    fn searches_isrc(&self) -> bool {
        false
    }

    /// Whether [`Source::search`] looks up a pasted link (`https://…`):
    /// a link is searched for on these sources only.
    fn takes_links(&self) -> bool {
        false
    }

    fn search(&self, _query: &str, _secret: Option<&str>) -> Result<Vec<Item>, String> {
        Err(format!("{} can't search", self.name()))
    }

    fn track(&self, _id: &str, _secret: Option<&str>) -> Result<Track, String> {
        Err(format!("{} can't look up songs", self.name()))
    }

    fn album(&self, _id: &str, _secret: Option<&str>) -> Result<Album, String> {
        Err(format!("{} can't look up albums", self.name()))
    }

    fn artist(&self, _id: &str, _secret: Option<&str>) -> Result<Artist, String> {
        Err(format!("{} can't look up artists", self.name()))
    }

    /// What `link` is, if it names one of this source's playlists. Asked
    /// before [`Source::search`], of sources that take no links too.
    fn playlist_link(&self, _link: &str) -> Option<PlaylistLink> {
        None
    }

    /// The whole playlist `id`, in as few requests as the site allows.
    fn playlist(&self, _id: &str, _secret: Option<&str>) -> Result<Playlist, String> {
        Err(format!("{} can't look up playlists", self.name()))
    }

    /// Opens song `id` at its beginning. Called on the decode thread, so
    /// stream URLs are found here, not when the song is queued.
    fn open(&self, id: &str, secret: Option<&str>) -> io::Result<Opened>;

    /// Fetches song `id` whole into a file from now on, for
    /// [`Source::open`] to play and [`Source::fetched`] to wait for, where
    /// songs are otherwise read as they play. Where it can't, they still are.
    fn fetch_whole(&self, _id: &str) {}

    /// Song `id`'s fetch, if this source fetches songs whole into files and
    /// has it open. `None` where opening it again would fetch it twice.
    fn fetched(&self, _id: &str) -> Option<Fetched> {
        None
    }

    /// The host this source is one of, told once it exists.
    fn attach(&self, _host: &Sources) {}

    /// Whether its songs can be downloaded: only where the site allows it.
    fn downloads(&self) -> bool {
        false
    }

    /// Song `id`'s file to download, the best there is, if it
    /// [`Source::downloads`]. [`Fetch`] does the fetching.
    fn song_file(&self, _id: &str, _secret: Option<&str>) -> Result<SongFile, String> {
        Err(format!(
            "{} doesn't let its songs be downloaded",
            self.name()
        ))
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    /// Sources are on until turned off.
    off: BTreeSet<String>,
    users: BTreeMap<String, String>,
    ranking: Ranking,
    /// Switches set away from their default, by source.
    switches: BTreeMap<String, BTreeMap<String, bool>>,
    /// Radio stations found to send "Title - Artist" (true) or "Artist -
    /// Title", by station id: kept so it is known before MusicBrainz answers.
    station_orders: BTreeMap<String, bool>,
    #[serde(skip)]
    errors: BTreeMap<String, String>,
}

/// The sources this device has, and what the user set for them. Cheap to
/// clone; every clone is the same host.
#[derive(Clone)]
pub struct Sources(Arc<Host>);

struct Host {
    sources: Vec<Arc<dyn Source>>,
    /// Where settings and sign-ins are kept; `None` keeps nothing.
    store: Option<(PathBuf, Secrets)>,
    saved: Mutex<Saved>,
    state: watch::Sender<SourcesState>,
    musicbrainz: MusicBrainz,
    /// Where artist pages are kept a few days (artist.rs); `None` keeps none.
    artists: Option<PathBuf>,
    /// The pictures search online has shown, by art key: their URLs.
    online_art: Mutex<std::collections::HashMap<String, String>>,
    /// The picture services that said when to ask again (Retry-After), by host.
    art_rests: Mutex<std::collections::HashMap<String, std::time::Instant>>,
    /// Whether Search online is on in Settings: nothing is asked of the
    /// network on a song's account (radio's covers) while it is off.
    online: std::sync::atomic::AtomicBool,
    /// Whether this device's network is metered, as the resolver last saw it.
    metered: std::sync::atomic::AtomicBool,
    /// The media servers (#381), where settings are kept: also one of `sources`.
    servers: Option<Arc<servers::Servers>>,
}

impl Default for Sources {
    /// No sources.
    fn default() -> Self {
        Self::new(None, Vec::new())
    }
}

impl Sources {
    /// `sources` with the settings kept in `dir`, sign-ins in the OS keyring.
    pub fn open(dir: &Path, sources: Vec<Arc<dyn Source>>) -> Self {
        Self::new(Some((dir.join(FILE), Secrets::new(dir))), sources)
    }

    fn new(store: Option<(PathBuf, Secrets)>, sources: Vec<Arc<dyn Source>>) -> Self {
        let artists = store
            .as_ref()
            .and_then(|(file, _)| Some(file.parent()?.join("artists")));
        Self::build(store, sources, MusicBrainz::online(), artists)
    }

    /// `sources`, keeping nothing, with MusicBrainz unreachable: for tests
    /// that must stay off the network.
    pub fn offline(sources: Vec<Arc<dyn Source>>) -> Self {
        Self::build(None, sources, MusicBrainz::offline(), None)
    }

    fn build(
        store: Option<(PathBuf, Secrets)>,
        mut sources: Vec<Arc<dyn Source>>,
        musicbrainz: MusicBrainz,
        artists: Option<PathBuf>,
    ) -> Self {
        let servers = store.as_ref().map(|(file, _)| {
            let servers = Arc::new(servers::Servers::open(Some(
                file.with_file_name("servers.json"),
            )));
            sources.push(servers.clone());
            servers
        });
        let mut saved: Saved = store
            .as_ref()
            .and_then(|(file, _)| std::fs::read(file).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        saved.ranking = saved.ranking.normalized();
        for source in &sources {
            for (id, on) in saved.switches.get(source.id()).into_iter().flatten() {
                source.set_switch(id, *on);
            }
        }
        let unencrypted = store
            .as_ref()
            .is_some_and(|(_, secrets)| !secrets.keyring_available());
        let host = Host {
            sources,
            store,
            saved: Mutex::new(saved),
            online_art: Mutex::default(),
            art_rests: Mutex::default(),
            online: Default::default(),
            metered: Default::default(),
            state: watch::Sender::new(SourcesState {
                sources: Vec::new(),
                ranking: Ranking::default(),
                secrets_unencrypted: unencrypted,
                add_on: Default::default(),
                servers: Vec::new(),
            }),
            musicbrainz,
            artists,
            servers,
        };
        let sources = Self(Arc::new(host));
        for source in &sources.0.sources {
            source.attach(&sources);
        }
        if let Some(add_on) = addon::add_on() {
            let host = Arc::downgrade(&sources.0);
            add_on.listen(move || {
                if let Some(host) = host.upgrade() {
                    Self(host).publish();
                }
            });
        }
        sources.publish();
        sources
    }

    /// Search online was turned on or off in Settings.
    pub fn set_online_search(&self, on: bool) {
        self.0
            .online
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn online_search(&self) -> bool {
        self.0.online.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether the network is metered: told before a song is opened.
    pub fn set_metered(&self, metered: bool) {
        self.0
            .metered
            .store(metered, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether a source with several files of a song should open the smallest.
    pub(crate) fn wants_smallest(&self) -> bool {
        self.0.metered.load(std::sync::atomic::Ordering::Relaxed)
            && self.ranking().mobile_data == protocol::MobileData::LowestQuality
    }

    /// The sources as Settings shows them, now and whenever they change.
    pub fn subscribe(&self) -> watch::Receiver<SourcesState> {
        // Looked at afresh for each client: what nothing here is told of
        // (the add-on app installed meanwhile) may have changed.
        self.publish();
        self.0.state.subscribe()
    }

    /// Turns a source on or off, signs it in or out. Signing in may block
    /// on the network; the error, if any, is also shown with the source.
    pub fn change(&self, change: SourceChange) -> Result<(), String> {
        let source = self
            .find(&change.source)
            .ok_or_else(|| format!("no source {:?} here", change.source))?;
        let id = source.id();
        if change.update_add_on == Some(true) {
            addon::add_on()
                .ok_or("no yt-dlp add-on here")?
                .update_soon();
        }
        if let Some(add) = &change.add_server {
            self.servers()?.add(add)?;
        }
        if let Some(id) = &change.remove_server {
            self.servers()?.remove(id)?;
        }
        let signed = change
            .sign_in
            .map(|credential| -> Result<Option<String>, String> {
                let (_, secrets) = self.0.store.as_ref().ok_or("sign-ins can't be kept here")?;
                if credential.is_empty() {
                    secrets
                        .set(&secret_name(id), None)
                        .map_err(|e| e.to_string())?;
                    return Ok(None);
                }
                let signed = source.sign_in(&credential)?;
                secrets
                    .set(&secret_name(id), Some(&signed.secret))
                    .map_err(|e| format!("can't keep the sign-in: {e}"))?;
                Ok(Some(signed.user))
            });
        {
            let mut saved = self.lock();
            match change.enabled {
                Some(true) => saved.off.remove(id),
                Some(false) => saved.off.insert(id.to_owned()),
                None => false,
            };
            match &signed {
                Some(Ok(user)) => {
                    saved.errors.remove(id);
                    match user {
                        Some(user) => saved.users.insert(id.to_owned(), user.clone()),
                        None => saved.users.remove(id),
                    };
                }
                Some(Err(err)) => {
                    saved.errors.insert(id.to_owned(), err.clone());
                }
                None => {}
            }
            if let Some(switch) = &change.switch
                && let Some(known) = source.switches().iter().find(|s| s.id == switch.id)
            {
                source.set_switch(known.id, switch.on);
                let set = saved.switches.entry(id.to_owned()).or_default();
                match switch.on == known.on {
                    true => set.remove(known.id),
                    false => set.insert(known.id.to_owned(), switch.on),
                };
                saved.switches.retain(|_, set| !set.is_empty());
            }
            self.save(&saved);
        }
        self.publish();
        signed.transpose().map(|_| ())
    }

    /// Sets the order songs play from and the mobile-data cap. Safe to repeat.
    pub fn set_ranking(&self, ranking: Ranking) {
        {
            let mut saved = self.lock();
            saved.ranking = ranking.normalized();
            self.save(&saved);
        }
        self.publish();
    }

    /// The order songs play from, and the mobile-data cap.
    pub fn ranking(&self) -> Ranking {
        self.lock().ranking.clone()
    }

    /// Where source `id` goes in the order, if it is one of these.
    pub fn kind(&self, id: &str) -> Option<SourceKind> {
        self.find(id).map(|s| s.kind())
    }

    /// Source `id`'s [`Source::stands_in`], if it is one of these.
    pub fn stands_in(&self, id: &str) -> bool {
        self.find(id).is_some_and(|s| s.stands_in())
    }

    /// Whether radio station `id` was found to send "Title - Artist".
    pub(crate) fn station_order(&self, id: &str) -> Option<bool> {
        self.lock().station_orders.get(id).copied()
    }

    pub(crate) fn learn_station_order(&self, id: &str, swapped: bool) {
        let mut saved = self.lock();
        if saved.station_orders.insert(id.to_owned(), swapped) != Some(swapped) {
            self.save(&saved);
        }
    }

    fn save(&self, saved: &Saved) {
        if let Some((file, _)) = &self.0.store {
            let kept = serde_json::to_vec_pretty(saved)
                .map_err(io::Error::other)
                .and_then(|json| replace(file, &json));
            if let Err(err) = kept {
                tracing::warn!(%err, "can't save source settings");
            }
        }
    }

    /// What plays `track`, if it is a song of one of these sources: its
    /// stream, or why it can't play (the source is off or not signed in).
    pub fn stream(&self, track: &TrackRef) -> Option<Result<engine::Source, String>> {
        let source = self.find(&track.source)?;
        Some(self.ready(source.as_ref()).map(|()| {
            let (host, id) = (self.clone(), track.id.clone());
            engine::Source::Stream {
                name: format!("{}:{}", source.id(), track.id),
                open: Arc::new(move || {
                    // Read here, on the decode thread: the keyring may be slow.
                    let secret = host.secret(source.sign_in_of());
                    source.open(&id, secret.as_deref())
                }),
                // Sources say nothing of how they stream yet.
                streamed: watch::channel(None).1,
                observe: None,
            }
        }))
    }

    /// `track`'s [`Source::fetch_whole`]. Blocks on the network.
    pub fn fetch_whole(&self, track: &TrackRef) {
        if let Some(source) = self.find(&track.source) {
            source.fetch_whole(&track.id);
        }
    }

    /// `track`'s [`Source::fetched`].
    pub fn fetched(&self, track: &TrackRef) -> Option<Fetched> {
        self.find(&track.source)?.fetched(&track.id)
    }

    /// Whether `track` is a song of a source here that is on (and signed
    /// in) but can't play for want of its add-on (yt-dlp, a JS runtime) or
    /// as that is broken: a linked engine may play it instead (#382).
    pub fn lacks_add_on(&self, track: &TrackRef) -> bool {
        self.find(&track.source).is_some_and(|source| {
            self.usable(source.as_ref()).is_ok()
                && matches!(
                    source.status(),
                    SourceStatus::NeedsAddOn { .. }
                        | SourceStatus::NeedsJsRuntime
                        | SourceStatus::Broken { .. }
                )
        })
    }

    /// Whether a source that can play here looks up pasted links.
    pub fn takes_links_here(&self) -> bool {
        (self.0.sources.iter()).any(|s| s.takes_links() && self.ready(s.as_ref()).is_ok())
    }

    /// What `link` is and whose, if it names a playlist (#389): a source's,
    /// which reads it itself even where it can't play, or Apple Music's.
    pub fn playlist_link(&self, link: &str) -> Option<(&'static str, PlaylistLink)> {
        let apple = || {
            let page = apple_playlist::link(link)?;
            Some((apple_playlist::ID, PlaylistLink::Listed(page)))
        };
        (self.0.sources.iter())
            .find_map(|s| Some((s.id(), s.playlist_link(link)?)))
            .or_else(apple)
    }

    /// Internet radio stations named like `search` (the popular ones if
    /// empty). Blocks on the network.
    pub fn stations(&self, search: &str) -> Result<Vec<protocol::Station>, String> {
        let source = self.find("radio").ok_or("no radio source here")?;
        self.usable(source.as_ref())?;
        let mut stations = radio::search(search)?;
        for station in &mut stations {
            station.art = station.art.take().map(|url| self.art_key(url));
        }
        Ok(stations)
    }

    /// Runs `call` on source `id` with its sign-in, if it is on and signed
    /// in: searching and looking up go through here. Its status isn't
    /// asked: one that can't play now (lacking an add-on) may still search.
    pub fn call<T>(
        &self,
        id: &str,
        call: impl FnOnce(&dyn Source, Option<&str>) -> Result<T, String>,
    ) -> Result<T, String> {
        let source = self
            .find(id)
            .ok_or_else(|| format!("no source {id:?} here"))?;
        self.usable(source.as_ref())?;
        call(source.as_ref(), self.secret(source.sign_in_of()).as_deref())
    }

    fn find(&self, id: &str) -> Option<Arc<dyn Source>> {
        self.0.sources.iter().find(|s| s.id() == id).cloned()
    }

    /// Why `source` can't play now, if it can't.
    fn ready(&self, source: &dyn Source) -> Result<(), String> {
        self.usable(source)?;
        let name = source.name();
        match source.status() {
            SourceStatus::Working | SourceStatus::NeedsSignIn | SourceStatus::BotCheck => Ok(()),
            SourceStatus::NeedsAddOn { add_on } => Err(format!("{name} needs the {add_on} add-on")),
            SourceStatus::NeedsJsRuntime => Err(format!(
                "{name} needs a JavaScript runtime (Deno or Node) on this device"
            )),
            SourceStatus::Blocked => Err(format!(
                "{name} is blocking Motif until you pass its check in Settings → Sources"
            )),
            SourceStatus::Broken { reason } => Err(format!("{name} isn't working: {reason}")),
        }
    }

    /// Why `source` can't be used at all now: off, or not signed in.
    fn usable(&self, source: &dyn Source) -> Result<(), String> {
        let saved = self.lock();
        if saved.off.contains(source.id()) {
            return Err(format!("{} is off in Settings → Sources", source.name()));
        }
        if source.needs_sign_in() && !saved.users.contains_key(source.id()) {
            return Err(format!(
                "sign in to {} in Settings → Sources",
                source.name()
            ));
        }
        Ok(())
    }

    fn secret(&self, id: &str) -> Option<String> {
        self.0.store.as_ref()?.1.get(&secret_name(id))
    }

    /// Keeps `secret` as source `id`'s sign-in, or forgets it.
    fn keep_secret(&self, id: &str, secret: Option<&str>) -> Result<(), String> {
        let (_, secrets) = self.0.store.as_ref().ok_or("sign-ins can't be kept here")?;
        (secrets.set(&secret_name(id), secret)).map_err(|e| format!("can't keep the sign-in: {e}"))
    }

    fn servers(&self) -> Result<&servers::Servers, String> {
        self.0
            .servers
            .as_deref()
            .ok_or_else(|| "no media servers here".into())
    }

    /// The media servers whose songs belong in the library: none while
    /// they are off in Settings.
    pub fn server_ids(&self) -> Vec<String> {
        match self.servers() {
            Ok(servers) if self.usable(servers).is_ok() => servers.ids(),
            _ => Vec::new(),
        }
    }

    /// Media server `id`'s songs for the library, by its ids for them.
    /// Blocks on the network; the count, or why it failed, is shown with
    /// the server.
    pub fn server_songs(
        &self,
        id: &str,
    ) -> Result<Vec<(String, library::catalog::CatalogTrack)>, String> {
        let found = self.servers()?.songs(id);
        self.publish();
        found
    }

    /// Whether cover `key` is a media server's, which is fetched whether or
    /// not Search online is on.
    pub fn server_art(&self, key: &str) -> bool {
        self.servers().is_ok_and(|s| s.cover_url(key).is_some())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Saved> {
        self.0.saved.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish(&self) {
        let (sources, ranking) = {
            let saved = self.lock();
            let ranking = saved.ranking.clone();
            let sources = self
                .0
                .sources
                .iter()
                .map(|source| {
                    let id = source.id();
                    let user = saved.users.get(id).cloned();
                    let set = saved.switches.get(id);
                    let switches = (source.switches().iter())
                        .map(|s| SourceSwitch {
                            id: s.id.into(),
                            label: s.label.into(),
                            on: set.and_then(|set| set.get(s.id)).copied().unwrap_or(s.on),
                        })
                        .collect();
                    SourceInfo {
                        id: id.into(),
                        name: source.name().into(),
                        enabled: !saved.off.contains(id),
                        sign_in: source.sign_in_kind(),
                        status: match source.status() {
                            SourceStatus::Working if source.needs_sign_in() && user.is_none() => {
                                SourceStatus::NeedsSignIn
                            }
                            status => status,
                        },
                        user,
                        error: saved.errors.get(id).cloned(),
                        switches,
                        downloads: source.downloads(),
                    }
                })
                .collect();
            (sources, ranking)
        };
        let add_on = addon::add_on().map(|add_on| {
            let found = ytdlp::YtDlp::find().ok();
            let (updating, error) = add_on.doing();
            let needs_companion = cfg!(target_os = "android") && addon::companion().is_none();
            protocol::AddOnState {
                version: found.as_ref().map(|y| y.version.clone()),
                own_copy: found.is_some_and(|y| y.own.is_some()),
                can_fetch: add_on.can_fetch(),
                companion: needs_companion.then(|| addon::COMPANION_PAGE.into()),
                updating,
                error,
            }
        });
        let add_on = add_on.unwrap_or_default();
        let servers = self.servers().map(|s| s.shown()).unwrap_or_default();
        self.0.state.send_if_modified(|state| {
            let changed = state.sources != sources
                || state.ranking != ranking
                || state.add_on != add_on
                || state.servers != servers;
            (state.sources, state.ranking, state.add_on, state.servers) =
                (sources, ranking, add_on, servers);
            changed
        });
    }
}

fn secret_name(source: &str) -> String {
    format!("source:{source}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A data folder of its own, and a keyring service kept apart from the
    /// real sign-ins. Each test uses its own source ids: they share it.
    fn sources(name: &str, list: &[Tone]) -> (PathBuf, Sources) {
        let dir = std::env::temp_dir().join(format!("motif-sources-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        (dir.clone(), reopen(&dir, list))
    }

    fn reopen(dir: &Path, list: &[Tone]) -> Sources {
        let list = list
            .iter()
            .map(|t| Arc::new(t.clone()) as Arc<dyn Source>)
            .collect();
        Sources::new(
            Some((dir.join(FILE), Secrets::in_service(dir, "motif-test"))),
            list,
        )
    }

    fn info(sources: &Sources, id: &str) -> SourceInfo {
        let state = sources.subscribe().borrow().clone();
        state.sources.into_iter().find(|s| s.id == id).unwrap()
    }

    fn song(source: &str) -> TrackRef {
        TrackRef {
            source: source.into(),
            id: "440".into(),
            ..Default::default()
        }
    }

    fn change(source: &str, enabled: Option<bool>, sign_in: Option<&str>) -> SourceChange {
        SourceChange {
            source: source.into(),
            enabled,
            sign_in: sign_in.map(Into::into),
            switch: None,
            update_add_on: None,
            add_server: None,
            remove_server: None,
        }
    }

    #[test]
    fn sources_are_listed_on_with_what_they_need() {
        let list = [Tone::new("list-a", true), Tone::new("list-b", false)];
        let (_, sources) = sources("list", &list);
        let a = info(&sources, "list-a");
        assert!(a.enabled && a.sign_in == Some(SignInKind::Password));
        assert_eq!(a.status, SourceStatus::NeedsSignIn);
        let b = info(&sources, "list-b");
        assert!(b.enabled && b.sign_in.is_none());
        assert_eq!(b.status, SourceStatus::Working);
        assert!(sources.stream(&song("list-b")).unwrap().is_ok());
        assert!(
            sources.stream(&song("list-a")).unwrap().is_err(),
            "not signed in"
        );
    }

    #[test]
    fn songs_of_no_source_here_are_left_to_the_rest() {
        let (_, sources) = sources("other", &[Tone::new("other", false)]);
        assert!(sources.stream(&song("local")).is_none());
        assert!(sources.change(change("nope", Some(false), None)).is_err());
    }

    #[test]
    fn an_off_source_stays_off_after_a_restart_and_wont_play() {
        let list = [Tone::new("off", false)];
        let (dir, sources) = sources("off", &list);
        for _ in 0..2 {
            sources.change(change("off", Some(false), None)).unwrap();
        }
        let sources = reopen(&dir, &list);
        assert!(!info(&sources, "off").enabled);
        let refused = sources.stream(&song("off")).unwrap().unwrap_err();
        assert!(refused.contains("off"), "{refused}");
        sources.change(change("off", Some(true), None)).unwrap();
        assert!(sources.stream(&song("off")).unwrap().is_ok());
    }

    #[test]
    fn a_sign_in_survives_a_restart_and_stays_out_of_plain_files() {
        let list = [Tone::new("signs", true)];
        let (dir, sources) = sources("signs", &list);
        sources
            .change(change("signs", None, Some("hunter2")))
            .unwrap();
        let shown = info(&sources, "signs");
        assert_eq!(
            (shown.user.as_deref(), shown.status),
            (Some("tester"), SourceStatus::Working)
        );

        let sources = reopen(&dir, &list);
        assert_eq!(info(&sources, "signs").user.as_deref(), Some("tester"));
        let settings = std::fs::read_to_string(dir.join(FILE)).unwrap();
        assert!(!settings.contains("hunter2"));
        let keyring = !sources.subscribe().borrow().secrets_unencrypted;
        let fallback = std::fs::read_to_string(dir.join("secrets.json")).unwrap_or_default();
        assert_eq!(fallback.contains("hunter2"), !keyring);
        let Ok(engine::Source::Stream { open, .. }) = sources.stream(&song("signs")).unwrap()
        else {
            panic!("signed in, it streams");
        };
        assert!(open().is_ok(), "the source got its secret back");

        sources.change(change("signs", None, Some(""))).unwrap();
        assert_eq!(info(&sources, "signs").status, SourceStatus::NeedsSignIn);
        assert!(open().is_err(), "signed out, the secret is gone");
    }

    #[test]
    fn a_source_that_needs_something_says_what_instead_of_opening() {
        struct Needs;
        impl Source for Needs {
            fn id(&self) -> &'static str {
                "needs"
            }
            fn name(&self) -> &'static str {
                "Needy"
            }
            fn status(&self) -> SourceStatus {
                SourceStatus::NeedsJsRuntime
            }
            fn open(&self, _: &str, _: Option<&str>) -> io::Result<Opened> {
                panic!("not opened while it can't work");
            }
        }
        let sources = Sources::new(None, vec![Arc::new(Needs)]);
        let refused = sources.stream(&song("needs")).unwrap().unwrap_err();
        assert!(refused.contains("JavaScript runtime"), "{refused}");
    }

    /// A source with one switch, on by default, that notes what it was told.
    #[derive(Default)]
    struct Switched(Mutex<Vec<bool>>);
    impl Source for Switched {
        fn id(&self) -> &'static str {
            "switched"
        }
        fn name(&self) -> &'static str {
            "Switched"
        }
        fn status(&self) -> SourceStatus {
            SourceStatus::NeedsAddOn {
                add_on: "yt-dlp".into(),
            }
        }
        fn switches(&self) -> &'static [Switch] {
            &[Switch {
                id: "skip",
                label: "Skip",
                on: true,
            }]
        }
        fn set_switch(&self, id: &str, on: bool) {
            assert_eq!(id, "skip");
            self.0.lock().unwrap().push(on);
        }
        fn search(&self, query: &str, _: Option<&str>) -> Result<Vec<Item>, String> {
            Ok(vec![Item::Track(Track {
                id: query.into(),
                ..Default::default()
            })])
        }
        fn open(&self, _: &str, _: Option<&str>) -> io::Result<Opened> {
            panic!("not opened while it can't play");
        }
    }

    #[test]
    fn a_switch_set_is_kept_told_to_its_source_and_shown() {
        let dir = std::env::temp_dir().join(format!("motif-sources-switch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(dir.join(FILE));
        let open = |source: &Arc<Switched>| {
            let store = Some((dir.join(FILE), Secrets::in_service(&dir, "motif-test")));
            Sources::new(store, vec![source.clone() as Arc<dyn Source>])
        };
        let first = Arc::new(Switched::default());
        let sources = open(&first);
        assert!(info(&sources, "switched").switches[0].on, "its default");
        assert!(first.0.lock().unwrap().is_empty(), "defaults aren't told");
        let off = SourceChange {
            switch: Some(protocol::SwitchChange {
                id: "skip".into(),
                on: false,
            }),
            ..change("switched", None, None)
        };
        for _ in 0..2 {
            sources.change(off.clone()).unwrap();
        }
        assert_eq!(*first.0.lock().unwrap(), [false, false]);
        assert!(!info(&sources, "switched").switches[0].on);

        let again = Arc::new(Switched::default());
        let sources = open(&again);
        assert_eq!(*again.0.lock().unwrap(), [false], "told at start");
        assert!(!info(&sources, "switched").switches[0].on);
    }

    #[test]
    fn a_song_whose_add_on_is_missing_may_play_elsewhere() {
        let lacking = Tone::new("lacking", false).needing_add_on().taking_links();
        let sources = Sources::new(
            None,
            vec![
                Arc::new(lacking),
                Arc::new(Tone::new("plays", false).taking_links()),
            ],
        );
        assert!(sources.lacks_add_on(&song("lacking")));
        assert!(!sources.lacks_add_on(&song("plays")), "it plays here");
        assert!(!sources.lacks_add_on(&song("elsewhere")), "no such source");
        assert!(sources.takes_links_here());
        sources
            .change(change("lacking", Some(false), None))
            .unwrap();
        assert!(
            !sources.lacks_add_on(&song("lacking")),
            "off: plays nowhere"
        );
        sources.change(change("plays", Some(false), None)).unwrap();
        assert!(!sources.takes_links_here());
    }

    #[test]
    fn a_source_that_cant_play_yet_still_searches() {
        let sources = Sources::new(None, vec![Arc::new(Switched::default())]);
        let found = sources.call("switched", |s, secret| s.search("song", secret));
        assert_eq!(found.unwrap().len(), 1);
        assert!(sources.stream(&song("switched")).unwrap().is_err());
    }

    #[test]
    fn the_ranking_is_kept_and_shown() {
        let list = [Tone::new("ranked", false)];
        let (dir, sources) = sources("ranked", &list);
        let ranking = Ranking {
            order: vec![SourceKind::YouTube],
            mobile_data: protocol::MobileData::NoStreaming,
        };
        sources.set_ranking(ranking.clone());
        let sources = reopen(&dir, &list);
        assert_eq!(sources.ranking(), ranking.clone().normalized());
        assert_eq!(
            sources.subscribe().borrow().ranking.order[0],
            SourceKind::YouTube
        );
        assert_eq!(sources.kind("ranked"), Some(SourceKind::OtherWeb));
    }

    #[test]
    fn a_failed_sign_in_is_shown_with_the_source() {
        let (_, sources) = sources("fails", &[Tone::new("fails", true)]);
        assert!(
            sources
                .change(change("fails", None, Some("wrong")))
                .is_err()
        );
        let shown = info(&sources, "fails");
        assert!(shown.error.is_some() && shown.user.is_none());
        assert!(sources.call("fails", |_, _| Ok(())).is_err());
    }
}
