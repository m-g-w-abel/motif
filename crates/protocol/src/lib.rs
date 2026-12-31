//! Wire protocol between the engine and its clients.
//!
//! Every UI (desktop window, Android app, browser) talks to the engine with
//! these types, serialised as JSON over a WebSocket. TypeScript bindings are
//! generated into `apps/ui/src/lib/protocol/` by `cargo test -p protocol`.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Bumped on any incompatible change to the types below.
pub const PROTOCOL_VERSION: u32 = 9;

/// A message sent from a client: a command for the engine, a query for the
/// library, or a change of subscription. `id` is echoed back in the matching
/// [`ServerMessage::Response`] or [`ServerMessage::QueryResult`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(export)]
pub enum ClientMessage {
    Command {
        id: u32,
        command: Command,
    },
    Query {
        id: u32,
        query: LibraryQuery,
    },
    /// Starts (`true`) or stops [`Event::Bands`] for this connection. Off
    /// when connecting; the engine only analyses audio while someone listens.
    Subscribe {
        id: u32,
        bands: bool,
    },
    /// Changes the host's [`IntegrationSettings`]; every client then gets
    /// [`Event::Integrations`].
    SetIntegrations {
        id: u32,
        changes: Box<IntegrationChanges>,
    },
    /// Turns a streaming source on or off, or signs it in or out; every
    /// client then gets [`Event::Sources`]. Needs [`Scope::Settings`].
    SetSource {
        id: u32,
        set_source: SourceChange,
    },
    /// Sets the order songs play from and the mobile-data cap, sent whole;
    /// every client then gets [`Event::Sources`]. Needs [`Scope::Settings`].
    SetRanking {
        id: u32,
        ranking: Ranking,
    },
    /// Pairing and paired-device management; needs [`Scope::Pairing`].
    Pairing {
        id: u32,
        pairing: PairingCommand,
    },
    /// What jam guests send instead of queue commands, and the host's rules
    /// for them; the host needs [`Scope::Pairing`].
    Jam {
        id: u32,
        jam: JamCommand,
    },
    /// Asks the engine's clock, for listening along (#333): answered at
    /// once with [`ServerMessage::Clock`], which echoes `clock` (the
    /// sender's own time, in µs on the clock its audio plays by).
    Clock {
        id: u32,
        #[ts(type = "number")]
        clock: u64,
    },
    /// A jam guest starts (`true`) or stops playing along ("Play here
    /// too"): [`Event::Listen`] then says what the host plays. Refused past
    /// ~5 listeners on the public relay, and by phones, which host no
    /// listen-along.
    Listen {
        id: u32,
        listen: bool,
    },
    /// A browser guest listening along asks for the song the host plays
    /// ([`ListenNow::file`]) as Opus from `from_ms` on, replacing any it
    /// asked for before. It comes as binary messages, each starting with
    /// this `id` (u32, big-endian) and a kind byte: `0`, the start, then
    /// channels (u8), pre-skip frames (u16) and the point it really starts
    /// at (u32 ms, as near as the file seeks); `1`, packets, each 2 bytes of
    /// length, 2 of its frames at 48 kHz, then the packet. Answered with
    /// [`ServerMessage::Response`] once it starts or is refused.
    ListenAudio {
        id: u32,
        #[ts(type = "number")]
        file: i64,
        #[ts(type = "number")]
        from_ms: u64,
    },
    /// Searches online for `search_online` (#375), replacing this
    /// connection's search, or with `None` stops it. What it finds comes as
    /// [`Event::Online`], again as more comes in. Refused while
    /// [`IntegrationSettings::online_search`] is off; turning it off stops
    /// every search.
    SearchOnline {
        id: u32,
        search_online: Option<String>,
    },
}

/// A message sent from the engine to a client.
// Built only to be serialised, so variant sizes don't matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export)]
pub enum ServerMessage {
    /// Sent once, immediately after connecting.
    Hello {
        protocol_version: u32,
        engine_version: String,
        /// What the engine is called ([`PairingState::name`]), which
        /// clients show it as.
        engine_name: String,
        /// Engine wall clock (Unix ms), so clients can convert
        /// [`PlayerState::sampled_at_ms`] to their own clock.
        #[ts(type = "number")]
        now_ms: u64,
    },
    /// The outcome of the [`ClientMessage::Command`] with the same `id`.
    Response { id: u32, error: Option<String> },
    /// The answer to the [`ClientMessage::Query`] with the same `id`.
    QueryResult {
        id: u32,
        error: Option<String>,
        result: Option<QueryResult>,
    },
    /// Pushed whenever engine state changes.
    Event { event: Event },
    /// The answer to [`ClientMessage::Clock`]: the engine's clock (µs,
    /// monotonic, the one [`ListenNow::at_us`] is on) when it answered.
    Clock {
        id: u32,
        #[ts(type = "number")]
        clock: u64,
        #[ts(type = "number")]
        host_us: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export)]
pub enum Command {
    Play,
    Pause,
    TogglePlayback,
    Stop,
    Next,
    Previous,
    Seek {
        #[ts(type = "number")]
        position_ms: u64,
    },
    /// Linear gain in `0.0..=1.0`.
    SetVolume {
        volume: f32,
    },
    SetRepeat {
        mode: RepeatMode,
    },
    /// Plays the context in a random order: what hasn't played yet is
    /// shuffled, the current track stays. Off goes back to the list's order
    /// from the current track. A new context while on is shuffled too, its
    /// `start` entry first.
    SetShuffle {
        on: bool,
    },
    /// Adds tracks to the end of the queue.
    Enqueue {
        tracks: Vec<TrackRef>,
    },
    /// Adds tracks to the front of the queue, so they play next.
    EnqueueNext {
        tracks: Vec<TrackRef>,
    },
    /// Replaces the context with the list played from, and clears the queue.
    /// Playback starts at index `start` if given; otherwise it is left
    /// stopped. Library `Play`/`PlayAlbum` queries send this.
    SetContext {
        tracks: Vec<TrackRef>,
        start: Option<u32>,
        kind: ContextKind,
        /// E.g. the album or list name.
        label: Option<String>,
    },
    /// The list played from changed (a playlist edited, a scan): its tracks
    /// now, in order. Entries keep their ids by track; the current entry and
    /// history stay, removed tracks drop and new ones are added. Unshuffled the
    /// order follows `tracks`; shuffled, new tracks go at random among what
    /// hasn't played. The server sends this for live play queries.
    UpdateContext {
        tracks: Vec<TrackRef>,
    },
    /// Plays a queue or context entry by its [`QueueItem::id`]. A queued
    /// entry leaves the queue; a context entry moves the context there. The
    /// rest of the queue is kept either way.
    PlayItem {
        #[ts(type = "number")]
        item_id: u64,
    },
    /// Removes a queue or context entry.
    RemoveItem {
        #[ts(type = "number")]
        item_id: u64,
    },
    /// Moves a queue entry to index `to` of the queue.
    MoveItem {
        #[ts(type = "number")]
        item_id: u64,
        to: u32,
    },
    /// Empties the queue. The context is kept.
    ClearQueue,
    /// Decoder plugins to try for each file, in order; plugins left out are
    /// not used. Names come from [`PlayerState::decoders`].
    SetDecoders {
        order: Vec<String>,
    },
    /// Plays through this output device ([`OutputDevice::id`]), or the
    /// system default if `None`.
    SetOutput {
        device: Option<String>,
    },
    /// Refreshes [`PlayerState::outputs`] (devices come and go).
    ListOutputs,
    SetReplayGain {
        settings: ReplayGainSettings,
    },
    /// Whether a song whose device can't be reached is skipped
    /// ([`PlayerState::skip_unreachable`]).
    SetSkipUnreachable {
        skip: bool,
    },
    /// Plays the entry stopped on because its device couldn't be reached
    /// ([`Unreachable::stopped`]) again; does nothing otherwise.
    Retry,
}

/// Which ReplayGain value levels each track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ReplayGainMode {
    Off,
    Track,
    Album,
    /// Album gain while playing an album context, track gain otherwise.
    #[default]
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ReplayGainSettings {
    pub mode: ReplayGainMode,
    /// Added to tagged gains, in dB.
    pub preamp_db: f32,
    /// Lowers the gain so the tagged peak doesn't clip.
    pub prevent_clipping: bool,
    /// Applied instead to files without gain tags, in dB.
    pub untagged_db: f32,
}

impl Default for ReplayGainSettings {
    fn default() -> Self {
        Self {
            mode: ReplayGainMode::Auto,
            preamp_db: 0.0,
            prevent_clipping: true,
            untagged_db: 0.0,
        }
    }
}

/// A file's ReplayGain values: gains in dB relative to the ReplayGain
/// reference (-18 LUFS), peaks as linear sample amplitude.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ReplayGain {
    pub track_gain: Option<f32>,
    pub track_peak: Option<f32>,
    pub album_gain: Option<f32>,
    pub album_peak: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct OutputDevice {
    /// Stable across restarts where the OS allows.
    pub id: String,
    pub name: String,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export)]
pub enum Event {
    State {
        state: PlayerState,
    },
    /// The queue (tracks added to play before the context resumes), sent
    /// when it changes.
    Queue {
        items: Vec<QueueItem>,
    },
    /// The context's entries from `offset`: all of them for up to 200, else a
    /// window around the position that moves every 100 tracks. Sent when it
    /// changes, and always before the [`Event::State`] that refers to it.
    Context {
        offset: u32,
        items: Vec<QueueItem>,
    },
    /// The library changed: scanning progress, or new contents (`revision`).
    Library {
        status: LibraryStatus,
    },
    /// Spectrum of what is playing, for visualisers: 32 log-spaced bands
    /// from 40 Hz to 16 kHz, each `0` (60 dB down or silent) to `255` (full
    /// scale), before the volume is applied. About 30 a second while playing,
    /// only after [`ClientMessage::Subscribe`].
    Bands {
        bands: Vec<u8>,
    },
    /// The host's integration settings, on connecting and whenever they change.
    Integrations {
        settings: IntegrationSettings,
    },
    /// The host's streaming sources, on connecting and whenever they change.
    Sources {
        state: SourcesState,
    },
    /// What this connection may do, on connecting and whenever it changes
    /// (the host changed the device's preset), so clients can hide controls.
    Access {
        scopes: Vec<Scope>,
    },
    /// Paired devices and pairing in progress, on connecting and whenever
    /// they change. Only sent to clients with [`Scope::Pairing`].
    Pairing {
        state: PairingState,
    },
    /// The jam this connection is a guest in, on connecting and whenever
    /// it changes. Only sent to guests (hosts read [`PairingState::jam`]).
    Jam {
        /// What the host engine is called.
        host: String,
        /// Every guest's name, this one's too, in order of joining.
        guests: Vec<String>,
        /// The jam's rules; `pending` holds this guest's own adds only.
        rules: JamRules,
        /// Whether guests may play along ([`ClientMessage::Listen`]):
        /// phones host no listen-along.
        listen_along: bool,
        /// The host's linked engines, which hold its `remote:` songs: guests
        /// mark and dim those as the host does (#351).
        linked: Vec<LinkedEngine>,
    },
    /// What the host plays, to a guest listening along
    /// ([`ClientMessage::Listen`]): when it changes and every second.
    Listen {
        now: Option<ListenNow>,
    },
    /// What this connection's online search ([`ClientMessage::SearchOnline`])
    /// found so far, sent whole whenever it finds more.
    Online {
        results: OnlineResults,
    },
}

