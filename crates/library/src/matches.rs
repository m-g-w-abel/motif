//! The streaming sources a song was found on (#372): every match with its
//! quality, score and when it was checked, plus "Wrong match" and "Pin this
//! source". All of it goes through the op log (sync.rs), so a song matched
//! or fixed on one engine is on every linked one without searching again.
//!
//! A song is known by its identity keys (audio hash, MusicBrainz recording,
//! ISRC; artist and title when it has none), so matches follow it to every
//! engine and every copy of it.

use protocol::{SongSource, SourceRef, StreamQuality, TrackRef};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{
    Error, Library, Result,
    sync::{self, Op, Track},
};

pub(crate) const SCHEMA: &str = "
    -- One row per source a song was found on, stored under `song` (its first
    -- identity key, see Song) with its keys to find it by. A song with no
    -- source has no row. `wrong` rows stay, so a search never brings back
    -- a match the user threw out. `quality` is JSON, `track` the op's Track.
    CREATE TABLE IF NOT EXISTS matches (
        song TEXT NOT NULL, hash TEXT, mb TEXT, isrc TEXT, tag TEXT,
        source TEXT NOT NULL CHECK (source != ''), id TEXT NOT NULL CHECK (id != ''),
        quality TEXT, score REAL NOT NULL, checked INTEGER NOT NULL,
        track TEXT NOT NULL, wrong INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (song, source, id)
    );
    CREATE INDEX IF NOT EXISTS matches_hash ON matches (hash);
    CREATE INDEX IF NOT EXISTS matches_mb ON matches (mb);
    CREATE INDEX IF NOT EXISTS matches_isrc ON matches (isrc);
    CREATE INDEX IF NOT EXISTS matches_tag ON matches (tag);
    -- The source pinned to each song, last writer wins (stamp `pin/<song>`).
    CREATE TABLE IF NOT EXISTS pins (
        song TEXT PRIMARY KEY, hash TEXT, mb TEXT, isrc TEXT, tag TEXT,
        source TEXT NOT NULL, id TEXT NOT NULL, track TEXT NOT NULL
    );";

/// Text that is never empty, such as a source's id and a song's id on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Named(String);

impl Named {
    pub fn new(text: impl Into<String>) -> Option<Self> {
        let text = text.into();
        (!text.trim().is_empty()).then_some(Self(text))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Named {
    type Error = String;
    fn try_from(text: String) -> std::result::Result<Self, String> {
        Self::new(text).ok_or_else(|| "can't be empty".into())
    }
}

impl From<Named> for String {
    fn from(named: Named) -> Self {
        named.0
    }
}

/// A song on a source: which source, and the song's id there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Where {
    pub source: Named,
    pub id: Named,
}

impl TryFrom<&SourceRef> for Where {
    type Error = Error;
    fn try_from(source: &SourceRef) -> Result<Self> {
        let named = |text: &str| {
            Named::new(text).ok_or_else(|| Error::Other("a source and its song need ids".into()))
        };
        Ok(Self {
            source: named(&source.source)?,
            id: named(&source.id)?,
        })
    }
}

/// A source a song was found on, as a search finds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Match {
    pub at: Where,
    pub quality: Option<StreamQuality>,
    /// How sure the match is, 0 to 1.
    pub score: f32,
    /// When it was found or checked (Unix seconds).
    pub checked: u64,
}

/// How a song is found: its identity keys, and the one it is stored under.
struct Song {
    key: String,
    hash: Option<String>,
    mb: Option<String>,
    isrc: Option<String>,
    tag: Option<String>,
}

