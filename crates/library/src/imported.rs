//! Playlists of a source or another service, imported by link (#389): a
//! playlist here of songs streamed, or in the library already. Its id and its
//! entries' come from the ones there, whatever plays them, so
//! importing again, or on another linked engine, meets the same playlist
//! and only adds what is new.

use std::collections::HashMap;

use protocol::{ImportedSong, QueryResult, StreamedSong};
use rusqlite::Connection;

use crate::{
    Error, Library, Result, db, playlists,
    sync::{self, Op},
};

impl Library {
    /// [`protocol::LibraryQuery::ImportPlaylist`].
    pub(crate) fn import_playlist(
        &self,
        source: &str,
        id: &str,
        name: &str,
        songs: &[ImportedSong],
    ) -> Result<QueryResult> {
        let name = playlists::name(name)?;
        if source.is_empty() || id.is_empty() || songs.is_empty() {
            return Err(Error::Other(
                "a playlist to import needs its source, its id and songs".into(),
            ));
        }
        let songs = self.new_there(&format!("{source}-{id}"), songs)?;
        let streamed: Vec<_> = (songs.iter())
            .filter(|(_, song)| song.track.source != "local")
            .map(|(_, song)| StreamedSong {
                track: song.track.clone(),
                ..Default::default()
            })
            .collect();
        let mut added_at = self.add_streamed(&streamed)?.into_iter();
        let paths = songs
            .iter()
            .map_while(|(_, song)| match &*song.track.source {
                "local" => Some(song.track.id.clone()),
                _ => added_at.next(),
            });
        let device = self.device();
        let (here, made, mut added);
        {
            let conn = self.db();
            let tx = db::write_tx(&conn)?;
            here = id_here(&tx, &format!("{source}-{id}"))?;
            made = playlists::exists(&tx, &here).is_err();
            if made {
                let op = Op::Name {
                    playlist: here.clone(),
                    name: name.into(),
                };
                sync::record(&tx, &device, op, None)?;
            }
            let end: f64 = tx.query_row(
                "SELECT coalesce(max(pos) + 1, 0) FROM playlist_items WHERE playlist = ?1",
                [&here],
                |r| r.get(0),
            )?;
            added = 0;
            for (i, ((item, _), path)) in songs.iter().zip(paths).enumerate() {
                let (item, pos) = (item.clone(), end + i as f64);
                added += playlists::put(&tx, &device, &here, item, &path, pos)? as u32;
            }
            tx.commit()?;
        }
        if made || added > 0 {
            self.shared.update(|s| s.playlists += 1);
        }
        let name = playlists::named_entries(&self.db(), &here)?.0;
        Ok(QueryResult::PlaylistImported {
            id: here,
            name,
            made,
            added,
        })
    }

    /// `songs` with their entry ids, without those listed elsewhere that
    /// playlist `id` has and the library too: another version of one, found
    /// or chosen this time, would only go in the library, beside the first.
    fn new_there<'s>(
        &self,
        id: &str,
        songs: &'s [ImportedSong],
    ) -> Result<Vec<(String, &'s ImportedSong)>> {
        let conn = self.db();
        let here = id_here(&conn, id)?;
        let mut held = conn.prepare(
            "SELECT 1 FROM playlist_items JOIN tracks ON path = file AND missing = 0
             WHERE playlist = ?1 AND item = ?2",
        )?;
        let mut times: HashMap<&str, u32> = HashMap::new();
        let mut new = Vec::new();
        for song in songs {
            // A song can be in a playlist more than once.
            let id = song.listed_as.as_ref().unwrap_or(&song.track.id);
            let time = times.entry(id).or_default();
            let item = format!("{id}/{time}");
            *time += 1;
            if song.listed_as.is_none() || !held.exists([&here, &item])? {
                new.push((item, song));
            }
        }
        Ok(new)
    }
}

/// The playlist id an import as `id` goes to. A deleted playlist's stays
/// deleted on every engine: asked for again, it is the next number's.
fn id_here(conn: &Connection, id: &str) -> Result<String> {
    let mut here = id.to_owned();
    let mut n = 1;
    while sync::tombstoned(conn, &format!("deleted/{here}"))? {
        n += 1;
        here = format!("{id}.{n}");
    }
    Ok(here)
}

#[cfg(test)]
mod tests {
    use protocol::{LibraryQuery, Playlist, PlaylistEntry, TrackRef};

    use super::*;
    use crate::sync::tests::{Engine, engine, meet};

    fn song(id: &str, title: &str) -> TrackRef {
        TrackRef {
            source: "youtube".into(),
            id: id.into(),
            title: Some(title.into()),
            artist: Some("Stream Band".into()),
            album: Some("Online".into()),
            duration_ms: Some(200_000),
            ..Default::default()
        }
    }