/// An online search's results (#375): the sources' own results come first,
/// then MusicBrainz's, each song grouped with what would play it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct OnlineResults {
    /// What was searched for.
    pub search: String,
    /// What the sources play: their own results, then MusicBrainz's
    /// recordings as each is found on one (named and pictured as
    /// MusicBrainz has it). A song keeps its place once sent: a source's
    /// song found to be a recording becomes it there; new ones go below.
    pub songs: Vec<OnlineSong>,
    pub albums: Vec<OnlineAlbum>,
    pub artists: Vec<OnlineArtist>,
    pub musicbrainz: MusicBrainzStatus,
    /// A source that failed to search, and why.
    pub failed: Vec<String>,
    /// Nothing more will come.
    pub done: bool,
    /// The playlist a pasted link is of (#389); no songs, albums or artists then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub playlist: Option<OnlinePlaylist>,
    /// The link of the playlist the pasted song link was opened from, to
    /// search for next.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub in_playlist: Option<String>,
}

/// A playlist by link ([`LibraryQuery::ImportPlaylist`] adds it once whole).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct OnlinePlaylist {
    /// The [`SourceInfo::id`] of whose playlist it is, or a name for a
    /// service that is no source: its songs are then found on the sources.
    pub source: String,
    pub id: String,
    pub name: String,
    pub songs: Vec<OnlinePlaylistSong>,
    /// Songs the source counts but doesn't name: private or deleted ones.
    pub hidden: u32,
    /// How many more songs `songs` will gain, one by one, as each is looked
    /// for on the sources: not to be imported until 0.
    #[serde(default)]
    pub looking: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct OnlinePlaylistSong {
    pub track: TrackRef,
    /// Why it can't play, so an import leaves it out.
    pub left_out: Option<String>,
    /// With `left_out`: the version nearest in length that a source has, as
    /// its source names it, for the user to choose; never imported unasked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub other_length: Option<TrackRef>,
    /// [`ImportedSong::listed_as`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub listed_as: Option<String>,
}

/// A song of [`LibraryQuery::ImportPlaylist`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ImportedSong {
    /// What plays it: a source's song, or one the library has (`local`).
    #[serde(flatten)]
    pub track: TrackRef,
    /// Its id in the playlist, where that isn't the track's: what plays it
    /// can change, and importing again must still know it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub listed_as: Option<String>,
}

/// Where MusicBrainz is in an online search.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export)]
pub enum MusicBrainzStatus {
    #[default]
    Searching,
    /// It turns requests away (it allows one a second, and fewer when
    /// busy); asked again in `retry_s` seconds. Not "nothing found".
    Busy {
        retry_s: u32,
    },
    Done,
    Failed {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct OnlineSong {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    #[ts(type = "number | null")]
    pub duration_ms: Option<u64>,
    /// The MusicBrainz recording, if it is one.
    pub musicbrainz: Option<String>,
    pub isrc: Option<String>,
    /// What would play it, best first; never empty.
    pub plays: Vec<OnlineAt>,
    /// Its picture, an art key the engine's art route fetches and serves:
    /// a playing source's own, else the release's front cover.
    pub art: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct OnlineAlbum {
    pub title: String,
    pub artist: String,
    /// The MusicBrainz release group, if it is one.
    pub musicbrainz: Option<String>,
    /// Its cover, an art key: the release group's front cover, else a
    /// source's.
    pub art: Option<String>,
    /// The sources that have it.
    pub on: Vec<OnlineAt>,
}

/// An album's page online (#378), from [`LibraryQuery::AlbumPage`]: one
/// edition's track list, each song with what plays it. What the library
/// holds of it the client asks the library for.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct AlbumPage {
    pub title: String,
    pub artist: String,
    /// The MusicBrainz release group; `None` where MusicBrainz lacks it,
    /// and the tracks are a source's.
    pub musicbrainz: Option<String>,
    pub year: Option<u16>,
    pub art: Option<String>,
    /// Its MusicBrainz releases, earliest first.
    pub editions: Vec<Edition>,
    /// The edition shown: the one asked for, else the one the library's
    /// songs are tagged with, else the most common.
    pub edition: Option<String>,
    pub tracks: Vec<AlbumPageTrack>,
    /// Why MusicBrainz couldn't be asked, if it couldn't.
    pub failed: Option<String>,
    /// Nothing plays it, and this source couldn't be asked, and why.
    #[serde(default)]
    pub source_failed: Option<String>,
}

/// A MusicBrainz release of an album: one edition of it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Edition {
    /// The MusicBrainz release.
    pub id: String,
    pub title: String,
    /// "1991-09-24", as precise as MusicBrainz knows it; empty if unknown.
    pub date: String,
    pub country: Option<String>,
    /// "CD", "2×Vinyl", "Digital Media".
    pub format: String,
    pub tracks: u32,
    /// What tells it apart ("deluxe edition").
    pub about: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct AlbumPageTrack {
    pub title: String,
    pub artist: String,
    #[ts(type = "number | null")]
    pub duration_ms: Option<u64>,
    pub disc: u32,
    pub no: u32,
    /// The MusicBrainz recording.
    pub musicbrainz: Option<String>,
    /// The song as a source streams it, named and numbered as here; `None`
    /// if no source has it.
    pub plays: Option<StreamedSong>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct OnlineArtist {
    pub name: String,
    /// Tells apart artists of one name ("Japanese composer").
    pub about: Option<String>,
    pub musicbrainz: Option<String>,
    pub on: Vec<OnlineAt>,
}

/// An artist's page as MusicBrainz and the sources have it (#377), from
/// [`LibraryQuery::ArtistOnline`]. What the library holds of them the
/// client asks the library for.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ArtistOnline {
    pub name: String,
    /// The MusicBrainz artist shown; `None` where MusicBrainz lacks them,
    /// and the sources' pages fill in.
    pub musicbrainz: Option<String>,
    /// A short description ("American rock band").
    pub about: Option<String>,
    /// Their picture, an art key: Wikidata's, else a source's.
    pub picture: Option<String>,
    /// Their releases, newest first.
    pub releases: Vec<OnlineRelease>,
    /// Their popular songs on a source, most played first.
    pub popular: Vec<OnlineSong>,
    /// Their pages on the sources.
    pub on: Vec<OnlineAt>,
    /// Why MusicBrainz couldn't be asked, if it couldn't: then only the
    /// sources' pages fill in.
    pub failed: Option<String>,
}

/// A release group of an artist's: an album, single or EP, as one.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct OnlineRelease {
    pub title: String,
    pub section: ReleaseSection,
    /// A bootleg, remix, demo or the like: shown only with "Show all".
    pub extra: bool,
    pub year: Option<u16>,
    /// How many songs its usual edition has, where MusicBrainz says.
    pub tracks: Option<u32>,
    /// The MusicBrainz release group, if it is one.
    pub musicbrainz: Option<String>,
    /// Its cover, an art key.
    pub art: Option<String>,
    /// The sources that have it.
    pub on: Vec<OnlineAt>,
}

/// Where an artist's page lists a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ReleaseSection {
    #[default]
    Albums,
    /// Singles and EPs.
    Singles,
    Compilations,
    Live,
    /// Someone else's releases they are on.
    AppearsOn,
}

/// A song, album or artist on a source: [`SourceInfo::id`] and
/// [`SourceInfo::name`], and its id there.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct OnlineAt {
    pub source: String,
    pub name: String,
    pub id: String,
}

/// The host's playback as heard there: `position_us` into the entry at
/// `at_us` on the host's clock ([`ServerMessage::Clock`]), moving on in real
/// time while `playing`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ListenNow {
    /// The host's queue entry ([`QueueItem::id`]): a new one starts over.
    #[ts(type = "number")]
    pub entry: u64,
    pub track: TrackRef,
    /// Its id for `motif/files/1` (ranges or Opus), a linked engine's
    /// song passed on from the host's copy (#360); `None` if the host
    /// can't send it.
    #[ts(type = "number | null")]
    pub file: Option<i64>,
    /// The host's library details of it (title, album, cover key…), shown
    /// by the guest for the song it plays along to.
    pub details: Option<LibraryTrack>,
    #[ts(type = "number")]
    pub position_us: u64,
    #[ts(type = "number")]
    pub at_us: u64,
    pub playing: bool,
}

/// Settings for integrations with outside services (lyrics, scrobbling…),
/// kept and obeyed by the host, always sent out whole and changed with
/// [`IntegrationChanges`]. Secrets (tokens) stay
/// on the host; at most who is signed in goes over the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct IntegrationSettings {
    /// Look up lyrics on LRCLIB.
    pub lrclib: bool,
    /// Scrobble to ListenBrainz.
    pub listenbrainz: ScrobbleAccount,
    /// Scrobble to Last.fm.
    pub lastfm: ScrobbleAccount,
    /// Scrobble to Libre.fm.
    pub librefm: ScrobbleAccount,
    /// Set by the host, ignored from clients: no OS keyring was found, so
    /// secrets are kept unencrypted in a file only this user can read.
    pub secrets_unencrypted: bool,
    /// Show what plays as Discord Rich Presence (desktop hosts).
    pub discord: bool,
    /// Search MusicBrainz and the streaming sources from search (#375).
    pub online_search: bool,
}

impl Default for IntegrationSettings {
    fn default() -> Self {
        Self {
            lrclib: true,
            listenbrainz: ScrobbleAccount::default(),
            lastfm: ScrobbleAccount::default(),
            librefm: ScrobbleAccount::default(),
            secrets_unencrypted: false,
            discord: false,
            online_search: true,
        }
    }
}