impl Song {
    /// `None` for a track with nothing to know it by.
    fn of(track: &Track) -> Option<Self> {
        let some = |v: &Option<String>| v.clone().filter(|v| !v.trim().is_empty());
        let (hash, mb, isrc) = (
            some(&track.hash),
            some(&track.musicbrainz),
            some(&track.isrc),
        );
        let tag = match (some(&track.artist), some(&track.title)) {
            (Some(artist), Some(title)) => Some(format!(
                "{}\u{1f}{}",
                artist.trim().to_lowercase(),
                title.trim().to_lowercase()
            )),
            _ => None,
        };
        let key = None
            .or(hash.as_ref().map(|h| format!("hash:{h}")))
            .or(mb.as_ref().map(|m| format!("mb:{m}")))
            .or(isrc.as_ref().map(|i| format!("isrc:{i}")))
            .or(tag.as_ref().map(|t| format!("tag:{t}")))?;
        Some(Self {
            key,
            hash,
            mb,
            isrc,
            tag,
        })
    }

    /// SQL that is true for rows of this song, with its keys from `?1` on:
    /// any identity key, or the tags when it has none.
    const IS: &str = "(hash = ?1 OR mb = ?2 OR isrc = ?3
        OR (?1 IS NULL AND ?2 IS NULL AND ?3 IS NULL AND tag = ?4))";

    fn keys(&self) -> [&Option<String>; 4] {
        [&self.hash, &self.mb, &self.isrc, &self.tag]
    }
}

/// Why a song with nothing to know it by can't have a source.
pub(crate) fn unknowable() -> Error {
    Error::Other("a song needs a title and artist or an identity key".into())
}

/// Whether `track` has something to know it by, so a match can be kept for it.
pub(crate) fn knowable(track: &Track) -> bool {
    Song::of(track).is_some()
}

fn json<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| Error::Other(e.to_string()))
}

/// Whether `at` was thrown out for `song`.
fn wrong(conn: &Connection, song: &Song, at: &Where) -> Result<bool> {
    let [h, m, i, t] = song.keys();
    let found = conn
        .query_row(
            &format!(
                "SELECT 1 FROM matches WHERE {} AND source = ?5 AND id = ?6 AND wrong = 1",
                Song::IS
            ),
            params![h, m, i, t, at.source.as_str(), at.id.as_str()],
            |_| Ok(()),
        )
        .optional()?;
    Ok(found.is_some())
}