    /// Imports playlist `PL1`, "Trip", of `songs`: whether it was made, and
    /// how many songs it gained.
    fn import(engine: &Engine, songs: &[TrackRef]) -> (bool, u32) {
        let own = |track: &TrackRef| ImportedSong {
            track: track.clone(),
            listed_as: None,
        };
        import_listed(engine, &songs.iter().map(own).collect::<Vec<_>>())
    }

    fn import_listed(engine: &Engine, songs: &[ImportedSong]) -> (bool, u32) {
        let query = LibraryQuery::ImportPlaylist {
            source: "youtube".into(),
            id: "PL1".into(),
            name: "Trip".into(),
            songs: songs.to_vec(),
        };
        match engine.library.query(query).unwrap() {
            QueryResult::PlaylistImported { made, added, .. } => (made, added),
            other => panic!("{other:?}"),
        }
    }

    fn playlists(engine: &Engine) -> Vec<Playlist> {
        match engine.library.query(LibraryQuery::Playlists).unwrap() {
            QueryResult::Playlists { playlists } => playlists,
            other => panic!("{other:?}"),
        }
    }

    /// The only playlist's entries.
    fn entries(engine: &Engine) -> Vec<PlaylistEntry> {
        let [playlist] = &playlists(engine)[..] else {
            panic!("one playlist");
        };
        let id = playlist.id.clone();
        match (engine.library).query(LibraryQuery::PlaylistTracks { id }) {
            Ok(QueryResult::PlaylistTracks { entries }) => entries,
            other => panic!("{other:?}"),
        }
    }

    fn titles(engine: &Engine) -> Vec<String> {
        (entries(engine).into_iter())
            .map(|e| e.track.track.title.unwrap())
            .collect()
    }

    #[test]
    fn a_playlist_comes_over_in_order_and_syncs() {
        let (a, b) = (engine("a"), engine("b"));
        let songs = [
            song("v2", "Second"),
            song("v1", "First"),
            song("v2", "Second"),
        ];
        assert_eq!(import(&a, &songs), (true, 3));
        assert_eq!(titles(&a), ["Second", "First", "Second"], "one twice in it");
        assert_eq!(playlists(&a)[0].name, "Trip");
        meet(&a, &b);
        assert_eq!(titles(&b), ["Second", "First", "Second"]);
        // Imported there too, it is the same playlist.
        assert_eq!(import(&b, &songs), (false, 0));
        meet(&a, &b);
        assert_eq!(titles(&a), ["Second", "First", "Second"]);
    }

    #[test]
    fn imported_again_it_gains_whats_new_and_keeps_the_users_edits() {
        let a = engine("a");
        let mut songs = vec![
            song("v1", "First"),
            song("v2", "Second"),
            song("v3", "Third"),
        ];
        import(&a, &songs);
        let (id, items) = (
            playlists(&a)[0].id.clone(),
            entries(&a).into_iter().map(|e| e.item).collect::<Vec<_>>(),
        );
        for edit in [
            LibraryQuery::RenamePlaylist {
                id: id.clone(),
                name: "Mine now".into(),
            },
            LibraryQuery::RemoveFromPlaylist {
                id: id.clone(),
                items: vec![items[1].clone()],
            },
            LibraryQuery::MovePlaylistItem {
                id,
                item: items[2].clone(),
                before: Some(items[0].clone()),
            },
        ] {
            a.library.query(edit).unwrap();
        }
        assert_eq!(import(&a, &songs), (false, 0));
        assert_eq!(titles(&a), ["Third", "First"]);
        // Moved about there, with a new one first and one gone.
        songs = vec![
            song("v4", "Fourth"),
            song("v3", "Third"),
            song("v2", "Second"),
        ];
        assert_eq!(import(&a, &songs), (false, 1));
        assert_eq!(titles(&a), ["Third", "First", "Fourth"]);
        assert_eq!(playlists(&a)[0].name, "Mine now");
    }

    #[test]
    fn a_deleted_playlist_is_made_anew_when_imported_again() {
        let (a, b) = (engine("a"), engine("b"));
        let songs = [song("v1", "First")];
        for _ in 0..2 {
            assert_eq!(import(&a, &songs), (true, 1));
            assert_eq!(import(&a, &songs), (false, 0));
            meet(&a, &b);
            assert_eq!(titles(&b), ["First"]);
            let id = playlists(&a)[0].id.clone();
            a.library
                .query(LibraryQuery::DeletePlaylist { id })
                .unwrap();
            meet(&a, &b);
            assert!(playlists(&b).is_empty());
        }
    }

