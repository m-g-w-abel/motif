//! Songs a source streams, added to the library (#376): rows of `tracks`
//! without a file, at `stream:<source>:<id>`, held by [`STREAM`]. Adding one
//! is a library change like any other: an op (sync.rs), so it is on every
//! linked engine, with a match (matches.rs) that plays it there.

use protocol::StreamedSong;
use rusqlite::{Connection, OptionalExtension};

use crate::{
    Error, Library, Match, Named, Result, Where,
    catalog::CatalogTrack,
    sync::{self, Op, Track},
};

/// The `device` of streamed songs' rows.
pub(crate) const STREAM: &str = "stream";

/// The path of the library song streamed from `at`.
fn path(at: &Where) -> String {
    format!("{STREAM}:{}:{}", at.source.as_str(), at.id.as_str())
}

/// A streamed song of one source, as [`Library::streamed_from`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub art: Option<String>,
}

/// Where the library song at `path` streams from, if it is a streamed one.
pub(crate) fn at(path: &str) -> Option<Where> {
    let (source, id) = path.strip_prefix("stream:")?.split_once(':')?;
    Some(Where {
        source: Named::new(source)?,
        id: Named::new(id)?,
    })
}

/// The engine that last added a streamed song showing artwork `key`, which
/// fetched it then; `None` if that is this one (its log `own`) or none.
pub(crate) fn art_owner(conn: &Connection, key: &str, own: &str) -> Option<String> {
    let path: String = conn
        .query_row(
            "SELECT path FROM tracks WHERE art = ?1 AND device = ?2 LIMIT 1",
            [key, STREAM],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()?;
    let at = at(&path)?;
    let log: String = conn
        .query_row(
            "SELECT device FROM stamps WHERE key = ?1",
            [stamp_key(&at)],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()?;
    // A log is its engine's key, and since #363 `@` when it began.
    let engine = log.split('@').next()?;
    (log != own && engine != own.split('@').next()?).then(|| engine.to_owned())
}

fn stamp_key(at: &Where) -> String {
    format!("stream/{}/{}", at.source.as_str(), at.id.as_str())
}

/// Applies an [`Op::Streamed`]; whether it changed anything. Last writer wins.
pub(crate) fn apply(
    conn: &Connection,
    at: &Where,
    track: Option<&CatalogTrack>,
    stamp: &sync::Stamp,
) -> Result<bool> {
    let key = stamp_key(at);
    if !sync::wins(conn, &key, stamp)? {
        return Ok(false);
    }
    sync::set_stamp(conn, &key, stamp)?;
    let path = path(at);
    Ok(match track {
        Some(track) => {
            crate::catalog::upsert(conn, &path, STREAM, track)?;
            // Its copy here still goes by it (downloads.rs).
            conn.execute(
                "UPDATE tracks SET audio_hash = path
                 WHERE path = ?1 AND path IN (SELECT source FROM downloads)",
                [&path],
            )?;
            true
        }
        None => {
            // Its plays become those of the file or copy that took its place, if any.
            if let Some(held) =
                sync::track_at(conn, &path)?.and_then(|t| sync::locate_held(conn, &t))
            {
                conn.execute(
                    "UPDATE OR IGNORE plays SET track_path = ?2, hash = ?3
                     WHERE track_path = ?1 OR hash = ?1",
                    rusqlite::params![path, held, sync::hash_of(conn, &held)?],
                )?;
            }
            conn.execute(
                "DELETE FROM tracks WHERE path = ?1 AND device = ?2",
                [&path, STREAM],
            )? > 0
        }
    })
}

/// The playlist entry a retired streamed song's entry `item` becomes: the
/// same on every engine, so engines that retire it at once add it once.
fn held_item(item: &str) -> String {
    format!("{item}+held")
}

/// Retires every streamed song that a file here or a linked engine's copy
/// now holds (a scan or a sync found it): its favourite, rating and
/// playlist entries go to that song, through synced ops, and its plays with
/// it. Safe to repeat.
pub(crate) fn retire(conn: &Connection, shared: &crate::Shared) -> Result<()> {
    let device = shared.device.lock().unwrap().clone();
    let mut retired = false;
    {
        let tx = crate::db::write_tx(conn)?;
        let paths: Vec<String> = tx
            .prepare("SELECT path FROM tracks WHERE device = ?1")?
            .query_map([STREAM], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for path in paths {
            let (Some(at), Some(track)) = (at(&path), sync::track_at(&tx, &path)?) else {
                continue;
            };
            let Some(held) = sync::locate_held(&tx, &track) else {
                continue;
            };
            let Some(found) = sync::track_at(&tx, &held)? else {
                continue;
            };
            let marks = crate::ratings::marks(&tx, &path)?;
            let theirs = crate::ratings::marks(&tx, found.hash.as_deref().unwrap_or(&held))?;
            let entries: Vec<(String, String, f64)> = tx
                .prepare(
                    "SELECT playlist, item, pos FROM playlist_items WHERE file = ?1 OR hash = ?1",
                )?
                .query_map([&path], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut ops = vec![Op::Streamed { at, track: None }];
            if marks.favourite && !theirs.favourite {
                let track = found.clone();
                ops.push(Op::Favourite { track, on: true });
            }
            if marks.rating.is_some() && theirs.rating.is_none() {
                let track = found.clone();
                ops.push(Op::Rating {
                    track,
                    rating: marks.rating,
                });
            }
            for (playlist, item, pos) in entries {
                let (to, track) = (playlist.clone(), found.clone());
                ops.push(Op::Add {
                    playlist: to,
                    item: held_item(&item),
                    track,
                    pos,
                });
                ops.push(Op::Remove { playlist, item });
            }
            for op in ops {
                sync::record(&tx, &device, op, Some(&held))?;
            }
            crate::downloads::source_retired(&tx, &path, &held, found.hash.as_deref())?;
            retired = true;
        }
        tx.commit()?;
    }
    if retired {
        shared.update(|s| {
            s.revision += 1;
            s.playlists += 1;
            s.ratings += 1;
        });
    }
    Ok(())
}

impl Library {
    /// Adds `songs` to the library as streamed songs, each with its source
    /// as a match. Songs the library has (a file, a linked engine's or one
    /// added before) are left out. The library's path of each, in order.
    pub fn add_streamed(&self, songs: &[StreamedSong]) -> Result<Vec<String>> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let device = self.device();
        let mut added = false;
        let mut paths = Vec::with_capacity(songs.len());
        {
            let conn = self.db();
            let tx = crate::db::write_tx(&conn)?;
            for song in songs {
                let t = &song.track;
                let named = |text: &str| {
                    Named::new(text)
                        .filter(|_| t.source != "local")
                        .ok_or_else(|| {
                            Error::Other("a streamed song needs its source and id".into())
                        })
                };
                let at = Where {
                    source: named(&t.source)?,
                    id: named(&t.id)?,
                };
                let found = Track::from(t);
                if !crate::matches::knowable(&found) {
                    return Err(crate::matches::unknowable());
                }
                if let Some(held) = sync::locate(&tx, &found) {
                    paths.push(held);
                    continue;
                }
                paths.push(path(&at));
                // Added before under another name (an album page's is
                // MusicBrainz's, a playlist's the site's): it keeps its tags.
                if sync::track_at(&tx, &path(&at))?.is_some() {
                    continue;
                }
                let track = CatalogTrack {
                    title: t.title.clone(),
                    artist: t.artist.clone(),
                    album: t.album.clone(),
                    album_artist: song.album_artist.clone(),
                    track_no: song.track_no,
                    duration_ms: t.duration_ms,
                    musicbrainz_recording: t.keys.musicbrainz_recording.clone(),
                    isrc: t.keys.isrc.clone(),
                    art: t.art.clone(),
                    added: Some(now as i64),
                    ..Default::default()
                };
                let matched = Match {
                    at: at.clone(),
                    quality: None,
                    score: 1.0,
                    checked: now,
                };
                let op = Op::Streamed {
                    at,
                    track: Some(Box::new(track)),
                };
                sync::record(&tx, &device, op, None)?;
                sync::record(
                    &tx,
                    &device,
                    Op::Matched {
                        track: found,
                        found: matched,
                    },
                    None,
                )?;
                added = true;
            }
            tx.commit()?;
        }
        if added {
            self.shared.update(|s| {
                s.revision += 1;
                s.sources += 1;
            });
        }
        Ok(paths)
    }

    /// Retires every streamed song that a file here or a linked engine's copy
    /// now holds ([`retire`]). Safe to repeat.
    pub(crate) fn retire_streamed(&self) -> Result<()> {
        retire(&self.db(), &self.shared)
    }

    /// The streamed songs of `source` in the library, as (id, title, artist,
    /// art key) by title.
    pub fn streamed_from(&self, source: &str) -> Result<Vec<Listed>> {
        let conn = self.db();
        let prefix = format!("{STREAM}:{source}:");
        let mut rows = conn.prepare(
            "SELECT path, coalesce(title, ''), coalesce(artist, ''), art FROM tracks
             WHERE device = ?1 AND substr(path, 1, ?2) = ?3 ORDER BY lower(title)",
        )?;
        let rows = rows.query_map(
            rusqlite::params![STREAM, prefix.len() as i64, prefix],
            |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        Ok(rows
            .filter_map(|r| r.ok())
            .filter_map(|(path, title, artist, art)| {
                Some(Listed {
                    id: at(&path)?.id.as_str().to_owned(),
                    title,
                    artist,
                    art,
                })
            })
            .collect())
    }

    /// Takes the streamed songs at `paths` out of the library; other paths
    /// are left alone, and so are songs with a download here till that is
    /// removed. Safe to repeat.
    pub fn remove_streamed(&self, paths: &[String]) -> Result<()> {
        let device = self.device();
        let mut removed = false;
        {
            let conn = self.db();
            let tx = crate::db::write_tx(&conn)?;
            for at in paths.iter().filter_map(|p| at(p)) {
                let held = tx
                    .query_row(
                        "SELECT 1 FROM tracks WHERE path = ?1 AND device = ?2
                         AND path NOT IN (SELECT source FROM downloads)",
                        [&path(&at), STREAM],
                        |_| Ok(()),
                    )
                    .is_ok();
                if held {
                    removed |= sync::record(&tx, &device, Op::Streamed { at, track: None }, None)?;
                }
            }
            tx.commit()?;
        }
        if removed {
            self.shared.update(|s| s.revision += 1);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use protocol::{LibraryQuery, LibraryTrack, QueryResult, TrackFilter, TrackKeys, TrackRef};

    use super::*;
    use crate::sync::tests::{Engine, engine, meet};

    fn song(id: &str, title: &str, track_no: u32) -> StreamedSong {
        StreamedSong {
            track: TrackRef {
                source: "youtube".into(),
                id: id.into(),
                keys: TrackKeys {
                    musicbrainz_recording: Some(format!("mb-{id}")),
                    ..Default::default()
                },
                title: Some(title.into()),
                artist: Some("Stream Band".into()),
                album: Some("Online".into()),
                duration_ms: Some(200_000),
                art: None,
            },
            album_artist: Some("Stream Band".into()),
            track_no: Some(track_no),
        }
    }

    fn tracks(engine: &Engine) -> Vec<LibraryTrack> {
        let QueryResult::Tracks { tracks, .. } = engine
            .library
            .query(LibraryQuery::Tracks {
                search: Some("Stream".into()),
                sort: vec![],
                filter: TrackFilter::default(),
                offset: 0,
                limit: 100,
            })
            .unwrap()
        else {
            panic!()
        };
        tracks
    }

    fn ids(engine: &Engine) -> Vec<String> {
        tracks(engine).into_iter().map(|t| t.track.id).collect()
    }

    #[test]
    fn an_added_song_is_a_library_song_without_a_file_in_album_order() {
        let a = engine("a");
        let added = a
            .library
            .add_streamed(&[song("v2", "Second", 2), song("v1", "First", 1)])
            .unwrap();
        assert_eq!(added, ["stream:youtube:v2", "stream:youtube:v1"]);
        let tracks = tracks(&a);
        assert_eq!(
            tracks
                .iter()
                .map(|t| t.track.id.as_str())
                .collect::<Vec<_>>(),
            ["stream:youtube:v1", "stream:youtube:v2"]
        );
        let first = &tracks[0];
        assert_eq!(first.track.title.as_deref(), Some("First"));
        assert_eq!(first.album_artist.as_deref(), Some("Stream Band"));
        assert_eq!(first.track_no, Some(1));
        // No engine holds it: it isn't another device's song.
        assert!(first.devices.is_empty());
        // What plays it: its source.
        let sources = a.library.song_sources(&first.track).unwrap();
        assert_eq!(
            sources
                .iter()
                .map(|s| (s.source.as_str(), s.id.as_str()))
                .collect::<Vec<_>>(),
            [("youtube", "v1")]
        );
    }

    #[test]
    fn an_album_says_whether_it_holds_streamed_songs() {
        let a = engine("a");
        a.library.add_streamed(&[song("v1", "First", 1)]).unwrap();
        let QueryResult::Albums { albums, .. } = a
            .library
            .query(LibraryQuery::Albums {
                search: None,
                artist: None,
                sort: vec![],
                filter: TrackFilter::default(),
                offset: 0,
                limit: 100,
            })
            .unwrap()
        else {
            panic!()
        };
        let streamed: Vec<(&str, bool, bool)> = albums
            .iter()
            .map(|a| (a.title.as_str(), a.streamed, a.here))
            .collect();
        assert!(streamed.contains(&("Online", true, false)));
        // The files' albums hold no streamed songs.
        assert!(
            streamed
                .iter()
                .filter(|a| a.0 != "Online")
                .all(|a| !a.1 && a.2)
        );
        assert!(streamed.len() > 1);
    }

    #[test]
    fn adding_again_or_a_song_already_held_adds_nothing_and_says_where_it_is() {
        let a = engine("a");
        a.library.add_streamed(&[song("v1", "First", 1)]).unwrap();
        assert_eq!(
            a.library.add_streamed(&[song("v1", "First", 1)]).unwrap(),
            ["stream:youtube:v1"]
        );
        // The same recording on another source.
        let mut again = song("other", "First", 1);
        again.track.source = "soundcloud".into();
        again.track.keys.musicbrainz_recording = Some("mb-v1".into());
        assert_eq!(
            a.library.add_streamed(&[again]).unwrap(),
            ["stream:youtube:v1"]
        );
        // A file here, found by its tags (sync.rs's engines hold Band's "A").
        let mut held = song("a", "A", 1);
        held.track.artist = Some("Band".into());
        held.track.keys = TrackKeys::default();
        held.track.duration_ms = Some(1000);
        let at = a.library.add_streamed(&[held]).unwrap();
        assert!(at.len() == 1 && at[0].ends_with(".flac"), "{at:?}");
        assert_eq!(ids(&a), ["stream:youtube:v1"]);
    }

    #[test]
    fn added_songs_go_in_a_playlist_by_the_paths_answered() {
        let a = engine("a");
        let songs = vec![song("v2", "Second", 2), song("v1", "First", 1)];
        // Sent again, as a client that lost the answer does.
        for _ in 0..2 {
            let added = LibraryQuery::AddStreamed {
                songs: songs.clone(),
            };
            let QueryResult::Added { paths } = a.library.query(added).unwrap() else {
                panic!()
            };
            let (id, name) = ("p".into(), "Mix".into());
            let made = LibraryQuery::CreatePlaylist { id, name, paths };
            a.library.query(made).unwrap();
        }
        let of = LibraryQuery::PlaylistTracks { id: "p".into() };
        let QueryResult::PlaylistTracks { entries } = a.library.query(of).unwrap() else {
            panic!()
        };
        let titles: Vec<_> = (entries.iter())
            .map(|e| e.track.track.title.as_deref().unwrap())
            .collect();
        assert_eq!(titles, ["Second", "First"]);
    }

    #[test]
    fn a_file_or_a_song_without_its_id_is_refused() {
        let a = engine("a");
        let mut local = song("/a.flac", "A", 1);
        local.track.source = "local".into();
        assert!(a.library.add_streamed(&[local]).is_err());
        assert!(a.library.add_streamed(&[song(" ", "A", 1)]).is_err());
        // Nothing to know it by, so nothing would ever play it.
        let mut nameless = song("v9", "A", 1);
        nameless.track.keys = TrackKeys::default();
        nameless.track.artist = None;
        let err = a.library.add_streamed(&[nameless]).unwrap_err();
        assert!(err.to_string().contains("title and artist"), "{err}");
        assert!(ids(&a).is_empty());
    }

    fn station(id: &str, name: &str) -> StreamedSong {
        StreamedSong {
            track: TrackRef {
                source: "radio".into(),
                id: id.into(),
                title: Some(name.into()),
                artist: Some("Stream Land".into()),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn favourite_stations_are_the_streamed_songs_of_the_radio_source_and_sync() {
        let (a, b) = (engine("a"), engine("b"));
        a.library
            .add_streamed(&[
                station("s2", "Zed FM"),
                station("s1", "alpha radio"),
                song("v1", "First", 1),
            ])
            .unwrap();
        let listed = |e: &Engine| e.library.streamed_from("radio").unwrap();
        let expected = [
            Listed {
                id: "s1".into(),
                title: "alpha radio".into(),
                artist: "Stream Land".into(),
                art: None,
            },
            Listed {
                id: "s2".into(),
                title: "Zed FM".into(),
                artist: "Stream Land".into(),
                art: None,
            },
        ];
        // By name, and no other source's songs.
        assert_eq!(listed(&a), expected);
        // On a linked engine too, which plays it from its source.
        meet(&a, &b);
        assert_eq!(listed(&b), expected);
        a.library
            .remove_streamed(&["stream:radio:s2".into()])
            .unwrap();
        meet(&a, &b);
        assert_eq!(listed(&b).len(), 1);
    }

    #[test]
    fn added_songs_sync_play_and_go_in_playlists_on_linked_engines() {
        let (a, b) = (engine("a"), engine("b"));
        a.library.add_streamed(&[song("v1", "First", 1)]).unwrap();
        a.library
            .query(LibraryQuery::CreatePlaylist {
                id: "p".into(),
                name: "Mix".into(),
                paths: vec!["stream:youtube:v1".into()],
            })
            .unwrap();
        a.library
            .set_favourite(&["stream:youtube:v1".into()], true)
            .unwrap();
        meet(&a, &b);
        let there = tracks(&b);
        assert_eq!(there.len(), 1);
        assert_eq!(there[0].track.id, "stream:youtube:v1");
        assert!(there[0].favourite);
        let sources = b.library.song_sources(&there[0].track).unwrap();
        assert_eq!(sources[0].id, "v1");
        let QueryResult::PlaylistTracks { entries } = b
            .library
            .query(LibraryQuery::PlaylistTracks { id: "p".into() })
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].track.track.id, "stream:youtube:v1");
    }

    #[test]
    fn a_removed_song_goes_everywhere_and_files_are_left_alone() {
        let (a, b) = (engine("a"), engine("b"));
        a.library.add_streamed(&[song("v1", "First", 1)]).unwrap();
        meet(&a, &b);
        b.library
            .remove_streamed(&["stream:youtube:v1".into(), "/b/A.flac".into()])
            .unwrap();
        b.library
            .remove_streamed(&["stream:youtube:v1".into()])
            .unwrap();
        meet(&a, &b);
        assert!(ids(&a).is_empty());
        assert!(ids(&b).is_empty());
        let all = |e: &Engine| {
            e.library
                .db()
                .query_row("SELECT count(*) FROM tracks", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        assert_eq!(all(&b), 4);
        // Added again after, it is back.
        a.library.add_streamed(&[song("v1", "First", 1)]).unwrap();
        meet(&a, &b);
        assert_eq!(ids(&b), ["stream:youtube:v1"]);
    }

    #[test]
    fn a_linked_engine_asks_the_one_that_added_a_song_for_its_cover() {
        let (a, b) = (engine("a"), engine("b"));
        let key = "0123456789abcdef0123456789abcdef";
        let mut with_art = song("v1", "First", 1);
        with_art.track.art = Some(key.into());
        a.library.add_streamed(&[with_art]).unwrap();
        // The adding engine has it already (the server fetches it as it adds).
        a.library.save_remote_art(key, PNG).unwrap();
        assert_eq!(a.library.art_owner(key), None);
        meet(&a, &b);
        assert_eq!(b.library.art_owner(key).as_deref(), Some("a"));
    }

    /// The smallest PNG: one transparent pixel.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn a_played_streamed_song_is_scrobbled() {
        let a = engine("a");
        a.library.add_streamed(&[song("v1", "First", 1)]).unwrap();
        let track = tracks(&a).remove(0).track;
        assert!(a.library.record_play(&track, 5_000).unwrap());
        let plays = a.library.unscrobbled("lastfm", 0).unwrap();
        assert_eq!(plays.len(), 1);
        assert_eq!(plays[0].track.title.as_deref(), Some("First"));
        assert_eq!(plays[0].track.artist.as_deref(), Some("Stream Band"));
    }

    /// A file of `title` by Stream Band, as a scan finds it.
    fn scanned(engine: &Engine, title: &str) -> String {
        let path = format!("/{}/{title}.flac", engine.name);
        engine
            .library
            .db()
            .execute(
                "INSERT INTO tracks (path, size, mtime, title, artist, album, duration_ms, audio_hash)
                 VALUES (?1, 1, 1, ?2, 'Stream Band', 'Online', 200000, ?3)",
                rusqlite::params![path, title, format!("hash-{title}")],
            )
            .unwrap();
        path
    }

    fn played(engine: &Engine) -> Vec<String> {
        let QueryResult::Played { plays, .. } = engine
            .library
            .query(LibraryQuery::RecentlyPlayed {
                offset: 0,
                limit: 10,
            })
            .unwrap()
        else {
            panic!()
        };
        plays.into_iter().map(|p| p.track.track.id).collect()
    }

    fn playlist(engine: &Engine, id: &str) -> Vec<String> {
        let QueryResult::PlaylistTracks { entries } = engine
            .library
            .query(LibraryQuery::PlaylistTracks { id: id.into() })
            .unwrap()
        else {
            panic!()
        };
        entries.into_iter().map(|e| e.track.track.id).collect()
    }

    #[test]
    fn a_file_found_later_takes_a_streamed_songs_place_marks_playlists_and_plays() {
        let (a, b) = (engine("a"), engine("b"));
        let stream = "stream:youtube:v1".to_string();
        a.library.add_streamed(&[song("v1", "First", 1)]).unwrap();
        a.library
            .set_favourite(std::slice::from_ref(&stream), true)
            .unwrap();
        a.library
            .set_rating(std::slice::from_ref(&stream), Some(8))
            .unwrap();
        for id in ["p", "q"] {
            a.library
                .query(LibraryQuery::CreatePlaylist {
                    id: id.into(),
                    name: id.into(),
                    paths: vec![stream.clone()],
                })
                .unwrap();
        }
        let track = tracks(&a).remove(0).track;
        a.library.record_play(&track, 5_000).unwrap();
        meet(&a, &b);

        let file = scanned(&a, "First");
        a.library.retire_streamed().unwrap();
        let held = tracks(&a);
        assert_eq!(
            held.iter().map(|t| t.track.id.as_str()).collect::<Vec<_>>(),
            [file.as_str()]
        );
        assert!(held[0].favourite);
        assert_eq!(held[0].rating, Some(8));
        assert_eq!(playlist(&a, "p"), std::slice::from_ref(&file));
        assert_eq!(played(&a), std::slice::from_ref(&file));
        // Safe to repeat.
        a.library.retire_streamed().unwrap();
        assert_eq!(playlist(&a, "q"), std::slice::from_ref(&file));

        // A linked engine with its own file of it ends the same, whichever retires it too.
        let theirs = scanned(&b, "First");
        b.library.retire_streamed().unwrap();
        meet(&a, &b);
        let there = tracks(&b);
        assert_eq!(
            there
                .iter()
                .map(|t| t.track.id.as_str())
                .collect::<Vec<_>>(),
            [theirs.as_str()]
        );
        assert!(there[0].favourite);
        assert_eq!(
            playlist(&b, "p"),
            std::slice::from_ref(&theirs),
            "one entry, not one per engine"
        );
        assert_eq!(played(&b), std::slice::from_ref(&theirs));
        assert_eq!(playlist(&a, "p"), [file]);
    }

    #[test]
    fn a_song_added_elsewhere_that_a_file_here_holds_is_retired_here() {
        let (a, b) = (engine("a"), engine("b"));
        let file = scanned(&b, "First");
        a.library.add_streamed(&[song("v1", "First", 1)]).unwrap();
        meet(&a, &b);
        assert_eq!(
            tracks(&b)
                .iter()
                .map(|t| t.track.id.as_str())
                .collect::<Vec<_>>(),
            [file.as_str()]
        );
    }

    #[test]
    fn unlinking_an_engine_keeps_streamed_songs() {
        let a = engine("a");
        a.library.add_streamed(&[song("v1", "First", 1)]).unwrap();
        a.library.keep_catalogs(&[]).unwrap();
        assert_eq!(ids(&a), ["stream:youtube:v1"]);
    }
}