/// The sources `song` was found on, best first, each once; those thrown
/// out last.
fn listed(conn: &Connection, song: &Song) -> Result<Vec<SongSource>> {
    let [h, m, i, t] = song.keys();
    let pinned: Option<(String, String)> = conn
        .query_row(
            &format!(
                "SELECT source, id FROM pins JOIN stamps ON stamps.key = 'pin/' || pins.song
                 WHERE {} ORDER BY stamps.at DESC, stamps.device DESC LIMIT 1",
                Song::IS
            ),
            params![h, m, i, t],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let mut stmt = conn.prepare(&format!(
        "SELECT source, id, quality, max(score), max(checked), max(wrong) FROM matches m
         WHERE {is} GROUP BY source, id
         ORDER BY max(wrong), max(score) DESC, max(checked) DESC, source, id",
        is = Song::IS
    ))?;
    let rows = stmt
        .query_map(params![h, m, i, t], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, f64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, bool>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .map(|(source, id, quality, score, checked, wrong)| SongSource {
            pinned: !wrong && pinned.as_ref() == Some(&(source.clone(), id.clone())),
            wrong,
            source,
            id,
            quality: quality.and_then(|q| serde_json::from_str(&q).ok()),
            score: score as f32,
            checked: checked as u64,
        })
        .collect())
}

/// Applies a [`Op::Matched`], [`Op::WrongMatch`] or [`Op::Pin`]; whether
/// it changed anything.
pub(crate) fn apply(conn: &Connection, op: &Op, stamp: &sync::Stamp) -> Result<bool> {
    let (Op::Matched { track, .. } | Op::WrongMatch { track, .. } | Op::Pin { track, .. }) = op
    else {
        return Ok(false);
    };
    let Some(song) = Song::of(track) else {
        return Ok(false);
    };
    let [h, m, i, t] = song.keys();
    let track = json(track)?;
    Ok(match op {
        Op::Matched { found, .. } => {
            let key = format!(
                "match/{}/{}/{}",
                song.key,
                found.at.source.as_str(),
                found.at.id.as_str()
            );
            if !sync::wins(conn, &key, stamp)? {
                return Ok(false);
            }
            sync::set_stamp(conn, &key, stamp)?;
            // A match thrown out stays out (its `wrong`) till marked not wrong.
            conn.execute(
                "INSERT INTO matches (song, hash, mb, isrc, tag, source, id, quality, score, checked, track, wrong)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT (song, source, id) DO UPDATE
                 SET quality = ?8, score = ?9, checked = ?10, track = ?11",
                params![
                    song.key,
                    h,
                    m,
                    i,
                    t,
                    found.at.source.as_str(),
                    found.at.id.as_str(),
                    found.quality.as_ref().map(json).transpose()?,
                    found.score.clamp(0.0, 1.0) as f64,
                    found.checked as i64,
                    track,
                    wrong(conn, &song, &found.at)?
                ],
            )?;
            true
        }
        Op::WrongMatch { at, wrong, .. } => {
            let (source, id) = (at.source.as_str(), at.id.as_str());
            let key = format!("wrong/{}/{source}/{id}", song.key);
            if !sync::wins(conn, &key, stamp)? {
                return Ok(false);
            }
            sync::set_stamp(conn, &key, stamp)?;
            let marked = conn.execute(
                &format!(
                    "UPDATE matches SET wrong = ?7 WHERE {} AND source = ?5 AND id = ?6",
                    Song::IS
                ),
                params![h, m, i, t, source, id, wrong],
            )?;
            if marked == 0 && *wrong {
                // Thrown out before it came here: kept so it never does.
                conn.execute(
                    "INSERT OR REPLACE INTO matches (song, hash, mb, isrc, tag, source, id, score, checked, track, wrong)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, 0, ?8, 1)",
                    params![song.key, h, m, i, t, source, id, track],
                )?;
            }
            true
        }
        Op::Pin { at, .. } => {
            let key = format!("pin/{}", song.key);
            if !sync::wins(conn, &key, stamp)? {
                return Ok(false);
            }
            sync::set_stamp(conn, &key, stamp)?;
            conn.execute("DELETE FROM pins WHERE song = ?1", [&song.key])?;
            if let Some(at) = at {
                conn.execute(
                    "INSERT INTO pins (song, hash, mb, isrc, tag, source, id, track)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        song.key,
                        h,
                        m,
                        i,
                        t,
                        at.source.as_str(),
                        at.id.as_str(),
                        track
                    ],
                )?;
            }
            true
        }
        _ => false,
    })
}

/// What the library holds of matches and pins as ops, for the first sync.
pub(crate) fn seed(conn: &Connection) -> Result<Vec<Op>> {
    let parse = |track: &str| -> Result<Track> {
        serde_json::from_str(track).map_err(|e| Error::Other(e.to_string()))
    };
    let named = |s: String| Named::new(s).ok_or_else(|| Error::Other("an empty source id".into()));
    let mut ops = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT track, source, id, quality, score, checked, wrong FROM matches ORDER BY rowid",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, f64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, bool>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (track, source, id, quality, score, checked, wrong) in rows {
        let (track, at) = (
            parse(&track)?,
            Where {
                source: named(source)?,
                id: named(id)?,
            },
        );
        // A match thrown out before it was found (checked 0) is only that.
        if !wrong || checked > 0 {
            let found = Match {
                at: at.clone(),
                quality: quality.and_then(|q| serde_json::from_str(&q).ok()),
                score: score as f32,
                checked: checked as u64,
            };
            ops.push(Op::Matched {
                track: track.clone(),
                found,
            });
        }
        if wrong {
            ops.push(Op::WrongMatch {
                track,
                at,
                wrong: true,
            });
        }
    }
    let mut stmt = conn.prepare("SELECT track, source, id FROM pins")?;
    let pins = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (track, source, id) in pins {
        let at = Some(Where {
            source: named(source)?,
            id: named(id)?,
        });
        ops.push(Op::Pin {
            track: parse(&track)?,
            at,
        });
    }
    Ok(ops)
}

