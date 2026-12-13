//! Songs a source streams, added to the library (#376): rows of `tracks`
//! without a file, at `stream:<source>:<id>`, held by [`STREAM`]. Adding one
//! is a library change like any other: an op (sync.rs), so it is on every
//! linked engine, with a match (matches.rs) that plays it there.

use protocol::StreamedSong;
use rusqlite::Connection;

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

/// Where the library song at `path` streams from, if it is a streamed one.
fn at(path: &str) -> Option<Where> {
    let (source, id) = path.strip_prefix("stream:")?.split_once(':')?;
    Some(Where {
        source: Named::new(source)?,
        id: Named::new(id)?,
    })
}

/// Applies an [`Op::Streamed`]; whether it changed anything. Last writer wins.
pub(crate) fn apply(
    conn: &Connection,
    at: &Where,
    track: Option<&CatalogTrack>,
    stamp: &sync::Stamp,
) -> Result<bool> {
    let key = format!("stream/{}/{}", at.source.as_str(), at.id.as_str());
    if !sync::wins(conn, &key, stamp)? {
        return Ok(false);
    }
    sync::set_stamp(conn, &key, stamp)?;
    let path = path(at);
    Ok(match track {
        Some(track) => {
            crate::catalog::upsert(conn, &path, STREAM, track)?;
            true
        }
        None => {
            conn.execute(
                "DELETE FROM tracks WHERE path = ?1 AND device = ?2",
                [&path, STREAM],
            )? > 0
        }
    })
}

impl Library {
    /// Adds `songs` to the library as streamed songs, each with its source
    /// as a match; how many were added. Songs the library has (a file, a
    /// linked engine's or one added before) are left out.
    pub fn add_streamed(&self, songs: &[StreamedSong]) -> Result<u32> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let device = self.device();
        let mut added = 0;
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
                if sync::locate(&tx, &found).is_some() {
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
                added += 1;
            }
            tx.commit()?;
        }
        if added > 0 {
            self.shared.update(|s| {
                s.revision += 1;
                s.sources += 1;
            });
        }
        Ok(added)
    }

    /// Takes the streamed songs at `paths` out of the library; other paths
    /// are left alone. Safe to repeat.
    pub fn remove_streamed(&self, paths: &[String]) -> Result<()> {
        let device = self.device();
        let mut removed = false;
        {
            let conn = self.db();
            let tx = crate::db::write_tx(&conn)?;
            for at in paths.iter().filter_map(|p| at(p)) {
                let held = tx
                    .query_row(
                        "SELECT 1 FROM tracks WHERE path = ?1 AND device = ?2",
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
        assert_eq!(added, 2);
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
    fn adding_again_or_a_song_already_held_adds_nothing() {
        let a = engine("a");
        a.library.add_streamed(&[song("v1", "First", 1)]).unwrap();
        assert_eq!(
            a.library.add_streamed(&[song("v1", "First", 1)]).unwrap(),
            0
        );
        // The same recording on another source.
        let mut again = song("other", "First", 1);
        again.track.source = "soundcloud".into();
        again.track.keys.musicbrainz_recording = Some("mb-v1".into());
        assert_eq!(a.library.add_streamed(&[again]).unwrap(), 0);
        // A file here, found by its tags (sync.rs's engines hold Band's "A").
        let mut held = song("a", "A", 1);
        held.track.artist = Some("Band".into());
        held.track.keys = TrackKeys::default();
        held.track.duration_ms = Some(1000);
        assert_eq!(a.library.add_streamed(&[held]).unwrap(), 0);
        assert_eq!(ids(&a), ["stream:youtube:v1"]);
    }

    #[test]
    fn a_file_or_a_song_without_its_id_is_refused() {
        let a = engine("a");
        let mut local = song("/a.flac", "A", 1);
        local.track.source = "local".into();
        assert!(a.library.add_streamed(&[local]).is_err());
        assert!(a.library.add_streamed(&[song(" ", "A", 1)]).is_err());
        assert!(ids(&a).is_empty());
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
    fn unlinking_an_engine_keeps_streamed_songs() {
        let a = engine("a");
        a.library.add_streamed(&[song("v1", "First", 1)]).unwrap();
        a.library.keep_catalogs(&[]).unwrap();
        assert_eq!(ids(&a), ["stream:youtube:v1"]);
    }
}