    #[test]
    fn songs_the_library_has_are_used_as_they_are() {
        let a = engine("a");
        // A file here (sync.rs's engines hold Band's "A", a second long), and
        // a stream added from an album's page, better tagged.
        let mut file = song("v1", "A");
        file.artist = Some("Band".into());
        file.duration_ms = Some(1000);
        let mut tagged = song("v2", "Second (2009 Remaster)");
        tagged.album = Some("The Album".into());
        a.library
            .add_streamed(&[StreamedSong {
                track: tagged,
                ..Default::default()
            }])
            .unwrap();
        assert_eq!(import(&a, &[file, song("v2", "Second")]), (true, 2));
        let entries = entries(&a);
        assert!(entries[0].track.track.id.ends_with(".flac"));
        assert_eq!(entries[1].track.track.id, "stream:youtube:v2");
        assert_eq!(
            entries[1].track.track.album.as_deref(),
            Some("The Album"),
            "its tags stay"
        );
    }

    fn library_size(engine: &Engine) -> i64 {
        (engine.library.db())
            .query_row("SELECT count(*) FROM tracks WHERE missing = 0", [], |r| {
                r.get(0)
            })
            .unwrap()
    }

    #[test]
    fn a_song_listed_elsewhere_is_known_by_its_id_there_whatever_plays_it() {
        let a = engine("a");
        let listed = |id: &str, track: TrackRef| ImportedSong {
            track,
            listed_as: Some(id.into()),
        };
        let songs = [
            listed("11", song("v1", "First")),
            listed("12", song("v2", "Second")),
            listed("11", song("v1", "First")),
        ];
        assert_eq!(import_listed(&a, &songs), (true, 3));
        let size = library_size(&a);
        let paths =
            |e: &Engine| -> Vec<_> { entries(e).into_iter().map(|e| e.track.track.id).collect() };
        let before = paths(&a);
        // Found on other videos since, and one song new.
        let songs = [
            listed("11", song("v8", "First")),
            listed("12", song("v9", "Second")),
            listed("11", song("v8", "First")),
            listed("13", song("v3", "Third")),
        ];
        assert_eq!(import_listed(&a, &songs), (false, 1));
        assert_eq!(titles(&a), ["First", "Second", "First", "Third"]);
        assert_eq!(paths(&a)[..3], before);
        assert_eq!(library_size(&a), size + 1, "no second copy of the others");
    }

    #[test]
    fn another_version_chosen_later_adds_nothing_to_the_library() {
        let a = engine("a");
        let of = |id: &str, seconds: u64| ImportedSong {
            track: TrackRef {
                duration_ms: Some(seconds * 1000),
                ..song(id, "First")
            },
            listed_as: Some("11".into()),
        };
        assert_eq!(import_listed(&a, &[of("v1", 240)]), (true, 1));
        let size = library_size(&a);
        // The playlist has the song, by another version.
        assert_eq!(import_listed(&a, &[of("v2", 300)]), (false, 0));
        assert_eq!(library_size(&a), size);
        // Taken out of the library since, it comes back with an import.
        let path = entries(&a)[0].track.track.id.clone();
        let gone = LibraryQuery::RemoveStreamed { paths: vec![path] };
        a.library.query(gone).unwrap();
        assert_eq!(library_size(&a), size - 1);
        import_listed(&a, &[of("v1", 240)]);
        assert_eq!(library_size(&a), size);
    }

    #[test]
    fn a_song_the_library_has_goes_in_as_it_is() {
        let a = engine("a");
        let mut owned = song("", "A");
        owned.artist = Some("Band".into());
        owned.duration_ms = Some(1000);
        let owned = a.library.held(&owned).unwrap();
        assert!(owned.source == "local" && owned.id.ends_with(".flac"));
        let mut gone = owned.clone();
        gone.id = "/not/in/the/library.flac".into();
        let listed = [("11", owned), ("12", gone)].map(|(id, track)| ImportedSong {
            track,
            listed_as: Some(id.into()),
        });
        let size = library_size(&a);
        assert_eq!(import_listed(&a, &listed), (true, 1));
        assert_eq!(titles(&a), ["A"]);
        assert_eq!(library_size(&a), size);
    }

    #[test]
    fn a_playlist_without_songs_makes_nothing() {
        let a = engine("a");
        let empty = LibraryQuery::ImportPlaylist {
            source: "youtube".into(),
            id: "PL1".into(),
            name: "Trip".into(),
            songs: vec![],
        };
        let err = a.library.query(empty).unwrap_err();
        assert!(err.to_string().contains("needs its"), "{err}");
        assert!(playlists(&a).is_empty());
    }
}