impl Library {
    /// Tells clients and linked engines (links.rs) when a song's sources changed.
    fn changed(&self, changed: bool) {
        if changed {
            self.shared.update(|s| s.sources += 1);
        }
    }

    /// The sources `track` was found on, best match first, the pinned one
    /// marked; thrown-out matches last, marked.
    pub fn song_sources(&self, track: &TrackRef) -> Result<Vec<SongSource>> {
        match Song::of(&track.into()) {
            Some(song) => listed(&self.db(), &song),
            None => Ok(Vec::new()),
        }
    }

    /// Keeps that `track` was found as `found`, or that it was checked
    /// again. Whether that was news: a match thrown out stays out (till
    /// marked not wrong), and one already kept as it is logs nothing.
    pub fn add_match(&self, track: &TrackRef, found: Match) -> Result<bool> {
        let track = Track::from(track);
        let Some(song) = Song::of(&track) else {
            return Err(unknowable());
        };
        let conn = self.db();
        let tx = crate::db::write_tx(&conn)?;
        let same = listed(&tx, &song)?.iter().any(|s| {
            (s.source.as_str(), s.id.as_str()) == (found.at.source.as_str(), found.at.id.as_str())
                && s.quality == found.quality
                && s.score == found.score.clamp(0.0, 1.0)
                && s.checked >= found.checked
        });
        let done = !same
            && !wrong(&tx, &song, &found.at)?
            && sync::record(&tx, &self.device(), Op::Matched { track, found }, None)?;
        tx.commit()?;
        drop(conn);
        self.changed(done);
        Ok(done)
    }

    /// "Wrong match": `at` never plays `track` again, here or on linked
    /// engines; with `wrong` false ("Not wrong"), it may again. Safe to repeat.
    pub fn wrong_match(&self, track: &TrackRef, at: Where, wrong: bool) -> Result<bool> {
        let track = Track::from(track);
        let Some(song) = Song::of(&track) else {
            return Ok(false);
        };
        let conn = self.db();
        let tx = crate::db::write_tx(&conn)?;
        let op = Op::WrongMatch { track, at, wrong };
        let Op::WrongMatch { at, .. } = &op else {
            unreachable!()
        };
        // Taking back what isn't thrown out changes nothing, so logs nothing.
        let done =
            self::wrong(&tx, &song, at)? != wrong && sync::record(&tx, &self.device(), op, None)?;
        tx.commit()?;
        drop(conn);
        self.changed(done);
        Ok(done)
    }

