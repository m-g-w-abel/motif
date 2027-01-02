//! The music library: what files this device has, their tags, artwork and
//! identity keys, in a SQLite database. It knows nothing about playback.
//!
//! A scanner thread keeps the database in line with the library folders
//! (watching them for changes) and fills in audio hashes in the background.
//! Seek bar waveforms are decoded when asked for and cached by audio hash,
//! and so is the loudness of files without ReplayGain tags. Lyrics are read
//! when asked for, LRCLIB's cached by audio hash.

#[macro_use]
mod ratings;
mod artists;
pub mod catalog;
mod db;
pub mod downloads;
mod hash;
mod history;
mod imported;
mod loudness;
mod lyrics;
mod matches;
mod playlists;
mod scan;
mod servers;
mod streamed;
pub mod sync;
mod tags;
pub mod transcode;
mod waveform;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
};

use protocol::{
    Command, ContextKind, ImageKind, LibraryAlbum, LibraryArtist, LibraryFolder, LibraryQuery,
    LibraryStatus, LibraryTrack, Lyrics, LyricsLine, LyricsSource, QueryResult, SortRule,
    TrackFilter, TrackGroup, TrackImage, TrackKeys, TrackRef,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use tokio::sync::watch;

pub use lyrics::{LRCLIB, tls_roots};
pub use matches::{Match, Named, Where};
pub use streamed::Listed;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// State shared between the handle and the scanner thread.
pub(crate) struct Shared {
    status: watch::Sender<LibraryStatus>,
    art_dir: PathBuf,
    db_path: PathBuf,
    /// Images listed by [`Library::images`] (key → file), kept in memory so
    /// listing them never waits on the scanner's writes.
    extras: Mutex<HashMap<String, PathBuf>>,
    /// Files waiting for their loudness to be measured, and whether a
    /// thread is measuring them (see [`loudness::request`]).
    measuring: Mutex<(VecDeque<PathBuf>, bool)>,
    /// Files the library's decoders can't measure (those only FFmpeg
    /// plays), so they aren't tried again on every engine change.
    unmeasurable: Mutex<HashSet<PathBuf>>,
    /// Streamed songs measured since start, or being measured from their
    /// fetched file, by their key (see [`loudness::observer`]).
    streams: Mutex<HashSet<String>>,
    /// Songs to measure if they are opened as a stream ([`Library::ask_streams`]).
    asked: Mutex<HashSet<String>>,
    /// Whether background work is held ([`Library::hold_background`]).
    background_held: AtomicBool,
    /// Held while a file is decoded for its loudness: one at a time.
    decoding: Mutex<()>,
    /// Set when a measurement is cached, until [`Library::take_measured`].
    measured: AtomicBool,
    /// When LRCLIB last failed (see [`lyrics::BACKOFF`]).
    lrclib_failed: Mutex<Option<std::time::Instant>>,
    /// Files on their way into the download folder, which the scanner leaves
    /// till they are noted as copies ([`Library::landing`]).
    landing: Mutex<HashSet<PathBuf>>,
    /// The streaming sources whose songs can be downloaded ([`Library::set_downloadable`]).
    downloadable: Mutex<HashSet<String>>,
    /// The log changes here go to ([`Library::set_device`]).
    pub(crate) device: Mutex<String>,
}

impl Shared {
    pub(crate) fn update(&self, f: impl FnOnce(&mut LibraryStatus)) {
        self.status.send_modify(f);
    }
}

/// Handle to the library. Cheap to clone.
#[derive(Clone)]
pub struct Library {
    conn: Arc<Mutex<Connection>>,
    shared: Arc<Shared>,
    scanner: mpsc::Sender<scan::Request>,
}

/// A new folder for one test. Counted, as Windows' and macOS's clocks are coarse
/// enough to give two tests the same time, and so the same (locked) database.
#[cfg(test)]
fn test_dir(name: &str) -> std::path::PathBuf {
    static MADE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let n = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("motif-{name}-{}-{nanos}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

impl Library {
    /// Opens (creating if needed) the library in `data_dir` and starts the
    /// scanner thread, which scans all folders once at start-up.
    pub fn open(data_dir: &Path) -> Result<Self> {
        let art_dir = data_dir.join("art");
        fs::create_dir_all(&art_dir)?;
        let db_path = data_dir.join("library.db");
        let conn = db::open(&db_path)?;
        let status = LibraryStatus {
            roots: db::roots(&conn)?,
            tracks: db::track_count(&conn)?,
            missing: conn.query_row("SELECT count(*) FROM tracks WHERE missing = 1", [], |r| {
                r.get(0)
            })?,
            watching: db::watching(&conn),
            ..Default::default()
        };
        let shared = Arc::new(Shared {
            status: watch::channel(status).0,
            art_dir,
            db_path: db_path.clone(),
            extras: Mutex::default(),
            measuring: Mutex::default(),
            unmeasurable: Mutex::default(),
            streams: Mutex::default(),
            asked: Mutex::default(),
            background_held: AtomicBool::new(false),
            decoding: Mutex::default(),
            measured: AtomicBool::new(false),
            lrclib_failed: Mutex::default(),
            landing: Mutex::default(),
            downloadable: Mutex::default(),
            device: Mutex::default(),
        });
        let (scanner, requests) = mpsc::channel();
        let scanner_conn = db::open(&db_path)?;
        let (thread_shared, notify_tx) = (shared.clone(), scanner.clone());
        std::thread::Builder::new()
            .name("library-scan".into())
            .spawn(move || scan::run(thread_shared, scanner_conn, requests, notify_tx))?;
        let library = Self {
            conn: Arc::new(Mutex::new(conn)),
            shared,
            scanner,
        };
        library.set_download_status(0, None);
        Ok(library)
    }

    /// Holds (or lets go of) background work: audio hashing, thumbnails and
    /// measuring what linked engines play ([`Self::measure_served`]).
    /// Scans still run. Safe to repeat.
    pub fn hold_background(&self, held: bool) {
        (self.shared.background_held).store(held, Ordering::Relaxed);
        let _ = self.scanner.send(scan::Request::Hold(held));
    }

    pub fn subscribe(&self) -> watch::Receiver<LibraryStatus> {
        self.shared.status.subscribe()
    }

    pub fn status(&self) -> LibraryStatus {
        self.shared.status.borrow().clone()
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Answers a query. `Play`, `PlayAlbum` and `PlayPlaylist` are answered by
    /// [`Self::selection`] instead, since they act on the engine.
    pub fn query(&self, query: LibraryQuery) -> Result<QueryResult> {
        if let LibraryQuery::Waveform { path } = &query {
            return Ok(QueryResult::Waveform {
                levels: self.waveform(path)?,
            });
        }
        // These lock the database themselves.
        match query {
            LibraryQuery::RecentlyPlayed { offset, limit } => {
                return self.recently_played(offset, limit);
            }
            LibraryQuery::RecentlyPlayedAlbums { offset, limit } => {
                return self.recently_played_albums(offset, limit);
            }
            _ => {}
        }
        let conn = self.db();
        let device = self.device();
        Ok(match query {
            LibraryQuery::Status => QueryResult::Status {
                status: self.status(),
            },
            LibraryQuery::Tracks {
                search,
                sort,
                filter,
                offset,
                limit,
            } => {
                let fts = db::fts_query(search.as_deref());
                let filter = ratings::filter(&filter);
                let total = conn.query_row(
                    &format!(
                        "SELECT count(*) FROM tracks WHERE {} AND {filter}",
                        db::SEARCH
                    ),
                    [&fts],
                    |r| r.get(0),
                )?;
                let mut stmt = conn.prepare(&format!(
                    "SELECT {TRACK_COLUMNS} FROM tracks WHERE {} AND {filter} {} LIMIT ?2 OFFSET ?3",
                    db::SEARCH,
                    db::order(&sort)
                ))?;
                let tracks = stmt
                    .query_map(params![fts, limit, offset], library_track)?
                    .collect::<rusqlite::Result<_>>()?;
                QueryResult::Tracks {
                    total,
                    offset,
                    tracks,
                }
            }
            LibraryQuery::Groups {
                search,
                sort,
                filter,
            } => QueryResult::Groups {
                groups: groups(&conn, search.as_deref(), &sort, &filter)?,
            },
            LibraryQuery::Albums {
                search,
                artist,
                sort,
                filter,
                offset,
                limit,
            } => {
                let fts = db::fts_query(search.as_deref());
                let filter = format!(
                    "{} AND (?4 IS NULL OR {} = ?4) AND {}",
                    db::SEARCH,
                    artists::sql_key("coalesce(album_artist, artist, '')"),
                    ratings::filter(&filter)
                );
                let artist = artist.as_deref().map(artists::key);
                let total = conn.query_row(
                    &format!(
                        "SELECT count(DISTINCT {}) FROM tracks WHERE {filter}",
                        db::ALBUM_KEY,
                    ),
                    params![fts, limit, offset, artist],
                    |r| r.get(0),
                )?;
                let mut stmt = conn.prepare(&format!(
                    "SELECT {key} AS k, coalesce(album, ''), coalesce(album_artist, artist, ''), min(coalesce(original_year, year)),
                            count(*), sum(coalesce(duration_ms, 0)), {art}, {ALBUM_DEVICES}, max(device = ''), max(device = 'stream'),
                            {ALBUM_SOURCES}
                     FROM tracks WHERE {filter} GROUP BY k {order} LIMIT ?2 OFFSET ?3",
                    key = db::ALBUM_KEY,
                    art = db::ALBUM_ART,
                    order = db::album_order(&sort)
                ))?;
                let albums = stmt
                    .query_map(params![fts, limit, offset, artist], library_album)?
                    .collect::<rusqlite::Result<_>>()?;
                QueryResult::Albums {
                    total,
                    offset,
                    albums,
                }
            }
            LibraryQuery::Artists {
                search,
                album_artists,
                filter: only,
                offset,
                limit,
            } => {
                // Only the name's own FTS column matches; a track without an album artist counts under its artist.
                let (name, filter) = if album_artists {
                    (
                        "coalesce(album_artist, artist)",
                        "(album_artist IS NULL AND id IN (SELECT rowid FROM tracks_fts WHERE tracks_fts MATCH '{artist} : ' || ?1)
                          OR id IN (SELECT rowid FROM tracks_fts WHERE tracks_fts MATCH '{album_artist} : ' || ?1))",
                    )
                } else {
                    (
                        "artist",
                        "id IN (SELECT rowid FROM tracks_fts WHERE tracks_fts MATCH '{artist} : ' || ?1)",
                    )
                };
                let fts = db::fts_query(search.as_deref()).map(|q| format!("({q})"));
                let filter = format!(
                    "{name} IS NOT NULL AND shadowed = 0 AND {} AND (?1 IS NULL OR {filter})",
                    ratings::filter(&only)
                );
                let total = conn.query_row(
                    &format!("SELECT count(DISTINCT {name}) FROM tracks WHERE {filter}"),
                    [&fts],
                    |r| r.get(0),
                )?;
                let mut stmt = conn.prepare(&format!(
                    "SELECT {name} AS n, count(DISTINCT {key}), count(*), max(art)
                     FROM tracks WHERE {filter} GROUP BY n ORDER BY n COLLATE NOCASE LIMIT ?2 OFFSET ?3",
                    key = db::ALBUM_KEY,
                ))?;
                let artists = stmt
                    .query_map(params![fts, limit, offset], |r| {
                        Ok(LibraryArtist {
                            name: r.get(0)?,
                            albums: r.get(1)?,
                            tracks: r.get(2)?,
                            art: r.get(3)?,
                        })
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                QueryResult::Artists {
                    total,
                    offset,
                    artists,
                }
            }
            LibraryQuery::Folders {
                search,
                offset,
                limit,
            } => {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {FOLDER} AS dir, count(*), sum(coalesce(duration_ms, 0)), max(art)
                     FROM tracks WHERE device = '' GROUP BY dir ORDER BY dir"
                ))?;
                let wanted = words(search.as_deref().unwrap_or_default());
                let mut folders = Vec::new();
                for folder in stmt.query_map([], |r| {
                    let dir: String = r.get(0)?;
                    Ok(LibraryFolder {
                        path: dir.trim_end_matches(SEP).to_string(),
                        tracks: r.get(1)?,
                        duration_ms: r.get::<_, i64>(2)? as u64,
                        art: r.get(3)?,
                    })
                })? {
                    let folder = folder?;
                    let name = folder.path.rsplit(SEP).next().unwrap_or_default();
                    if words_match(&wanted, name) {
                        folders.push(folder);
                    }
                }
                let total = folders.len() as u32;
                QueryResult::Folders {
                    total,
                    offset,
                    folders: folders
                        .into_iter()
                        .skip(offset as usize)
                        .take(limit as usize)
                        .collect(),
                }
            }
            LibraryQuery::AlbumPosition {
                search,
                sort,
                album,
                filter,
            } => QueryResult::Position {
                index: groups(&conn, search.as_deref(), &sort, &filter)?
                    .into_iter()
                    .find(|g| g.key == album)
                    .map(|g| g.start),
            },
            LibraryQuery::Lookup { paths } => {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {TRACK_COLUMNS} FROM tracks WHERE path = ?1"
                ))?;
                let mut tracks = Vec::new();
                for path in paths.iter().take(1000) {
                    if let Some(track) = stmt.query_row([path], library_track).optional()? {
                        tracks.push(track);
                    }
                }
                QueryResult::Tracks {
                    total: tracks.len() as u32,
                    offset: 0,
                    tracks,
                }
            }
            LibraryQuery::AlbumTracks {
                albums,
                sort,
                filter,
            } => {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {TRACK_COLUMNS} FROM tracks WHERE {} = ?1 AND shadowed = 0 AND {} {}",
                    db::ALBUM_KEY,
                    ratings::filter(&filter),
                    db::order(&sort)
                ))?;
                let mut tracks = Vec::new();
                for album in &albums {
                    for track in stmt.query_map([album], library_track)? {
                        tracks.push(track?);
                    }
                }
                QueryResult::Tracks {
                    total: tracks.len() as u32,
                    offset: 0,
                    tracks,
                }
            }
            LibraryQuery::Downloaded => {
                drop(conn);
                self.downloaded()?
            }
            LibraryQuery::SetDownloaded {
                member,
                downloaded,
                quality,
            } => {
                drop(conn);
                self.set_downloaded(&member, downloaded, quality)?;
                QueryResult::Done
            }
            LibraryQuery::SetDownloadFolder { path } => {
                drop(conn);
                self.set_download_folder(&path)?;
                QueryResult::Done
            }
            LibraryQuery::SetDownloadAuto { mb } => {
                drop(conn);
                self.set_download_auto(mb)?;
                QueryResult::Done
            }
            LibraryQuery::Playlists => QueryResult::Playlists {
                playlists: playlists::list(&conn)?,
            },
            LibraryQuery::PlaylistTracks { id } => QueryResult::PlaylistTracks {
                entries: playlists::entries(&conn, &id)?,
            },
            LibraryQuery::CreatePlaylist { id, name, paths } => {
                playlists::create(&conn, &device, &id, &name, &paths)?;
                self.playlists_changed()
            }
            LibraryQuery::RenamePlaylist { id, name } => {
                playlists::rename(&conn, &device, &id, &name)?;
                self.playlists_changed()
            }
            LibraryQuery::DeletePlaylist { id } => {
                playlists::delete(&conn, &device, &id)?;
                self.playlists_changed()
            }
            LibraryQuery::AddToPlaylist { id, op, paths } => {
                playlists::add(&conn, &device, &id, &op, &paths)?;
                self.playlists_changed()
            }
            LibraryQuery::RemoveFromPlaylist { id, items } => {
                playlists::remove(&conn, &device, &id, &items)?;
                self.playlists_changed()
            }
            LibraryQuery::MovePlaylistItem { id, item, before } => {
                playlists::move_item(&conn, &device, &id, &item, before.as_deref())?;
                self.playlists_changed()
            }
            LibraryQuery::SetFavourite { paths, favourite } => {
                drop(conn);
                self.set_favourite(&paths, favourite)?;
                QueryResult::Done
            }
            LibraryQuery::SetRating { paths, rating } => {
                drop(conn);
                self.set_rating(&paths, rating)?;
                QueryResult::Done
            }
            LibraryQuery::SongSources { track } => {
                drop(conn);
                QueryResult::SongSources {
                    sources: self.song_sources(&track)?,
                }
            }
            LibraryQuery::PinSource { track, source } => {
                drop(conn);
                let at = source.as_ref().map(Where::try_from).transpose()?;
                self.pin_source(&track, at)?;
                QueryResult::Done
            }
            LibraryQuery::WrongMatch {
                track,
                source,
                wrong,
            } => {
                drop(conn);
                self.wrong_match(&track, Where::try_from(&source)?, wrong)?;
                QueryResult::Done
            }
            LibraryQuery::AddStreamed { songs } => {
                drop(conn);
                QueryResult::Added {
                    paths: self.add_streamed(&songs)?,
                }
            }
            LibraryQuery::ImportPlaylist {
                source,
                id,
                name,
                songs,
            } => {
                drop(conn);
                self.import_playlist(&source, &id, &name, &songs)?
            }
            LibraryQuery::RemoveStreamed { paths } => {
                drop(conn);
                self.remove_streamed(&paths)?;
                QueryResult::Done
            }
            LibraryQuery::AlbumOnline { .. }
            | LibraryQuery::AlbumPage { .. }
            | LibraryQuery::ArtistOnline { .. } => {
                return Err(Error::Other(
                    "the sources look albums and artists up".into(),
                ));
            }
            LibraryQuery::OnlyHere { .. } => {
                return Err(Error::Other("the sources say what they still have".into()));
            }
            LibraryQuery::SetArtistId { name, musicbrainz } => {
                drop(conn);
                self.set_artist_id(&name, musicbrainz.as_deref())?;
                QueryResult::Done
            }
            LibraryQuery::Stations { .. } => {
                return Err(Error::Other("the sources list stations".into()));
            }
            LibraryQuery::Waveform { .. }
            | LibraryQuery::RecentlyPlayed { .. }
            | LibraryQuery::RecentlyPlayedAlbums { .. } => unreachable!("answered above"),
            LibraryQuery::Play { .. }
            | LibraryQuery::PlayAlbum { .. }
            | LibraryQuery::PlayFolder { .. }
            | LibraryQuery::PlayPlaylist { .. } => {
                return Err(Error::Other("play queries go through selection()".into()));
            }
            LibraryQuery::Lyrics { .. }
            | LibraryQuery::StreamedLyrics { .. }
            | LibraryQuery::SaveLyrics { .. } => {
                return Err(Error::Other(
                    "lyrics queries go through lyrics() and save_lyrics()".into(),
                ));
            }
            LibraryQuery::Heard => {
                return Err(Error::Other("the engine answers what is heard".into()));
            }
            LibraryQuery::AddRoot { path } => {
                let path =
                    fs::canonicalize(&path).map_err(|e| Error::Other(format!("{path}: {e}")))?;
                if !path.is_dir() {
                    return Err(Error::Other(format!("{} is not a folder", path.display())));
                }
                let path = path
                    .to_str()
                    .ok_or_else(|| Error::Other("folder name is not UTF-8".into()))?;
                conn.execute("INSERT OR IGNORE INTO roots (path) VALUES (?1)", [path])?;
                self.roots_changed(&conn)?;
                QueryResult::Done
            }
            LibraryQuery::RemoveRoot { path } => {
                // Roots are stored resolved (AddRoot canonicalizes), so resolve this
                // one too; a folder that no longer exists is matched as given.
                let path = fs::canonicalize(&path)
                    .ok()
                    .and_then(|p| p.to_str().map(str::to_string))
                    .unwrap_or(path);
                // Removing a folder in Motif is the one way tracks leave the library.
                conn.execute("DELETE FROM roots WHERE path = ?1", [&path])?;
                conn.execute(
                    &format!("DELETE FROM tracks WHERE {}", db::UNDER_ROOT),
                    [&path],
                )?;
                self.roots_changed(&conn)?;
                QueryResult::Done
            }
            LibraryQuery::Rescan => {
                let _ = self.scanner.send(scan::Request::Rescan);
                QueryResult::Done
            }
            LibraryQuery::SetWatching { enabled } => {
                db::set_watching(&conn, enabled)?;
                self.shared.update(|s| s.watching = enabled);
                let _ = self.scanner.send(scan::Request::Roots);
                QueryResult::Done
            }
        })
    }

    fn playlists_changed(&self) -> QueryResult {
        self.shared.update(|s| s.playlists += 1);
        QueryResult::Done
    }

    fn roots_changed(&self, conn: &Connection) -> Result<()> {
        let (roots, tracks) = (db::roots(conn)?, db::track_count(conn)?);
        self.shared.update(|s| {
            s.roots = roots;
            s.tracks = tracks;
            s.revision += 1;
        });
        let _ = self.scanner.send(scan::Request::Roots);
        Ok(())
    }

    /// The engine command that plays what a `Play`, `PlayAlbum` or `PlayPlaylist` query
    /// selects: the tracks in order as the context, labelled, from the start index.
    pub fn selection(&self, query: &LibraryQuery) -> Result<Command> {
        let conn = self.db();
        if let LibraryQuery::PlayPlaylist { id, start } = query {
            let (name, entries) = playlists::named_entries(&conn, id)?;
            if entries.is_empty() {
                return Err(Error::Other("nothing to play".into()));
            }
            return Ok(Command::SetContext {
                tracks: entries.into_iter().map(|e| e.track.track).collect(),
                start: Some(*start),
                kind: ContextKind::List,
                label: Some(name),
            });
        }
        let (sql, arg, start, kind) = match query {
            LibraryQuery::Play {
                search,
                sort,
                filter,
                start,
            } => (
                format!(
                    "SELECT {TRACK_COLUMNS} FROM tracks WHERE {} AND {} {}",
                    db::SEARCH,
                    ratings::filter(filter),
                    db::order(sort)
                ),
                db::fts_query(search.as_deref()),
                *start,
                ContextKind::List,
            ),
            LibraryQuery::PlayFolder { path, start } => (
                // The folder's own tracks, as `Folders` counts them.
                format!(
                    "SELECT {TRACK_COLUMNS} FROM tracks WHERE {FOLDER} = ?1 || '{SEP}' ORDER BY path"
                ),
                Some(path.clone()),
                *start,
                ContextKind::List,
            ),
            LibraryQuery::PlayAlbum {
                album,
                sort,
                start,
                filter,
            } => (
                format!(
                    "SELECT {TRACK_COLUMNS} FROM tracks WHERE {} = ?1 AND shadowed = 0 AND {} {}",
                    db::ALBUM_KEY,
                    ratings::filter(filter),
                    db::order(sort)
                ),
                Some(album.clone()),
                start.unwrap_or(0),
                ContextKind::Album,
            ),
            _ => return Err(Error::Other("not a play query".into())),
        };
        let mut stmt = conn.prepare(&sql)?;
        let tracks = stmt
            .query_map([arg], library_track)?
            .map(|t| t.map(|t| t.track))
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if tracks.is_empty() {
            return Err(Error::Other("nothing to play".into()));
        }
        let label = match query {
            LibraryQuery::Play {
                search: Some(search),
                ..
            } if !search.trim().is_empty() => Some(format!("Search: {}", search.trim())),
            LibraryQuery::Play { .. } => Some("Library".into()),
            LibraryQuery::PlayFolder { path, .. } => path.rsplit(SEP).next().map(Into::into),
            _ => tracks[0].album.clone(),
        };
        Ok(Command::SetContext {
            tracks,
            start: Some(start),
            kind,
            label,
        })
    }

    /// A file on this device holding `track`, matched by identity keys (audio
    /// hash, MusicBrainz recording, ISRC) or, failing those, by artist, title
    /// and duration. Used for references queued on other devices.
    pub fn find(&self, track: &TrackRef) -> Option<PathBuf> {
        // An online song's download by what it is of: its length can be off
        // what the source says.
        let online = match track.source.as_str() {
            "local" => track.id.clone(),
            source => format!("stream:{source}:{}", track.id),
        };
        let conn = self.db();
        let copy = conn
            .prepare_cached(
                "SELECT path FROM downloads WHERE source = ?1 AND source GLOB 'stream:*'",
            )
            .and_then(|mut stmt| {
                stmt.query_row([online], |r| r.get::<_, String>(0))
                    .optional()
            })
            .ok()
            .flatten();
        let there = |path: String| Some(PathBuf::from(path)).filter(|path| path.is_file());
        (copy.and_then(there)).or_else(|| there(sync::locate(&conn, &track.into())?))
    }

    /// `track` as the library has it, if it does: a file here, a linked
    /// engine's copy or a streamed song, matched as [`Library::find`] does.
    pub fn held(&self, track: &TrackRef) -> Option<TrackRef> {
        Some(TrackRef {
            source: "local".into(),
            id: sync::locate(&self.db(), &track.into())?,
            ..track.clone()
        })
    }

    /// The ReplayGain values for the file at `path`: its tags, else its
    /// measured loudness (album gain once every track of its album is
    /// measured or tagged). All `None` if it isn't in the library or has
    /// neither.
    pub fn replay_gain(&self, path: &Path) -> protocol::ReplayGain {
        let Some(path) = path.to_str() else {
            return Default::default();
        };
        let conn = self.db();
        // Each track's tags, measurement and duration.
        let row = |r: &Row| -> rusqlite::Result<_> {
            let tags: (Option<f64>, Option<f64>, Option<f64>, Option<f64>) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            let measured: Option<(Option<f64>, f64)> = r
                .get::<_, Option<f64>>(5)?
                .map(|peak| (r.get(4).ok().flatten(), peak));
            Ok((tags, measured, r.get::<_, Option<f64>>(6)?.unwrap_or(0.0)))
        };
        let select = format!(
            "SELECT rg_track_gain, rg_track_peak, rg_album_gain, rg_album_peak,
                    l.lufs, l.peak, duration_ms, {} FROM tracks
             LEFT JOIN loudness l ON l.hash = audio_hash",
            db::ALBUM_KEY
        );
        let Ok((tags, measured, _, album)) =
            conn.query_row(&format!("{select} WHERE path = ?1"), [path], |r| {
                let (tags, measured, ms) = row(r)?;
                Ok((tags, measured, ms, r.get::<_, String>(7)?))
            })
        else {
            return Default::default();
        };
        let f32s = |v: Option<f64>| v.map(|v| v as f32);
        if tags.0.is_some() || measured.is_none() {
            return protocol::ReplayGain {
                track_gain: f32s(tags.0),
                track_peak: f32s(tags.1),
                album_gain: f32s(tags.2),
                album_peak: f32s(tags.3),
            };
        }
        let (lufs, peak) = measured.unwrap_or_default();
        // Every track's loudness, from its tag or measurement, or None if one is unknown.
        let tracks: Option<Vec<_>> = conn
            .prepare(&format!(
                "{select} WHERE missing = 0 AND {} = ?1",
                db::ALBUM_KEY
            ))
            .and_then(|mut stmt| {
                stmt.query_map([&album], |r| {
                    let ((gain, tag_peak, ..), measured, ms) = row(r)?;
                    Ok(match (gain, measured) {
                        (Some(gain), _) => Some((
                            Some(loudness::REFERENCE - gain),
                            tag_peak.unwrap_or(0.0),
                            ms,
                        )),
                        (None, Some((lufs, peak))) => Some((lufs, peak, ms)),
                        (None, None) => None,
                    })
                })?
                .collect::<rusqlite::Result<_>>()
            })
            .unwrap_or_default();
        let album = tracks.as_deref().and_then(loudness::album);
        protocol::ReplayGain {
            track_gain: f32s(lufs.map(|l| loudness::REFERENCE - l)),
            track_peak: Some(peak as f32),
            album_gain: f32s(album.map(|a| a.0)),
            album_peak: f32s(album.map(|a| a.1)),
        }
    }

    /// Measures the loudness of the library files at `paths` that have no
    /// ReplayGain tags or cached measurement, in order on a background
    /// thread; [`Self::take_measured`] says when one is cached.
    pub fn measure(&self, paths: Vec<PathBuf>) {
        loudness::request(&self.shared, paths);
    }

    /// [`Self::measure`]s a file a linked engine opened, which gets the result
    /// with the catalog; not while background work is held. Safe to repeat.
    pub fn measure_served(&self, path: &Path) {
        if !self.shared.background_held.load(Ordering::Relaxed) {
            self.measure(vec![path.to_owned()]);
        }
    }

    /// Notes that the songs called `keys` are to be measured once opened, if
    /// they stream: [`Self::take_asked`] then says so, once.
    pub fn ask_streams(&self, keys: impl Iterator<Item = String>) {
        self.shared.asked.lock().unwrap().extend(keys);
    }

    pub fn take_asked(&self, key: &str) -> bool {
        self.shared.asked.lock().unwrap().remove(key)
    }

    /// Measures a streamed song from the file its source fetches it into, in
    /// the background, and keeps it as `key` as [`Self::loudness_observer`]
    /// does. `fetched` waits for the whole song, then opens it.
    pub fn measure_fetched(
        &self,
        key: &str,
        fetched: impl FnOnce() -> Option<engine::Opener> + Send + 'static,
    ) {
        loudness::measure_fetched(&self.shared, key, fetched);
    }

    /// The track gain measured for the streamed song kept as `key`
    /// ([`Self::loudness_observer`], [`Self::measure_fetched`]), if it was.
    pub fn stream_gain(&self, key: &str) -> protocol::ReplayGain {
        let measured: Option<(Option<f64>, f64)> = self
            .db()
            .query_row(
                "SELECT lufs, peak FROM loudness WHERE hash = ?1",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        let Some((lufs, peak)) = measured else {
            return Default::default();
        };
        protocol::ReplayGain {
            track_gain: lufs.map(|l| (loudness::REFERENCE - l) as f32),
            track_peak: Some(peak as f32),
            ..Default::default()
        }
    }

    /// Watches the decodes of a streamed song for the engine
    /// ([`engine::Source::Stream`]'s `observe`): one played whole is
    /// measured and kept as `key` for [`Self::stream_gain`];
    /// [`Self::take_measured`] then says so.
    pub fn loudness_observer(&self, key: &str) -> engine::Observer {
        loudness::observer(&self.shared, key)
    }

    /// Whether a measurement was cached since the last call, which can
    /// change what [`Self::replay_gain`] returns.
    pub fn take_measured(&self) -> bool {
        self.shared.measured.swap(false, Ordering::Relaxed)
    }

    /// The MusicBrainz release (album) ID tagged on the track at `path`.
    pub fn musicbrainz_album(&self, path: &str) -> Option<String> {
        self.db()
            .query_row(
                "SELECT musicbrainz_album FROM tracks WHERE path = ?1",
                [path],
                |r| r.get(0),
            )
            .ok()
            .flatten()
    }

    /// The seek bar waveform of the track at `path` (see [`waveform::compute`]),
    /// cached by audio hash or decoded now, which takes a moment for a long
    /// file. The database isn't locked meanwhile.
    pub fn waveform(&self, path: &str) -> Result<Vec<u8>> {
        let known: Option<String> = self
            .db()
            .query_row(
                "SELECT audio_hash FROM tracks WHERE path = ?1",
                [path],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| Error::Other("not in the library".into()))?;
        if known.as_deref() == Some("") {
            return Err(Error::Other("the file can't be decoded".into()));
        }
        // Not hashed yet: a FLAC's hash is free, others are hashed after decoding.
        let hash = known.or_else(|| hash::flac_hash(Path::new(path)));
        if let Some(hash) = &hash {
            let cached = self
                .db()
                .query_row(
                    "SELECT levels FROM waveforms WHERE hash = ?1",
                    [hash],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(levels) = cached {
                return Ok(levels);
            }
        }
        let levels = waveform::compute(Path::new(path)).map_err(Error::Other)?;
        let Ok(hash) = hash.map_or_else(|| hash::audio_hash(Path::new(path)), Ok) else {
            return Ok(levels);
        };
        let stored = levels.clone();
        self.write_aside("waveform", move |conn| {
            conn.execute(
                "INSERT OR REPLACE INTO waveforms (hash, levels) VALUES (?1, ?2)",
                params![hash, stored],
            )
        });
        Ok(levels)
    }

    /// Runs `write` on a connection and thread of its own: the scanner may
    /// hold the write lock for seconds, and neither queries nor the answer
    /// that made `what` wait.
    fn write_aside(
        &self,
        what: &'static str,
        write: impl FnOnce(&Connection) -> rusqlite::Result<usize> + Send + 'static,
    ) {
        let db_path = self.shared.db_path.clone();
        std::thread::spawn(move || {
            let store = || -> rusqlite::Result<()> {
                let conn = Connection::open(db_path)?;
                conn.busy_timeout(std::time::Duration::from_secs(30))?;
                write(&conn)?;
                Ok(())
            };
            if let Err(err) = store() {
                tracing::warn!(%err, "can't cache {what}");
            }
        });
    }

    /// The lyrics of the track at `path` (see [`LibraryQuery::Lyrics`]), from
    /// the LRCLIB server at `lrclib` if it is on and nothing local has them.
    /// The database isn't locked while LRCLIB answers.
    pub fn lyrics(&self, path: &str, lrclib: Option<&str>) -> Result<Option<Lyrics>> {
        type Row = (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
        );
        let (title, artist, album, duration_ms, hash): Row = self
            .db()
            .query_row(
                "SELECT title, coalesce(artist, album_artist), album, duration_ms, audio_hash
                 FROM tracks WHERE path = ?1",
                [path],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?
            .ok_or_else(|| Error::Other("not in the library".into()))?;
        let file = Path::new(path);
        // Sidecars beat embedded lyrics, but synced beats plain first (#90).
        let sidecars = lyrics::sidecars(file).into_iter();
        let embedded = lyrics::embedded(file).into_iter();
        let local = lyrics::best(
            (sidecars.map(|l| (LyricsSource::Sidecar, l)))
                .chain(embedded.map(|l| (LyricsSource::Embedded, l))),
        );
        let found = |best: Option<(LyricsSource, Vec<LyricsLine>)>| {
            Ok(best.map(|(source, lines)| Lyrics { source, lines }))
        };
        if local
            .as_ref()
            .is_some_and(|(_, lines)| lyrics::synced(lines))
        {
            return found(local);
        }
        // Not hashed yet: a FLAC's hash is free; others are asked for uncached
        // until the scanner hashes them. A streamed song (#376) is cached by its path.
        let hash = hash
            .filter(|h| !h.is_empty())
            .or_else(|| path.starts_with("stream:").then(|| path.to_owned()))
            .or_else(|| hash::flac_hash(file));
        self.lrclib_lyrics(local, lrclib, (title, artist, album, duration_ms), hash)
    }

    /// The lyrics of a song a source streams that isn't in the library: LRCLIB's,
    /// cached under the key its library row would have (`stream:<source>:<id>`).
    pub fn streamed_lyrics(
        &self,
        track: &TrackRef,
        lrclib: Option<&str>,
    ) -> Result<Option<Lyrics>> {
        let key = format!("stream:{}:{}", track.source, track.id);
        let duration = track.duration_ms.map(|d| d as i64);
        let tags = (
            track.title.clone(),
            track.artist.clone(),
            track.album.clone(),
            duration,
        );
        self.lrclib_lyrics(None, lrclib, tags, Some(key))
    }

    /// The best of `local` and LRCLIB's lyrics for the song with `tags` (title, artist, album,
    /// duration), cached under `hash` when there is one.
    fn lrclib_lyrics(
        &self,
        local: Option<(LyricsSource, Vec<LyricsLine>)>,
        lrclib: Option<&str>,
        tags: (Option<String>, Option<String>, Option<String>, Option<i64>),
        hash: Option<String>,
    ) -> Result<Option<Lyrics>> {
        let (title, artist, album, duration_ms) = tags;
        let found = |best: Option<(LyricsSource, Vec<LyricsLine>)>| {
            Ok(best.map(|(source, lines)| Lyrics { source, lines }))
        };
        let (Some(base), Some(title), Some(artist)) = (lrclib, title, artist) else {
            return found(local);
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let cached: Option<(Option<String>, Option<String>, i64)> = match &hash {
            Some(hash) => self
                .db()
                .query_row(
                    "SELECT synced, plain, fetched FROM lyrics WHERE hash = ?1",
                    [hash],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?,
            None => None,
        };
        let (synced, plain) = match cached {
            Some((synced, plain, fetched))
                if synced.is_some() || plain.is_some() || now - fetched < lyrics::RETRY_SECS =>
            {
                (synced, plain)
            }
            _ => {
                let failed = *self.shared.lrclib_failed.lock().unwrap();
                if failed.is_some_and(|at| at.elapsed() < lyrics::BACKOFF) {
                    return found(local);
                }
                let duration = duration_ms.map(|d| d.max(0) as u64);
                let fetched = match lyrics::fetch(base, &artist, &title, album.as_deref(), duration)
                {
                    Ok(fetched) => fetched.unwrap_or_default(),
                    Err(err) => {
                        tracing::warn!(title, %err, "can't ask LRCLIB for lyrics");
                        *self.shared.lrclib_failed.lock().unwrap() =
                            Some(std::time::Instant::now());
                        return found(local);
                    }
                };
                if let Some(hash) = hash {
                    let stored = fetched.clone();
                    self.write_aside("lyrics", move |conn| {
                        conn.execute(
                            "INSERT OR REPLACE INTO lyrics (hash, synced, plain, fetched)
                             VALUES (?1, ?2, ?3, ?4)",
                            params![hash, stored.0, stored.1, now],
                        )
                    });
                }
                fetched
            }
        };
        // Local plain lyrics beat LRCLIB's plain ones, not its synced ones.
        let fetched = [synced, plain]
            .into_iter()
            .flatten()
            .map(|text| (LyricsSource::Lrclib, lyrics::parse(&text)));
        found(lyrics::best(local.into_iter().chain(fetched)))
    }

    /// Writes the lyrics [`Self::lyrics`] finds as `<track>.lrc` next to the
    /// file, every time moved by `offset_ms` (positive is later).
    pub fn save_lyrics(&self, path: &str, offset_ms: i32, lrclib: Option<&str>) -> Result<()> {
        let lyrics = self
            .lyrics(path, lrclib)?
            .ok_or_else(|| Error::Other("no lyrics to save".into()))?;
        let file = Path::new(path).with_extension("lrc");
        let text = match fs::read_to_string(&file) {
            // The lyrics came from this file: move its offset, keeping word stamps and tags.
            Ok(existing)
                if lyrics.source == LyricsSource::Sidecar
                    && lyrics::synced(&lyrics::parse(&existing)) =>
            {
                lyrics::shift(&existing, offset_ms)
            }
            Ok(_) => {
                return Err(Error::Other(format!(
                    "{} already exists; not replacing it",
                    file.display()
                )));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                lyrics::to_lrc(&lyrics.lines, offset_ms)
            }
            // Unreadable (not UTF-8, say): leave it alone too.
            Err(err) => return Err(Error::Other(format!("{}: {err}", file.display()))),
        };
        fs::write(&file, text)
            .map_err(|e| Error::Other(format!("can't save {}: {e}", file.display())))
    }

    /// The image file for artwork `key`, scaled to fit `size` pixels (made
    /// once and cached) or full size. A picture embedded in a track has no
    /// file of its own at full size: [`Self::art_image`] reads it.
    pub fn art(&self, key: &str, size: Option<u32>) -> Result<PathBuf> {
        let source = self.art_source(key)?;
        let embedded = tags::is_audio(&source);
        // Never upscaled: an image no larger than asked for is sent as it is.
        let fits = |(w, h): (u32, u32)| size.is_none_or(|size| w.max(h) <= size);
        match size {
            Some(size) if embedded || !image::image_dimensions(&source).is_ok_and(fits) => {
                thumbnail(&self.shared, key, &source, size, &|| {
                    self.tracks_with_art(key)
                })
            }
            None if embedded => Err(Error::Other("embedded artwork has no file".into())),
            _ => Ok(source),
        }
    }

    /// Artwork `key` as [`Self::art`] gives it, read, with its media type.
    pub fn art_image(&self, key: &str, size: Option<u32>) -> Result<(Vec<u8>, &'static str)> {
        let bytes = match size {
            Some(_) => fs::read(self.art(key, size)?)?,
            None => art_bytes(key, &self.art_source(key)?, &|| self.tracks_with_art(key))?,
        };
        let png = bytes.starts_with(b"\x89PNG");
        Ok((bytes, if png { "image/png" } else { "image/jpeg" }))
    }

    fn tracks_with_art(&self, key: &str) -> Vec<PathBuf> {
        tracks_with_art(&self.db(), key)
    }

    /// Where artwork `key` comes from: an image file, or a track it is embedded in.
    fn art_source(&self, key: &str) -> Result<PathBuf> {
        let stored: Option<String> = self
            .db()
            .query_row("SELECT path FROM art WHERE key = ?1", [key], |r| r.get(0))
            .optional()?;
        stored
            .map(PathBuf::from)
            .or_else(|| self.shared.extras.lock().unwrap().get(key).cloned())
            .ok_or_else(|| Error::Other("no such artwork".into()))
    }

    /// Every image of the track at `path`, named when it says what it shows:
    /// its own art first, then the other pictures embedded in it, then the
    /// other images in its folder (back, booklet, disc…). Read when asked,
    /// not at scan (#18).
    pub fn images(&self, path: &str) -> Result<Vec<TrackImage>> {
        let art: Option<String> = self
            .db()
            .query_row("SELECT art FROM tracks WHERE path = ?1", [path], |r| {
                r.get(0)
            })
            .optional()?
            .ok_or_else(|| Error::Other("not in the library".into()))?;
        let file = Path::new(path);
        let pictures = tags::pictures(file);
        let mut folder: Vec<PathBuf> = file
            .parent()
            .and_then(|dir| fs::read_dir(dir).ok())
            .into_iter()
            .flatten()
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| tags::is_image(p))
            .collect();
        folder.sort();
        let shown: Option<String> = art.as_ref().and_then(|key| {
            self.db()
                .query_row("SELECT path FROM art WHERE key = ?1", [key], |r| r.get(0))
                .ok()
        });
        // Only read the database: the scanner may hold its write lock for
        // seconds, so new keys go in memory for `art` to find.
        let mut found: Vec<(String, PathBuf, Option<ImageKind>)> = pictures
            .iter()
            .map(|(bytes, _, kind)| (scan::art_key(bytes), file.to_path_buf(), *kind))
            .collect();
        for image in folder {
            let (Some(name), Ok(meta)) = (image.to_str(), fs::metadata(&image)) else {
                continue;
            };
            if shown.as_deref() == Some(name) {
                continue;
            }
            // Keyed by content like embedded art, so a copy of a track's
            // cover shows once; large booklet scans by path, size and
            // modification time instead, so they aren't read each time.
            let small = meta.len() <= CONTENT_KEY_LIMIT;
            let key = match small.then(|| fs::read(&image).ok()).flatten() {
                Some(bytes) => scan::art_key(&bytes),
                None => {
                    let id = format!("{name}\0{}\0{:?}", meta.len(), meta.modified().ok());
                    scan::art_key(id.as_bytes())
                }
            };
            let kind = tags::image_kind(&image);
            found.push((key, image, kind));
        }
        let mut images: Vec<TrackImage> = art
            .map(|key| {
                // Named by its picture type if embedded, else by its file name.
                let kind = match found.iter().find(|(k, ..)| *k == key) {
                    Some((.., kind)) => *kind,
                    None => shown
                        .as_deref()
                        .and_then(|p| tags::image_kind(Path::new(p))),
                };
                TrackImage { key, kind }
            })
            .into_iter()
            .collect();
        let mut extras = self.shared.extras.lock().unwrap();
        for (key, file, kind) in found {
            if !images.iter().any(|i| i.key == key) {
                extras.insert(key.clone(), file);
                images.push(TrackImage { key, kind });
            }
        }
        Ok(images)
    }
}

/// Folder images up to this size are keyed by their content (see
/// [`Library::images`]).
const CONTENT_KEY_LIMIT: u64 = 2 << 20;

/// The artwork size the player bar asks for. The scanner makes it for all
/// artwork in the background, so the bar's cover shows at once (#59).
pub const BAR_ART_SIZE: u32 = 128;

fn thumb_path(shared: &Shared, key: &str, size: u32) -> PathBuf {
    shared.art_dir.join(format!("{key}-{size}.jpg"))
}

/// Artwork `key` (stored at `source`) scaled to fit `size`, made and cached
/// on first use.
fn thumbnail(
    shared: &Shared,
    key: &str,
    source: &Path,
    size: u32,
    others: &dyn Fn() -> Vec<PathBuf>,
) -> Result<PathBuf> {
    let size = size.clamp(32, 1024);
    let thumb = thumb_path(shared, key, size);
    if !thumb.exists() {
        let image = image::load_from_memory(&art_bytes(key, source, others)?)
            .map_err(|e| Error::Other(e.to_string()))?;
        // Embedded pictures get here at any size: never upscaled either.
        let image = if image.width().max(image.height()) > size {
            image.thumbnail(size, size)
        } else {
            image
        };
        let mut out = Vec::new();
        image
            .into_rgb8()
            .write_to(
                &mut std::io::Cursor::new(&mut out),
                image::ImageFormat::Jpeg,
            )
            .map_err(|e| Error::Other(e.to_string()))?;
        // Written aside and renamed, so a request racing the scanner never
        // reads a half-written file.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let part = thumb.with_extension(format!("{}.part", NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::write(&part, out)?;
        fs::rename(&part, &thumb)?;
    }
    Ok(thumb)
}

/// The bytes of artwork `key` stored at `source`: an image file, or a
/// picture embedded in an audio file. If that file is gone or has another
/// cover now, the picture is read from one of the `others` that show it.
fn art_bytes(key: &str, source: &Path, others: &dyn Fn() -> Vec<PathBuf>) -> Result<Vec<u8>> {
    if !tags::is_audio(source) && source.exists() {
        return Ok(fs::read(source)?);
    }
    tags::embedded(source, key)
        .or_else(|| {
            let others = others();
            // A moved album's cover row names its old file; a folder image is
            // cheaper to check than reading every track for a picture.
            let mut folders = tags::FolderArt::default();
            others
                .iter()
                .filter_map(|track| folders.find(track).filter(|image| image.key == key))
                .find_map(|image| fs::read(image.path).ok())
                .or_else(|| others.iter().find_map(|track| tags::embedded(track, key)))
        })
        .ok_or_else(|| Error::Other("artwork not in its file".into()))
}

/// Present tracks showing artwork `key`.
fn tracks_with_art(conn: &Connection, key: &str) -> Vec<PathBuf> {
    conn.prepare("SELECT path FROM tracks WHERE art = ?1 AND missing = 0")
        .and_then(|mut stmt| {
            stmt.query_map([key], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

const TRACK_COLUMNS: &str = concat!(
    "id, path, title, artist, album, album_artist, track_no, disc_no, year, genre, \
     duration_ms, codec, sample_rate, bit_depth, channels, bitrate, musicbrainz_recording, isrc, audio_hash, art, \
     missing, problem, original_year, ",
    favourite!(),
    ", ",
    rating!(),
    ", ",
    // The engines holding the audio ([`LibraryTrack::devices`]), this one
    // under its own key: the row's, those of rows with its audio hash, and a
    // downloaded copy's source (whatever the two are hashed as).
    // Streamed songs (streamed.rs) are on none.
    "(SELECT group_concat(d, ' ') FROM (
         SELECT CASE device WHEN '' THEN (SELECT value FROM settings WHERE key = 'device') ELSE device END AS d
         FROM tracks t WHERE t.id = tracks.id
         UNION SELECT CASE device WHEN '' THEN (SELECT value FROM settings WHERE key = 'device') ELSE device END
         FROM tracks t WHERE t.audio_hash = nullif(tracks.audio_hash, '')
         UNION SELECT s.device FROM tracks s JOIN downloads ON downloads.source = s.path
         WHERE downloads.path = tracks.path AND s.missing = 0) WHERE d != 'stream')"
);

#[cfg(not(windows))]
const SEP: char = '/';
#[cfg(windows)]
const SEP: char = '\\';
/// A track's folder, ending in its separator: `rtrim` by every character but
/// the separator leaves the path up to its last one.
#[cfg(not(windows))]
const FOLDER: &str = "rtrim(path, replace(path, '/', ''))";
#[cfg(windows)]
const FOLDER: &str = "rtrim(path, replace(path, '\\', ''))";

/// `text` as lowercase words, split as FTS splits them.
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(Into::into)
        .collect()
}

/// Whether every word of `search` starts a word of `text`, as an FTS search matches.
fn words_match(search: &[String], text: &str) -> bool {
    let text = words(text);
    search.iter().all(|w| text.iter().any(|t| t.starts_with(w)))
}

/// An album's [`LibraryAlbum::sources`]: from its songs' `stream:<source>:<id>` paths.
pub(crate) const ALBUM_SOURCES: &str = "group_concat(DISTINCT CASE device WHEN 'stream'
    THEN substr(path, 8, instr(substr(path, 8), ':') - 1) END)";

/// An album's [`LibraryAlbum::devices`]: its rows from linked engines' catalogs.
pub(crate) const ALBUM_DEVICES: &str =
    "group_concat(DISTINCT nullif(nullif(device, ''), 'stream'))";

fn library_album(r: &Row<'_>) -> rusqlite::Result<LibraryAlbum> {
    Ok(LibraryAlbum {
        key: r.get(0)?,
        title: r.get(1)?,
        artist: r.get(2)?,
        year: r.get(3)?,
        tracks: r.get(4)?,
        duration_ms: r.get::<_, i64>(5)? as u64,
        art: r.get(6)?,
        devices: {
            let devices: Option<String> = r.get(7)?;
            let mut devices: Vec<String> = devices
                .iter()
                .flat_map(|d| d.split(','))
                .map(str::to_string)
                .collect();
            devices.sort();
            devices
        },
        here: r.get(8)?,
        streamed: r.get(9)?,
        sources: (r.get::<_, Option<String>>(10)?.iter())
            .flat_map(|s| s.split(','))
            .map(str::to_string)
            .collect(),
    })
}

fn library_track(r: &Row<'_>) -> rusqlite::Result<LibraryTrack> {
    Ok(LibraryTrack {
        id: r.get(0)?,
        track: TrackRef {
            source: "local".into(),
            id: r.get(1)?,
            keys: TrackKeys {
                musicbrainz_recording: r.get(16)?,
                isrc: r.get(17)?,
                audio_hash: r.get::<_, Option<String>>(18)?.filter(|h| !h.is_empty()),
            },
            title: r.get(2)?,
            artist: r.get(3)?,
            album: r.get(4)?,
            duration_ms: r.get::<_, Option<i64>>(10)?.map(|d| d as u64),
            art: None,
        },
        album_artist: r.get(5)?,
        track_no: r.get(6)?,
        disc_no: r.get(7)?,
        year: r.get(8)?,
        genre: r.get(9)?,
        codec: r.get(11)?,
        sample_rate: r.get(12)?,
        bit_depth: r.get(13)?,
        channels: r.get(14)?,
        bitrate: r.get(15)?,
        art: r.get(19)?,
        missing: r.get(20)?,
        problem: r.get(21)?,
        original_year: r.get(22)?,
        favourite: r.get(23)?,
        rating: r.get(24)?,
        devices: {
            let devices: Option<String> = r.get(25)?;
            let mut devices: Vec<String> = devices
                .iter()
                .flat_map(|d| d.split(' '))
                .map(str::to_string)
                .collect();
            devices.sort();
            devices
        },
    })
}

/// Runs of consecutive tracks from the same album, in list order.
fn groups(
    conn: &Connection,
    search: Option<&str>,
    sort: &[SortRule],
    filter: &TrackFilter,
) -> Result<Vec<TrackGroup>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {}, coalesce(album, ''), coalesce(album_artist, artist, ''), coalesce(duration_ms, 0)
         FROM tracks WHERE {} AND {} {}",
        db::ALBUM_KEY,
        db::SEARCH,
        ratings::filter(filter),
        db::order(sort)
    ))?;
    let mut rows = stmt.query([db::fts_query(search)])?;
    let mut groups: Vec<TrackGroup> = Vec::new();
    let mut index = 0;
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        let duration = row.get::<_, i64>(3)? as u64;
        match groups.last_mut() {
            Some(g) if g.key == key => {
                g.count += 1;
                g.duration_ms += duration;
            }
            _ => groups.push(TrackGroup {
                start: index,
                count: 1,
                key,
                title: row.get(1)?,
                artist: row.get(2)?,
                duration_ms: duration,
            }),
        }
        index += 1;
    }
    Ok(groups)
}

