//! Imports the library XML that iTunes and Apple's Music app write: ratings,
//! hearts, playlists, dates added and last plays, for the songs the library
//! has. All but the dates are synced ops like changes made by hand (the
//! dates travel with the catalog). Everything only fills in what isn't there
//! and was never set or removed in Motif, so importing again is harmless.

use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    time::UNIX_EPOCH,
};

use icu_normalizer::ComposingNormalizerBorrowed;
use percent_encoding::percent_decode_str;
use protocol::{ItunesImport, ItunesMiss, ItunesMissed};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;

use crate::{
    Error, Library, Result, history, playlists, ratings,
    sync::{self, Op, SCROBBLERS},
};

/// How far a song's length here may be from iTunes'.
const TOLERANCE_MS: i64 = 2000;

/// The most missed songs a report names.
const MISSED: usize = 1000;

/// Plays older than this need no mark against being scrobbled, which takes an
/// op for each service: none are sent after 14 days (`MAX_AGE` in the
/// integrations crate), and this leaves room for clocks that differ.
const SCROBBLED_SECS: u64 = 30 * 86_400;

/// Changes written at once: the database is free for others in between, as a
/// big library brings tens of thousands.
const BATCH: usize = 200;

/// The parts of the file read here. The flags are only there when true.
#[derive(Deserialize)]
struct File {
    #[serde(rename = "Music Folder")]
    folder: Option<String>,
    #[serde(rename = "Tracks")]
    songs: BTreeMap<String, Song>,
    #[serde(rename = "Playlists", default)]
    playlists: Vec<List>,
}

#[derive(Deserialize)]
struct Song {
    #[serde(rename = "Track ID")]
    id: u64,
    /// Stays the same from one export to the next, unlike `id`.
    #[serde(rename = "Persistent ID")]
    persistent: Option<String>,
    #[serde(rename = "Name")]
    title: Option<String>,
    #[serde(rename = "Artist")]
    artist: Option<String>,
    #[serde(rename = "Album Artist")]
    album_artist: Option<String>,
    #[serde(rename = "Album")]
    album: Option<String>,
    #[serde(rename = "Total Time")]
    duration_ms: Option<i64>,
    #[serde(rename = "Date Added")]
    added: Option<plist::Date>,
    #[serde(rename = "Play Date UTC")]
    played: Option<plist::Date>,
    /// 0 to 100.
    #[serde(rename = "Rating")]
    rating: Option<i64>,
    /// iTunes worked the rating out from the album's.
    #[serde(rename = "Rating Computed", default)]
    computed: bool,
    #[serde(rename = "Loved", default)]
    loved: bool,
    /// What newer versions of Music may call Loved.
    #[serde(rename = "Favorited", default)]
    favorited: bool,
    /// `File`, `Remote` (only in the cloud) or `URL` (a stream).
    #[serde(rename = "Track Type")]
    kind: Option<String>,
    #[serde(rename = "Location")]
    location: Option<String>,
    #[serde(rename = "Podcast", default)]
    podcast: bool,
    #[serde(rename = "Movie", default)]
    movie: bool,
    #[serde(rename = "TV Show", default)]
    tv_show: bool,
    #[serde(rename = "Has Video", default)]
    video: bool,
}

#[derive(Deserialize)]
struct List {
    #[serde(rename = "Name", default)]
    name: String,
    #[serde(rename = "Playlist Persistent ID")]
    persistent: Option<String>,
    #[serde(rename = "Master", default)]
    master: bool,
    /// One iTunes makes itself (Music, Purchased…).
    #[serde(rename = "Distinguished Kind")]
    distinguished: Option<i64>,
    #[serde(rename = "Folder", default)]
    folder: bool,
    /// The rules, in a format of iTunes' own.
    #[serde(rename = "Smart Info")]
    smart: Option<serde::de::IgnoredAny>,
    #[serde(rename = "Playlist Items", default)]
    items: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    #[serde(rename = "Track ID")]
    song: u64,
}

impl Song {
    fn is_music(&self) -> bool {
        !(self.podcast || self.movie || self.tv_show || self.video)
            && self.kind.as_deref() != Some("URL")
    }

    /// Half stars, if the user gave any.
    fn half_stars(&self) -> Option<u8> {
        let stars = (self.rating.filter(|_| !self.computed)?.clamp(0, 100) + 5) / 10;
        (stars > 0).then_some(stars as u8)
    }
}

impl List {
    /// The playlist's id in Motif: the same for every import of it.
    fn id(&self) -> String {
        format!("itunes-{}", self.persistent.as_ref().unwrap_or(&self.name))
    }
}

