//! Playlists of a source, imported by link (#389): a playlist here of songs
//! streamed from there. Its id and its entries' come from the source's, so
//! importing again, or on another linked engine, meets the same playlist
//! and only adds what is new.

use std::collections::HashMap;

use protocol::{QueryResult, StreamedSong, TrackRef};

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
        songs: &[TrackRef],
    ) -> Result<QueryResult> {
        let name = playlists::name(name)?;
        if source.is_empty() || id.is_empty() || songs.is_empty() {
            return Err(Error::Other(
                "a playlist to import needs its source, its id and songs".into(),
            ));
        }
        let streamed: Vec<_> = (songs.iter().cloned())
            .map(|track| StreamedSong {
                track,
                ..Default::default()
            })
            .collect();
        let paths = self.add_streamed(&streamed)?;
        let device = self.device();
        let (here, made, mut added);
        {
            let conn = self.db();
            let tx = db::write_tx(&conn)?;
            // A deleted playlist's id stays deleted on every engine: asked for
            // again, it is the next number's.
            let mut n = 1;
            here = loop {
                let id = match n {
                    1 => format!("{source}-{id}"),
                    _ => format!("{source}-{id}.{n}"),
                };
                if !sync::tombstoned(&tx, &format!("deleted/{id}"))? {
                    break id;
                }
                n += 1;
            };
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
            let mut times: HashMap<&str, u32> = HashMap::new();
            for (i, (song, path)) in songs.iter().zip(&paths).enumerate() {
                // A song can be in a playlist more than once.
                let time = times.entry(&song.id).or_default();
                let item = format!("{}/{time}", song.id);
                *time += 1;
                added += playlists::put(&tx, &device, &here, item, path, end + i as f64)? as u32;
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
}

#[cfg(test)]
mod tests {
    use protocol::{LibraryQuery, Playlist, PlaylistEntry};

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