    /// "Pin this source": `at`, one of the song's sources, plays it ahead of
    /// the order; `None` unpins. Safe to repeat.
    pub fn pin_source(&self, track: &TrackRef, at: Option<Where>) -> Result<bool> {
        let track = Track::from(track);
        let Some(song) = Song::of(&track) else {
            return Err(Error::Other("not a song this library knows".into()));
        };
        let conn = self.db();
        let tx = crate::db::write_tx(&conn)?;
        let sources = listed(&tx, &song)?;
        let is = |s: &SongSource, at: &Where| {
            (s.source.as_str(), s.id.as_str()) == (at.source.as_str(), at.id.as_str())
        };
        if let Some(at) = &at
            && !sources.iter().any(|s| is(s, at) && !s.wrong)
        {
            return Err(Error::Other(format!(
                "{} isn't one of this song's sources",
                at.source.as_str()
            )));
        }
        let now = sources.iter().find(|s| s.pinned);
        let same = match (&at, now) {
            (Some(at), Some(now)) => is(now, at),
            (None, None) => true,
            _ => false,
        };
        let done = !same && sync::record(&tx, &self.device(), Op::Pin { track, at }, None)?;
        tx.commit()?;
        drop(conn);
        self.changed(done);
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use protocol::TrackKeys;

    use super::*;
    use crate::sync::tests::{engine, meet};

    fn song(hash: &str) -> TrackRef {
        TrackRef {
            source: "local".into(),
            id: format!("/{hash}.flac"),
            keys: TrackKeys {
                audio_hash: Some(hash.into()),
                musicbrainz_recording: Some(format!("mb-{hash}")),
                isrc: None,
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

    fn found(source: &str, id: &str, score: f32) -> Match {
        Match {
            at: at(source, id),
            quality: Some(StreamQuality::Lossy { kbps: 160 }),
            score,
            checked: 1_000,
        }
    }

    /// Each source's id, and `p` pinned, `w` wrong or ` `.
    fn ids(sources: &[SongSource]) -> Vec<(&str, char)> {
        sources
            .iter()
            .map(|s| {
                (
                    s.id.as_str(),
                    if s.pinned {
                        'p'
                    } else if s.wrong {
                        'w'
                    } else {
                        ' '
                    },
                )
            })
            .collect()
    }

    #[test]
    fn a_source_needs_an_id_and_a_song_something_to_know_it_by() {
        assert!(Named::new("  ").is_none());
        assert!(serde_json::from_str::<Where>(r#"{"source":"youtube","id":""}"#).is_err());
        let phone = engine("needs");
        let nothing = TrackRef::default();
        assert!(
            phone
                .library
                .add_match(&nothing, found("yt", "x", 1.0))
                .is_err()
        );
        assert!(phone.library.song_sources(&nothing).unwrap().is_empty());
        let empty = SourceRef {
            source: "yt".into(),
            id: "".into(),
        };
        assert!(Where::try_from(&empty).is_err());
    }

    #[test]
    fn matches_are_listed_best_first_and_kept_once() {
        let phone = engine("listed");
        let a = song("h1");
        assert!(
            phone
                .library
                .add_match(&a, found("yt", "low", 0.5))
                .unwrap()
        );
        assert!(
            phone
                .library
                .add_match(&a, found("sc", "high", 0.9))
                .unwrap()
        );
        assert!(
            !phone
                .library
                .add_match(&a, found("sc", "high", 0.9))
                .unwrap(),
            "nothing new"
        );
        assert_eq!(
            ids(&phone.library.song_sources(&a).unwrap()),
            [("high", ' '), ("low", ' ')]
        );
        // The same song known by its MusicBrainz recording alone finds them too.
        let by_mb = TrackRef {
            keys: TrackKeys {
                musicbrainz_recording: Some("mb-h1".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(phone.library.song_sources(&by_mb).unwrap().len(), 2);
        assert!(phone.library.song_sources(&song("h2")).unwrap().is_empty());
    }

    #[test]
    fn matches_pins_and_wrong_matches_sync_to_linked_engines() {
        let (phone, desktop, laptop) = (engine("phone"), engine("desktop"), engine("laptop"));
        let a = song("h1");
        phone
            .library
            .add_match(&a, found("yt", "one", 0.9))
            .unwrap();
        phone
            .library
            .add_match(&a, found("yt", "two", 0.8))
            .unwrap();
        meet(&phone, &desktop);
        assert_eq!(
            ids(&desktop.library.song_sources(&a).unwrap()),
            [("one", ' '), ("two", ' ')]
        );

        // Fixed on the desktop: "one" was the wrong song, "two" is pinned.
        assert!(
            desktop
                .library
                .wrong_match(&a, at("yt", "one"), true)
                .unwrap()
        );
        assert!(
            !desktop
                .library
                .wrong_match(&a, at("yt", "one"), true)
                .unwrap(),
            "safe to repeat"
        );
        assert!(
            desktop
                .library
                .pin_source(&a, Some(at("yt", "two")))
                .unwrap()
        );
        assert!(
            !desktop
                .library
                .pin_source(&a, Some(at("yt", "two")))
                .unwrap()
        );
        assert!(
            desktop
                .library
                .pin_source(&a, Some(at("yt", "one")))
                .is_err(),
            "thrown out"
        );
        // Meanwhile the phone searched again and found "one" once more.
        phone
            .library
            .add_match(&a, found("yt", "one", 0.95))
            .unwrap();
        meet(&desktop, &laptop);
        meet(&phone, &desktop);
        meet(&desktop, &laptop);
        for engine in [&phone, &desktop, &laptop] {
            assert_eq!(
                ids(&engine.library.song_sources(&a).unwrap()),
                [("two", 'p'), ("one", 'w')],
                "{}",
                engine.name
            );
            assert!(
                !engine
                    .library
                    .add_match(&a, found("yt", "one", 1.0))
                    .unwrap(),
                "it stays out"
            );
        }

        // The last pin wins everywhere.
        laptop.library.pin_source(&a, None).unwrap();
        meet(&laptop, &desktop);
        meet(&desktop, &phone);
        assert_eq!(
            ids(&phone.library.song_sources(&a).unwrap()),
            [("two", ' '), ("one", 'w')]
        );
    }

    #[test]
    fn matches_made_before_sync_sync_too() {
        let (phone, desktop) = (crate::sync::tests::unnamed("phone"), engine("desktop"));
        let a = song("h1");
        phone
            .library
            .add_match(&a, found("yt", "one", 0.9))
            .unwrap();
        phone
            .library
            .add_match(&a, found("yt", "two", 0.8))
            .unwrap();
        phone
            .library
            .wrong_match(&a, at("yt", "one"), true)
            .unwrap();
        phone.library.pin_source(&a, Some(at("yt", "two"))).unwrap();
        phone.library.set_device("phone").unwrap();
        meet(&phone, &desktop);
        assert_eq!(
            ids(&desktop.library.song_sources(&a).unwrap()),
            [("two", 'p'), ("one", 'w')]
        );
    }

    /// Whether `engine` has "one" thrown out for `song("h1")`.
    fn one_is_wrong(engine: &crate::sync::tests::Engine) -> bool {
        let sources = engine.library.song_sources(&song("h1")).unwrap();
        sources.iter().any(|s| s.id == "one" && s.wrong)
    }

    #[test]
    fn a_wrong_match_taken_back_syncs_and_the_last_word_wins() {
        let (phone, desktop) = (engine("phone"), engine("desktop"));
        let a = song("h1");
        phone
            .library
            .add_match(&a, found("yt", "one", 0.9))
            .unwrap();
        meet(&phone, &desktop);
        // Wrong on the desktop, taken back on the phone, wrong again on the desktop.
        for (engine, wrong) in [(&desktop, true), (&phone, false), (&desktop, true)] {
            assert!(
                engine
                    .library
                    .wrong_match(&a, at("yt", "one"), wrong)
                    .unwrap()
            );
            meet(&phone, &desktop);
            assert_eq!(
                (one_is_wrong(&phone), one_is_wrong(&desktop)),
                (wrong, wrong)
            );
        }
        assert!(
            !phone
                .library
                .wrong_match(&a, at("yt", "one"), true)
                .unwrap(),
            "no news"
        );

        // Apart, both change it: the later word wins on both, whichever hears first.
        for (first, then) in [(&phone, &desktop), (&desktop, &phone)] {
            first
                .library
                .wrong_match(&a, at("yt", "one"), false)
                .unwrap();
            meet(&phone, &desktop);
            first
                .library
                .wrong_match(&a, at("yt", "one"), true)
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
            then.library.wrong_match(&a, at("yt", "one"), true).unwrap();
            then.library
                .wrong_match(&a, at("yt", "one"), false)
                .unwrap();
            meet(then, first);
            assert!(!one_is_wrong(&phone) && !one_is_wrong(&desktop));
        }

        // Taken back, a later search may bring it back, and it plays again.
        desktop
            .library
            .wrong_match(&a, at("yt", "one"), false)
            .unwrap();
        assert!(
            desktop
                .library
                .add_match(&a, found("yt", "one", 0.97))
                .unwrap()
        );
        meet(&desktop, &phone);
        let sources = phone.library.song_sources(&a).unwrap();
        assert_eq!(ids(&sources), [("one", ' ')]);
        assert_eq!(sources[0].score, 0.97);
    }
}