/// One thing to bring over; `path` is the library's song.
enum Change<'a> {
    Added {
        path: &'a str,
        at: i64,
    },
    Rating {
        path: &'a str,
        half_stars: u8,
    },
    Heart {
        path: &'a str,
    },
    Played {
        path: &'a str,
        at: u64,
    },
    Playlist {
        id: String,
        name: &'a str,
    },
    Entry {
        playlist: String,
        item: String,
        path: &'a str,
        pos: f64,
    },
}

/// Case and how accents are composed (macOS splits them off) don't count.
fn fold(text: &str) -> String {
    ComposingNormalizerBorrowed::new_nfc()
        .normalize(text.trim())
        .to_lowercase()
}

/// What a `file:` URL names, whichever system wrote it.
fn decode(location: &str) -> Option<String> {
    let path = location.strip_prefix("file://")?;
    let path = path.strip_prefix("localhost").unwrap_or(path);
    Some(percent_decode_str(path).decode_utf8_lossy().into_owned())
}

/// The folded names a path goes through, without its drive or `\\?\` (which
/// Windows' resolved paths, as the library has them, start with).
fn parts(path: &str) -> Vec<String> {
    path.split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != "?" && !(p.len() == 2 && p.ends_with(':')))
        .map(fold)
        .collect()
}

/// The folder a `file:` URL names, as its own system writes it.
fn folder(location: &str) -> Option<String> {
    let path = decode(location)?;
    let path = path.trim_end_matches('/');
    let bytes = path.as_bytes();
    Some(if bytes.len() > 2 && bytes[0] == b'/' && bytes[2] == b':' {
        path[1..].replace('/', "\\")
    } else {
        path.to_owned()
    })
}

/// A song of the library.
struct Held {
    path: String,
    /// Its file is here, rather than on a linked engine or a stream.
    here: bool,
    title: String,
    album: String,
    duration_ms: Option<i64>,
    parts: Vec<String>,
}

/// The library's songs, to look iTunes' up in.
struct Songs {
    held: Vec<Held>,
    by_file: HashMap<String, Vec<usize>>,
    by_tags: HashMap<(String, String), Vec<usize>>,
}

fn close(a: Option<i64>, b: Option<i64>) -> Option<bool> {
    Some((a? - b?).abs() <= TOLERANCE_MS)
}

impl Songs {
    fn read(conn: &Connection) -> Result<Self> {
        let mut songs = Self {
            held: Vec::new(),
            by_file: HashMap::new(),
            by_tags: HashMap::new(),
        };
        let mut stmt = conn.prepare(
            "SELECT path, device, title, artist, album_artist, album, duration_ms FROM tracks
             WHERE missing = 0 AND shadowed = 0 ORDER BY id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let text = |i| -> rusqlite::Result<String> {
                Ok(fold(&r.get::<_, Option<String>>(i)?.unwrap_or_default()))
            };
            let (path, device): (String, String) = (r.get(0)?, r.get(1)?);
            let (here, i) = (device.is_empty(), songs.held.len());
            let parts = if here { parts(&path) } else { Vec::new() };
            if let Some(file) = parts.last() {
                songs.by_file.entry(file.clone()).or_default().push(i);
            }
            let (title, artist, album_artist) = (text(2)?, text(3)?, text(4)?);
            for (n, by) in [&artist, &album_artist].into_iter().enumerate() {
                if !title.is_empty() && !by.is_empty() && (n == 0 || *by != artist) {
                    let key = (title.clone(), by.clone());
                    songs.by_tags.entry(key).or_default().push(i);
                }
            }
            songs.held.push(Held {
                path,
                here,
                title,
                album: text(5)?,
                duration_ms: r.get(6)?,
                parts,
            });
        }
        Ok(songs)
    }

    /// The library's `song`: the same file, else one whose path ends the same
    /// and has its title or length, else the one with its tags.
    fn find(&self, song: &Song) -> std::result::Result<&Held, ItunesMiss> {
        if let Some(held) = self.by_path(song) {
            return Ok(held);
        }
        let mut fits = self.by_tags(song);
        // A file here goes before a linked engine's or a stream.
        if fits.iter().any(|h| h.here) {
            fits.retain(|h| h.here);
        }
        match fits[..] {
            [held] => Ok(held),
            [] if song.location.is_none() => Err(ItunesMiss::Cloud),
            [] => Err(ItunesMiss::NotFound),
            _ => Err(ItunesMiss::Unsure),
        }
    }

