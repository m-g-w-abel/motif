//! Which MusicBrainz artist a name is (#377): a name several artists share
//! is picked once on the artist page, kept and synced (last writer wins).

use rusqlite::{OptionalExtension, params};

use crate::{Library, Result, sync};

pub(crate) const SCHEMA: &str = "
    -- The MusicBrainz artist each name was picked as, by its lowercase name.
    CREATE TABLE IF NOT EXISTS artist_ids (name TEXT PRIMARY KEY, musicbrainz TEXT NOT NULL);";

/// How a name is kept: names differ only in case and spaces are one artist.
pub(crate) fn key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// [`key`] in SQL, of the column `expr`, to compare with a bound `key(name)`.
// shortcut: collapses runs of up to four spaces and ignores tabs, as SQLite has no regex; enough for tags.
pub(crate) fn sql_key(expr: &str) -> String {
    format!("lower(trim(replace(replace({expr}, '  ', ' '), '  ', ' ')))")
}

/// Applies an [`sync::Op::ArtistId`]; whether it changed anything.
pub(crate) fn apply(
    conn: &rusqlite::Connection,
    name: &str,
    musicbrainz: Option<&str>,
    stamp: &sync::Stamp,
) -> Result<bool> {
    let name = key(name);
    let stamped = format!("artist/{name}");
    if !sync::wins(conn, &stamped, stamp)? {
        return Ok(false);
    }
    sync::set_stamp(conn, &stamped, stamp)?;
    match musicbrainz {
        Some(id) => conn.execute(
            "INSERT OR REPLACE INTO artist_ids (name, musicbrainz) VALUES (?1, ?2)",
            params![name, id],
        )?,
        None => conn.execute("DELETE FROM artist_ids WHERE name = ?1", [name])?,
    };
    Ok(true)
}

impl Library {
    /// The MusicBrainz artist `name` was picked as, if it was.
    pub fn artist_id(&self, name: &str) -> Result<Option<String>> {
        let id = self
            .db()
            .query_row(
                "SELECT musicbrainz FROM artist_ids WHERE name = ?1",
                [key(name)],
                |r| r.get(0),
            )
            .optional()?;
        Ok(id)
    }

    /// Picks the MusicBrainz artist `name` is, or forgets it with `None`;
    /// synced. Whether it changed anything: safe to repeat.
    pub fn set_artist_id(&self, name: &str, musicbrainz: Option<&str>) -> Result<bool> {
        if key(name).is_empty() || self.artist_id(name)?.as_deref() == musicbrainz {
            return Ok(false);
        }
        let conn = self.db();
        let tx = crate::db::write_tx(&conn)?;
        let op = sync::Op::ArtistId {
            name: name.trim().to_owned(),
            musicbrainz: musicbrainz.map(Into::into),
        };
        let done = sync::record(&tx, &self.device(), op, None)?;
        tx.commit()?;
        drop(conn);
        // Linked engines sync when a count of what they carry moves: the sources' is the nearest.
        if done {
            self.shared.update(|s| s.sources += 1);
        }
        Ok(done)
    }