/// The [`IntegrationSettings`] a client changes: only the fields given are
/// replaced, so a client with an old copy doesn't undo what another client
/// (or the host) changed meanwhile. Of an account, only `enabled` and
/// `sign_in` are taken; the rest is the host's.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct IntegrationChanges {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub lrclib: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub listenbrainz: Option<ScrobbleAccount>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub lastfm: Option<ScrobbleAccount>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub librefm: Option<ScrobbleAccount>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub discord: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub online_search: Option<bool>,
}

/// The host's streaming sources (#373), always sent out whole.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SourcesState {
    pub sources: Vec<SourceInfo>,
    #[serde(default)]
    pub ranking: Ranking,
    /// No OS keyring was found, so sign-ins are kept unencrypted in a file
    /// only this user can read.
    pub secrets_unencrypted: bool,
    /// The yt-dlp add-on (#382) the YouTube and other sites' sources run.
    #[serde(default)]
    pub add_on: AddOnState,
    /// The media servers added (#381), whose songs are in the library.
    #[serde(default)]
    pub servers: Vec<MediaServer>,
}

/// The API a media server speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ServerKind {
    /// Navidrome, Funkwhale, Gonic, Airsonic and the like.
    Subsonic,
    Jellyfin,
}

/// A media server as Settings → Sources shows it. Its songs' rows are
/// `server:<id>:<song>` ([`LibraryTrack::devices`] names it `server:<id>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct MediaServer {
    /// Stable: the same address and user give the same id.
    pub id: String,
    pub kind: ServerKind,
    pub url: String,
    pub user: String,
    /// What the server calls itself.
    pub name: String,
    /// How many songs its last refresh found; `None` before one finished.
    pub songs: Option<u32>,
    /// Why its last refresh failed.
    pub error: Option<String>,
}

/// Adds a media server ([`SourceChange::add_server`]).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ServerSignIn {
    /// Its address; `https://` is tried first where it has no scheme.
    pub url: String,
    pub user: String,
    /// Checked with the server and never kept: what it gives back to sign
    /// in with (a token) goes to the OS keyring.
    pub password: String,
}

/// The yt-dlp add-on as Settings → Sources shows it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct AddOnState {
    /// The version of the yt-dlp that runs, if one does.
    pub version: Option<String>,
    /// Whether that is Motif's own copy, which updates itself, rather than
    /// one installed on the system.
    pub own_copy: bool,
    /// Whether Motif can fetch its own copy here ([`SourceChange::update_add_on`]).
    pub can_fetch: bool,
    /// Where to get the companion app this device needs first (Android
    /// without it), if it needs one.
    pub companion: Option<String>,
    /// Fetching or updating now.
    pub updating: bool,
    /// Why fetching or updating last failed.
    pub error: Option<String>,
}

/// A streaming source as Settings → Sources shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SourceInfo {
    /// Stable: the [`TrackRef::source`] of its songs.
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// The sign-in it offers, if any.
    pub sign_in: Option<SignInKind>,
    /// The signed-in account.
    pub user: Option<String>,
    /// Why signing in last failed.
    pub error: Option<String>,
    pub status: SourceStatus,
    /// What it lets the user turn on and off.
    #[serde(default)]
    pub switches: Vec<SourceSwitch>,
    /// Its songs can be saved as files ([`LibraryQuery::SaveAsFiles`]).
    #[serde(default)]
    pub saves: bool,
}

/// How a source signs in ([`SourceChange::sign_in`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum SignInKind {
    /// A password; it plays only once signed in.
    Password,
    /// Optional, for YouTube's bot check (#404): `browser:<name>` to use
    /// that browser's sign-in on the engine's computer, or a cookies.txt's text.
    #[serde(rename = "youtube")]
    YouTube {
        /// The browsers with a cookie store on the engine's computer.
        browsers: Vec<String>,
    },
}

/// A setting of one source, on or off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SourceSwitch {
    /// Stable, for [`SourceChange::switch`].
    pub id: String,
    pub label: String,
    pub on: bool,
}

/// Whether a source can play now, and what it needs if not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum SourceStatus {
    Working,
    NeedsSignIn,
    /// An add-on it runs isn't installed (`add_on` names it: yt-dlp).
    NeedsAddOn {
        add_on: String,
    },
    /// The site's player needs a JavaScript runtime (Deno or Node) and none
    /// was found.
    NeedsJsRuntime,
    /// The site refuses automated clients until the user passes its check
    /// (a Cloudflare challenge) in a web view.
    Blocked,
    /// YouTube's bot check stopped the last song: it wants this device to
    /// sign in ([`SignInKind::YouTube`]). Songs still try to play.
    BotCheck,
    /// It stopped working with this site: `reason` says how.
    Broken {
        reason: String,
    },
}

/// Where a song can play from, as the resolver ranks them (#372).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SourceKind {
    /// A file on this device: its own, or a downloaded copy.
    Here,
    /// A linked engine reached on the same network.
    LinkedLan,
    /// A media server (Subsonic, Jellyfin).
    MediaServer,
    /// A linked engine reached over the internet.
    LinkedInternet,
    /// Web sources with lossless files (KHinsider FLAC, Bandcamp purchases, archive.org).
    LosslessWeb,
    #[serde(rename = "soundcloud")]
    SoundCloud,
    #[serde(rename = "youtube")]
    YouTube,
    /// Every other streaming source.
    OtherWeb,
}

impl SourceKind {
    /// The order songs play from until the user changes it.
    pub const DEFAULT_ORDER: [SourceKind; 8] = [
        SourceKind::Here,
        SourceKind::LinkedLan,
        SourceKind::MediaServer,
        SourceKind::LinkedInternet,
        SourceKind::LosslessWeb,
        SourceKind::SoundCloud,
        SourceKind::YouTube,
        SourceKind::OtherWeb,
    ];
}

/// What streaming does on a metered network ([`NetState::metered`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum MobileData {
    /// Streams as on any network.
    #[default]
    Stream,
    /// The lowest-quality stream a song has, ahead of the order.
    LowestQuality,
    /// Only files on this device play.
    NoStreaming,
}

/// How the resolver picks where a song plays from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Ranking {
    /// Every [`SourceKind`] once, best first.
    pub order: Vec<SourceKind>,
    pub mobile_data: MobileData,
}

impl Default for Ranking {
    fn default() -> Self {
        Self {
            order: SourceKind::DEFAULT_ORDER.to_vec(),
            mobile_data: MobileData::default(),
        }
    }
}

impl Ranking {
    /// Every kind once: repeats dropped, missing ones (kinds added since
    /// it was saved) added at the end.
    pub fn normalized(mut self) -> Self {
        let mut seen = Vec::new();
        self.order.retain(|kind| {
            let new = !seen.contains(kind);
            seen.push(*kind);
            new
        });
        for kind in SourceKind::DEFAULT_ORDER {
            if !self.order.contains(&kind) {
                self.order.push(kind);
            }
        }
        self
    }
}

/// How good a source's stream of a song is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum StreamQuality {
    Lossy { kbps: u32 },
    Lossless,
}

impl StreamQuality {
    /// Orders qualities by how much data they take: lossy by bitrate, then lossless.
    pub fn rank(self) -> u32 {
        match self {
            StreamQuality::Lossy { kbps } => kbps,
            StreamQuality::Lossless => u32::MAX,
        }
    }
}

/// A song on a streaming source: which, and its id there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SourceRef {
    /// [`SourceInfo::id`].
    pub source: String,
    pub id: String,
}

/// A song a source streams, as added to the library
/// ([`LibraryQuery::AddStreamed`]) or found on an album online
/// ([`LibraryQuery::AlbumOnline`]): `track` names the source and its id there.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct StreamedSong {
    pub track: TrackRef,
    pub album_artist: Option<String>,
    pub track_no: Option<u32>,
}

/// A source a library song was found on ([`LibraryQuery::SongSources`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SongSource {
    /// [`SourceInfo::id`].
    pub source: String,
    pub id: String,
    pub quality: Option<StreamQuality>,
    /// How sure the match is, 0 to 1.
    pub score: f32,
    /// When it was found or last checked (Unix seconds).
    #[ts(type = "number")]
    pub checked: u64,
    /// Plays ahead of the order ("Pin this source").
    pub pinned: bool,
    /// Thrown out ("Wrong match"): it never plays, till marked not wrong.
    pub wrong: bool,
}

/// What [`ClientMessage::SetSource`] changes on one source; fields left out
/// stay as they are, so repeating it is harmless.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct SourceChange {
    /// [`SourceInfo::id`].
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub enabled: Option<bool>,
    /// A credential to sign in with, or empty to sign out. Kept in the OS
    /// keyring, never in a settings file, never sent out.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sign_in: Option<String>,
    /// Turns one of its [`SourceInfo::switches`] on or off.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub switch: Option<SwitchChange>,
    /// Fetches Motif's own copy of the yt-dlp add-on, or updates it, now
    /// (any source names it). Asked again while it runs, nothing more happens.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub update_add_on: Option<bool>,
    /// Adds a media server, or signs it in again (the same address and
    /// user); refused if it can't be signed in to.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub add_server: Option<ServerSignIn>,
    /// Removes media server [`MediaServer::id`] and its songs.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub remove_server: Option<String>,
}

/// Sets [`SourceSwitch::on`] of switch `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SwitchChange {
    pub id: String,
    pub on: bool,
}

/// A scrobbling service in [`IntegrationSettings`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct ScrobbleAccount {
    pub enabled: bool,
    /// Set by the host: the signed-in account.
    pub user: Option<String>,
    /// Set by the host: why signing in or the last submission failed.
    pub error: Option<String>,
    /// Set by the host while signing in through the browser (Last.fm, Libre.fm): the
    /// page where the user allows Motif.
    pub auth_url: Option<String>,
    /// From clients only, never sent out or saved: a credential to sign in
    /// with (the ListenBrainz user token; anything for Last.fm and Libre.fm, which sign
    /// in through the browser), or empty to sign out or stop signing in.
    #[serde(skip_serializing, default)]
    pub sign_in: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum PlaybackStatus {
    #[default]
    Stopped,
    Playing,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

/// What kind of list the context is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ContextKind {
    Album,
    /// Any other list: the library, search results, later playlists.
    #[default]
    List,
}