/// Where the library and engine keep their data: `MOTIF_DATA_DIR`, else the
/// OS data directory (e.g. `~/.local/share/motif`; debug builds use
/// `motif-dev`, so tests and dev engines never touch the installed app's library).
pub fn data_dir() -> Option<PathBuf> {
    pick_data_dir(
        std::env::var_os("MOTIF_DATA_DIR"),
        dirs::data_dir(),
        cfg!(debug_assertions),
    )
}

fn pick_data_dir(
    over: Option<std::ffi::OsString>,
    os_dir: Option<PathBuf>,
    debug: bool,
) -> Option<PathBuf> {
    over.map(PathBuf::from)
        .or_else(|| Some(os_dir?.join(if debug { "motif-dev" } else { "motif" })))
}

/// Exclusive use of a library directory by one engine. The desktop app and
/// the headless engine share the library on a machine; whichever starts
/// first owns it and the other connects to that engine instead.
pub struct Claim {
    file: fs::File,
}

impl Claim {
    /// Claims `data_dir`, or returns the address the current owner published.
    pub fn take(data_dir: &Path) -> Result<std::result::Result<Self, Option<String>>> {
        fs::create_dir_all(data_dir)?;
        let path = data_dir.join("engine.lock");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        match file.try_lock() {
            Ok(()) => Ok(Ok(Self { file })),
            Err(fs::TryLockError::WouldBlock) => {
                let owner = fs::read_to_string(&path)
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                Ok(Err(owner))
            }
            Err(fs::TryLockError::Error(err)) => Err(err.into()),
        }
    }