    /// A few MusicBrainz releases the library's songs by `name` are tagged
    /// with, for telling which artist of that name they are.
    pub fn artist_releases(&self, name: &str) -> Result<Vec<String>> {
        let conn = self.db();
        let mut found = conn.prepare(&format!(
            "SELECT DISTINCT musicbrainz_album FROM tracks
             WHERE missing = 0 AND musicbrainz_album IS NOT NULL AND musicbrainz_album != ''
               AND ({} = ?1 OR {} = ?1)
             LIMIT 3",
            sql_key("artist"),
            sql_key("album_artist")
        ))?;
        let found = found
            .query_map([key(name)], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(found)
    }

    /// The MusicBrainz releases the library's songs of album `title` by
    /// `artist` are tagged with: which edition of it the files are.
    pub fn album_releases(&self, artist: &str, title: &str) -> Result<Vec<String>> {
        let conn = self.db();
        let mut found = conn.prepare(&format!(
            "SELECT DISTINCT musicbrainz_album FROM tracks
             WHERE missing = 0 AND musicbrainz_album IS NOT NULL AND musicbrainz_album != ''
               AND ({} = ?1 OR {} = ?1) AND {} = ?2
             LIMIT 3",
            sql_key("artist"),
            sql_key("album_artist"),
            sql_key("album")
        ))?;
        let found = found
            .query_map([key(artist), key(title)], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use crate::sync::tests::{engine, meet};

    #[test]
    fn a_picked_artist_is_kept_and_synced_and_the_last_pick_wins() {
        let (phone, desktop) = (engine("phone"), engine("desktop"));
        assert_eq!(phone.library.artist_id("Nirvana").unwrap(), None);
        assert!(
            phone
                .library
                .set_artist_id("Nirvana", Some("mb-us"))
                .unwrap()
        );
        assert!(
            !phone
                .library
                .set_artist_id("nirvana ", Some("mb-us"))
                .unwrap(),
            "safe to repeat, whatever the case"
        );
        meet(&phone, &desktop);
        assert_eq!(
            desktop.library.artist_id("NIRVANA").unwrap().as_deref(),
            Some("mb-us")
        );

        assert!(
            desktop
                .library
                .set_artist_id("Nirvana", Some("mb-uk"))
                .unwrap()
        );
        meet(&phone, &desktop);
        assert_eq!(
            phone.library.artist_id("Nirvana").unwrap().as_deref(),
            Some("mb-uk")
        );

        assert!(phone.library.set_artist_id("Nirvana", None).unwrap());
        meet(&phone, &desktop);
        assert_eq!(desktop.library.artist_id("Nirvana").unwrap(), None);
    }

    #[test]
    fn an_artists_releases_come_from_their_songs_tags() {
        let phone = engine("phone");
        phone
            .library
            .db()
            .execute(
                "INSERT INTO tracks (path, size, mtime, title, artist, album_artist, musicbrainz_album)
                 VALUES ('/x.flac', 1, 1, 'X', 'Guest', 'Band', 'rel-1')",
                [],
            )
            .unwrap();
        assert_eq!(phone.library.artist_releases("band").unwrap(), ["rel-1"]);
        assert_eq!(phone.library.artist_releases("Guest").unwrap(), ["rel-1"]);
        assert!(phone.library.artist_releases("Other").unwrap().is_empty());
    }

    #[test]
    fn an_albums_releases_come_from_its_songs_tags() {
        let phone = engine("phone");
        phone
            .library
            .db()
            .execute_batch(
                "INSERT INTO tracks (path, size, mtime, title, artist, album_artist, album, musicbrainz_album)
                 VALUES ('/x.flac', 1, 1, 'X', 'Guest', 'Band', 'Hits', 'rel-1');
                 INSERT INTO tracks (path, size, mtime, title, artist, album, musicbrainz_album)
                 VALUES ('/y.flac', 1, 1, 'Y', 'Band', 'Other', 'rel-2');",
            )
            .unwrap();
        let releases = |artist, album| phone.library.album_releases(artist, album).unwrap();
        assert_eq!(releases("band", " HITS"), ["rel-1"]);
        assert!(releases("Band", "Misses").is_empty());
        assert!(releases("Someone", "Hits").is_empty());
    }

    #[test]
    fn an_artists_albums_are_theirs_whatever_the_case_and_spaces() {
        let phone = engine("phone");
        phone
            .library
            .db()
            .execute_batch(
                "INSERT INTO tracks (path, size, mtime, title, artist, album, musicbrainz_album)
                 VALUES ('/a.flac', 1, 1, 'A', 'my bloody valentine', 'Loveless', 'rel-mbv');
                 INSERT INTO tracks (path, size, mtime, title, artist, album_artist, album)
                 VALUES ('/b.flac', 1, 1, 'B', 'Guest', ' My  Bloody Valentine', 'EPs');
                 INSERT INTO tracks (path, size, mtime, title, artist, album)
                 VALUES ('/c.flac', 1, 1, 'C', 'Other', 'Theirs');",
            )
            .unwrap();
        let protocol::QueryResult::Albums { total, albums, .. } = phone
            .library
            .query(protocol::LibraryQuery::Albums {
                search: None,
                artist: Some("My Bloody Valentine".into()),
                sort: vec![],
                filter: Default::default(),
                offset: 0,
                limit: 10,
            })
            .unwrap()
        else {
            panic!()
        };
        let mut titles: Vec<_> = albums.iter().map(|a| a.title.clone()).collect();
        titles.sort();
        assert_eq!(
            (total, titles),
            (2, vec!["EPs".to_owned(), "Loveless".to_owned()])
        );
        assert_eq!(
            phone
                .library
                .artist_releases(" MY BLOODY  valentine")
                .unwrap(),
            ["rel-mbv"]
        );
    }
}