/// The list playback came from. Its entries come in [`Event::Context`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PlayContext {
    pub kind: ContextKind,
    pub label: Option<String>,
    /// Number of entries.
    pub len: u32,
    /// Index of the current track, if it comes from the context.
    pub index: Option<u32>,
    /// Index of the entry that plays once the queue is empty, if any
    /// (following repeat).
    pub next: Option<u32>,
}

/// Snapshot of the transport. The queue and context entries come separately
/// in [`Event::Queue`] and [`Event::Context`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PlayerState {
    pub status: PlaybackStatus,
    /// Playing, but the song (or where it was sought to) isn't heard yet,
    /// e.g. while a stream opens: `position_ms` holds still meanwhile.
    #[serde(default)]
    pub loading: bool,
    pub volume: f32,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    /// Position at the moment this snapshot was taken.
    #[ts(type = "number")]
    pub position_ms: u64,
    /// Engine wall clock (Unix ms) when `position_ms` was sampled, so clients
    /// can extrapolate the position without polling.
    #[ts(type = "number")]
    pub sampled_at_ms: u64,
    /// The playing, paused or last played entry.
    pub current: Option<QueueItem>,
    /// `None` until something is played from a list.
    pub context: Option<PlayContext>,
    /// Enabled decoder plugins in the order they are tried.
    pub decoders: Vec<String>,
    /// Every decoder plugin this engine has.
    pub available_decoders: Vec<String>,
    /// The chosen output device, or `None` for the system default.
    pub output: Option<String>,
    /// Output devices found at the last [`Command::ListOutputs`].
    pub outputs: Vec<OutputDevice>,
    pub replay_gain: ReplayGainSettings,
    /// The ReplayGain adjustment applied to the current track, in dB
    /// (`None` when off or nothing is loaded).
    pub gain_db: Option<f32>,
    /// How the current track comes from a linked engine, while it streams
    /// from one (`None` for this device's files).
    pub streamed: Option<Streamed>,
    /// What the engine decodes for the current track while it streams from a
    /// source, which has no library tags to tell it (#402).
    pub decoding: Option<Decoding>,
    /// A device that couldn't be reached, while it matters: playback stopped
    /// on its song, or songs were skipped past it.
    pub unreachable: Option<Unreachable>,
    /// Skip songs whose device can't be reached rather than stop on them.
    pub skip_unreachable: bool,
}

/// Songs a device held that couldn't be played because it couldn't be reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Unreachable {
    /// The device's name.
    pub from: String,
    /// Songs skipped past ([`PlayerState::skip_unreachable`]).
    pub skipped: u32,
    /// Playback stopped on the current entry, its song; [`Command::Retry`]
    /// plays it again.
    pub stopped: bool,
}

impl Default for PlayerState {
    fn default() -> Self {
        Self {
            status: PlaybackStatus::Stopped,
            loading: false,
            volume: 1.0,
            repeat: RepeatMode::Off,
            shuffle: false,
            position_ms: 0,
            sampled_at_ms: 0,
            current: None,
            context: None,
            decoders: Vec::new(),
            available_decoders: Vec::new(),
            output: None,
            outputs: Vec::new(),
            replay_gain: ReplayGainSettings::default(),
            gain_db: None,
            streamed: None,
            decoding: None,
            unreachable: None,
            skip_unreachable: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct QueueItem {
    /// Stable for the lifetime of the entry, unlike its index.
    #[ts(type = "number")]
    pub id: u64,
    pub track: TrackRef,
    /// Why nothing on the playing device could play this entry, if it was
    /// tried and failed. Such entries are skipped, not removed.
    pub error: Option<String>,
}

/// A track independent of where it is stored, so any device can play it with
/// whatever it has: its own copy first, then the original source, then a
/// match elsewhere (see the resolver in the engine).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct TrackRef {
    /// Where `id` comes from: `local` (a file path on the device that queued
    /// it), later source plugins such as `youtube`.
    pub source: String,
    pub id: String,
    /// Identifies the recording across devices and sources.
    #[serde(default)]
    pub keys: TrackKeys,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    #[ts(type = "number | null")]
    pub duration_ms: Option<u64>,
    /// Its picture's art key (for `/art/<key>`) where it isn't in a library
    /// to look up, such as a song played from search online.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub art: Option<String>,
}

/// Identity keys for matching a [`TrackRef`] to a copy on another device.
/// Tags (artist, title, album, duration) are the fallback when these are absent.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct TrackKeys {
    pub musicbrainz_recording: Option<String>,
    pub isrc: Option<String>,
    /// Hash of the decoded audio only, so tag edits don't change it.
    pub audio_hash: Option<String>,
}

/// What a library list can be ordered by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SortKey {
    AlbumArtist,
    Artist,
    Album,
    Year,
    /// When the track first entered the library.
    Added,
    Title,
    Genre,
    Disc,
    Track,
    Duration,
    Format,
    Path,
    /// Favourites first when descending.
    Favourite,
    /// Half stars; unrated tracks count as none.
    Rating,
}

/// Which tracks a list holds besides its search: both limits apply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct TrackFilter {
    /// Only favourites.
    #[serde(default)]
    pub favourite: bool,
    /// Only tracks rated at least this many half stars (1 to 10).
    #[serde(default)]
    #[ts(optional)]
    pub min_rating: Option<u8>,
    /// Only tracks whose audio is on this engine, not linked engines'.
    #[serde(default)]
    pub this_device: bool,
}

/// One tier of a list's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SortRule {
    pub key: SortKey,
    pub descending: bool,
}

