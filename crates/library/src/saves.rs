//! Songs a source streams, being saved as files: which ones (`saves`, kept
//! so they go on after a restart), what is written into each file, and its
//! place in the library. The server fetches them. Once saved a file is the
//! user's like any other: nothing here ever deletes one.

use std::path::{Path, PathBuf};

use lofty::{
    config::WriteOptions,
    file::{AudioFile, TaggedFileExt},
    picture::{MimeType, Picture, PictureType},
    prelude::{Accessor, ItemKey},
    probe::Probe,
    tag::Tag,
};
use protocol::{QueryResult, Saving, StreamedSong};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    Error, Library, Named, Result, TRACK_COLUMNS, Where, db, downloads, library_track, scan,
    streamed::{self, STREAM},
    sync::{self, Track},
    tags,
};

pub(crate) const SCHEMA: &str = "
    -- A song to save, by its `stream:<source>:<id>`: a StreamedSong as JSON,
    -- and why it couldn't be saved.
    CREATE TABLE IF NOT EXISTS saves (path TEXT PRIMARY KEY, song TEXT NOT NULL, error TEXT);
";

/// What the source says of a song beside what the library knows of it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Extra {
    pub track_no: Option<u32>,
    /// "1977-05-08", or as much as is known.
    pub date: Option<String>,
    /// A JPEG or PNG, for a file with no picture of its own.
    pub cover: Option<Vec<u8>>,
}

/// The songs being saved and those that failed, in the order asked for.
pub(crate) fn list(conn: &Connection) -> Result<Vec<Saving>> {
    let mut rows = conn.prepare("SELECT path, song, error FROM saves ORDER BY rowid")?;
    let rows = rows.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get(2)?)))?;
    rows.map(|row| {
        let (path, song, error) = row?;
        let song = serde_json::from_str(&song).map_err(|e| Error::Other(e.to_string()))?;
        Ok(Saving { path, song, error })
    })
    .collect()
}

/// Where a song streams from: its source and its id there.
pub fn stream_of(song: &StreamedSong) -> Option<(String, String)> {
    let at = match song.track.source.as_str() {
        "local" => streamed::at(&song.track.id)?,
        source => Where {
            source: Named::new(source)?,
            id: Named::new(song.track.id.as_str())?,
        },
    };
    Some((at.source.as_str().into(), at.id.as_str().into()))
}

/// The hidden file the song at `path` is fetched to, in the save folder.
pub fn part_name(path: &str) -> String {
    let hash = blake3::hash(path.as_bytes()).to_hex();
    format!(".motif-{}.part", &hash[..16])
}

