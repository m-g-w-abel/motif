use std::path::{Path, PathBuf};

use engine::{Playable, Resolver, Source};
use library::Library;
use protocol::{MobileData, Ranking, SourceKind, StreamQuality, TrackRef};
use tokio::runtime::Handle;

use crate::{Pairing, files};

/// Resolves queue entries on this device (#372): every place the song can
/// play from (the referenced file if it is here, a library file with the
/// same identity keys, linked engines' copies, the streaming sources it was
/// found on and its own source), ranked by the order in Settings → Playback,
/// a pinned source first. The best one that can play now plays.
pub struct LibraryResolver {
    pub library: Option<Library>,
    /// The linked engines to stream from; `None` plays only what is here.
    pub pairing: Option<Pairing>,
    pub sources: sources::Sources,
}

/// A way to play a song.
#[derive(Debug, Clone, PartialEq)]
enum Way {
    File(PathBuf),
    /// Copies on linked engines (key, track id), tried in turn.
    Linked(Vec<(String, i64)>),
    Stream(Box<TrackRef>),
}

/// A way to play a song, with what ranks it.
#[derive(Debug, Clone, PartialEq)]
struct Candidate {
    kind: SourceKind,
    quality: Option<StreamQuality>,
    score: f32,
    pinned: bool,
    way: Way,
}

/// `candidates` in the order to try them: a pinned one first, then by
/// `ranking.order`, the better match first. On a metered network the
/// mobile-data cap leaves only files here, or puts files here and then the
/// smallest streams first.
fn rank(mut candidates: Vec<Candidate>, ranking: &Ranking, metered: bool) -> Vec<Candidate> {
    let cap = if metered {
        ranking.mobile_data
    } else {
        MobileData::Stream
    };
    if cap == MobileData::NoStreaming {
        candidates.retain(|c| c.kind == SourceKind::Here);
    }
    let place = |kind| ranking.order.iter().position(|k| *k == kind);
    let size = |c: &Candidate| match (cap, c.kind) {
        (MobileData::LowestQuality, SourceKind::Here) => 0,
        (MobileData::LowestQuality, _) => c.quality.map_or(u32::MAX, StreamQuality::rank),
        _ => 0,
    };
    candidates.sort_by(|a, b| {
        (!a.pinned, size(a), place(a.kind))
            .cmp(&(!b.pinned, size(b), place(b.kind)))
            .then(b.score.total_cmp(&a.score))
    });
    candidates
}

/// The key a streamed song's loudness is kept under.
fn stream_key(track: &TrackRef) -> String {
    format!("stream:{}:{}", track.source, track.id)
}

impl LibraryResolver {
    /// The file on this device that plays `track`, if any.
    fn path(&self, track: &TrackRef) -> Option<PathBuf> {
        let path = PathBuf::from(&track.id);
        if track.source == "local" && path.is_file() {
            return Some(path);
        }
        self.library.as_ref()?.find(track)
    }

    /// Every way to play `track` here, unranked, and the linked engines'
    /// copies that can't be reached now: whether they can is found out
    /// when one is opened, so a queue restored before the links are up
    /// keeps them, after everything else.
    fn candidates(&self, track: &TrackRef) -> (Vec<Candidate>, Option<Candidate>) {
        let mut found = Vec::new();
        let mut add = |kind, quality, score, pinned, way| {
            found.push(Candidate {
                kind,
                quality,
                score,
                pinned,
                way,
            })
        };
        if let Some(path) = self.path(track) {
            add(SourceKind::Here, None, 1.0, false, Way::File(path));
        }
        // A downloaded copy is a library file here, found above.
        let mut unreachable = None;
        if let (Some(library), Some(pairing)) = (&self.library, &self.pairing) {
            let copies = library.copies(track).into_iter();
            let (mut lan, mut internet, mut away) = (Vec::new(), Vec::new(), Vec::new());
            for copy in copies.filter(|(key, _)| pairing.syncs_with(key)) {
                match pairing.reach(&copy.0) {
                    protocol::Reach::Unreachable => away.push(copy),
                    _ if pairing.on_lan(&copy.0) => lan.push(copy),
                    _ => internet.push(copy),
                }
            }
            let sent = pairing.stream_quality().kbps();
            let sent = sent.map(|kbps| StreamQuality::Lossy { kbps });
            if !lan.is_empty() {
                add(SourceKind::LinkedLan, None, 1.0, false, Way::Linked(lan));
            }
            if !internet.is_empty() {
                add(
                    SourceKind::LinkedInternet,
                    sent,
                    1.0,
                    false,
                    Way::Linked(internet),
                );
            }
            unreachable = (!away.is_empty()).then_some(Candidate {
                kind: SourceKind::LinkedInternet,
                quality: sent,
                score: 0.0,
                pinned: false,
                way: Way::Linked(away),
            });
        }
        // A media server's copy (#381): its own row, or the same song.
        let served = self.library.as_ref().and_then(|l| l.server_copy(track));
        if let Some((server, id)) = served
            && let Some(kind) = self.sources.kind(sources::SERVER)
        {
            let song = TrackRef {
                source: sources::SERVER.into(),
                id: format!("{server}:{id}"),
                ..track.clone()
            };
            add(kind, None, 1.0, false, Way::Stream(Box::new(song)));
        }
        let matches = self.library.as_ref().map(|l| l.song_sources(track));
        let matches = matches.and_then(Result::ok).unwrap_or_default();
        let own = (track.source.as_str(), track.id.as_str());
        let mut own_listed = false;
        for found in matches {
            // Thrown out ("Wrong match"): never plays, its own source's song neither.
            let listed = (found.source.as_str(), found.id.as_str()) == own;
            own_listed |= listed;
            // Added to the library, its id is its row's path.
            let itself = listed || track.id == format!("stream:{}:{}", found.source, found.id);
            // A live recording's match is only by the studio's artist and title.
            let fits = itself || found.pinned || self.sources.stands_in(&found.source);
            let Some(kind) = (self.sources.kind(&found.source)).filter(|_| !found.wrong && fits)
            else {
                continue;
            };
            let song = TrackRef {
                source: found.source,
                id: found.id,
                ..track.clone()
            };
            add(
                kind,
                found.quality,
                found.score,
                found.pinned,
                Way::Stream(Box::new(song)),
            );
        }
        if !own_listed && let Some(kind) = self.sources.kind(&track.source) {
            add(kind, None, 1.0, false, Way::Stream(Box::new(track.clone())));
        }
        (found, unreachable)
    }