/// Questions and requests for the library. Lists are paged so a large
/// library never crosses the wire at once. Each takes an optional search and
/// `sort`, tiered rules applied in turn (empty for the default: album artist,
/// album, disc, track); queries that should agree must send the same rules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export)]
pub enum LibraryQuery {
    Status,
    Tracks {
        search: Option<String>,
        #[serde(default)]
        sort: Vec<SortRule>,
        #[serde(default)]
        filter: TrackFilter,
        offset: u32,
        limit: u32,
    },
    /// Runs of consecutive tracks from one album, for album headers.
    Groups {
        search: Option<String>,
        #[serde(default)]
        sort: Vec<SortRule>,
        #[serde(default)]
        filter: TrackFilter,
    },
    Albums {
        search: Option<String>,
        /// Only this album artist's albums (a track without one counts under its artist).
        #[serde(default)]
        #[ts(optional)]
        artist: Option<String>,
        #[serde(default)]
        sort: Vec<SortRule>,
        /// Albums with a track it lets through, counted by those.
        #[serde(default)]
        filter: TrackFilter,
        offset: u32,
        limit: u32,
    },
    /// Artists whose name matches `search` (as [`LibraryQuery::Tracks`]
    /// does), by name. `album_artists` lists album artists instead (a track
    /// without one counts under its artist).
    Artists {
        search: Option<String>,
        #[serde(default)]
        album_artists: bool,
        #[serde(default)]
        filter: TrackFilter,
        offset: u32,
        limit: u32,
    },
    /// Folders holding tracks whose own name (not the folders above it)
    /// matches `search`, by path.
    Folders {
        search: Option<String>,
        offset: u32,
        limit: u32,
    },
    /// Tracks that counted as played (the scrobble rule), newest first; a
    /// track played twice is listed twice.
    RecentlyPlayed {
        offset: u32,
        limit: u32,
    },
    /// Albums with a track that counted as played, the latest play first.
    /// (Recently added albums: [`LibraryQuery::Albums`] sorted by `added`, descending.)
    RecentlyPlayedAlbums {
        offset: u32,
        limit: u32,
    },
    /// Index of an album's first track in [`LibraryQuery::Tracks`].
    AlbumPosition {
        search: Option<String>,
        #[serde(default)]
        sort: Vec<SortRule>,
        album: String,
        #[serde(default)]
        filter: TrackFilter,
    },
    /// Library details (artwork, format…) for tracks by path, e.g. the queue
    /// or the playing track. Paths not in the library are left out.
    Lookup {
        paths: Vec<String>,
    },
    /// Makes the matching tracks the context and plays from `start`.
    Play {
        search: Option<String>,
        #[serde(default)]
        sort: Vec<SortRule>,
        #[serde(default)]
        filter: TrackFilter,
        start: u32,
    },
    PlayAlbum {
        album: String,
        #[serde(default)]
        sort: Vec<SortRule>,
        /// Index of the track to start at; the first if left out.
        #[serde(default)]
        #[ts(optional)]
        start: Option<u32>,
        /// The album's tracks it lets through, as its card counts them.
        #[serde(default)]
        filter: TrackFilter,
    },
    /// Makes the tracks in a folder and the folders below it the context,
    /// by path, and plays from `start`.
    PlayFolder {
        path: String,
        start: u32,
    },
    /// The tracks of these albums, album after album in the order given,
    /// e.g. to queue them.
    AlbumTracks {
        albums: Vec<String>,
        #[serde(default)]
        sort: Vec<SortRule>,
        #[serde(default)]
        filter: TrackFilter,
    },
    AddRoot {
        path: String,
    },
    RemoveRoot {
        path: String,
    },
    Rescan,
    /// Marks or unmarks the library tracks at `paths` as favourites. Safe to repeat.
    SetFavourite {
        paths: Vec<String>,
        favourite: bool,
    },
    /// Rates the library tracks at `paths` in half stars (1 to 10), or clears
    /// their rating with `None`. Safe to repeat.
    SetRating {
        paths: Vec<String>,
        rating: Option<u8>,
    },
    /// Whether changes made outside Motif (files added, edited or removed by
    /// other programs) are picked up as they happen. Rescan picks them up
    /// either way.
    SetWatching {
        enabled: bool,
    },
    /// The seek bar waveform of the library track at `path`. Decoded on first
    /// request (up to a few seconds for a long file), then cached.
    Waveform {
        path: String,
    },
    /// The lyrics of the library track at `path`: embedded in the file, else
    /// a sidecar `.lrc` or `.txt`, else LRCLIB when that setting is on
    /// (fetched once, then cached). Synced beats plain within each source.
    Lyrics {
        path: String,
    },
    /// The lyrics of a song a source streams that isn't in the library: LRCLIB's
    /// when that setting is on (fetched once, then cached).
    StreamedLyrics {
        track: TrackRef,
    },
    /// The streaming sources `track` was found on, best match first.
    SongSources {
        track: TrackRef,
    },
    /// Makes `source` (one of [`LibraryQuery::SongSources`]) play `track`
    /// whatever the order, or with `None` lets the order pick again.
    /// Synced to linked engines. Safe to repeat.
    PinSource {
        track: TrackRef,
        source: Option<SourceRef>,
    },
    /// Says `source` isn't `track` ("Wrong match"): it never plays it again,
    /// here or on linked engines, and the next candidate does; with `wrong`
    /// false, takes that back. Safe to repeat.
    WrongMatch {
        track: TrackRef,
        source: SourceRef,
        wrong: bool,
    },
    /// Adds songs a source streams to the library (#376): each becomes a
    /// library song without a file (path `stream:<source>:<id>`), synced
    /// to linked engines. Songs the library has already are left out, so
    /// it is safe to repeat. Answered by [`QueryResult::Added`].
    AddStreamed {
        songs: Vec<StreamedSong>,
    },
    /// Makes a playlist of source `source`'s playlist `id` (#389), its songs
    /// added to the library as [`LibraryQuery::AddStreamed`] does. Imported
    /// again, it only adds the songs that are new there, at the end: its
    /// name, order and what was removed stay as the user left them. One
    /// deleted since is made anew. Answered by [`QueryResult::PlaylistImported`].
    ImportPlaylist {
        source: String,
        id: String,
        name: String,
        songs: Vec<ImportedSong>,
    },
    /// Takes the streamed songs at `paths` out of the library, here and on
    /// linked engines. Other paths are left alone. Safe to repeat.
    RemoveStreamed {
        paths: Vec<String>,
    },
    /// Saves songs a source streams as files in a library folder, in the
    /// background ([`LibraryStatus::saves`]): each is the library's like any
    /// other file, in the place of its streamed song. Songs `local` with a path
    /// `stream:<source>:<id>` are saved as the library has them; other library
    /// songs, and those a file here holds, are left out. Safe to repeat: one
    /// being saved goes on, one that failed is tried again. Answered by
    /// [`QueryResult::Saving`].
    SaveAsFiles {
        songs: Vec<StreamedSong>,
    },
    /// Stops saving the songs at `paths` ([`Saving::path`]), and forgets those
    /// that failed. Safe to repeat.
    CancelSaves {
        paths: Vec<String>,
    },
    /// The songs being saved and those that failed. Answered by
    /// [`QueryResult::Saves`].
    Saves,
    /// The songs of album `title` by `artist` as a source streams them, in
    /// album order; empty if no source has it, an error if none was found and
    /// a source couldn't be asked. `on` is where it is known to be
    /// ([`OnlineRelease::on`]): opened there first, then searched for by
    /// name. Refused while [`IntegrationSettings::online_search`] is off.
    AlbumOnline {
        artist: String,
        title: String,
        #[serde(default)]
        #[ts(as = "Option<Vec<SourceRef>>", optional)]
        on: Vec<SourceRef>,
    },
    /// Album `title` by `artist`'s page online (#378): MusicBrainz release
    /// group `musicbrainz` if given, else the one of that title and artist;
    /// its release `edition` if given ([`AlbumPage::edition`] otherwise);
    /// `on` as in [`LibraryQuery::AlbumOnline`]. Refused while [`IntegrationSettings::online_search`] is off.
    AlbumPage {
        artist: String,
        title: String,
        #[serde(default)]
        #[ts(optional)]
        musicbrainz: Option<String>,
        #[serde(default)]
        #[ts(optional)]
        edition: Option<String>,
        #[serde(default)]
        #[ts(as = "Option<Vec<SourceRef>>", optional)]
        on: Vec<SourceRef>,
    },
    /// Internet radio stations whose name has `search` (the popular ones if
    /// empty), and the favourite stations (streamed library songs of source
    /// `radio`, [`LibraryQuery::AddStreamed`]) whose name has it. Refused
    /// while the radio source is off.
    Stations {
        search: String,
    },
    /// Artist `name`'s page online (#377): the MusicBrainz artist
    /// `musicbrainz` if given, else the one picked for that name
    /// ([`LibraryQuery::SetArtistId`]), else the one their songs' tags name,
    /// else the one of that name; [`QueryResult::ArtistChoices`] if several
    /// go by it. Refused while [`IntegrationSettings::online_search`] is off.
    ArtistOnline {
        name: String,
        #[serde(default)]
        #[ts(optional)]
        musicbrainz: Option<String>,
    },
    /// Picks the MusicBrainz artist `name` is, or forgets the pick with
    /// `None`; kept and synced to linked engines. Safe to repeat.
    SetArtistId {
        name: String,
        musicbrainz: Option<String>,
    },
    /// Writes the lyrics [`LibraryQuery::Lyrics`] finds as `<track>.lrc`
    /// next to the file, every time moved by `offset_ms` (positive shows
    /// lines later). Never touches the audio file.
    SaveLyrics {
        path: String,
        #[serde(default)]
        offset_ms: i32,
    },
    /// Saved playlists, by name.
    Playlists,
    /// A playlist's tracks in order. Entries whose files the library no
    /// longer has are left out (and come back with them).
    PlaylistTracks {
        id: String,
    },
    /// Makes the playlist the context and plays from `start`.
    PlayPlaylist {
        id: String,
        start: u32,
    },
    /// Makes a playlist with these tracks. `id` is the client's (e.g. a UUID),
    /// so a repeat does nothing.
    CreatePlaylist {
        id: String,
        name: String,
        #[serde(default)]
        paths: Vec<String>,
    },
    RenamePlaylist {
        id: String,
        name: String,
    },
    DeletePlaylist {
        id: String,
    },
    /// Appends tracks. `op` is the client's id for this addition, so a
    /// repeat adds nothing; the entries' ids are `<op>/<index>`.
    AddToPlaylist {
        id: String,
        op: String,
        paths: Vec<String>,
    },
    RemoveFromPlaylist {
        id: String,
        items: Vec<String>,
    },
    /// Moves an entry before another (`None`: to the end).
    MovePlaylistItem {
        id: String,
        item: String,
        before: Option<String>,
    },
    /// What this device's Downloaded group holds.
    Downloaded,
    /// What the listener hears this moment, to the millisecond (#333).
    Heard,
    /// Adds to or removes from the Downloaded group: linked engines' tracks
    /// it takes in are downloaded here, and copies no member needs any more
    /// deleted. Safe to repeat.
    /// Adding one already in sets its download quality: `None` follows the
    /// download quality setting. Where members overlap, a song comes at the
    /// highest any of them asks for; one already here at another quality is
    /// downloaded again, the old copy playing until the new one replaces it.
    SetDownloaded {
        member: Downloadable,
        downloaded: bool,
        #[serde(default)]
        quality: Option<Quality>,
    },
    /// Where downloads are saved (a library folder; Music/Motif by default).
    SetDownloadFolder {
        path: String,
    },
    /// Also fills the Downloaded group with the most played tracks up to
    /// `mb` megabytes, dropping the least played as counts change; members
    /// added by hand never count against it. `None` turns it off (the
    /// default). Safe to repeat.
    SetDownloadAuto {
        mb: Option<u32>,
    },
}

/// Something in this device's Downloaded group (#245). The group is this
/// device's own: it isn't synced.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum Downloadable {
    /// Following its edits.
    Playlist { id: String },
    /// By album key, as [`LibraryQuery::PlayAlbum`] names it.
    Album { album: String },
    /// Every album of an album artist (or artist, for tracks without one),
    /// later ones too.
    Artist { name: String },
    /// One library track, by path.
    Track { path: String },
}

/// A member of the Downloaded group and the quality it downloads at
/// (`None`: the download quality setting).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct DownloadMember {
    pub member: Downloadable,
    pub quality: Option<Quality>,
}

/// How downloading the Downloaded group is going.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct DownloadStatus {
    /// Where downloads are saved.
    pub folder: String,
    /// Tracks still to download.
    pub waiting: u32,
    /// The auto-fill's cap in megabytes ([`LibraryQuery::SetDownloadAuto`]);
    /// `None`: off.
    #[serde(default)]
    pub auto_mb: Option<u32>,
    /// The ones downloading now (a few at once).
    #[serde(default)]
    pub fetching: Vec<Fetching>,
    /// Why the last one failed (the disk is full, its engine is unreachable).
    pub error: Option<String>,
    /// Bytes per second of songs coming in from linked engines and going
    /// out to them, over the last second; 0 while nothing moves.
    #[serde(default)]
    #[ts(type = "number")]
    pub received: u64,
    #[serde(default)]
    #[ts(type = "number")]
    pub sent: u64,
}

/// How saving songs as files is going ([`LibraryQuery::SaveAsFiles`]).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SaveStatus {
    /// Songs still to save.
    pub waiting: u32,
    /// Songs that couldn't be saved, till tried again or cancelled.
    pub failed: u32,
    /// The one being fetched now.
    pub fetching: Vec<Fetching>,
    /// Why it is waiting to try again (no connection).
    pub error: Option<String>,
    /// Bumped whenever what [`LibraryQuery::Saves`] lists changes.
    #[ts(type = "number")]
    pub revision: u64,
}

/// A song being saved as a file, or that couldn't be.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Saving {
    /// `stream:<source>:<id>`, whether or not the library has it as a streamed song.
    pub path: String,
    pub song: StreamedSong,
    /// Why it couldn't be saved.
    pub error: Option<String>,
}

/// A track downloading or being saved now and how far it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Fetching {
    /// Its path: `remote:<engine>:<id>`, or [`Saving::path`].
    pub source: String,
    /// How much of it is here, in percent.
    pub percent: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export)]
