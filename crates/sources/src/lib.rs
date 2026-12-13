//! Streaming sources (#373): built-in Rust sources behind one trait,
//! [`Source`], and [`Sources`], the host that keeps which are on and their
//! sign-ins and turns a source's song into something the engine plays. The
//! engine knows none of this: the server's resolver asks [`Sources::stream`].

mod online;
mod tone;

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use engine::Opened;
use integrations::settings::{Secrets, replace};
use protocol::{
    Ranking, SourceChange, SourceInfo, SourceKind, SourceStatus, SourcesState, TrackRef,
};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

pub use online::MusicBrainz;
pub use tone::Tone;

/// Which sources are off and who is signed in, kept in the data directory.
/// The sign-ins' secrets go to the keyring.
const FILE: &str = "sources.json";

/// The sources this build has: none yet but the test tone, in dev builds.
pub fn built_in() -> Vec<Arc<dyn Source>> {
    match cfg!(debug_assertions) {
        true => vec![Arc::new(Tone::new("tone", true))],
        false => Vec::new(),
    }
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
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Artist {
    pub id: String,
    pub name: String,
    /// Empty where the source lists artists without their albums (search).
    pub albums: Vec<Album>,
}

/// What signing in to a source keeps.
#[derive(Debug, Clone, PartialEq)]
pub struct SignedIn {
    /// The account, as shown.
    pub user: String,
    /// Kept in the keyring and passed back to the source's calls.
    pub secret: String,
}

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

    /// Whether [`Source::search`] finds a song by its ISRC, given in quotes.
    fn searches_isrc(&self) -> bool {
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

    /// Opens song `id` at its beginning. Called on the decode thread, so
    /// stream URLs are found here, not when the song is queued.
    fn open(&self, id: &str, secret: Option<&str>) -> io::Result<Opened>;

    /// Saves song `id` as a file at `to`, where the site allows it.
    fn save(&self, _id: &str, _to: &Path, _secret: Option<&str>) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    /// Sources are on until turned off.
    off: BTreeSet<String>,
    users: BTreeMap<String, String>,
    ranking: Ranking,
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
    /// The pictures search online has shown, by art key: their URLs.
    online_art: Mutex<std::collections::HashMap<String, String>>,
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
        Self::build(store, sources, MusicBrainz::online())
    }

    /// `sources`, keeping nothing, with MusicBrainz unreachable: for tests
    /// that must stay off the network.
    pub fn offline(sources: Vec<Arc<dyn Source>>) -> Self {
        Self::build(None, sources, MusicBrainz::offline())
    }

    fn build(
        store: Option<(PathBuf, Secrets)>,
        sources: Vec<Arc<dyn Source>>,
        musicbrainz: MusicBrainz,
    ) -> Self {
        let mut saved: Saved = store
            .as_ref()
            .and_then(|(file, _)| std::fs::read(file).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        saved.ranking = saved.ranking.normalized();
        let unencrypted = store
            .as_ref()
            .is_some_and(|(_, secrets)| !secrets.keyring_available());
        let host = Host {
            sources,
            store,
            saved: Mutex::new(saved),
            online_art: Mutex::default(),
            state: watch::Sender::new(SourcesState {
                sources: Vec::new(),
                ranking: Ranking::default(),
                secrets_unencrypted: unencrypted,
            }),
            musicbrainz,
        };
        let sources = Self(Arc::new(host));
        sources.publish();
        sources
    }

    /// The sources as Settings shows them, now and whenever they change.
    pub fn subscribe(&self) -> watch::Receiver<SourcesState> {
        self.0.state.subscribe()
    }

    /// Turns a source on or off, signs it in or out. Signing in may block
    /// on the network; the error, if any, is also shown with the source.
    pub fn change(&self, change: SourceChange) -> Result<(), String> {
        let source = self
            .find(&change.source)
            .ok_or_else(|| format!("no source {:?} here", change.source))?;
        let id = source.id();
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
                    let secret = host.secret(source.id());
                    source.open(&id, secret.as_deref())
                }),
                // Sources say nothing of how they stream yet.
                streamed: watch::channel(None).1,
                observe: None,
            }
        }))
    }

    /// Runs `call` on source `id` with its sign-in, if it is on and signed
    /// in: searching and looking up go through here.
    pub fn call<T>(
        &self,
        id: &str,
        call: impl FnOnce(&dyn Source, Option<&str>) -> Result<T, String>,
    ) -> Result<T, String> {
        let source = self
            .find(id)
            .ok_or_else(|| format!("no source {id:?} here"))?;
        self.ready(source.as_ref())?;
        call(source.as_ref(), self.secret(id).as_deref())
    }

    fn find(&self, id: &str) -> Option<Arc<dyn Source>> {
        self.0.sources.iter().find(|s| s.id() == id).cloned()
    }

    /// Why `source` can't be used now, if it can't.
    fn ready(&self, source: &dyn Source) -> Result<(), String> {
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
        let name = source.name();
        match source.status() {
            SourceStatus::Working | SourceStatus::NeedsSignIn => Ok(()),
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

    fn secret(&self, id: &str) -> Option<String> {
        self.0.store.as_ref()?.1.get(&secret_name(id))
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
                    SourceInfo {
                        id: id.into(),
                        name: source.name().into(),
                        enabled: !saved.off.contains(id),
                        signs_in: source.needs_sign_in(),
                        status: match source.status() {
                            SourceStatus::Working if source.needs_sign_in() && user.is_none() => {
                                SourceStatus::NeedsSignIn
                            }
                            status => status,
                        },
                        user,
                        error: saved.errors.get(id).cloned(),
                    }
                })
                .collect();
            (sources, ranking)
        };
        self.0.state.send_if_modified(|state| {
            let changed = state.sources != sources || state.ranking != ranking;
            (state.sources, state.ranking) = (sources, ranking);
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
        }
    }

    #[test]
    fn sources_are_listed_on_with_what_they_need() {
        let list = [Tone::new("list-a", true), Tone::new("list-b", false)];
        let (_, sources) = sources("list", &list);
        let a = info(&sources, "list-a");
        assert!(a.enabled && a.signs_in);
        assert_eq!(a.status, SourceStatus::NeedsSignIn);
        let b = info(&sources, "list-b");
        assert!(b.enabled && !b.signs_in);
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