    /// What plays `candidate` here, with its gain; `None` if it can't here,
    /// `Some(Err)` with why if it can't now. A source's stream not measured
    /// yet is measured once opened: ahead of what plays if [`Resolver::measure`]
    /// asked for `track` and its source fetches it whole (a media server's only
    /// for this, and not on a metered network), else as it plays.
    fn open(&self, track: &TrackRef, candidate: Candidate) -> Option<Result<Opened, String>> {
        match candidate.way {
            Way::File(path) => {
                let gain = self.library.as_ref().map(|l| l.replay_gain(&path));
                Some(Ok((path.into(), gain.unwrap_or_default())))
            }
            Way::Linked(copies) => {
                let (library, pairing) = (self.library.as_ref()?, self.pairing.as_ref()?);
                let runtime = tokio::runtime::Handle::try_current().ok()?;
                let (key, id) = &copies[0];
                let gain = library.replay_gain(Path::new(&format!("remote:{key}:{id}")));
                Some(Ok((files::source(pairing.clone(), copies, runtime), gain)))
            }
            // No yt-dlp here: a linked engine with it plays it (#382).
            Way::Stream(song) if self.sources.lacks_add_on(&song) => {
                let (pairing, runtime) = (self.pairing.as_ref(), Handle::try_current().ok());
                let linked = pairing
                    .zip(runtime)
                    .and_then(|(p, rt)| files::stream_source(p, &song, rt));
                let gain = self
                    .library
                    .as_ref()
                    .map(|l| l.stream_gain(&stream_key(&song)));
                match linked {
                    Some(source) => Some(Ok((source, gain.unwrap_or_default()))),
                    None => self
                        .sources
                        .stream(&song)
                        .map(|s| s.map(|s| (s, Default::default()))),
                }
            }
            Way::Stream(song) => Some(self.sources.stream(&song)?.map(|mut source| {
                let key = stream_key(&song);
                let Some(library) = &self.library else {
                    return (source, Default::default());
                };
                // A media server says the gain of some of its songs: its row's tags.
                let mut gain = match song.source == sources::SERVER {
                    true => library.replay_gain(Path::new(&format!("server:{}", song.id))),
                    false => Default::default(),
                };
                if gain.track_gain.is_none() {
                    gain = library.stream_gain(&key);
                }
                if gain.track_gain.is_none()
                    && let Source::Stream { open, observe, .. } = &mut source
                {
                    *observe = Some(library.loudness_observer(&key));
                    let (opens, asked) = (open.clone(), stream_key(track));
                    let (library, sources) = (library.clone(), self.sources.clone());
                    let pairing = self.pairing.clone();
                    *open = std::sync::Arc::new(move || {
                        let measure = library.take_asked(&asked);
                        // Not on mobile data, which skipping the song would waste. A
                        // fetch going on when the network changes is finished.
                        if measure && !pairing.as_ref().is_some_and(Pairing::metered) {
                            sources.fetch_whole(&song);
                        }
                        let opened = opens().inspect_err(|_| {
                            // Still to be measured: by the next source tried, or the next try.
                            if measure {
                                library.ask_streams(std::iter::once(asked.clone()));
                            }
                        })?;
                        // Before the engine asks the observer, which then leaves it be.
                        if measure && let Some(fetched) = sources.fetched(&song) {
                            library.measure_fetched(&key, fetched);
                        }
                        Ok(opened)
                    });
                }
                (source, gain)
            })),
        }
    }