    /// Records where clients reach the owning engine.
    pub fn publish(&mut self, url: &str) -> Result<()> {
        self.file.set_len(0)?;
        std::io::Seek::rewind(&mut self.file)?;
        self.file.write_all(url.as_bytes())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_folder_depends_on_build_and_env_overrides() {
        let os = || Some(PathBuf::from("/data"));
        assert_eq!(pick_data_dir(None, os(), false), Some("/data/motif".into()));
        assert_eq!(
            pick_data_dir(None, os(), true),
            Some("/data/motif-dev".into())
        );
        let over = Some("/tmp/x".into());
        assert_eq!(
            pick_data_dir(over.clone(), os(), false),
            Some("/tmp/x".into())
        );
        assert_eq!(pick_data_dir(over, os(), true), Some("/tmp/x".into()));
        assert_eq!(pick_data_dir(None, None, false), None);
    }

    #[test]
    fn search_words_match_word_starts() {
        assert_eq!(
            db::fts_query(Some("beast  nast")).as_deref(),
            Some("\"beast\"* \"nast\"*")
        );
        assert_eq!(db::fts_query(Some("  ")), None);
        assert_eq!(db::fts_query(Some("a\"b")).as_deref(), Some("\"a\"\"b\"*"));
    }

    #[test]
    fn folder_names_match_word_starts() {
        let matches = |search: &str, name: &str| words_match(&words(search), name);
        assert!(matches("ok comp", "OK Computer (1997)"));
        assert!(matches("ac/dc", "AC-DC Live"));
        assert!(!matches("comp", "Recomputed"));
        assert!(matches("", "anything"));
    }
}