    fn by_path(&self, song: &Song) -> Option<&Held> {
        let wanted = parts(&decode(song.location.as_deref()?)?);
        let title = fold(song.title.as_deref().unwrap_or_default());
        let mut best: (usize, Vec<&Held>) = (0, Vec::new());
        for held in self.by_file.get(wanted.last()?)? {
            let held = &self.held[*held];
            if held.parts == wanted {
                return Some(held);
            }
            let same = (held.parts.iter().rev())
                .zip(wanted.iter().rev())
                .take_while(|(a, b)| a == b)
                .count();
            // The file's name alone ("01 Intro.mp3") says too little.
            let agrees = (!title.is_empty() && held.title == title)
                || close(held.duration_ms, song.duration_ms) == Some(true);
            if same < 2 || same < best.0 || !agrees {
                continue;
            }
            if same > best.0 {
                best = (same, Vec::new());
            }
            best.1.push(held);
        }
        match best.1[..] {
            [held] => Some(held),
            _ => None,
        }
    }

    fn by_tags(&self, song: &Song) -> Vec<&Held> {
        let title = fold(song.title.as_deref().unwrap_or_default());
        let mut fits: Vec<usize> = [&song.artist, &song.album_artist]
            .into_iter()
            .flatten()
            .filter_map(|artist| self.by_tags.get(&(title.clone(), fold(artist))))
            .flatten()
            .copied()
            // A length unknown on either side leaves it to the tags.
            .filter(|i| close(self.held[*i].duration_ms, song.duration_ms) != Some(false))
            .collect();
        fits.sort_unstable();
        fits.dedup();
        let album = fold(song.album.as_deref().unwrap_or_default());
        if fits.iter().any(|i| self.held[*i].album == album) {
            fits.retain(|i| self.held[*i].album == album);
        }
        fits.into_iter().map(|i| &self.held[i]).collect()
    }
}