pub enum QueryResult {
    Status {
        status: LibraryStatus,
    },
    /// [`LibraryQuery::SaveAsFiles`]: how many of the songs are to be saved,
    /// and the folder they go in.
    Saving {
        songs: u32,
        folder: String,
    },
    Saves {
        saves: Vec<Saving>,
    },
    Downloaded {
        members: Vec<DownloadMember>,
        /// The linked engines' rows of songs taken out of a member that
        /// takes them in (Remove download on the song), so they stay out.
        #[serde(default)]
        excluded: Vec<String>,
    },
    Tracks {
        total: u32,
        offset: u32,
        tracks: Vec<LibraryTrack>,
    },
    Played {
        total: u32,
        offset: u32,
        plays: Vec<PlayedTrack>,
    },
    Groups {
        groups: Vec<TrackGroup>,
    },
    Albums {
        total: u32,
        offset: u32,
        albums: Vec<LibraryAlbum>,
    },
    Artists {
        total: u32,
        offset: u32,
        artists: Vec<LibraryArtist>,
    },
    Folders {
        total: u32,
        offset: u32,
        folders: Vec<LibraryFolder>,
    },
    Position {
        index: Option<u32>,
    },
    /// Loudness (0–255, the loudest point 255) at evenly spaced points
    /// along the track.
    Waveform {
        levels: Vec<u8>,
    },
    /// `None` when no source has lyrics for the track.
    Lyrics {
        lyrics: Option<Lyrics>,
    },
    Playlists {
        playlists: Vec<Playlist>,
    },
    PlaylistTracks {
        entries: Vec<PlaylistEntry>,
    },
    Heard {
        heard: Option<Heard>,
    },
    SongSources {
        sources: Vec<SongSource>,
    },
    AlbumOnline {
        songs: Vec<StreamedSong>,
    },
    AlbumPage {
        page: AlbumPage,
    },
    Stations {
        favourites: Vec<Station>,
        found: Vec<Station>,
    },
    ArtistOnline {
        page: ArtistOnline,
    },
    /// The MusicBrainz artists going by the name asked for, none picked
    /// yet: ask which, then [`LibraryQuery::SetArtistId`].
    ArtistChoices {
        choices: Vec<OnlineArtist>,
    },
    /// Where the library has each of the songs of
    /// [`LibraryQuery::AddStreamed`], in their order: added now, or there
    /// before. Older engines answer `Done`.
    Added {
        paths: Vec<String>,
    },
    /// [`LibraryQuery::ImportPlaylist`]'s playlist, by its id here.
    PlaylistImported {
        id: String,
        name: String,
        /// It wasn't there before.
        made: bool,
        /// How many songs it gained.
        added: u32,
    },
    Done,
}

/// An internet radio station: its id on the radio source, which plays it
/// as a [`TrackRef`] of source `radio`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Station {
    pub id: String,
    pub name: String,
    pub country: String,
    /// Comma-separated, as the directory lists them; empty for a favourite.
    pub tags: String,
    /// "MP3", "AAC"; empty for a favourite.
    pub codec: String,
    pub kbps: u32,
    /// The station's own picture, an art key (for `/art/<key>`).
    pub art: Option<String>,
}

/// What the listener hears: `position_us` into `track` at `wall_us` (the
/// engine's wall clock), and the output latency the device reports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Heard {
    pub track: TrackRef,
    #[ts(type = "number")]
    pub position_us: u64,
    #[ts(type = "number")]
    pub wall_us: u64,
    pub playing: bool,
    #[ts(type = "number")]
    pub latency_us: u64,
}

/// A saved playlist, summed up like a [`LibraryAlbum`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub tracks: u32,
    #[ts(type = "number")]
    pub duration_ms: u64,
    /// The first track's artwork.
    pub art: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PlaylistEntry {
    /// Names this entry for removing and moving; a track may be in a playlist twice.
    pub item: String,
    pub track: LibraryTrack,
}

/// A track's lyrics. Synced lyrics have a time on every line, in order;
/// plain lyrics have none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Lyrics {
    pub source: LyricsSource,
    pub lines: Vec<LyricsLine>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct LyricsLine {
    /// When the line starts, from the start of the track.
    #[ts(type = "number | null")]
    pub time_ms: Option<u64>,
    pub text: String,
}

/// Where lyrics came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum LyricsSource {
    /// Tags in the audio file.
    Embedded,
    /// A `.lrc` or `.txt` file next to it.
    Sidecar,
    Lrclib,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct LibraryStatus {
    /// Folders being scanned.
    pub roots: Vec<String>,
    pub tracks: u32,
    /// Tracks whose files have disappeared. They stay in the library.
    pub missing: u32,
    /// See [`LibraryQuery::SetWatching`].
    pub watching: bool,
    pub scanning: bool,
    /// Files looked at so far in the current scan.
    pub scanned: u32,
    /// Tracks still waiting for their audio hash.
    pub hashing: u32,
    /// Bumped whenever the contents change, so clients refetch what they show.
    #[ts(type = "number")]
    pub revision: u64,
    /// Bumped whenever a playlist changes.
    #[ts(type = "number")]
    pub playlists: u64,
    /// Bumped whenever a track counts as played (Recently Played changes).
    #[ts(type = "number")]
    pub plays: u64,
    /// Bumped whenever a favourite mark or rating changes.
    #[ts(type = "number")]
    pub ratings: u64,
    /// Bumped whenever a song's sources change: a match found, thrown out
    /// or pinned ([`LibraryQuery::SongSources`]).
    #[serde(default)]
    #[ts(type = "number")]
    pub sources: u64,
    /// Bumped whenever a file's loudness is measured: linked engines are sent
    /// it with the catalog. Not for clients.
    #[serde(skip)]
    pub loudness: u64,
    pub error: Option<String>,
    #[serde(default)]
    pub downloads: DownloadStatus,
    #[serde(default)]
    pub saves: SaveStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct LibraryTrack {
    #[ts(type = "number")]
    pub id: i64,
    pub track: TrackRef,
    pub album_artist: Option<String>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    /// This release's year; see `original_year`.
    pub year: Option<u32>,
    /// When the music first came out, if the file says. Lists show this, falling back to `year`.
    pub original_year: Option<u32>,
    pub genre: Option<String>,
    /// Codec or container, e.g. `FLAC`, `MP3`.
    pub codec: Option<String>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
    pub channels: Option<u32>,
    /// kbps.
    pub bitrate: Option<u32>,
    /// Artwork id, served at `/art/<id>`.
    pub art: Option<String>,
    /// The file is no longer where the library last saw it.
    pub missing: bool,
    /// Why the file can't be played, if it is damaged.
    pub problem: Option<String>,
    pub favourite: bool,
    /// Half stars, 1 to 10; none if unrated.
    pub rating: Option<u8>,
    /// The linked engines holding this audio, by key, this engine's own for
    /// a file here; empty until the engine knows its key. Clients show
    /// whether each is reachable from `NetState`.
    pub devices: Vec<String>,
}

/// A library track and when it was played.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PlayedTrack {
    pub track: LibraryTrack,
    /// When the listen started, Unix seconds.
    #[ts(type = "number")]
    pub played_at: u64,
}

