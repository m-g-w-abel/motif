//! Media servers' libraries (#381): a Subsonic or Jellyfin server's songs,
//! held as rows of `tracks` at `server:<server>:<song>` with `device`
//! `server:<server>`. Like a linked engine's catalog the server owns them:
//! each refresh replaces them whole, and they never leave this engine. A
//! song a file here or a linked engine's copy already holds is `shadowed`,
//! so it shows once.

use protocol::TrackRef;
use rusqlite::params;

use crate::{
    Library, Result,
    catalog::{COLUMNS, CatalogTrack},
    sync,
};

/// The `device` of media server `server`'s rows.
fn device(server: &str) -> String {
    format!("server:{server}")
}

/// Only rows that aren't a media server's.
const NOT_SERVERS: &str = "device NOT LIKE 'server:%'";

impl Library {
    /// Makes what the library holds of media server `server` exactly
    /// `songs`, each with the server's id for it. Unchanged rows aren't
    /// written, so a refresh that finds nothing new costs no writes. Safe to
    /// repeat.
    pub fn set_server_songs(&self, server: &str, songs: &[(String, CatalogTrack)]) -> Result<()> {
        let device = device(server);
        let mut changed = false;
        {
            let conn = self.db();
            let tx = crate::db::write_tx(&conn)?;
            let held: std::collections::HashMap<String, CatalogTrack> = tx
                .prepare(&format!(
                    "SELECT path, {COLUMNS} FROM tracks WHERE device = ?1"
                ))?
                .query_map([&device], |r| Ok((r.get(0)?, crate::catalog::track(r, 1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut wanted = std::collections::HashSet::new();
            for (id, track) in songs {
                let path = format!("{device}:{id}");
                if held.get(&path) != Some(track) {
                    crate::catalog::upsert(&tx, &path, &device, track)?;
                    changed = true;
                }
                wanted.insert(path);
            }
            for path in held.keys().filter(|p| !wanted.contains(*p)) {
                tx.execute("DELETE FROM tracks WHERE path = ?1", [path])?;
                changed = true;
            }
            changed |= shadow(&tx, &device)?;
            tx.commit()?;
        }
        if changed {
            self.shared.update(|s| s.revision += 1);
        }
        Ok(())
    }

    /// Drops the songs of media servers other than `servers` (removed).
    pub fn keep_servers(&self, servers: &[String]) -> Result<()> {
        let devices: Vec<String> = servers.iter().map(|s| device(s)).collect();
        let devices =
            serde_json::to_string(&devices).map_err(|e| crate::Error::Other(e.to_string()))?;
        let dropped = self.db().execute(
            "DELETE FROM tracks WHERE device LIKE 'server:%'
             AND device NOT IN (SELECT value FROM json_each(?1))",
            [&devices],
        )?;
        if dropped > 0 {
            self.shared.update(|s| s.revision += 1);
        }
        Ok(())
    }

    /// A media server's song that plays `track` (its own row, or the same
    /// song by its keys or tags): the server and its id for the song.
    pub fn server_copy(&self, track: &TrackRef) -> Option<(String, String)> {
        let conn = self.db();
        let path = match track.id.starts_with("server:") {
            true => track.id.clone(),
            false => sync::locate_in(&conn, &track.into(), "device LIKE 'server:%'")?,
        };
        let (server, id) = path.strip_prefix("server:")?.split_once(':')?;
        Some((server.to_owned(), id.to_owned()))
    }
}

/// Shadows `device`'s rows that a file here, a linked engine's copy or a
/// streamed song holds, and shows the rest; whether any changed.
// shortcut: run on each refresh only, so a file scanned meanwhile shows twice until the next one.
fn shadow(conn: &rusqlite::Connection, device: &str) -> Result<bool> {
    let rows: Vec<(String, bool, sync::Track)> = conn
        .prepare(
            "SELECT path, shadowed, musicbrainz_recording, isrc, title, artist, album, duration_ms
             FROM tracks WHERE device = ?1",
        )?
        .query_map([device], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                sync::Track {
                    hash: None,
                    musicbrainz: r.get(2)?,
                    isrc: r.get(3)?,
                    title: r.get(4)?,
                    artist: r.get(5)?,
                    album: r.get(6)?,
                    duration_ms: r.get::<_, Option<i64>>(7)?.map(|d| d as u64),
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut changed = false;
    for (path, was, track) in rows {
        let now = sync::locate_in(conn, &track, NOT_SERVERS).is_some();
        if now != was {
            conn.execute(
                "UPDATE tracks SET shadowed = ?2 WHERE path = ?1",
                params![path, now],
            )?;
            changed = true;
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use protocol::{LibraryQuery, QueryResult, TrackFilter};

    use super::*;
    use crate::sync::tests::{Engine, engine};

    fn song(title: &str, artist: &str) -> CatalogTrack {
        CatalogTrack {
            title: Some(title.into()),
            artist: Some(artist.into()),
            album: Some("Served".into()),
            duration_ms: Some(1000),
            codec: Some("flac".into()),
            ..Default::default()
        }
    }

    /// The paths of the songs the library shows, by path.
    fn shown(engine: &Engine) -> Vec<String> {
        let QueryResult::Tracks { tracks, .. } = engine
            .library
            .query(LibraryQuery::Tracks {
                search: None,
                sort: vec![],
                filter: TrackFilter::default(),
                offset: 0,
                limit: 100,
            })
            .unwrap()
        else {
            panic!()
        };
        let mut paths: Vec<String> = tracks.into_iter().map(|t| t.track.id).collect();
        paths.sort();
        paths
    }

    fn revision(engine: &Engine) -> u64 {
        engine.library.status().revision
    }

    #[test]
    fn a_servers_songs_show_once_beside_the_files_and_refresh_in_place() {
        let a = engine("a");
        // "A" by Band is a file here (sync.rs's engines hold A to D).
        let songs = vec![
            ("1".to_owned(), song("Far", "Remote Band")),
            ("2".to_owned(), song("A", "Band")),
        ];
        for _ in 0..2 {
            a.library.set_server_songs("nd", &songs).unwrap();
        }
        let files = ["/a/A.flac", "/a/B.flac", "/a/C.flac", "/a/D.flac"];
        let mut expected: Vec<String> = files.iter().map(|f| f.to_string()).collect();
        expected.push("server:nd:1".into());
        assert_eq!(shown(&a), expected);

        // Nothing new: nothing written, nothing for clients to fetch again.
        let before = revision(&a);
        a.library.set_server_songs("nd", &songs).unwrap();
        assert_eq!(revision(&a), before);

        // The server lost "Far" and gained one.
        a.library
            .set_server_songs("nd", &[("3".to_owned(), song("Near", "Remote Band"))])
            .unwrap();
        assert!(shown(&a).contains(&"server:nd:3".to_string()));
        assert!(!shown(&a).contains(&"server:nd:1".to_string()));
        assert!(revision(&a) > before);
    }

    #[test]
    fn a_servers_song_plays_its_own_row_and_the_same_song_held_elsewhere() {
        let a = engine("a");
        a.library
            .set_server_songs("nd", &[("7".to_owned(), song("A", "Band"))])
            .unwrap();
        let own = TrackRef {
            source: "local".into(),
            id: "server:nd:7".into(),
            ..Default::default()
        };
        let pair = Some(("nd".to_owned(), "7".to_owned()));
        assert_eq!(a.library.server_copy(&own), pair);
        // A song queued elsewhere, known by its tags.
        let tagged = TrackRef {
            source: "local".into(),
            id: "/phone/A.flac".into(),
            title: Some("a".into()),
            artist: Some("band".into()),
            duration_ms: Some(1500),
            ..Default::default()
        };
        assert_eq!(a.library.server_copy(&tagged), pair);
        let other = TrackRef {
            title: Some("Zed".into()),
            ..tagged
        };
        assert_eq!(a.library.server_copy(&other), None);
    }

    #[test]
    fn a_removed_servers_songs_go_and_linked_engines_leave_them_alone() {
        let a = engine("a");
        a.library
            .set_server_songs("nd", &[("1".to_owned(), song("Far", "Remote Band"))])
            .unwrap();
        a.library
            .set_server_songs("jf", &[("x".to_owned(), song("Wide", "Remote Band"))])
            .unwrap();
        // No linked engines: their catalogs go, servers' songs stay.
        a.library.keep_catalogs(&[]).unwrap();
        assert_eq!(shown(&a).len(), 6);
        a.library.keep_servers(&["jf".to_owned()]).unwrap();
        let shown = shown(&a);
        assert!(shown.contains(&"server:jf:x".to_string()));
        assert!(!shown.contains(&"server:nd:1".to_string()));
        // Not asked of a linked engine for its cover.
        let art = "0123456789abcdef0123456789abcdef";
        let mut covered = song("Wide", "Remote Band");
        covered.art = Some(art.into());
        a.library
            .set_server_songs("jf", &[("x".to_owned(), covered)])
            .unwrap();
        assert_eq!(a.library.art_owner(art), None);
    }
}