fn seconds(date: &Option<plist::Date>) -> Option<u64> {
    let time = std::time::SystemTime::from((*date)?);
    Some(time.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

/// Reads the library file at `path`. What is wrong with a file is not
/// quoted: a remote client may name any.
fn read(path: &Path) -> Result<File> {
    let named = |e: std::io::Error| Error::Other(format!("{}: {e}", path.display()));
    if !std::fs::metadata(path).map_err(named)?.is_file() {
        return Err(Error::Other(format!("{} is not a file", path.display())));
    }
    let file = std::fs::File::open(path).map_err(named)?;
    plist::from_reader(std::io::BufReader::new(file)).map_err(|err| {
        tracing::warn!(%err, "can't read an iTunes library file");
        Error::Other(
            "this isn't a library file Motif can read: export it as XML from iTunes or Music"
                .into(),
        )
    })
}

/// What to bring over from `file` for the songs in `songs`, and the report.
fn plan<'a>(
    conn: &Connection,
    file: &'a File,
    songs: &'a Songs,
) -> Result<(Vec<Change<'a>>, ItunesImport)> {
    let mut report = ItunesImport {
        folder: file.folder.as_deref().and_then(folder),
        ..Default::default()
    };
    let mut changes = Vec::new();
    // By iTunes' track id: its lasting id and the library's song.
    let mut found: HashMap<u64, (String, &str)> = HashMap::new();
    for song in file.songs.values().filter(|s| s.is_music()) {
        report.songs += 1;
        let path = match songs.find(song) {
            Ok(held) => held.path.as_str(),
            Err(why) => {
                *match why {
                    ItunesMiss::NotFound => &mut report.not_found,
                    ItunesMiss::Unsure => &mut report.unsure,
                    ItunesMiss::Cloud => &mut report.cloud,
                } += 1;
                report.missed.push(ItunesMissed {
                    title: song.title.clone(),
                    artist: song.artist.clone(),
                    album: song.album.clone(),
                    why,
                });
                continue;
            }
        };
        report.found += 1;
        let lasting = song.persistent.clone();
        found.insert(
            song.id,
            (lasting.unwrap_or_else(|| song.id.to_string()), path),
        );
        if let Some(at) = seconds(&song.added) {
            changes.push(Change::Added {
                path,
                at: at as i64,
            });
        }
        if let Some(half_stars) = song.half_stars() {
            changes.push(Change::Rating { path, half_stars });
        }
        if song.loved || song.favorited {
            changes.push(Change::Heart { path });
        }
        if let Some(at) = seconds(&song.played) {
            changes.push(Change::Played { path, at });
        }
    }
    // The ones worth looking at first, then as a list of songs reads.
    report.missed.sort_by_cached_key(|m| {
        let text = |t: &Option<String>| fold(t.as_deref().unwrap_or_default());
        (m.why, text(&m.artist), text(&m.album), text(&m.title))
    });
    report.missed.truncate(MISSED);

    for list in &file.playlists {
        if list.master || list.folder || list.distinguished.is_some() {
            continue;
        }
        if list.smart.is_some() {
            report.smart.push(list.name.clone());
            continue;
        }
        let id = list.id();
        if sync::tombstoned(conn, &format!("deleted/{id}"))? {
            continue;
        }
        let mut times: HashMap<&str, u32> = HashMap::new();
        let mut entries = Vec::new();
        for (pos, item) in list.items.iter().enumerate() {
            let Some((lasting, path)) = found.get(&item.song) else {
                continue;
            };
            // A song can be in a playlist more than once.
            let time = times.entry(lasting).or_default();
            entries.push(Change::Entry {
                playlist: id.clone(),
                item: format!("{lasting}/{time}"),
                path,
                pos: pos as f64,
            });
            *time += 1;
        }
        if !entries.is_empty() {
            report.playlists += 1;
            let name = Some(list.name.trim()).filter(|n| !n.is_empty());
            changes.push(Change::Playlist {
                id,
                name: name.unwrap_or("iTunes playlist"),
            });
            changes.append(&mut entries);
        }
    }
    Ok((changes, report))
}

/// Whether the song at `path` has never had its `field` (`rating`,
/// `favourite`) set or cleared, here or on a linked engine.
fn untouched(conn: &Connection, field: &str, path: &str) -> Result<bool> {
    let key = sync::hash_of(conn, path)?.unwrap_or_else(|| path.to_owned());
    let marks = ratings::marks(conn, &key)?;
    let set = match field {
        "rating" => marks.rating.is_some(),
        _ => marks.favourite,
    };
    Ok(!set && !sync::tombstoned(conn, &format!("{field}/{key}"))?)
}

/// Makes `change` unless it was made before or the user decided otherwise;
/// whether it did.
fn apply(conn: &Connection, device: &str, change: &Change) -> Result<bool> {
    match change {
        Change::Added { path, at } => Ok(conn.execute(
            "UPDATE tracks SET added = ?2 WHERE path = ?1 AND device = '' AND (added IS NULL OR added > ?2)",
            params![path, at],
        )? > 0),
        Change::Rating { path, half_stars } => {
            let Some(track) = sync::track_at(conn, path)? else {
                return Ok(false);
            };
            let rating = Some(*half_stars);
            Ok(untouched(conn, "rating", path)?
                && sync::record(conn, device, Op::Rating { track, rating }, Some(path))?)
        }
        Change::Heart { path } => {
            let Some(track) = sync::track_at(conn, path)? else {
                return Ok(false);
            };
            Ok(untouched(conn, "favourite", path)?
                && sync::record(conn, device, Op::Favourite { track, on: true }, Some(path))?)
        }
        Change::Played { path, at } => {
            // By its audio too: the file may have moved since the last import.
            let there = conn
                .query_row(
                    "SELECT 1 FROM plays WHERE played_at = ?2 AND (track_path = ?1 OR hash = ?3)",
                    params![path, *at as i64, sync::hash_of(conn, path)?],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if there || !history::add(conn, device, path, *at)? {
                return Ok(false);
            }
            // Not a listen Motif saw: whether iTunes' were scrobbled was up to iTunes.
            let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH);
            if now.is_ok_and(|now| now.as_secs().saturating_sub(*at) > SCROBBLED_SECS) {
                return Ok(true);
            }
            let seq = sync::last_seq(conn, device)?;
            for service in SCROBBLERS {
                let op = Op::Scrobbled {
                    service: service.into(),
                    device: device.into(),
                    seq,
                };
                sync::record(conn, device, op, None)?;
            }
            Ok(true)
        }
        Change::Playlist { id, name } => {
            if playlists::exists(conn, id).is_ok() || sync::tombstoned(conn, &format!("deleted/{id}"))? {
                return Ok(false);
            }
            let op = Op::Name {
                playlist: id.clone(),
                name: (*name).into(),
            };
            sync::record(conn, device, op, None)
        }
        Change::Entry { playlist, item, path, pos } => {
            // Deleted by the user while this runs.
            if playlists::exists(conn, playlist).is_err() {
                return Ok(false);
            }
            playlists::put(conn, device, playlist, item.clone(), path, *pos)
        }
    }
}

impl Library {
    /// [`protocol::LibraryQuery::ImportItunes`]. Interrupted halfway, what
    /// was brought over stays, and importing again brings the rest.
    pub(crate) fn import_itunes(&self, path: &Path, check: bool) -> Result<ItunesImport> {
        let file = read(path)?;
        let device = self.device();
        if self.status().scanning || device.is_empty() {
            return Err(Error::Other(
                "Motif is still scanning your music folders: import once that is done".into(),
            ));
        }
        let songs = Songs::read(&self.db())?;
        let (changes, report) = plan(&self.db(), &file, &songs)?;
        if check {
            return Ok(report);
        }
        let (mut dates, mut marks, mut plays, mut lists) = (false, false, false, false);
        let done = changes.chunks(BATCH).try_for_each(|batch| {
            let conn = self.db();
            let tx = crate::db::write_tx(&conn)?;
            for change in batch {
                let changed = apply(&tx, &device, change)?;
                *match change {
                    Change::Added { .. } => &mut dates,
                    Change::Rating { .. } | Change::Heart { .. } => &mut marks,
                    Change::Played { .. } => &mut plays,
                    Change::Playlist { .. } | Change::Entry { .. } => &mut lists,
                } |= changed;
            }
            tx.commit()?;
            Ok(())
        });
        if dates || marks || plays || lists {
            self.shared.update(|s| {
                s.revision += dates as u64;
                s.ratings += marks as u64;
                s.plays += plays as u64;
                s.playlists += lists as u64;
            });
        }
        done.map(|()| report)
    }
}

#[cfg(test)]
mod tests {
    use protocol::{ItunesMiss, LibraryQuery, QueryResult, TrackFilter};
    use rusqlite::params;

    use super::*;
    use crate::sync::{
        SCROBBLERS,
        tests::{Engine, meet, unnamed},
    };

    /// A song of the file: its id, name, seconds and other keys as XML.
    fn song(id: u32, name: &str, secs: u32, rest: &str) -> String {
        format!(
            "<key>{id}</key><dict><key>Track ID</key><integer>{id}</integer>
             <key>Persistent ID</key><string>P{id}</string>
             <key>Name</key><string>{name}</string><key>Artist</key><string>Band</string>
             <key>Album</key><string>Alpha</string>
             <key>Total Time</key><integer>{}</integer>{rest}</dict>",
            secs * 1000
        )
    }

    fn at(location: &str) -> String {
        format!(
            "<key>Track Type</key><string>File</string><key>Location</key><string>{location}</string>"
        )
    }

    fn playlist(id: &str, name: &str, rest: &str, songs: &[u32]) -> String {
        let items: String = songs
            .iter()
            .map(|s| format!("<dict><key>Track ID</key><integer>{s}</integer></dict>"))
            .collect();
        format!(
            "<dict><key>Name</key><string>{name}</string>
             <key>Playlist Persistent ID</key><string>{id}</string>{rest}
             <key>Playlist Items</key><array>{items}</array></dict>"
        )
    }

    /// An engine called `name` with songs (path, title, seconds, audio hash).
    fn holding(name: &str, songs: &[(&str, &str, u32, &str)]) -> Engine {
        let engine = unnamed(name);
        {
            let db = engine.library.db();
            db.execute("DELETE FROM tracks", []).unwrap();
            for (path, title, secs, hash) in songs {
                db.execute(
                    "INSERT INTO tracks (path, size, mtime, title, artist, album, duration_ms, audio_hash, added)
                     VALUES (?1, 1, 1, ?2, 'Band', 'Alpha', ?3, nullif(?4, ''), 2000000000)",
                    params![path, title, secs * 1000, hash],
                )
                .unwrap();
            }
        }
        engine.library.set_device(name).unwrap();
        engine
    }

    fn run(engine: &Engine, check: bool, songs: &[String], playlists: &[String]) -> ItunesImport {
        let dir = crate::test_dir("itunes");
        let path = dir.join("Library.xml");
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple Computer//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>Major Version</key><integer>1</integer>
<key>Music Folder</key><string>file://localhost/C:/Users/Ann/My%20Music/</string>
<key>Tracks</key><dict>{}</dict><key>Playlists</key><array>{}</array></dict></plist>"#,
            songs.concat(),
            playlists.concat()
        );
        std::fs::write(&path, xml).unwrap();
        // The scan at start-up would mark these made-up files missing again and again.
        while engine.library.status().scanning {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let query = LibraryQuery::ImportItunes {
            path: path.to_string_lossy().into(),
            check,
        };
        let result = engine.library.query(query);
        std::fs::remove_dir_all(dir).unwrap();
        let QueryResult::Itunes { import } = result.unwrap() else {
            panic!()
        };
        import
    }

    fn import(engine: &Engine, songs: &[String], playlists: &[String]) -> ItunesImport {
        run(engine, false, songs, playlists)
    }

    /// Title, heart and half stars of every song, by title.
    fn marks(engine: &Engine) -> Vec<(String, bool, Option<u8>)> {
        let query = LibraryQuery::Tracks {
            search: None,
            sort: vec![],
            filter: TrackFilter::default(),
            offset: 0,
            limit: 100,
        };
        let QueryResult::Tracks { tracks, .. } = engine.library.query(query).unwrap() else {
            panic!()
        };
        let mut marks: Vec<_> = tracks
            .into_iter()
            .map(|t| (t.track.title.unwrap(), t.favourite, t.rating))
            .collect();
        marks.sort();
        marks
    }

    /// Every playlist's name and the titles in it.
    fn playlists(engine: &Engine) -> Vec<(String, Vec<String>)> {
        let QueryResult::Playlists { playlists } =
            engine.library.query(LibraryQuery::Playlists).unwrap()
        else {
            panic!()
        };
        playlists
            .into_iter()
            .map(|p| {
                (
                    p.name,
                    entries(engine, &p.id).into_iter().map(|e| e.1).collect(),
                )
            })
            .collect()
    }

    /// The entries of a playlist: id and title.
    fn entries(engine: &Engine, id: &str) -> Vec<(String, String)> {
        let query = LibraryQuery::PlaylistTracks { id: id.into() };
        let QueryResult::PlaylistTracks { entries } = engine.library.query(query).unwrap() else {
            panic!()
        };
        entries
            .into_iter()
            .map(|e| (e.item, e.track.track.title.unwrap()))
            .collect()
    }

    fn plays(engine: &Engine) -> Vec<(String, u64)> {
        let query = LibraryQuery::RecentlyPlayed {
            offset: 0,
            limit: 100,
        };
        let QueryResult::Played { plays, .. } = engine.library.query(query).unwrap() else {
            panic!()
        };
        plays
            .into_iter()
            .map(|p| (p.track.track.title.unwrap(), p.played_at))
            .collect()
    }

    fn ops(engine: &Engine) -> u64 {
        engine.library.versions().unwrap().values().sum()
    }

    /// The titles of songs with a rating after importing `songs`, all rated.
    fn matched(engine: &Engine, songs: &[String]) -> Vec<String> {
        import(engine, songs, &[]);
        marks(engine)
            .into_iter()
            .filter(|m| m.2.is_some())
            .map(|m| m.0)
            .collect()
    }

    const RATED: &str = "<key>Rating</key><integer>80</integer>";

    #[test]
    fn songs_are_found_by_path_whatever_computer_it_is_from() {
        let engine = holding(
            "paths",
            &[
                ("/m/Band/Alpha/01 Caf\u{e9} & Co.mp3", "One", 100, "h1"),
                (r"\\?\D:\Music\Band\Alpha\02 Two.mp3", "Two", 100, "h2"),
                ("/m/Band/Alpha/03 Three.mp3", "Three", 100, "h3"),
                ("/m/03 Three.mp3", "Other", 100, "h4"),
            ],
        );
        let found = matched(
            &engine,
            &[
                // Decomposed and escaped, from a Mac, and named otherwise in iTunes.
                song(
                    1,
                    "Uno",
                    100,
                    &(at("file:///Users/ann/Music/Band/Alpha/01%20Cafe%CC%81%20&amp;%20Co.mp3")
                        + RATED),
                ),
                // The very file, though its length and title differ.
                song(
                    2,
                    "Zwei",
                    300,
                    &(at("file://localhost/d:/music/band/alpha/02%20Two.mp3") + RATED),
                ),
                // The end of the path fits, but neither length nor title.
                song(
                    3,
                    "Drei",
                    300,
                    &(at("file:///Users/ann/Band/Alpha/03%20Three.mp3") + RATED),
                ),
            ],
        );
        assert_eq!(found, ["One", "Two"]);
    }

    #[test]
    fn songs_are_found_by_tags_near_their_length_and_not_guessed_between_equals() {
        let engine = holding(
            "tags",
            &[
                ("/m/1.flac", "BJÖRK", 100, "h1"),
                ("/m/2.flac", "Long", 100, "h2"),
                ("/m/3.flac", "Twice", 100, "h3"),
                ("/m/4.flac", "Twice", 101, "h4"),
            ],
        );
        let other = "file:///Users/ann/x/y.m4a";
        let songs = [
            song(1, "Björk", 101, &(at(other) + RATED)),
            song(2, "Long", 110, &(at(other) + RATED)),
            song(3, "Twice", 100, &(at(other) + RATED)),
            // Not on the Mac either, but here.
            song(
                4,
                "bjo\u{308}rk",
                100,
                "<key>Track Type</key><string>Remote</string>",
            ),
            song(
                5,
                "Elsewhere",
                100,
                "<key>Track Type</key><string>Remote</string>",
            ),
        ];
        let report = import(&engine, &songs, &[]);
        assert_eq!((report.songs, report.found), (5, 2));
        assert_eq!((report.not_found, report.unsure, report.cloud), (1, 1, 1));
        let missed: Vec<_> = report
            .missed
            .iter()
            .map(|m| (m.title.as_deref().unwrap(), m.why))
            .collect();
        assert_eq!(
            missed,
            [
                ("Long", ItunesMiss::NotFound),
                ("Twice", ItunesMiss::Unsure),
                ("Elsewhere", ItunesMiss::Cloud)
            ]
        );
        assert_eq!(report.folder.as_deref(), Some(r"C:\Users\Ann\My Music"));
        assert_eq!(marks(&engine)[0], ("BJÖRK".into(), false, Some(8)));
    }

    #[test]
    fn podcasts_and_videos_are_left_out() {
        let engine = holding("kinds", &[("/m/1.flac", "A", 100, "h1")]);
        let songs = [
            song(1, "A", 100, "<key>Podcast</key><true/>"),
            song(2, "A", 100, "<key>Has Video</key><true/>"),
            song(3, "A", 100, "<key>Track Type</key><string>URL</string>"),
        ];
        let mut all = songs.to_vec();
        all.push(song(4, "A", 100, ""));
        assert_eq!(import(&engine, &all, &[]).songs, 1);
    }

    const ABC: [(&str, &str, u32, &str); 3] = [
        ("/m/a.flac", "A", 100, "h1"),
        ("/m/b.flac", "B", 100, "h2"),
        // Not hashed yet.
        ("/m/c.flac", "C", 100, ""),
    ];

    #[test]
    fn ratings_and_hearts_fill_in_only_what_was_never_set_here() {
        let engine = holding("marks", &ABC);
        let path = |p: &str| vec![p.to_string()];
        engine
            .library
            .set_rating(&path("/m/b.flac"), Some(3))
            .unwrap();
        engine.library.set_rating(&path("/m/b.flac"), None).unwrap();
        engine
            .library
            .set_favourite(&path("/m/b.flac"), true)
            .unwrap();
        engine
            .library
            .set_favourite(&path("/m/b.flac"), false)
            .unwrap();
        let marked = |stars: u32| {
            format!("<key>Rating</key><integer>{stars}</integer><key>Loved</key><true/>")
        };
        let computed = "<key>Rating</key><integer>60</integer><key>Rating Computed</key><true/><key>Favorited</key><true/>";
        let songs = [
            song(1, "A", 100, &marked(90)),
            song(2, "B", 100, &marked(100)),
            song(3, "C", 100, computed),
        ];
        import(&engine, &songs, &[]);
        let expected = [
            ("A".into(), true, Some(9)),
            ("B".into(), false, None),
            ("C".into(), true, None),
        ];
        assert_eq!(marks(&engine), expected);

        // Changed here since, then imported again from a newer file.
        engine
            .library
            .set_rating(&path("/m/a.flac"), Some(2))
            .unwrap();
        let before = ops(&engine);
        import(&engine, &[song(1, "A", 100, &marked(100))], &[]);
        assert_eq!(marks(&engine)[0], ("A".into(), true, Some(2)));
        assert_eq!(ops(&engine), before);
    }

    #[test]
    fn playlists_come_once_and_keep_what_was_changed_here() {
        let engine = holding("lists", &ABC);
        let songs = [
            song(1, "A", 100, ""),
            song(2, "B", 100, ""),
            song(3, "C", 100, ""),
        ];
        let folder = "<key>Folder</key><true/><key>Smart Info</key><data>AA==</data>";
        let lists = |road: &[u32]| {
            [
                playlist("L", "Library", "<key>Master</key><true/>", &[1, 2, 3]),
                playlist(
                    "M",
                    "Music",
                    "<key>Distinguished Kind</key><integer>4</integer><key>Smart Info</key><data>AA==</data>",
                    &[1],
                ),
                playlist("F", "Folder", folder, &[1]),
                playlist("S", "Jazz", "<key>Smart Info</key><data>AA==</data>", &[1]),
                playlist("R", "Road", "", road),
                playlist("D", "Dull", "", &[2]),
                playlist("N", "Nothing here", "", &[9]),
            ]
        };
        let report = import(&engine, &songs, &lists(&[2, 1, 2]));
        assert_eq!(report.playlists, 2);
        assert_eq!(report.smart, ["Jazz"]);
        let names = |titles: &[&str]| titles.iter().map(|t| t.to_string()).collect::<Vec<_>>();
        assert_eq!(
            playlists(&engine),
            [
                ("Dull".into(), names(&["B"])),
                ("Road".into(), names(&["B", "A", "B"]))
            ]
        );

        // Again, unchanged: nothing at all happens.
        let before = ops(&engine);
        import(&engine, &songs, &lists(&[2, 1, 2]));
        assert_eq!(ops(&engine), before);

        // Changed here, then a newer file with one more song.
        let QueryResult::Playlists { playlists: all } =
            engine.library.query(LibraryQuery::Playlists).unwrap()
        else {
            panic!()
        };
        let id = |name: &str| all.iter().find(|p| p.name == name).unwrap().id.clone();
        let first = entries(&engine, &id("Road")).remove(0).0;
        for query in [
            LibraryQuery::DeletePlaylist { id: id("Dull") },
            LibraryQuery::RenamePlaylist {
                id: id("Road"),
                name: "Trip".into(),
            },
            LibraryQuery::RemoveFromPlaylist {
                id: id("Road"),
                items: vec![first],
            },
        ] {
            engine.library.query(query).unwrap();
        }
        let report = import(&engine, &songs, &lists(&[2, 1, 2, 3]));
        assert_eq!(report.playlists, 1);
        assert_eq!(
            playlists(&engine),
            [("Trip".into(), names(&["A", "B", "C"]))]
        );
    }

    #[test]
    fn last_plays_come_once_and_are_never_scrobbled() {
        let engine = holding("plays", &ABC);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let played = |secs: u64| {
            let date =
                plist::Date::from(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs));
            format!(
                "<key>Play Count</key><integer>7</integer><key>Play Date UTC</key><date>{}</date>",
                date.to_xml_format()
            )
        };
        import(&engine, &[song(1, "A", 100, &played(now - 60))], &[]);
        assert_eq!(plays(&engine), [("A".into(), now - 60)]);
        for service in SCROBBLERS {
            let since = now - 14 * 86_400;
            assert_eq!(engine.library.unscrobbled(service, since).unwrap(), []);
        }

        // Its file moved since: still the same play.
        engine
            .library
            .db()
            .execute(
                "UPDATE tracks SET path = '/m/moved.flac' WHERE title = 'A'",
                [],
            )
            .unwrap();
        import(&engine, &[song(1, "A", 100, &played(now - 60))], &[]);
        assert_eq!(plays(&engine).len(), 1);
        // Played in iTunes since.
        import(&engine, &[song(1, "A", 100, &played(now - 30))], &[]);
        assert_eq!(plays(&engine).len(), 2);
    }

    #[test]
    fn the_earlier_date_added_stands() {
        let engine = holding("dates", &ABC);
        let added = |day: &str| format!("<key>Date Added</key><date>{day}T00:00:00Z</date>");
        let songs = [
            song(1, "A", 100, &added("2005-01-01")),
            song(2, "B", 100, &added("2050-01-01")),
        ];
        let before = engine.library.status().revision;
        import(&engine, &songs, &[]);
        let dates: Vec<i64> = engine
            .library
            .db()
            .prepare("SELECT added FROM tracks ORDER BY title")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(dates, [1_104_537_600, 2_000_000_000, 2_000_000_000]);
        assert_eq!(
            engine.library.status().revision,
            before + 1,
            "lists refetch"
        );
        import(&engine, &songs, &[]);
        assert_eq!(engine.library.status().revision, before + 1);
    }

    #[test]
    fn checking_changes_nothing_and_linked_engines_get_what_is_imported() {
        let (a, b) = (holding("a", &ABC), holding("b", &ABC));
        let songs = [song(1, "A", 100, RATED), song(2, "B", 100, "")];
        let lists = [playlist("R", "Road", "", &[1, 2])];
        let before = ops(&a);
        let checked = run(&a, true, &songs, &lists);
        assert_eq!(ops(&a), before);
        assert_eq!(playlists(&a), []);
        assert_eq!(import(&a, &songs, &lists), checked);
        // Imported on both before they met: one playlist.
        import(&b, &songs, &lists);
        meet(&a, &b);
        for engine in [&a, &b] {
            assert_eq!(
                playlists(engine),
                [("Road".into(), vec!["A".into(), "B".into()])]
            );
            assert_eq!(marks(engine)[0].2, Some(8));
        }
    }

    #[test]
    fn other_files_are_refused_without_quoting_them() {
        let engine = holding("refused", &ABC);
        let dir = crate::test_dir("itunes-refused");
        let path = dir.join("secret.txt");
        std::fs::write(&path, "hunter2").unwrap();
        let error = engine.library.import_itunes(&path, false).unwrap_err();
        assert!(error.to_string().contains("XML"), "{error}");
        assert!(!error.to_string().contains("hunter2"), "{error}");
        assert!(engine.library.import_itunes(&dir, false).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