/// One of a track's images, as listed by the server's `GET /images`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct TrackImage {
    /// Artwork key, for `/art/<key>`.
    pub key: String,
    /// What it shows, when its picture type or file name says; never guessed.
    pub kind: Option<ImageKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ImageKind {
    Front,
    Back,
    Booklet,
    Disc,
    Artist,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct LibraryAlbum {
    /// Album artist and title, as used by [`LibraryQuery::PlayAlbum`].
    pub key: String,
    pub title: String,
    pub artist: String,
    pub year: Option<u32>,
    pub tracks: u32,
    #[ts(type = "number")]
    pub duration_ms: u64,
    pub art: Option<String>,
    /// The linked engines holding its songs that aren't here, by key.
    pub devices: Vec<String>,
    /// Some of its songs are here.
    pub here: bool,
    /// Some of its songs are streamed from a source, not files (#376).
    #[serde(default)]
    pub streamed: bool,
    /// The sources those stream from ([`SourceInfo::id`]).
    #[serde(default)]
    pub sources: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct LibraryArtist {
    pub name: String,
    pub albums: u32,
    pub tracks: u32,
    /// Artwork of one of their albums.
    pub art: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct LibraryFolder {
    /// As used by [`LibraryQuery::PlayFolder`].
    pub path: String,
    /// Tracks directly in the folder.
    pub tracks: u32,
    #[ts(type = "number")]
    pub duration_ms: u64,
    pub art: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct TrackGroup {
    /// Index of the first track in [`LibraryQuery::Tracks`].
    pub start: u32,
    pub count: u32,
    pub key: String,
    pub title: String,
    pub artist: String,
    #[ts(type = "number")]
    pub duration_ms: u64,
}

/// What a client may do. Every client may read the player state and the
/// library; each scope allows changing something.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Scope {
    /// Transport, volume, repeat, and choosing what plays.
    Playback,
    /// Adding, moving and removing queue entries.
    Queue,
    /// Library folders, rescans, watching, saving lyrics, editing playlists.
    Library,
    /// Engine and integration settings (decoders, output, ReplayGain…).
    Settings,
    /// Pairing new devices and managing paired ones.
    Pairing,
    /// Getting this engine's library and synced data: a linked engine
    /// ([`PairedDevice::public_key`]).
    Sync,
}

/// The sets of [`Scope`]s offered when approving a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Preset {
    Full,
    ControlPlayback,
    ViewOnly,
}

impl Preset {
    pub fn scopes(self) -> Vec<Scope> {
        match self {
            Preset::Full => vec![
                Scope::Playback,
                Scope::Queue,
                Scope::Library,
                Scope::Settings,
                Scope::Pairing,
                Scope::Sync,
            ],
            Preset::ControlPlayback => vec![Scope::Playback, Scope::Queue],
            Preset::ViewOnly => vec![],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export)]
pub enum PairingCommand {
    /// Makes a one-time code for a new device, shown in
    /// [`PairingState::code`]. Replaces any earlier code.
    Start,
    /// Withdraws the current code.
    Cancel,
    /// Lets a waiting device ([`PendingDevice::id`]) in with these scopes.
    Approve {
        request: u32,
        preset: Preset,
    },
    Deny {
        request: u32,
    },
    /// Lets devices in without approval, with this preset; `None` (the
    /// default) asks every time.
    SetAutoApprove {
        preset: Option<Preset>,
    },
    Rename {
        device: String,
        name: String,
    },
    SetPreset {
        device: String,
        preset: Preset,
    },
    /// Forgets the device and closes its connections.
    Revoke {
        device: String,
    },
    /// Closes one connection ([`Connection::id`]); the device stays paired.
    Disconnect {
        connection: u32,
    },
    /// The LAN switch ([`LanState::allowed`]). Off closes the LAN to every
    /// device without revoking any; starting a pairing turns it on.
    SetLan {
        allowed: bool,
    },
    /// Turns the MPD server ([`MpdState`]) on or off.
    SetMpd {
        enabled: bool,
    },
    /// The password MPD clients send to get control; empty removes it,
    /// leaving them read-only.
    SetMpdPassword {
        password: String,
    },
    /// The internet switch ([`NetState::internet`]).
    SetInternet {
        allowed: bool,
    },
    /// Your own relay ([`NetState::own_relay`]); `None` or empty uses the
    /// public ones.
    SetRelay {
        url: Option<String>,
    },
    /// One of [`NetState::quality`].
    SetQuality {
        of: QualityFor,
        quality: Quality,
    },
    /// [`NetState::downloads_on_metered`].
    SetDownloadsOnMetered {
        allowed: bool,
    },
    /// [`NetState::full_size_covers`].
    SetFullSizeCovers {
        allowed: bool,
    },
    /// What this engine is called ([`PairingState::name`]).
    SetName {
        name: String,
    },
    /// The sending device's own engine key (ed25519, hex; the desktop app's
    /// or the phone's), linking the two engines: pairings from before links
    /// send it on connecting. Needs [`Scope::Sync`]; safe to repeat.
    SetEngineKey {
        key: String,
        /// The token this engine keeps to control the sender's engine:
        /// pairing is mutual. Engines from before send none.
        #[serde(default)]
        #[ts(optional)]
        token: Option<String>,
    },
    /// Opens a jam session ([`PairingState::jam`]) with a new ticket; safe
    /// to repeat (keeps the one open). The LAN is open while it lasts,
    /// whatever [`LanState::allowed`] says.
    StartJam,
    /// Ends it: every guest is dropped and the ticket stops working.
    EndJam,
    /// Drops a guest ([`JamGuest::id`]) now; it may join again.
    KickGuest {
        guest: u32,
    },
    /// Drops a guest and refuses its device key from now on, in later
    /// sessions too. Browser guests have no key: this only drops them.
    BlockGuest {
        guest: u32,
    },
    UnblockGuest {
        key: String,
    },
    /// Plays along with a jam on this engine ("Play here too", #333): joins
    /// it as `name` and plays what the host plays, in step with it.
    /// `offset_ms` moves this device's sound later (positive) or earlier,
    /// on top of the output latency the device reports. Safe to repeat:
    /// the same ticket keeps playing along with the new offset. What played
    /// here before comes back when it stops. `token` is the app's own
    /// guest token in that jam ([`JamJoined::token`]): the engine joins in
    /// its place, so the two are one guest rather than replacing each other.
    ListenAlong {
        ticket: JamTicket,
        name: String,
        offset_ms: i32,
        #[serde(default)]
        #[ts(optional)]
        token: Option<String>,
    },
    StopListening,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PairingState {
    /// The engine's public key (ed25519, hex), its identity.
    pub engine_key: String,
    /// What other devices call it: its computer's or phone's name until
    /// renamed.
    pub name: String,
    pub code: Option<PairingCode>,
    pub auto_approve: Option<Preset>,
    /// Devices that redeemed a code and wait for approval.
    pub pending: Vec<PendingDevice>,
    pub devices: Vec<PairedDevice>,
    pub connected: Vec<Connection>,
    /// Newest last, capped.
    pub log: Vec<PairingLogEntry>,
    pub lan: LanState,
    pub mpd: MpdState,
    pub net: NetState,
    /// The linked engines by key and name, and whether they can be reached
    /// now: which songs that are elsewhere can play.
    pub linked: Vec<LinkedEngine>,
    pub jam: JamState,
}

/// Jam sessions hosted here: guests join with the ticket, over iroh
/// (`motif/jam/1`) or on the LAN (`POST /jam`, then `/ws` with the token).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct JamState {
    /// The session open now, if any.
    pub session: Option<JamSession>,
    /// App guests, remembered by device key between sessions.
    pub known: Vec<KnownGuest>,
    /// The jam this engine plays along with, if any.
    #[serde(default)]
    pub listening: Option<Listening>,
}

/// Playing along with another engine's jam ([`PairingCommand::ListenAlong`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Listening {
    /// The host's engine key.
    pub host: String,
    pub offset_ms: i32,
    pub status: ListenStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export)]
pub enum ListenStatus {
    /// Joining the host's jam and matching clocks with it.
    Joining,
    Along {
        sync: ListenSync,
    },
    /// Not playing along: the host refused or can't be reached (tried
    /// again in a moment), or plays a song it can't send.
    Failed {
        problem: String,
    },
}

/// How in step with the host an engine playing along is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ListenSync {
    /// Within a few milliseconds (or both paused).
    InSync,
    /// Off by more, closing in by speed changes or a jump.
    CatchingUp,
    /// Waiting for the song's audio to arrive.
    Buffering,
    /// Paused on this device: the host plays on, and Play rejoins it.
    PausedHere,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct JamSession {
    pub ticket: JamTicket,
    /// In order of joining; at most 32.
    pub guests: Vec<JamGuest>,
    pub rules: JamRules,
}

/// What a jam does with the host's real queue. Every option starts off and
/// the host changes them during the session ([`JamCommand::SetOptions`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct JamOptions {
    /// Guests' adds wait in [`JamRules::pending`] for the host.
    pub approve_adds: bool,
    /// Guests may vote to skip the playing song ([`JamCommand::VoteSkip`]).
    pub vote_skip: bool,
    /// Votes that skip it, the host's included; half of those who can vote
    /// (the host and the guests, rounded up) if `None`.
    #[ts(optional)]
    pub skip_votes: Option<u32>,
    /// Guests may skip, pause and play on their own.
    pub guest_transport: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct JamRules {
    pub options: JamOptions,
    /// Who added each upcoming queue entry a guest added; any other entry
    /// is the host's. Entries leave this with the queue.
    pub added: Vec<JamAdded>,
    /// Adds waiting for the host, oldest first.
    pub pending: Vec<PendingAdd>,
    /// The votes to skip the playing song so far, if any.
    pub skip: Option<SkipVotes>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct JamAdded {
    #[ts(type = "number")]
    pub item: u64,
    /// The guest's [`JamGuest::id`]; it may have left since.
    pub guest: u32,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PendingAdd {
    pub id: u32,
    pub guest: u32,
    pub name: String,
    pub tracks: Vec<TrackRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SkipVotes {
    /// The playing [`QueueItem::id`] they are for.
    #[ts(type = "number")]
    pub item: u64,
    pub votes: u32,
    /// How many skip it, with who can vote now.
    pub needed: u32,
}

/// What a jam guest (or the host) asks of a jam; every one is safe to
/// repeat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export)]
pub enum JamCommand {
    /// Adds tracks, round-robin by guest. `client_id` makes a retry a
    /// no-op: use a new one for every add.
    Add {
        #[ts(type = "number")]
        client_id: u64,
        tracks: Vec<TrackRef>,
    },
    /// Takes back one of the sender's own adds waiting for approval.
    Withdraw { pending: u32 },
    /// Removes one of the sender's own queue entries.
    RemoveOwn {
        #[ts(type = "number")]
        item_id: u64,
    },
    /// One vote, per sender and song, to skip the playing song `item_id`;
    /// a vote for a song no longer playing does nothing.
    VoteSkip {
        #[ts(type = "number")]
        item_id: u64,
    },
    /// Host only: changes the options.
    SetOptions { options: JamOptions },
    /// Host only: queues a waiting add.
    Approve { pending: u32 },
    /// Host only: drops a waiting add.
    Deny { pending: u32 },
}

/// What a guest needs to join: where the host is and the session secret.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct JamTicket {
    /// The host's iroh endpoint id (its engine key, hex).
    pub engine_key: String,
    /// Proves a guest got the ticket (hex); new for every session. Over
    /// iroh every stream starts with it, before anything else.
    pub secret: String,
    /// The host's direct addresses (`ip:port`, UDP), while iroh runs.
    pub direct: Vec<String>,
    /// Its home relay, without the trailing dot WebKit can't reach.
    pub relay: Option<String>,
    /// Where its server listens on the LAN (`ip:port`), while it does.
    pub lan: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct JamGuest {
    pub id: u32,
    pub name: String,
    /// Its device key, for app guests joining over iroh.
    pub key: Option<String>,
    /// It plays along ("Play here too").
    pub listening: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct KnownGuest {
    pub key: String,
    /// The name it last joined under.
    pub name: String,
    pub blocked: bool,
}

/// Body of `POST /jam`: joins the open session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct JamJoin {
    /// [`JamTicket::secret`].
    pub secret: String,
    pub name: String,
    /// The token this guest joined with before (rejoining after a dropped
    /// connection): the same place again while it is still in the jam.
    #[serde(default)]
    #[ts(optional)]
    pub token: Option<String>,
}

/// Answer to [`JamJoin`]; refusals are a 403 with the reason as text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct JamJoined {
    /// For `/ws` and artwork, like a paired device's token; works until
    /// the guest leaves, is kicked or the session ends.
    pub token: String,
    /// This guest's [`JamGuest::id`].
    pub guest: u32,
}

/// How linked engines reach each other (iroh, end-to-end encrypted).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct NetState {
    /// The switch, kept across restarts: off, linked engines meet only on
    /// the LAN, directly.
    pub internet: bool,
    /// A relay URL of your own (`https://relay.example.com`); `None` uses
    /// the public iroh relays, which are slow (~4 Mbit/s).
    pub own_relay: Option<String>,
    /// Each linked device ([`PairedDevice::id`]) and how it is reached now.
    pub links: Vec<LinkState>,
    /// What linked engines send this one, kept across restarts. Streams on
    /// the LAN always get the original.
    pub quality: Qualities,
    /// Whether this device's network costs by the byte (Android says so;
    /// elsewhere never): streams then use [`Qualities::metered`].
    pub metered: bool,
    /// Whether downloads carry on over a metered network
    /// ([`PairingCommand::SetDownloadsOnMetered`]); off, they wait for Wi-Fi.
    pub downloads_on_metered: bool,
    /// Whether downloads carry the owner's cover at its original size
    /// ([`PairingCommand::SetFullSizeCovers`]); off, a smaller one.
    pub full_size_covers: bool,
}

impl Default for NetState {
    fn default() -> Self {
        Self {
            internet: true,
            own_relay: None,
            links: Vec::new(),
            quality: Qualities::default(),
            metered: false,
            downloads_on_metered: false,
            full_size_covers: false,
        }
    }
}

/// What a linked engine sends of a track: the file, or Opus at a bitrate.
/// Opus goes only for lossless files and those above its bitrate: a lossy
/// file at or below it comes as it is, as encoding it again would lose more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Quality {
    Original,
    Opus256,
    Opus192,
    Opus128,
    Opus96,
}

impl Quality {
    /// The Opus bitrate, or `None` for the original.
    pub fn kbps(self) -> Option<u32> {
        match self {
            Quality::Original => None,
            Quality::Opus256 => Some(256),
            Quality::Opus192 => Some(192),
            Quality::Opus128 => Some(128),
            Quality::Opus96 => Some(96),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Qualities {
    /// Streams off the LAN.
    pub stream: Quality,
    /// Streams off the LAN on a metered network.
    pub metered: Quality,
    /// Downloaded copies.
    pub download: Quality,
}

impl Default for Qualities {
    fn default() -> Self {
        Self {
            stream: Quality::Opus256,
            metered: Quality::Opus128,
            download: Quality::Opus256,
        }
    }
}

/// A track streaming from a linked engine: which one, what it sends and how
/// it gets here, which can change mid-track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Streamed {
    /// The linked engine's name.
    pub from: String,
    /// The original, or the Opus it encodes the file to.
    pub sent: Quality,
    pub route: Route,
}

/// What the engine decodes for a track a source streams (#402).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Decoding {
    /// The codec, upper case: "AAC", "OPUS".
    pub codec: String,
    pub sample_rate: u32,
    /// The bitrate the source said it picked, else the stream's average.
    pub kbps: Option<u32>,
}

/// How a connection to a linked engine runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Route {
    /// Directly, on the same network.
    Lan,
    /// Directly, over the internet.
    Internet,
    /// Through a relay.
    Relayed,
}

/// Which of [`Qualities`] a [`PairingCommand::SetQuality`] sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum QualityFor {
    Stream,
    Metered,
    Download,
}