/// Whether `file` is named as [`part_name`] names one, and not merely much like it.
pub fn is_part(file: &Path) -> bool {
    file.file_name()
        .and_then(|name| {
            name.to_str()?
                .strip_prefix(".motif-")?
                .strip_suffix(".part")
        })
        .is_some_and(|hash| {
            hash.len() == 16 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// Where `song`'s file goes in the save folder, without its extension.
pub fn file_name(song: &StreamedSong, extra: &Extra) -> PathBuf {
    let track = &song.track;
    downloads::file_name(
        song.album_artist.as_deref().or(track.artist.as_deref()),
        track.album.as_deref(),
        (None, song.track_no.or(extra.track_no)),
        track.title.as_deref(),
    )
}

/// Writes what the library and the source know of `song` into `file`, over
/// what it says itself: the library finds the song again by it. Its other
/// tags, and a picture it has, stay.
pub fn write_tags(file: &Path, song: &StreamedSong, extra: &Extra) -> Result<()> {
    let failed = |err: &dyn std::fmt::Display| Error::Other(format!("can't write its tags: {err}"));
    // By its contents: a file on its way has no extension to go by.
    let probe = Probe::open(file)
        .and_then(|probe| Ok(probe.guess_file_type()?))
        .map_err(|e| failed(&e))?;
    let mut tagged = probe.read().map_err(|e| failed(&e))?;
    let kind = tagged.primary_tag_type();
    if tagged.primary_tag().is_none() {
        tagged.insert_tag(Tag::new(kind));
    }
    let tag = tagged
        .primary_tag_mut()
        .ok_or_else(|| failed(&"this format has none"))?;
    let track = &song.track;
    let no = (song.track_no.or(extra.track_no)).map(|n| n.to_string());
    for (key, value) in [
        (ItemKey::TrackTitle, &track.title),
        (ItemKey::TrackArtist, &track.artist),
        (ItemKey::AlbumTitle, &track.album),
        (ItemKey::AlbumArtist, &song.album_artist),
        (ItemKey::TrackNumber, &no),
        (
            ItemKey::MusicBrainzRecordingId,
            &track.keys.musicbrainz_recording,
        ),
        (ItemKey::Isrc, &track.keys.isrc),
    ] {
        if let Some(value) = value {
            tag.insert_text(key, value.clone());
        }
    }
    if song.album_artist.is_none() {
        // Else it would go in another album than the streamed song's.
        tag.remove_key(ItemKey::AlbumArtist);
    }
    if let Some(date) = extra.date.as_deref().and_then(|d| d.parse().ok()) {
        tag.set_date(date);
    }
    if let (Some(cover), []) = (&extra.cover, tag.pictures()) {
        let mime = match cover.starts_with(b"\x89PNG") {
            true => MimeType::Png,
            false => MimeType::Jpeg,
        };
        tag.push_picture(
            Picture::unchecked(cover.clone())
                .pic_type(PictureType::CoverFront)
                .mime_type(mime)
                .build(),
        );
    }
    tagged
        .save_to_path(file, WriteOptions::default())
        .map_err(|e| failed(&e))
}

impl Library {
    /// Where songs are saved: the first library folder that is there and isn't
    /// the download folder (whose files are copies that come and go), else
    /// Music/Motif Saved.
    pub fn save_folder(&self) -> PathBuf {
        let conn = self.db();
        let copies = downloads::folder(&conn);
        let mut roots = db::roots(&conn).unwrap_or_default().into_iter();
        roots
            .find(|root| Path::new(root) != copies && Path::new(root).is_dir())
            .map_or_else(
                || downloads::music_folder().join("Motif Saved"),
                PathBuf::from,
            )
    }

    pub(crate) fn save_as_files(&self, songs: &[StreamedSong]) -> Result<QueryResult> {
        let mut asked = 0;
        {
            let conn = self.db();
            let tx = db::write_tx(&conn)?;
            for song in songs {
                let Some((source, id)) = stream_of(song) else {
                    continue;
                };
                let path = format!("{STREAM}:{source}:{id}");
                let row = tx
                    .query_row(
                        &format!(
                            "SELECT {TRACK_COLUMNS} FROM tracks WHERE path = ?1 AND device = ?2"
                        ),
                        [&path, STREAM],
                        library_track,
                    )
                    .optional()?;
                // As the library has it, so the file is known for the same song.
                let mut song = match row {
                    Some(row) => StreamedSong {
                        track: protocol::TrackRef {
                            art: row.art,
                            ..row.track
                        },
                        album_artist: row.album_artist,
                        track_no: row.track_no,
                    },
                    None => song.clone(),
                };
                (song.track.source, song.track.id) = (source, id);
                let track = Track::from(&song.track);
                if song.track.title.is_none() || !crate::matches::knowable(&track) {
                    return Err(crate::matches::unknowable());
                }
                let held = "device = '' AND path NOT IN (SELECT path FROM downloads)";
                if sync::locate_in(&tx, &track, held).is_some() {
                    continue;
                }
                let json = serde_json::to_string(&song).map_err(|e| Error::Other(e.to_string()))?;
                tx.execute(
                    "INSERT INTO saves (path, song) VALUES (?1, ?2)
                     ON CONFLICT (path) DO UPDATE SET error = NULL",
                    [&path, &json],
                )?;
                asked += 1;
            }
            tx.commit()?;
            self.saves_changed(&conn)?;
        }
        Ok(QueryResult::Saving {
            songs: asked,
            folder: self.save_folder().to_string_lossy().into_owned(),
        })
    }

    pub(crate) fn cancel_saves(&self, paths: &[String]) -> Result<()> {
        let conn = self.db();
        for path in paths {
            conn.execute("DELETE FROM saves WHERE path = ?1", [path])?;
        }
        self.saves_changed(&conn)
    }

    /// The songs still to save, in the order asked for.
    pub fn to_save(&self) -> Result<Vec<Saving>> {
        let mut all = list(&self.db())?;
        all.retain(|s| s.error.is_none());
        Ok(all)
    }

    /// Whether the song at `path` is still to be saved.
    pub fn saving(&self, path: &str) -> bool {
        let sql = "SELECT 1 FROM saves WHERE path = ?1 AND error IS NULL";
        self.db().query_row(sql, [path], |_| Ok(())).is_ok()
    }

    /// Notes why the song at `path` can't be saved, till it is asked for again.
    pub fn save_failed(&self, path: &str, why: &str) -> Result<()> {
        let conn = self.db();
        conn.execute("UPDATE saves SET error = ?2 WHERE path = ?1", [path, why])?;
        self.saves_changed(&conn)
    }

    /// Takes the file of the song at `path`, whole at `file`, into the
    /// library, where it stands in for the streamed song from now on.
    pub fn add_saved(&self, path: &str, file: &Path) -> Result<()> {
        let conn = self.db();
        let text = (file.to_str()).ok_or_else(|| Error::Other("file name is not UTF-8".into()))?;
        let meta = std::fs::metadata(file)?;
        if !(db::roots(&conn)?.iter()).any(|root| file.starts_with(root)) {
            // The save folder, made for it: `<folder>/Artist/Album/01 Title.flac`.
            let folder = file.ancestors().nth(3).and_then(Path::to_str);
            conn.execute("INSERT OR IGNORE INTO roots (path) VALUES (?1)", [folder])?;
            self.roots_changed(&conn)?;
        }
        let tx = db::write_tx(&conn)?;
        scan::store(
            &tx,
            file,
            text,
            meta.len() as i64,
            scan::mtime(&meta),
            &mut tags::FolderArt::default(),
        )?;
        tx.execute("DELETE FROM saves WHERE path = ?1", [path])?;
        tx.commit()?;
        let tracks = db::track_count(&conn)?;
        self.shared.update(|s| {
            s.tracks = tracks;
            s.revision += 1;
        });
        self.saves_changed(&conn)?;
        streamed::retire(&conn, &self.shared, Some((path, text)))?;
        // For its audio hash and thumbnail.
        let _ = self.scanner.send(scan::Request::Changed);
        Ok(())
    }

    pub(crate) fn saves_changed(&self, conn: &Connection) -> Result<()> {
        let (waiting, failed) = conn.query_row(
            "SELECT count(*) - count(error), count(error) FROM saves",
            params![],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        self.shared.update(|s| {
            s.saves.waiting = waiting;
            s.saves.failed = failed;
            s.saves.revision += 1;
            if waiting == 0 {
                s.saves.error = None;
            }
        });
        Ok(())
    }

    /// Says how far the song at `path` is; `None`: it isn't being fetched now.
    pub fn set_save_fetching(&self, path: &str, percent: Option<u8>) {
        self.shared.status.send_if_modified(|s| {
            // Bytes come again: whatever it waited for is over.
            let was = percent.and_then(|_| s.saves.error.take());
            downloads::set_fetching(&mut s.saves.fetching, path, percent) || was.is_some()
        });
    }

    /// Says why the songs still to save wait to be tried again.
    pub fn set_save_error(&self, why: String) {
        self.shared.update(|s| s.saves.error = Some(why));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{LibraryQuery, LibraryTrack, TrackFilter, TrackKeys, TrackRef};

    fn library(name: &str) -> (Library, PathBuf) {
        let dir = std::fs::canonicalize(crate::test_dir(name)).unwrap();
        let library = Library::open(&dir.join("data")).unwrap();
        // Off the user's own Music folder.
        let copies = dir.join("copies").to_string_lossy().into_owned();
        library
            .query(LibraryQuery::SetDownloadFolder { path: copies })
            .unwrap();
        (library, dir)
    }

    fn add_root(library: &Library, dir: &Path) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.to_string_lossy().into_owned();
        library.query(LibraryQuery::AddRoot { path }).unwrap();
        dir.to_owned()
    }

    fn song(id: &str, title: &str) -> StreamedSong {
        StreamedSong {
            track: TrackRef {
                source: "archive".into(),
                id: id.into(),
                title: Some(title.into()),
                artist: Some("Taper Band".into()),
                album: Some("Barton Hall".into()),
                // Not the fixtures' (1 s): what the source said was off.
                duration_ms: Some(60_000),
                ..Default::default()
            },
            album_artist: None,
            track_no: Some(3),
        }
    }

    fn save(library: &Library, songs: &[StreamedSong]) -> u32 {
        let songs = songs.to_vec();
        match library.query(LibraryQuery::SaveAsFiles { songs }).unwrap() {
            QueryResult::Saving { songs, .. } => songs,
            other => panic!("{other:?}"),
        }
    }

    fn tracks(library: &Library) -> Vec<LibraryTrack> {
        let query = LibraryQuery::Tracks {
            search: None,
            sort: vec![],
            filter: TrackFilter::default(),
            offset: 0,
            limit: 100,
        };
        match library.query(query).unwrap() {
            QueryResult::Tracks { tracks, .. } => tracks,
            other => panic!("{other:?}"),
        }
    }

    fn paths(library: &Library) -> Vec<String> {
        let saves = library.to_save().unwrap();
        saves.into_iter().map(|s| s.path).collect()
    }

    fn fixture(name: &str) -> PathBuf {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        fixtures.join(name)
    }

    /// `song`'s file as a source would have it, tagged and in `folder`.
    fn saved(folder: &Path, song: &StreamedSong) -> PathBuf {
        let extra = Extra::default();
        let to = folder.join(file_name(song, &extra)).with_extension("flac");
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(fixture("Artist A/First Album/01 Opening.flac"), &to).unwrap();
        write_tags(&to, song, &extra).unwrap();
        to
    }

    #[test]
    fn a_saved_file_takes_the_streamed_songs_place_with_its_marks_and_playlists() {
        let (library, dir) = library("saved");
        let music = add_root(&library, &dir.join("music"));
        library
            .add_streamed(&[song("bh/01", "Minglewood")])
            .unwrap();
        let stream = "stream:archive:bh/01".to_string();
        library
            .set_rating(std::slice::from_ref(&stream), Some(8))
            .unwrap();
        library
            .query(LibraryQuery::CreatePlaylist {
                id: "p".into(),
                name: "p".into(),
                paths: vec![stream.clone()],
            })
            .unwrap();
        library
            .record_play(&tracks(&library)[0].track, 5_000)
            .unwrap();

        // As a menu sends a library song: by its path, with nothing else.
        let mut from_list = StreamedSong::default();
        from_list.track.source = "local".into();
        from_list.track.id = stream.clone();
        assert_eq!(save(&library, &[from_list]), 1);
        let asked = library.to_save().unwrap().remove(0);
        assert_eq!(asked.path, stream);
        assert_eq!(asked.song.track.title.as_deref(), Some("Minglewood"));
        assert_eq!(asked.song.track_no, Some(3));

        let file = saved(&music, &asked.song);
        library.add_saved(&asked.path, &file).unwrap();
        let file = file.to_str().unwrap();
        let now = tracks(&library);
        assert_eq!(now.len(), 1, "once, not beside the streamed one");
        assert_eq!(now[0].track.id, file);
        assert_eq!(now[0].rating, Some(8));
        let QueryResult::PlaylistTracks { entries, .. } = library
            .query(LibraryQuery::PlaylistTracks { id: "p".into() })
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(entries[0].track.track.id, file);
        let QueryResult::Played { plays, .. } = library
            .query(LibraryQuery::RecentlyPlayed {
                offset: 0,
                limit: 10,
            })
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(plays[0].track.track.id, file);
        assert_eq!(paths(&library), [""; 0]);
        assert_eq!(library.status().saves.waiting, 0);
    }

    #[test]
    fn asking_again_adds_nothing_and_what_a_file_holds_is_left_out() {
        let (library, dir) = library("again");
        let music = add_root(&library, &dir.join("music"));
        let two = [song("bh/01", "One"), song("bh/02", "Two")];
        assert_eq!((save(&library, &two), save(&library, &two)), (2, 2));
        assert_eq!(paths(&library).len(), 2);
        let file = saved(&music, &two[0]);
        library.add_saved("stream:archive:bh/01", &file).unwrap();
        // Its own length now, as the page it was saved from may know it.
        let mut held = two[0].clone();
        held.track.duration_ms = None;
        assert_eq!(save(&library, &[held, two[1].clone()]), 1);
        assert_eq!(paths(&library), ["stream:archive:bh/02"]);
        // A file of the library's is no song to save, in a mixed selection.
        let file = tracks(&library).remove(0).track;
        let file = StreamedSong {
            track: file,
            ..Default::default()
        };
        assert_eq!(save(&library, &[file]), 0);
    }

    #[test]
    fn a_failed_song_waits_to_be_asked_for_again_and_the_list_outlives_a_restart() {
        let (library, dir) = library("failed");
        save(&library, &[song("bh/01", "One"), song("bh/02", "Two")]);
        library.save_failed("stream:archive:bh/01", "gone").unwrap();
        let counts = |l: &Library| (l.status().saves.waiting, l.status().saves.failed);
        assert_eq!(counts(&library), (1, 1));
        assert!(!library.saving("stream:archive:bh/01"));
        drop(library);
        let library = Library::open(&dir.join("data")).unwrap();
        assert_eq!(counts(&library), (1, 1));
        save(&library, &[song("bh/01", "One")]);
        assert_eq!(counts(&library), (2, 0));
        let paths = paths(&library);
        for _ in 0..2 {
            let paths = paths.clone();
            library.query(LibraryQuery::CancelSaves { paths }).unwrap();
        }
        assert_eq!(counts(&library), (0, 0));
    }

    #[test]
    fn songs_go_in_a_library_folder_never_among_the_downloads() {
        let (library, dir) = library("folder");
        assert!(library.save_folder().ends_with("Motif Saved"));
        add_root(&library, &dir.join("copies"));
        assert!(library.save_folder().ends_with("Motif Saved"));
        let music = add_root(&library, &dir.join("music"));
        assert_eq!(library.save_folder(), music);
        // Unplugged.
        std::fs::remove_dir(&music).unwrap();
        assert!(library.save_folder().ends_with("Motif Saved"));
    }

    #[test]
    fn a_folder_made_for_saved_songs_joins_the_library() {
        let (library, dir) = library("made");
        let one = song("bh/01", "One");
        save(&library, std::slice::from_ref(&one));
        let folder = dir.join("Motif Saved");
        let file = saved(&folder, &one);
        library.add_saved("stream:archive:bh/01", &file).unwrap();
        assert_eq!(library.status().roots, [folder.to_string_lossy()]);
        assert_eq!(tracks(&library).len(), 1);
    }

    #[test]
    fn every_format_takes_the_tags_and_keeps_a_picture_it_has() {
        let dir = crate::test_dir("save-tags");
        let mut one = song("bh/01", "Mexicali: Blues?");
        one.track.keys = TrackKeys {
            musicbrainz_recording: Some("0b0b0b0b-0000-4000-8000-000000000001".into()),
            ..Default::default()
        };
        let cover = std::fs::read(fixture("Artist B/Second Album/cover.png")).unwrap();
        let extra = Extra {
            track_no: Some(9),
            date: Some("1977-05-08".into()),
            cover: Some(cover.clone()),
        };
        assert_eq!(
            file_name(&one, &extra),
            Path::new("Taper Band/Barton Hall/03 Mexicali_ Blues_")
        );
        let mut wav = b"RIFF\x24\x08\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
        wav.extend([0x40, 0x1f, 0, 0, 0x80, 0x3e, 0, 0, 2, 0, 16, 0]);
        wav.extend(b"data\0\x08\0\0");
        wav.extend([0; 2048]);
        std::fs::write(dir.join("w.wav"), wav).unwrap();
        for from in [
            fixture("Artist A/First Album/01 Opening.flac"),
            fixture("Artist B/Second Album/01 Beginning.mp3"),
            fixture("Artist B/Second Album/02 Ending.ogg"),
            dir.join("w.wav"),
        ] {
            // Named as a file on its way.
            let file = dir.join(".x.part");
            std::fs::copy(&from, &file).unwrap();
            let had = tags::read(&file).picture;
            write_tags(&file, &one, &extra).unwrap();
            let t = tags::read(&file);
            let from = from.display();
            assert_eq!(t.title.as_deref(), Some("Mexicali: Blues?"), "{from}");
            assert_eq!(t.artist.as_deref(), Some("Taper Band"), "{from}");
            assert_eq!(t.album.as_deref(), Some("Barton Hall"), "{from}");
            assert_eq!(t.album_artist, None, "{from}");
            assert_eq!((t.track_no, t.year), (Some(3), Some(1977)), "{from}");
            assert_eq!(
                t.musicbrainz_recording,
                one.track.keys.musicbrainz_recording
            );
            let kept = had.map_or(cover.clone(), |(bytes, _)| bytes);
            assert!(t.picture.unwrap().0 == kept, "{from}");
        }
    }
}