    /// The best way to play `track` that can play now. A stream (a source's,
    /// or a linked engine's) may still fail when the decode thread opens it,
    /// so the streams ranked after it, up to the next file, are tried in turn
    /// then.
    fn pick(&self, track: &TrackRef) -> Result<Playable, String> {
        let (candidates, unreachable) = self.candidates(track);
        let metered = self.pairing.as_ref().is_some_and(Pairing::metered);
        self.sources.set_metered(metered);
        let mut ranked = rank(candidates, &self.sources.ranking(), metered);
        ranked.extend(unreachable);
        // Cheap: nothing is opened until the decode thread asks.
        let (mut opened, mut why) = (Vec::new(), Vec::new());
        for candidate in ranked {
            match self.open(track, candidate) {
                Some(Ok(found)) => opened.push(found),
                Some(Err(err)) => why.push(err),
                None => {}
            }
        }
        let mut opened = opened.into_iter();
        let first = opened.next();
        let rest: Vec<Source> = match &first {
            Some((Source::Stream { .. }, ..)) => opened
                .map(|(source, ..)| source)
                .take_while(|source| matches!(source, Source::Stream { .. }))
                .collect(),
            _ => Vec::new(),
        };
        let Some((source, gain)) = first else {
            // Reported, and the song stays in the queue.
            return Err(match (why.is_empty(), track.source.as_str()) {
                (false, _) => why.join("; "),
                (true, "local") => format!("not on this device: {}", track.id),
                (true, other) => format!("no {other} source on this device"),
            });
        };
        Ok(Playable::File(in_turn(source, rest), gain))
    }
}

/// What plays a song here: its audio and gain.
type Opened = (Source, protocol::ReplayGain);

/// `first`, or where it doesn't open, the first of `rest` that does: one
/// stream for the engine, named as `first`. Once one opens, it is tried
/// first again (each decoder tried opens it anew), and its own observer
/// watches what plays.
fn in_turn(first: Source, rest: Vec<Source>) -> Source {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    if rest.is_empty() || matches!(first, Source::File(_)) {
        return first;
    }
    let Source::Stream { name, streamed, .. } = &first else {
        return first;
    };
    let (name, streamed) = (name.clone(), streamed.clone());
    let (openers, observers): (Vec<_>, Vec<_>) = std::iter::once(first)
        .chain(rest)
        .filter_map(|source| match source {
            Source::Stream { open, observe, .. } => Some((open, observe)),
            Source::File(_) => None,
        })
        .unzip();
    let worked = Arc::new(AtomicUsize::new(0));
    let opened = worked.clone();
    Source::Stream {
        name,
        streamed,
        open: Arc::new(move || {
            let from = worked.load(Ordering::Relaxed);
            let mut last = None;
            for (i, open) in openers.iter().enumerate().skip(from) {
                match open() {
                    Ok(opened) => {
                        worked.store(i, Ordering::Relaxed);
                        return Ok(opened);
                    }
                    Err(err) => {
                        tracing::debug!(%err, "a song's stream didn't open; trying the next");
                        last = Some(err);
                    }
                }
            }
            Err(last.unwrap_or_else(|| std::io::ErrorKind::NotFound.into()))
        }),
        // Asked once a decode has opened, so it is the one that did.
        observe: Some(Arc::new(move || {
            observers[opened.load(Ordering::Relaxed)].as_ref()?()
        })),
    }
}