/// A linked engine as a jam guest sees it: what holds the host's songs
/// that are elsewhere, and whether the host can reach it now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct LinkedEngine {
    pub key: String,
    pub name: String,
    pub reachable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct LinkState {
    pub device: String,
    pub reach: Reach,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Reach {
    Direct,
    /// Through a relay, which sees only encrypted traffic.
    Relayed,
    Unreachable,
}

/// The MPD server for third-party clients (ncmpcpp, M.A.L.P.…): off by
/// default; on the LAN while [`LanState::allowed`], else this machine only.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct MpdState {
    pub enabled: bool,
    /// Clients that send the password may control playback; without one
    /// set, every client is read-only.
    pub password_set: bool,
    pub port: u16,
    /// Enabled and listening (false if the port is taken).
    pub listening: bool,
}

/// Whether other machines can reach this engine.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct LanState {
    /// The switch, kept across restarts.
    pub allowed: bool,
    /// Listening on every interface and advertised over mDNS: allowed, and
    /// a code is live, a device waits for approval or one is paired.
    pub open: bool,
    /// This machine's LAN addresses with the port (`192.168.1.5:7700`), the
    /// likeliest first. Empty while closed.
    pub addresses: Vec<String>,
    /// While open and a code is live: a URL per address
    /// (`http://<address>/pair?code=<code>&id=<engine key>`) for a QR code.
    pub pair_urls: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PairingCode {
    pub code: String,
    #[ts(type = "number")]
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PendingDevice {
    pub id: u32,
    pub name: String,
    /// The device's ed25519 public key (hex), if it has one (Motif apps).
    pub public_key: Option<String>,
    pub address: String,
    #[ts(type = "number")]
    pub requested_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PairedDevice {
    pub id: String,
    pub name: String,
    /// Its engine's key, if it has one (Motif apps). Paired both ways, the
    /// engines are linked and each holds a token to control the other,
    /// whatever their scopes; [`NetState::links`] lists the linked ones.
    pub public_key: Option<String>,
    pub scopes: Vec<Scope>,
    #[ts(type = "number")]
    pub paired_at_ms: u64,
    #[ts(type = "number | null")]
    pub last_seen_ms: Option<u64>,
}

/// A client connected now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Connection {
    pub id: u32,
    /// The paired device, or `None` for this machine (loopback).
    pub device: Option<String>,
    pub address: String,
    #[ts(type = "number")]
    pub connected_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PairingLogEntry {
    #[ts(type = "number")]
    pub at_ms: u64,
    pub action: PairingAction,
    /// The device's name after the action.
    pub device: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum PairingAction {
    /// Let in without approval.
    Paired,
    Approved,
    Denied,
    Revoked,
    Renamed,
    PresetChanged,
    /// Its engine became linked (sent its key, or this one paired with it).
    Linked,
}

/// Body of `POST /pair`, sent by a new device with the code it was shown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PairRequest {
    pub code: String,
    pub name: String,
    /// The device's own engine key (ed25519, hex), if it has one (Motif
    /// apps; browsers have none).
    #[serde(default)]
    pub public_key: Option<String>,
}

/// The answer to [`PairRequest`] once the device is let in. `token` goes in
/// `Authorization: Bearer <token>` or a `token` URL parameter (for `/ws`,
/// `/art` and `/images`); the engine keeps only its hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Paired {
    pub device: String,
    pub token: String,
    pub engine_key: String,
    pub engine_name: String,
}

/// What a paired browser needs to control its engine from away (#337), as
/// `GET /away` answers it on the LAN: the hosted page dials `engine_key`
/// through `relay` with `secret` as its iroh identity, then sends its token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Away {
    pub engine_key: String,
    /// Its home relay, without the trailing dot WebKit can't reach.
    pub relay: String,
    /// The browser's iroh secret key (hex), derived by the engine.
    pub secret: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_wire_format() {
        let msg: ClientMessage =
            serde_json::from_str(r#"{"id":7,"command":{"type":"seek","position_ms":1500}}"#)
                .unwrap();
        assert_eq!(
            msg,
            ClientMessage::Command {
                id: 7,
                command: Command::Seek { position_ms: 1500 }
            }
        );
        let query: ClientMessage =
            serde_json::from_str(r#"{"id":8,"query":{"type":"rescan"}}"#).unwrap();
        assert_eq!(
            query,
            ClientMessage::Query {
                id: 8,
                query: LibraryQuery::Rescan
            }
        );

        let unit: Command = serde_json::from_str(r#"{"type":"toggle_playback"}"#).unwrap();
        assert_eq!(unit, Command::TogglePlayback);
    }

    #[test]
    fn playlist_wire_format() {
        let query: LibraryQuery = serde_json::from_str(
            r#"{"type":"move_playlist_item","id":"p1","item":"a1/0","before":null}"#,
        )
        .unwrap();
        assert_eq!(
            query,
            LibraryQuery::MovePlaylistItem {
                id: "p1".into(),
                item: "a1/0".into(),
                before: None
            }
        );
        let create: LibraryQuery =
            serde_json::from_str(r#"{"type":"create_playlist","id":"p1","name":"Road"}"#).unwrap();
        assert_eq!(
            create,
            LibraryQuery::CreatePlaylist {
                id: "p1".into(),
                name: "Road".into(),
                paths: vec![]
            },
            "an empty playlist needs no paths"
        );
    }

    #[test]
    fn an_album_asked_for_by_an_older_client_is_known_to_be_nowhere() {
        for query in ["album_online", "album_page"] {
            let json = format!(r#"{{"type":"{query}","artist":"A","title":"B"}}"#);
            let (LibraryQuery::AlbumOnline { on, .. } | LibraryQuery::AlbumPage { on, .. }) =
                serde_json::from_str(&json).unwrap()
            else {
                panic!("{query}")
            };
            assert!(on.is_empty());
        }
    }

    #[test]
    fn server_message_wire_format() {
        let json = serde_json::to_value(ServerMessage::Response { id: 3, error: None }).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"type": "response", "id": 3, "error": null})
        );
    }

    #[test]
    fn set_source_is_told_apart_from_other_messages() {
        let message: ClientMessage =
            serde_json::from_str(r#"{"id":4,"set_source":{"source":"tone","enabled":false}}"#)
                .unwrap();
        assert_eq!(
            message,
            ClientMessage::SetSource {
                id: 4,
                set_source: SourceChange {
                    source: "tone".into(),
                    enabled: Some(false),
                    sign_in: None,
                    switch: None,
                    update_add_on: None,
                    add_server: None,
                    remove_server: None,
                },
            }
        );
    }

    #[test]
    fn a_ranking_holds_every_kind_once() {
        use SourceKind::*;
        let ranking = Ranking {
            order: vec![YouTube, Here, YouTube, LinkedInternet],
            mobile_data: MobileData::NoStreaming,
        }
        .normalized();
        assert_eq!(
            ranking.order,
            [
                YouTube,
                Here,
                LinkedInternet,
                LinkedLan,
                MediaServer,
                LosslessWeb,
                SoundCloud,
                OtherWeb
            ]
        );
        assert_eq!(Ranking::default().normalized(), Ranking::default());
        let message: ClientMessage = serde_json::from_str(
            r#"{"id":5,"ranking":{"order":["youtube"],"mobile_data":"lowest_quality"}}"#,
        )
        .unwrap();
        assert!(matches!(message, ClientMessage::SetRanking { id: 5, .. }));
    }

    #[test]
    fn a_track_carries_its_art_only_when_it_has_one() {
        let old = r#"{"source":"tone","id":"440","title":"Tone","artist":null,"album":null,"duration_ms":null}"#;
        let track: TrackRef = serde_json::from_str(old).unwrap();
        assert_eq!(track.art, None);
        assert!(!serde_json::to_string(&track).unwrap().contains("\"art\""));
        let art = TrackRef {
            art: Some("0123456789abcdef0123456789abcdef".into()),
            ..track
        };
        let back: TrackRef = serde_json::from_str(&serde_json::to_string(&art).unwrap()).unwrap();
        assert_eq!(back, art);
    }

    #[test]
    fn search_online_is_told_apart_and_on_by_default() {
        let message: ClientMessage =
            serde_json::from_str(r#"{"id":6,"search_online":"zun"}"#).unwrap();
        assert_eq!(
            message,
            ClientMessage::SearchOnline {
                id: 6,
                search_online: Some("zun".into())
            }
        );
        let stop: ClientMessage = serde_json::from_str(r#"{"id":7,"search_online":null}"#).unwrap();
        assert!(matches!(
            stop,
            ClientMessage::SearchOnline {
                search_online: None,
                ..
            }
        ));
        let settings: IntegrationSettings = serde_json::from_str("{}").unwrap();
        assert!(settings.online_search);
    }

    #[test]
    fn sign_in_credentials_are_never_sent_out() {
        let settings: IntegrationSettings =
            serde_json::from_str(r#"{"listenbrainz":{"sign_in":"t0ken"}}"#).unwrap();
        assert_eq!(settings.listenbrainz.sign_in.as_deref(), Some("t0ken"));
        assert!(settings.lrclib, "missing fields keep their defaults");
        let json = serde_json::to_string(&settings).unwrap();
        assert!(!json.contains("t0ken"));
    }
}