impl Resolver for LibraryResolver {
    fn resolve(&self, track: &TrackRef) -> Result<Playable, String> {
        // shortcut: the UI's demo library goes in phase 1 milestone 6.
        if track.source == "demo" {
            return Ok(Playable::Simulated);
        }
        // The song a jam host plays, played along with (listen.rs): `key:id`.
        if track.source == "jam"
            && let (Some(pairing), Some((key, id))) = (&self.pairing, track.id.split_once(':'))
            && let Ok(id) = id.parse()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let source = files::source(pairing.clone(), vec![(key.to_owned(), id)], runtime);
            return Ok(Playable::File(source, Default::default()));
        }
        self.pick(track)
    }

    fn measure(&self, tracks: &[TrackRef]) {
        if let Some(library) = &self.library {
            // Those that stream are measured once the engine opens them (Self::open).
            library.ask_streams(tracks.iter().map(stream_key));
            library.measure(tracks.iter().filter_map(|t| self.path(t)).collect());
        }
    }

    fn measured(&self) -> bool {
        self.library.as_ref().is_some_and(Library::take_measured)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use SourceKind::*;
    use engine::audio::decoder;
    use library::{Match, Named, Where};
    use protocol::TrackKeys;
    use sources::Tone;

    use super::*;

    fn candidate(kind: SourceKind, score: f32, quality: Option<u32>) -> Candidate {
        Candidate {
            kind,
            quality: quality.map(|kbps| StreamQuality::Lossy { kbps }),
            score,
            pinned: false,
            way: Way::Stream(Box::new(TrackRef {
                source: format!("{kind:?}"),
                id: format!("{score}"),
                ..Default::default()
            })),
        }
    }

    fn kinds(ranked: &[Candidate]) -> Vec<(SourceKind, f32)> {
        ranked.iter().map(|c| (c.kind, c.score)).collect()
    }

    #[test]
    fn songs_rank_by_the_order_then_by_how_well_they_match() {
        let all = vec![
            candidate(YouTube, 0.9, Some(128)),
            candidate(YouTube, 0.6, Some(160)),
            candidate(LinkedInternet, 1.0, Some(256)),
            candidate(SoundCloud, 0.8, Some(128)),
            candidate(LinkedLan, 1.0, None),
            candidate(MediaServer, 1.0, None),
            candidate(Here, 1.0, None),
        ];
        let default = Ranking::default();
        assert_eq!(
            kinds(&rank(all.clone(), &default, false)),
            [
                (Here, 1.0),
                (LinkedLan, 1.0),
                (MediaServer, 1.0),
                (LinkedInternet, 1.0),
                (SoundCloud, 0.8),
                (YouTube, 0.9),
                (YouTube, 0.6)
            ]
        );
        let youtube_first = Ranking {
            order: vec![YouTube],
            ..default.clone()
        }
        .normalized();
        assert_eq!(rank(all.clone(), &youtube_first, false)[0].kind, YouTube);

        let mut pinned = all.clone();
        pinned[1].pinned = true;
        assert_eq!(
            kinds(&rank(pinned, &default, false))[0],
            (YouTube, 0.6),
            "a pin wins"
        );
    }

    #[test]
    fn mobile_data_caps_streaming_only_on_a_metered_network() {
        let all = vec![
            candidate(SoundCloud, 0.8, Some(128)),
            candidate(LinkedInternet, 1.0, Some(256)),
            candidate(YouTube, 0.9, Some(96)),
            candidate(Here, 1.0, None),
        ];
        let capped = |mobile_data| Ranking {
            mobile_data,
            ..Ranking::default()
        };
        let none = capped(MobileData::NoStreaming);
        assert_eq!(kinds(&rank(all.clone(), &none, true)), [(Here, 1.0)]);
        assert_eq!(rank(all.clone(), &none, false).len(), 4, "not metered");
        assert!(rank(all[..3].to_vec(), &none, true).is_empty());

        let lowest = capped(MobileData::LowestQuality);
        assert_eq!(
            kinds(&rank(all, &lowest, true)),
            [
                (Here, 1.0),
                (YouTube, 0.9),
                (SoundCloud, 0.8),
                (LinkedInternet, 1.0)
            ]
        );
    }

    /// A song known only by its MusicBrainz recording, so no file plays it.
    fn song() -> TrackRef {
        TrackRef {
            source: "local".into(),
            id: "/elsewhere/a.flac".into(),
            keys: TrackKeys {
                musicbrainz_recording: Some("mb-a".into()),
                ..Default::default()
            },
            title: Some("A".into()),
            artist: Some("Band".into()),
            ..Default::default()
        }
    }

    fn at(source: &str, id: &str) -> Where {
        Where {
            source: Named::new(source).unwrap(),
            id: Named::new(id).unwrap(),
        }
    }

    fn found(source: &str, id: &str) -> Match {
        Match {
            at: at(source, id),
            quality: None,
            score: 0.9,
            checked: 1,
        }
    }

    /// A resolver with a library and two test sources ranked as SoundCloud
    /// (`sc`) and YouTube (`yt`), the song found on both.
    fn resolver(name: &str) -> (LibraryResolver, Library) {
        let dir =
            std::env::temp_dir().join(format!("motif-resolver-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let library = Library::open(&dir).unwrap();
        library.set_device(name).unwrap();
        let sources = sources::Sources::open(
            &dir,
            vec![
                Arc::new(Tone::new("sc", false).ranked_as(SoundCloud)),
                Arc::new(Tone::new("yt", false).ranked_as(YouTube)),
            ],
        );
        library.add_match(&song(), found("yt", "440")).unwrap();
        library.add_match(&song(), found("sc", "220")).unwrap();
        let resolver = LibraryResolver {
            library: Some(library.clone()),
            pairing: None,
            sources,
        };
        (resolver, library)
    }

    fn turn(source: &str, on: bool) -> protocol::SourceChange {
        protocol::SourceChange {
            source: source.into(),
            enabled: Some(on),
            sign_in: None,
            switch: None,
            update_add_on: None,
            add_server: None,
            remove_server: None,
        }
    }

    fn plays_from(resolver: &LibraryResolver) -> String {
        match resolver.resolve(&song()) {
            Ok(Playable::File(source, _)) => source.name(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_song_plays_from_its_best_reachable_source() {
        let (resolver, library) = resolver("best");
        assert_eq!(plays_from(&resolver), "sc:220", "SoundCloud before YouTube");

        resolver.sources.set_ranking(Ranking {
            order: vec![YouTube],
            mobile_data: MobileData::Stream,
        });
        assert_eq!(plays_from(&resolver), "yt:440", "reordered");
        resolver.sources.set_ranking(Ranking::default());

        library.pin_source(&song(), Some(at("yt", "440"))).unwrap();
        assert_eq!(plays_from(&resolver), "yt:440", "pinned");
        library.pin_source(&song(), None).unwrap();

        resolver.sources.change(turn("sc", false)).unwrap();
        assert_eq!(
            plays_from(&resolver),
            "yt:440",
            "the best one that can play"
        );
        resolver.sources.change(turn("sc", true)).unwrap();
        assert_eq!(plays_from(&resolver), "sc:220");

        library.wrong_match(&song(), at("sc", "220"), true).unwrap();
        assert_eq!(plays_from(&resolver), "yt:440", "a wrong match never plays");
        library
            .wrong_match(&song(), at("sc", "220"), false)
            .unwrap();
        assert_eq!(
            plays_from(&resolver),
            "sc:220",
            "taken back, it plays again"
        );
    }

    #[test]
    fn a_live_recording_plays_only_as_itself_or_pinned() {
        let (mut resolver, library) = resolver("tapes");
        let dir = std::env::temp_dir().join(format!("motif-resolver-tapes-{}", std::process::id()));
        resolver.sources = sources::Sources::open(
            &dir,
            vec![
                Arc::new(
                    Tone::new("tapes", false)
                        .ranked_as(LosslessWeb)
                        .only_itself(),
                ),
                Arc::new(Tone::new("yt", false).ranked_as(YouTube)),
            ],
        );
        // Two nights' tapes of the song, known as the studio's is: by artist and title.
        for id in ["220", "880"] {
            library.add_match(&song(), found("tapes", id)).unwrap();
        }
        assert_eq!(
            plays_from(&resolver),
            "yt:440",
            "though the tapes rank first"
        );
        let tape = |source: &str, id: &str| {
            let tape = TrackRef {
                source: source.into(),
                id: id.into(),
                ..song()
            };
            match resolver.resolve(&tape) {
                Ok(Playable::File(source, _)) => source.name(),
                other => panic!("{other:?}"),
            }
        };
        for id in ["220", "880"] {
            let itself = format!("tapes:{id}");
            assert_eq!(tape("tapes", id), itself, "found online");
            assert_eq!(
                tape("local", &format!("stream:tapes:{id}")),
                itself,
                "added"
            );
        }
        library
            .pin_source(&song(), Some(at("tapes", "880")))
            .unwrap();
        assert_eq!(plays_from(&resolver), "tapes:880", "the user's own pick");
    }

    #[test]
    fn a_stream_that_fails_to_open_falls_back_to_the_next_source() {
        let dir = std::env::temp_dir().join(format!("motif-resolver-fails-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let library = Library::open(&dir).unwrap();
        library.set_device("fails").unwrap();
        let sources = sources::Sources::open(
            &dir,
            vec![
                Arc::new(Tone::new("sc", false).ranked_as(SoundCloud).failing()),
                Arc::new(Tone::new("yt", false).ranked_as(YouTube)),
            ],
        );
        library.add_match(&song(), found("sc", "220")).unwrap();
        library.add_match(&song(), found("yt", "440")).unwrap();
        let resolver = LibraryResolver {
            library: Some(library),
            pairing: None,
            sources,
        };
        let Ok(Playable::File(source, _)) = resolver.resolve(&song()) else {
            panic!("resolved");
        };
        assert_eq!(
            source.name(),
            "sc:220",
            "the best source, as far as resolving can tell"
        );
        // On the decode thread SoundCloud refuses it, so YouTube's plays: a 440 Hz tone.
        let mut decoder = decoder::open(&source, &decoder::all()).unwrap();
        let mut samples = Vec::new();
        while decoder.decode(&mut samples).unwrap() {}
        let crossings = samples
            .iter()
            .step_by(2)
            .collect::<Vec<_>>()
            .windows(2)
            .filter(|w| *w[0] < 0.0 && *w[1] >= 0.0)
            .count();
        assert!(
            (870..=890).contains(&crossings),
            "two seconds at 440 Hz: {crossings}"
        );
    }

    #[test]
    fn a_song_on_a_media_server_plays_from_it_before_the_web() {
        let (resolver, library) = resolver("served");
        let served = library::catalog::CatalogTrack {
            title: Some("A".into()),
            artist: Some("Band".into()),
            musicbrainz_recording: Some("mb-a".into()),
            ..Default::default()
        };
        library
            .set_server_songs("nd", &[("7".into(), served)])
            .unwrap();
        assert_eq!(plays_from(&resolver), "server:nd:7");
        resolver.sources.set_ranking(Ranking {
            order: vec![SoundCloud],
            mobile_data: MobileData::Stream,
        });
        assert_eq!(plays_from(&resolver), "sc:220", "reordered");
    }

    #[test]
    fn a_song_nothing_can_play_says_why() {
        let (resolver, library) = resolver("none");
        library.wrong_match(&song(), at("sc", "220"), true).unwrap();
        resolver.sources.change(turn("yt", false)).unwrap();
        let why = resolver.resolve(&song()).unwrap_err();
        assert!(why.contains("off in Settings"), "{why}");
    }

    /// Decodes what `resolver` plays of `song()` as the engine would, its
    /// observer watching: to the end, or stopped after `blocks` blocks.
    fn play(resolver: &LibraryResolver, blocks: Option<usize>) {
        let Ok(Playable::File(source, _)) = resolver.resolve(&song()) else {
            panic!("resolved")
        };
        let mut decoder = decoder::open(&source, &decoder::all()).unwrap();
        let Source::Stream {
            observe: Some(observe),
            ..
        } = &source
        else {
            panic!("watched")
        };
        let mut watch = observe().expect("not measured yet");
        let mut samples = Vec::new();
        for _ in 0..blocks.unwrap_or(usize::MAX) {
            samples.clear();
            let more = decoder.decode(&mut samples).unwrap();
            let (rate, channels) = (decoder.sample_rate(), decoder.channels());
            watch(engine::Observed::Samples {
                rate,
                channels,
                samples: &samples,
            });
            if !more {
                watch(engine::Observed::End { whole: true });
                return;
            }
        }
        watch(engine::Observed::End { whole: false });
    }

    fn gain(resolver: &LibraryResolver) -> protocol::ReplayGain {
        let Ok(Playable::File(_, gain)) = resolver.resolve(&song()) else {
            panic!()
        };
        gain
    }

    #[test]
    fn a_streamed_song_played_through_keeps_its_loudness_and_one_stopped_halfway_none() {
        let (resolver, _library) = resolver("loud");
        play(&resolver, Some(3));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!resolver.measured(), "stopped halfway");
        assert_eq!(gain(&resolver).track_gain, None);

        play(&resolver, None);
        let start = std::time::Instant::now();
        while !resolver.measured() {
            assert!(start.elapsed().as_secs() < 10, "measured");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let gain = gain(&resolver);
        assert!(
            gain.track_gain.is_some() && gain.track_peak.is_some(),
            "{gain:?}"
        );
        let Ok(Playable::File(Source::Stream { observe, .. }, _)) = resolver.resolve(&song())
        else {
            panic!()
        };
        assert!(observe.is_none_or(|o| o().is_none()), "measured once");
    }

    /// Plays the 440 Hz test tone, `fetches`: as a source fetching it whole
    /// into a file, from the start or once told to. Counts the times it was
    /// opened for playing.
    struct Fetching {
        tone: Tone,
        fetches: AtomicBool,
        opened: AtomicUsize,
        /// How the fetch ended, once it has.
        ended: Arc<Mutex<Option<bool>>>,
    }

    impl sources::Source for Fetching {
        fn id(&self) -> &'static str {
            self.tone.id()
        }
        fn name(&self) -> &'static str {
            "Fetching"
        }
        fn open(&self, _: &str, _: Option<&str>) -> std::io::Result<engine::Opened> {
            self.opened.fetch_add(1, Ordering::Relaxed);
            self.tone.open("440", None)
        }
        fn fetch_whole(&self, _: &str) {
            if self.id() == sources::SERVER {
                self.fetches.store(true, Ordering::Relaxed);
            }
        }
        fn fetched(&self, _: &str) -> Option<sources::Fetched> {
            let (ended, tone) = (self.ended.clone(), self.tone.clone());
            self.fetches.load(Ordering::Relaxed).then(|| {
                Box::new(move || {
                    while ended.lock().unwrap().is_none() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let open: engine::Opener = Arc::new(move || tone.open("440", None));
                    (*ended.lock().unwrap())?.then_some(open)
                }) as sources::Fetched
            })
        }
    }

    /// A resolver whose library finds `song()` on a [`Fetching`] only.
    fn fetching(name: &str, fetches: bool) -> (LibraryResolver, Arc<Fetching>) {
        let source = Arc::new(Fetching {
            tone: Tone::new("yt", false),
            fetches: AtomicBool::new(fetches),
            opened: AtomicUsize::new(0),
            ended: Arc::default(),
        });
        let (resolver, library) = resolver(name);
        library.wrong_match(&song(), at("sc", "220"), true).unwrap();
        let resolver = LibraryResolver {
            sources: sources::Sources::offline(vec![source.clone()]),
            ..resolver
        };
        (resolver, source)
    }

    /// Opens `song()` as the engine does to preload it, and asks its
    /// observer: whether what plays would be metered.
    fn preload(resolver: &LibraryResolver) -> bool {
        let Ok(Playable::File(source, _)) = resolver.resolve(&song()) else {
            panic!("resolved")
        };
        let Source::Stream { open, observe, .. } = source else {
            panic!("a stream")
        };
        open().unwrap();
        observe.is_some_and(|observe| observe().is_some())
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let start = std::time::Instant::now();
        while !done() {
            assert!(start.elapsed().as_secs() < 10, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_fetched_song_has_its_gain_before_it_plays() {
        let (resolver, source) = fetching("fetched", true);
        resolver.measure(&[song()]);
        assert!(!preload(&resolver), "not metered again as it plays");
        assert!(!preload(&resolver), "opened again, still measured once");
        assert_eq!(gain(&resolver).track_gain, None, "still being fetched");
        *source.ended.lock().unwrap() = Some(true);
        until("measured", || resolver.measured());
        let early = gain(&resolver);
        assert_eq!(source.opened.load(Ordering::Relaxed), 2, "only to play");

        // As loud as what plays: the same as metered while playing.
        let (other, _) = fetching("fetched-played", false);
        play(&other, None);
        until("metered", || other.measured());
        assert!(early.track_gain.is_some() && early.track_peak.is_some());
        assert_eq!(early, gain(&other));
    }

    /// A resolver that finds `song()` first on a media server, which says
    /// `gain` of it. It is a [`Fetching`] that fetches only when told to:
    /// a real one's sign-in would go to the user's keyring.
    fn served(name: &str, gain: Option<f64>) -> (LibraryResolver, Arc<Fetching>) {
        let source = Arc::new(Fetching {
            tone: Tone::new("server", false),
            fetches: AtomicBool::new(false),
            opened: AtomicUsize::new(0),
            ended: Arc::new(Mutex::new(Some(true))),
        });
        let (resolver, library) = resolver(name);
        let served = library::catalog::CatalogTrack {
            title: Some("A".into()),
            artist: Some("Band".into()),
            musicbrainz_recording: Some("mb-a".into()),
            rg_track_gain: gain,
            ..Default::default()
        };
        library
            .set_server_songs("nd", &[("440".into(), served)])
            .unwrap();
        let resolver = LibraryResolver {
            pairing: Some(Pairing::in_memory()),
            sources: sources::Sources::offline(vec![source.clone()]),
            ..resolver
        };
        (resolver, source)
    }

    #[test]
    fn a_media_servers_song_has_its_gain_before_it_plays() {
        let (resolver, _source) = served("server-early", None);
        resolver.measure(&[song()]);
        assert!(!preload(&resolver), "measured from its file");
        until("measured", || resolver.measured());
        assert!(gain(&resolver).track_gain.is_some());
    }

    #[test]
    fn a_media_servers_song_is_read_as_it_plays_when_metered_or_not_asked_for() {
        let (resolver, source) = served("server-metered", None);
        let fetches = || source.fetches.load(Ordering::Relaxed);
        assert!(preload(&resolver), "ReplayGain off: metered as it plays");
        assert!(!fetches(), "and written nowhere");

        let pairing = resolver.pairing.clone().unwrap();
        pairing.set_metered(true);
        resolver.measure(&[song()]);
        assert!(preload(&resolver), "metered as it plays");
        assert!(!fetches());

        // The network is asked about when the song opens, not when it is queued.
        resolver.measure(&[song()]);
        pairing.set_metered(false);
        assert!(!preload(&resolver));
        assert!(fetches());
    }

    #[test]
    fn a_media_servers_own_gain_is_used_and_the_song_not_measured() {
        let (resolver, source) = served("server-tagged", Some(-7.25));
        assert_eq!(gain(&resolver).track_gain, Some(-7.25));
        resolver.measure(&[song()]);
        assert!(!preload(&resolver), "nothing to measure");
        assert!(!source.fetches.load(Ordering::Relaxed));
    }

    #[test]
    fn a_failed_fetch_keeps_no_loudness() {
        let (resolver, source) = fetching("fetch-failed", true);
        resolver.measure(&[song()]);
        assert!(!preload(&resolver), "to be measured from its file");
        *source.ended.lock().unwrap() = Some(false);
        until("given up: metered as it plays", || preload(&resolver));
        assert!(!resolver.measured());
        assert_eq!(gain(&resolver).track_gain, None);
    }

    #[test]
    fn a_fetched_song_is_measured_early_only_when_asked() {
        // ReplayGain off: the engine asks for no measurement.
        let (resolver, source) = fetching("unasked", true);
        *source.ended.lock().unwrap() = Some(true);
        assert!(preload(&resolver), "metered if it plays through");
        // Asked, but never opened (the rest of an album): nothing starts.
        resolver.measure(&[song()]);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!resolver.measured());
        assert_eq!(source.opened.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_song_read_as_it_plays_is_opened_only_to_play() {
        let (resolver, source) = fetching("as-it-plays", false);
        resolver.measure(&[song()]);
        assert!(preload(&resolver), "metered as it plays");
        std::thread::sleep(Duration::from_millis(200));
        assert!(!resolver.measured());
        assert_eq!(source.opened.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_linked_engine_s_copy_ranks_with_the_sources_and_fixes_sync_over() {
        use crate::files::tests::{library, tracks, until, wav};

        let (a, b) = (Pairing::in_memory(), Pairing::in_memory());
        for p in [&a, &b] {
            p.command(protocol::PairingCommand::SetInternet { allowed: false })
                .unwrap();
        }
        let (library_a, dir_a) = library("ranked-owner", &[("a.wav", wav(1))]).await;
        let (resolver, library_b) = resolver("ranked-b");
        library_a.set_device(a.engine_key()).unwrap();
        library_b.set_device(b.engine_key()).unwrap();
        b.link("A", a.engine_key(), &[]).unwrap();
        tokio::spawn(crate::links::run(
            b.clone(),
            0,
            Some(library_b.clone()),
            None,
        ));
        until("B bound", || b.iroh_port().is_some()).await;
        let at_b = format!("127.0.0.1:{}", b.iroh_port().unwrap());
        a.link("B", b.engine_key(), &[at_b]).unwrap();
        tokio::spawn(crate::links::run(
            a.clone(),
            0,
            Some(library_a.clone()),
            None,
        ));
        // Untagged, it is known by its hash alone, which comes after it does.
        until("A's hashed song on B", || {
            tracks(&library_b)
                .iter()
                .any(|t| t.keys.audio_hash.is_some())
        })
        .await;
        let track = tracks(&library_b).remove(0);
        let key = a.engine_key().to_owned();
        until("A on the LAN", || b.on_lan(&key)).await;

        // Found on two sources on A, which B hears of through the op log.
        library_a.add_match(&track, found("yt", "440")).unwrap();
        library_a.add_match(&track, found("sc", "220")).unwrap();
        until("A's matches on B", || {
            library_b.song_sources(&track).unwrap().len() == 2
        })
        .await;
        let resolver = LibraryResolver {
            pairing: Some(b.clone()),
            ..resolver
        };
        let plays_from = |resolver: &LibraryResolver| match resolver.resolve(&track) {
            Ok(Playable::File(source, _)) => source.name(),
            other => panic!("{other:?}"),
        };
        assert!(
            plays_from(&resolver).starts_with("remote:"),
            "the LAN first"
        );
        resolver.sources.set_ranking(Ranking {
            order: vec![SoundCloud, YouTube],
            mobile_data: MobileData::Stream,
        });
        assert_eq!(plays_from(&resolver), "sc:220");
        library_a
            .wrong_match(&track, at("sc", "220"), true)
            .unwrap();
        until("the fix on B", || plays_from(&resolver) == "yt:440").await;

        // B opens A's song: A measures it, and B has its gain from then on.
        let gain = |library: &Library| library.replay_gain(Path::new(&track.id));
        assert_eq!(gain(&library_b).track_gain, None);
        library_b.take_measured();
        // As its library has it: the temporary folder is a link on macOS.
        let file = dir_a.join("music").join("a.wav").canonicalize().unwrap();
        resolver.sources.set_ranking(Ranking::default());
        let Ok(Playable::File(Source::Stream { open, .. }, _)) = resolver.resolve(&track) else {
            panic!("streams from A");
        };
        let _playing = tokio::task::spawn_blocking(move || open())
            .await
            .unwrap()
            .unwrap();
        until("A's measurement on B", || {
            gain(&library_b).track_gain.is_some()
        })
        .await;
        assert!(library_b.take_measured(), "the engine is told");
        assert_eq!(gain(&library_b), library_a.replay_gain(&file));
        let _ = std::fs::remove_dir_all(dir_a);
    }

    #[test]
    fn a_source_s_song_plays_through_the_resolver() {
        let dir = std::env::temp_dir().join(format!("motif-resolver-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let resolver = LibraryResolver {
            library: None,
            pairing: None,
            sources: sources::Sources::open(&dir, vec![Arc::new(Tone::new("tone", false))]),
        };
        let track = TrackRef {
            source: "tone".into(),
            id: "440".into(),
            ..Default::default()
        };
        let Ok(Playable::File(source, _)) = resolver.resolve(&track) else {
            panic!("a tone plays");
        };
        let mut decoder = decoder::open(&source, &decoder::all()).unwrap();
        let mut samples = Vec::new();
        while decoder.decode(&mut samples).unwrap() {}
        assert_eq!((decoder.sample_rate(), samples.len()), (44_100, 2 * 44_100));
    }
}
