//! The Downloaded group (#245): what this device keeps copies of, in
//! `download_members` (playlists, albums, artists, single tracks), and the
//! copies Motif downloaded, in `downloads`. The group is this device's own
//! and isn't synced. Members are matched against the library each time, so
//! a playlist's edits and an artist's later albums follow; the server
//! fetches the linked engines' tracks and online songs they take in
//! ([`Library::download_plan`]) and deletes copies no member needs any more.
//! Only copies listed in `downloads` are ever deleted, never the user's own files.
//!
//! A linked engine's track and its copy are one song by their audio hash. An
//! online song (streamed.rs) has no audio to hash, so once downloaded it and
//! its copy go by its path in that place: marks, plays and playlist entries
//! stay with it as the copy comes and goes. That hash means nothing to other
//! engines, and never leaves this one (`sync::track_at`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lofty::{
    config::WriteOptions,
    file::{AudioFile, TaggedFileExt},
    prelude::{Accessor, ItemKey},
    probe::Probe,
    tag::{Tag, TagType},
};
use protocol::{DownloadMember, DownloadStatus, Downloadable, Fetching, Quality, QueryResult};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::{
    Error, Library, Result, db,
    streamed::{self, STREAM},
};

pub(crate) const SCHEMA: &str = "
    -- `key`: a playlist's id, an album key, an artist's name, a track's
    -- path; `hash`: a track's audio, which finds it again once it moves.
    CREATE TABLE IF NOT EXISTS download_members (
        kind TEXT NOT NULL, key TEXT NOT NULL, hash TEXT, PRIMARY KEY (kind, key)
    );
    -- A copy Motif downloaded: its file here, the row it came from
    -- (`remote:<engine>:<id>` or `stream:<source>:<id>`) and that track's audio
    -- hash, which the copy takes (an Opus copy hashes differently).
    CREATE TABLE IF NOT EXISTS downloads (path TEXT PRIMARY KEY, source TEXT NOT NULL, hash TEXT);
    -- What a streamed song's file is at its source, known once it was downloaded.
    CREATE TABLE IF NOT EXISTS stream_files (path TEXT PRIMARY KEY, codec TEXT, bitrate INTEGER);
    -- A song taken out of a member that takes it in: its catalog row and audio.
    CREATE TABLE IF NOT EXISTS download_excluded (path TEXT PRIMARY KEY, hash TEXT);
";

/// A linked engine's track or an online song to download.
#[derive(Debug, Clone, PartialEq)]
pub struct Wanted {
    /// Its row's path, `remote:<engine>:<id>` or `stream:<source>:<id>`.
    pub source: String,
    pub hash: Option<String>,
    /// Where to save it in the download folder, without an extension:
    /// `Artist/Album/01 Title`.
    pub name: PathBuf,
    /// Its format and bitrate (kb/s), which say whether it comes encoded
    /// ([`crate::transcode::plan`]).
    pub codec: Option<String>,
    pub bitrate: Option<u32>,
    pub length: Option<std::time::Duration>,
    /// What to fetch it as: the highest its members ask for, or the
    /// original where encoding it would gain nothing. An online song's format
    /// is only known once it was downloaded: until then, what is asked for.
    pub quality: Quality,
}

/// Whether `dir` holds an image file: its album has its cover, and the next
/// song of it needn't fetch one.
pub fn has_image(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .filter_map(|e| Some(e.ok()?.path()))
            .any(|p| crate::tags::is_image(&p))
    })
}

/// Saves `image` as the folder image next to the downloaded `file`, unless
/// its folder has one: a copy of a file with no picture of its own then
/// shows the album's art (#303).
pub fn put_cover(file: &Path, image: &[u8]) -> std::io::Result<()> {
    let Some(dir) = file.parent() else {
        return Ok(());
    };
    if has_image(dir) {
        return Ok(());
    }
    let ext = if image.starts_with(b"\x89PNG") {
        "png"
    } else {
        "jpg"
    };
    std::fs::write(dir.join(format!("cover.{ext}")), image)
}

/// Bytes of songs moved to and from linked engines since the last
/// [`Library::publish_rates`] (#310).
#[derive(Default)]
pub struct Transfers {
    down: AtomicU64,
    up: AtomicU64,
}

impl Transfers {
    pub fn received(&self, bytes: usize) {
        self.down.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub fn sent(&self, bytes: usize) {
        self.up.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

impl Wanted {
    /// The source an online song is at, and its id there.
    pub fn online(&self) -> Option<(String, String)> {
        let at = streamed::at(&self.source)?;
        Some((at.source.as_str().into(), at.id.as_str().into()))
    }

    /// The extension of a copy of the original file.
    pub fn extension(&self) -> String {
        let codec = self.codec.as_deref().unwrap_or_default();
        let ext = match codec {
            "Vorbis" => "ogg",
            "WavPack" => "wv",
            other => &other.to_ascii_lowercase(),
        };
        match crate::tags::AUDIO_EXTENSIONS.contains(&ext) {
            true => ext.into(),
            // shortcut: an MP4 container shows as its extension; an odd one is guessed as M4A.
            false => "m4a".into(),
        }
    }
}

/// A copy's path, and the source and id of the online song it is of ([`Library::online_copies`]).
pub type OnlineCopy = (String, Option<(String, String)>);

/// What downloading the Downloaded group takes now.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plan {
    pub fetch: Vec<Wanted>,
    /// Copies no member needs any more.
    pub remove: Vec<PathBuf>,
}

/// A track a member takes in.
struct Matched {
    path: String,
    device: String,
    hash: Option<String>,
    missing: bool,
    name: PathBuf,
    codec: Option<String>,
    bitrate: Option<u32>,
    length: Option<std::time::Duration>,
}

const MATCHED: &str = "tracks.path, tracks.device, nullif(tracks.audio_hash, ''), tracks.missing,
    coalesce(album_artist, artist), album, disc_no, track_no, title,
    coalesce(codec, (SELECT f.codec FROM stream_files f WHERE f.path = tracks.path)),
    coalesce(bitrate, (SELECT f.bitrate FROM stream_files f WHERE f.path = tracks.path)), duration_ms";

fn matched(r: &Row) -> rusqlite::Result<Matched> {
    let part = |i: usize| -> rusqlite::Result<String> {
        let text: Option<String> = r.get(i)?;
        Ok(safe(text.as_deref().unwrap_or("Unknown")))
    };
    let (disc, number): (Option<u32>, Option<u32>) = (r.get(6)?, r.get(7)?);
    let title = match (disc, number) {
        (Some(d), Some(n)) if d > 1 => format!("{d}-{n:02} {}", part(8)?),
        (_, Some(n)) => format!("{n:02} {}", part(8)?),
        _ => part(8)?,
    };
    Ok(Matched {
        path: r.get(0)?,
        device: r.get(1)?,
        hash: r.get(2)?,
        missing: r.get(3)?,
        name: [part(4)?, part(5)?, title].iter().collect(),
        codec: r.get(9)?,
        bitrate: r.get(10)?,
        length: r
            .get::<_, Option<u32>>(11)?
            .map(|ms| std::time::Duration::from_millis(ms.into())),
    })
}

/// `name` as one file or folder name anywhere: no separators, nothing
/// Windows or Android's storage refuse, never `.` or `..`.
fn safe(name: &str) -> String {
    let bad = |c: char| c.is_control() || "/\\:*?\"<>|".contains(c);
    let name: String = name.chars().map(|c| if bad(c) { '_' } else { c }).collect();
    let name = name.trim().trim_end_matches('.').trim();
    let name: String = name.chars().take(100).collect();
    match name.as_str() {
        "" => "_".into(),
        _ => name,
    }
}

fn kind(member: &Downloadable) -> (&'static str, &str) {
    match member {
        Downloadable::Playlist { id } => ("playlist", id),
        Downloadable::Album { album } => ("album", album),
        Downloadable::Artist { name } => ("artist", name),
        Downloadable::Track { path } => ("track", path),
    }
}

/// The catalog row a track stands for (a downloaded copy's source) and its
/// audio hash. A member's track may be gone with its engine.
fn source_of(conn: &Connection, path: &str) -> Result<(String, Option<String>)> {
    let hash_of = |path: &str| -> Result<Option<Option<String>>> {
        Ok(conn
            .query_row(
                "SELECT nullif(audio_hash, '') FROM tracks WHERE path = ?1",
                [path],
                |r| r.get(0),
            )
            .optional()?)
    };
    let copy: Option<String> = conn
        .query_row(
            "SELECT source FROM downloads WHERE path = ?1",
            [path],
            |r| r.get(0),
        )
        .optional()?;
    let source = copy.unwrap_or_else(|| path.to_string());
    let member = || {
        conn.query_row(
            "SELECT hash FROM download_members WHERE kind = 'track' AND key = ?1",
            [path],
            |r| r.get(0),
        )
        .optional()
    };
    let hash = match hash_of(&source)? {
        Some(hash) => hash,
        None => match hash_of(path)? {
            Some(hash) => hash,
            None => member()?.ok_or_else(|| Error::Other(format!("no track {path}")))?,
        },
    };
    Ok((source, hash))
}

/// How a quality is kept in the database: as the protocol names it.
fn quality_text(quality: Quality) -> Option<String> {
    serde_json::to_value(quality).ok()?.as_str().map(Into::into)
}

fn quality_of(text: Option<String>) -> Option<Quality> {
    serde_json::from_value(serde_json::Value::String(text?)).ok()
}

/// Which of two qualities is higher: the original above any Opus bitrate.
fn higher(a: Quality, b: Quality) -> Quality {
    let rank = |q: Quality| q.kbps().unwrap_or(u32::MAX);
    if rank(a) >= rank(b) { a } else { b }
}

/// What `track` comes as at `quality`: the original if encoding it gains nothing.
fn effective(track: &Matched, quality: Quality) -> Quality {
    if track.device == STREAM && track.codec.is_none() {
        return quality;
    }
    match crate::transcode::plan(track.codec.as_deref(), track.bitrate, quality) {
        Some(_) => quality,
        None => Quality::Original,
    }
}

fn wanted(track: &Matched, quality: Quality) -> Wanted {
    Wanted {
        source: track.path.clone(),
        hash: track.hash.clone(),
        name: track.name.clone(),
        codec: track.codec.clone(),
        bitrate: track.bitrate,
        length: track.length,
        quality,
    }
}

/// Each member, its track's audio hash and its quality (`None`: the setting).
type Member = (Downloadable, Option<String>, Option<Quality>);

fn members(conn: &Connection) -> Result<Vec<Member>> {
    let mut stmt =
        conn.prepare("SELECT kind, key, hash, quality FROM download_members ORDER BY kind, key")?;
    let rows = stmt.query_map([], |r| {
        let (kind, key): (String, String) = (r.get(0)?, r.get(1)?);
        let member = match kind.as_str() {
            "playlist" => Downloadable::Playlist { id: key },
            "album" => Downloadable::Album { album: key },
            "artist" => Downloadable::Artist { name: key },
            _ => Downloadable::Track { path: key },
        };
        Ok((member, r.get(2)?, quality_of(r.get(3)?)))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The songs `member` names one by one (path and audio hash), whether or not
/// their engine is still linked: their copies stay.
fn named(
    conn: &Connection,
    member: &Downloadable,
    hash: Option<&str>,
) -> Result<Vec<(String, Option<String>)>> {
    Ok(match member {
        Downloadable::Track { path } => vec![(path.clone(), hash.map(Into::into))],
        Downloadable::Playlist { id } => conn
            .prepare_cached("SELECT file, hash FROM playlist_items WHERE playlist = ?1")?
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?,
        Downloadable::Album { .. } | Downloadable::Artist { .. } => Vec::new(),
    })
}

/// Whether two songs (path and audio hash) are the same.
fn same(a: (&str, &Option<String>), b: (&str, &Option<String>)) -> bool {
    a.0 == b.0 || (a.1.is_some() && a.1 == b.1)
}

/// The tracks `member` takes in, on any engine.
fn tracks_of(conn: &Connection, member: &Downloadable, hash: Option<&str>) -> Result<Vec<Matched>> {
    let (sql, key) = match member {
        Downloadable::Playlist { id } => (
            format!(
                "SELECT {MATCHED} FROM playlist_items i JOIN tracks ON tracks.id = {}
                 WHERE i.playlist = ?1",
                db::resolve("i.file", "i.hash")
            ),
            id,
        ),
        Downloadable::Album { album } => (
            format!("SELECT {MATCHED} FROM tracks WHERE {} = ?1", db::ALBUM_KEY),
            album,
        ),
        Downloadable::Artist { name } => (
            format!("SELECT {MATCHED} FROM tracks WHERE coalesce(album_artist, artist) = ?1"),
            name,
        ),
        Downloadable::Track { path } => (
            format!("SELECT {MATCHED} FROM tracks WHERE path = ?1 OR audio_hash = ?2"),
            path,
        ),
    };
    let mut stmt = conn.prepare(&sql)?;
    let params: &[&dyn rusqlite::ToSql] = match member {
        Downloadable::Track { .. } => &[key, &hash],
        _ => &[key],
    };
    Ok(stmt
        .query_map(params, matched)?
        .collect::<rusqlite::Result<_>>()?)
}

/// The linked engines' (not online) most played tracks that fit in `cap` bytes, most
/// played first: none a member takes in (`manual`), nor one the user has a
/// file of. Copies already downloaded count against the cap, those whose
/// engine is gone too.
fn auto_fill(
    conn: &Connection,
    manual: &[Matched],
    cap: u64,
    quality: Quality,
) -> Result<Vec<Matched>> {
    // shortcut: plays without an audio hash don't count; fine while every scanned track has one.
    let mut stmt = conn.prepare(&format!(
        "WITH counts AS (SELECT hash, count(*) AS n FROM plays WHERE hash != '' GROUP BY hash)
         SELECT {MATCHED}, duration_ms, size FROM counts JOIN tracks ON tracks.audio_hash = counts.hash
         WHERE (tracks.device != '' OR tracks.path IN (SELECT path FROM downloads))
         AND counts.hash NOT GLOB 'stream:*'
         AND tracks.missing = 0 AND NOT EXISTS (
             SELECT 1 FROM tracks mine WHERE mine.audio_hash = counts.hash AND mine.device = ''
             AND mine.missing = 0 AND mine.path NOT IN (SELECT path FROM downloads))
         AND NOT EXISTS (SELECT 1 FROM download_excluded e WHERE e.path = tracks.path OR e.hash = counts.hash)
         ORDER BY n DESC, tracks.device = '', tracks.path"
    ))?;
    let rows = stmt.query_map([], |r| {
        let (ms, size): (Option<i64>, Option<i64>) = (r.get(12)?, r.get(13)?);
        Ok((
            matched(r)?,
            ms.map(|ms| ms.max(0) as u64),
            size.unwrap_or(0).max(0) as u64,
        ))
    })?;
    let mut taken: std::collections::HashSet<_> = manual
        .iter()
        .flat_map(|t| [Some(t.path.clone()), t.hash.clone()])
        .flatten()
        .collect();
    let (mut used, mut fill) = (0, Vec::new());
    for row in rows {
        let (track, ms, size) = row?;
        // An encoded copy's size follows from its length; else the file's.
        // shortcut: estimated, not the copy's real size; read the files if it overfills disks noticeably.
        let bytes = match (
            crate::transcode::plan(track.codec.as_deref(), track.bitrate, quality),
            ms,
        ) {
            (Some(kbps), Some(ms)) => ms * u64::from(kbps) / 8,
            _ => size,
        };
        let key = track.hash.clone().unwrap_or_else(|| track.path.clone());
        // One too big for what's left is passed over for smaller ones below it.
        if used + bytes > cap || taken.contains(&key) || taken.contains(&track.path) {
            continue;
        }
        taken.insert(key);
        used += bytes;
        fill.push(track);
    }
    Ok(fill)
}

impl Library {
    /// What the Downloaded group holds.
    pub(crate) fn downloaded(&self) -> Result<QueryResult> {
        let conn = self.db();
        // A song whose engine is gone goes by its copy here, or by another engine's.
        let mut shown = conn.prepare(
            "SELECT path FROM tracks WHERE path = ?1 OR audio_hash = ?2
                 OR path IN (SELECT path FROM downloads WHERE source = ?1)
             ORDER BY path = ?1 DESC, device LIMIT 1",
        )?;
        let members = (members(&conn)?.into_iter())
            .map(|(mut member, hash, quality)| {
                if let Downloadable::Track { path } = &mut member {
                    let found = shown.query_row(params![&*path, hash], |r| r.get(0));
                    *path = found.optional()?.unwrap_or(std::mem::take(path));
                }
                Ok(DownloadMember { member, quality })
            })
            .collect::<Result<_>>()?;
        let mut stmt = conn.prepare("SELECT path FROM download_excluded ORDER BY path")?;
        let excluded = stmt.query_map([], |r| r.get(0))?;
        let excluded = excluded.collect::<rusqlite::Result<_>>()?;
        Ok(QueryResult::Downloaded { members, excluded })
    }

    /// Adds `member` to the Downloaded group at `quality` (`None`: the
    /// setting; one in already takes the new quality), or takes it out. Safe
    /// to repeat. A song taken out that another member takes in stays out of
    /// it, until it is added again or that member is taken out.
    pub(crate) fn set_downloaded(
        &self,
        member: &Downloadable,
        downloaded: bool,
        quality: Option<Quality>,
    ) -> Result<()> {
        let conn = self.db();
        let (kind, key) = kind(member);
        let quality = quality.and_then(quality_text);
        if let Downloadable::Track { path } = member {
            let (source, hash) = source_of(&conn, path)?;
            conn.execute(
                "DELETE FROM download_excluded WHERE path = ?1 OR hash = ?2",
                params![source, hash],
            )?;
            conn.execute(
                // Added from another engine that has it, too.
                "DELETE FROM download_members WHERE kind = 'track' AND (key IN (?1, ?2) OR hash = ?3)",
                params![path, source, hash],
            )?;
            if downloaded {
                conn.execute(
                    "INSERT INTO download_members (kind, key, hash, quality) VALUES ('track', ?1, ?2, ?3)",
                    params![source, hash, quality],
                )?;
            } else {
                let mut taken = false;
                for (member, h, _) in members(&conn)? {
                    let song = (source.as_str(), &hash);
                    taken |= (tracks_of(&conn, &member, h.as_deref())?.iter())
                        .any(|t| same((&t.path, &t.hash), song))
                        || (named(&conn, &member, h.as_deref())?.iter())
                            .any(|(p, h)| same((p, h), song));
                }
                // The auto-fill would take it back too.
                taken |= conn
                    .prepare_cached("SELECT 1 FROM settings WHERE key = 'download_auto_mb'")?
                    .exists([])?;
                if taken {
                    conn.execute(
                        "INSERT OR REPLACE INTO download_excluded (path, hash) VALUES (?1, ?2)",
                        params![source, hash],
                    )?;
                }
            }
        } else if !downloaded {
            // What was taken out of it can come back with it.
            for t in tracks_of(&conn, member, None)? {
                conn.execute(
                    "DELETE FROM download_excluded WHERE path = ?1 OR hash = ?2",
                    params![t.path, t.hash],
                )?;
            }
            conn.execute(
                "DELETE FROM download_members WHERE kind = ?1 AND key = ?2",
                [kind, key],
            )?;
        } else {
            conn.execute(
                "INSERT INTO download_members (kind, key, quality) VALUES (?1, ?2, ?3)
                 ON CONFLICT (kind, key) DO UPDATE SET quality = excluded.quality",
                params![kind, key, quality],
            )?;
        }
        drop(conn);
        // The server's downloader follows the library's changes.
        self.shared.update(|s| s.revision += 1);
        Ok(())
    }

    /// Where downloads are saved: the setting, else Music/Motif.
    pub fn download_folder(&self) -> PathBuf {
        folder(&self.db())
    }

    /// Saves downloads to `path` from now on; those made already stay where
    /// they are.
    pub(crate) fn set_download_folder(&self, path: &str) -> Result<()> {
        if !Path::new(path).is_absolute() {
            return Err(Error::Other(format!("{path} is not a full path")));
        }
        self.db().execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('download_folder', ?1)",
            [path],
        )?;
        let folder = path.to_string();
        self.shared.update(|s| s.downloads.folder = folder);
        Ok(())
    }

    /// The auto-fill's cap in megabytes, if it's on.
    fn download_auto(&self) -> Option<u32> {
        self.db()
            .query_row(
                "SELECT value FROM settings WHERE key = 'download_auto_mb'",
                [],
                |r| r.get::<_, String>(0),
            )
            .ok()?
            .parse()
            .ok()
    }

    /// Fills the group with the most played tracks up to `mb` megabytes
    /// from now on, or stops (`None`). Safe to repeat.
    pub(crate) fn set_download_auto(&self, mb: Option<u32>) -> Result<()> {
        match mb {
            Some(mb) => self.db().execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('download_auto_mb', ?1)",
                [mb.to_string()],
            )?,
            None => self
                .db()
                .execute("DELETE FROM settings WHERE key = 'download_auto_mb'", [])?,
        };
        self.shared.update(|s| s.downloads.auto_mb = mb);
        Ok(())
    }

    /// The linked engines' tracks and online songs (of sources that can send
    /// them, [`Library::set_downloadable`]) the Downloaded group takes in that aren't
    /// here at the quality asked for, and the copies Motif downloaded that no
    /// member needs any more. `default` is the download quality setting: the
    /// auto-fill's and that of members without their own. A song several
    /// members take in comes at the highest they ask for.
    pub fn download_plan(&self, default: Quality) -> Result<Plan> {
        let auto = self.download_auto();
        let conn = self.db();
        let key = |t: &Matched| t.hash.clone().unwrap_or_else(|| t.path.clone());
        let mut all = Vec::new();
        let mut asked = std::collections::HashMap::new();
        let excluded = |path: &str, hash: &Option<String>| {
            conn.prepare_cached("SELECT 1 FROM download_excluded WHERE path = ?1 OR hash = ?2")?
                .exists(params![path, hash])
        };
        let mut kept = Vec::new();
        for (member, hash, quality) in members(&conn)? {
            let quality = quality.unwrap_or(default);
            for (path, hash) in named(&conn, &member, hash.as_deref())? {
                if !excluded(&path, &hash)? {
                    kept.push((path, hash));
                }
            }
            for track in tracks_of(&conn, &member, hash.as_deref())? {
                if !excluded(&track.path, &track.hash)? {
                    let q = asked.entry(key(&track)).or_insert(quality);
                    *q = higher(*q, quality);
                    all.push(track);
                }
            }
        }
        // The user's own file of it (not a copy Motif made).
        let mine = |hash: &Option<String>| -> Result<bool> {
            let Some(hash) = hash else { return Ok(false) };
            Ok(conn
                .prepare_cached(
                    "SELECT 1 FROM tracks WHERE audio_hash = ?1 AND device = '' AND missing = 0
                     AND path NOT IN (SELECT path FROM downloads)",
                )?
                .exists([hash])?)
        };
        // A copy of it here at `quality`; one from before qualities were kept counts as the setting.
        let copied = |track: &Matched, quality: Quality| -> Result<bool> {
            let mut stmt = conn
                .prepare_cached("SELECT quality FROM downloads WHERE source = ?1 OR hash = ?2")?;
            let made = stmt.query_map(params![track.path, track.hash], |r| r.get(0))?;
            for made in made {
                let made = quality_of(made?).unwrap_or_else(|| effective(track, default));
                if made == quality {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        let downloadable = self.shared.downloadable.lock().unwrap().clone();
        let can_be_had = |path: &str| {
            streamed::at(path).is_none_or(|at| downloadable.contains(at.source.as_str()))
        };
        let mut plan = Plan::default();
        let mut taken = std::collections::HashSet::new();
        for track in &all {
            if track.device.is_empty()
                || track.missing
                || !can_be_had(&track.path)
                || !taken.insert(key(track))
            {
                continue;
            }
            let quality = effective(track, asked[&key(track)]);
            if !mine(&track.hash)? && !copied(track, quality)? {
                plan.fetch.push(wanted(track, quality));
            }
        }
        if let Some(mb) = auto {
            for track in auto_fill(&conn, &all, u64::from(mb) * 1_000_000, default)? {
                let quality = effective(&track, default);
                // A copy whose engine is gone only stays.
                if !track.device.is_empty() && !mine(&track.hash)? && !copied(&track, quality)? {
                    plan.fetch.push(wanted(&track, quality));
                }
                all.push(track);
            }
        }
        let needed = |path: &str, source: &str, hash: &Option<String>| {
            (all.iter()).any(|t| t.path == path || same((&t.path, &t.hash), (source, hash)))
                || (kept.iter()).any(|(p, h)| same((p, h), (source, hash)))
        };
        let mut stmt = conn.prepare("SELECT path, source, hash FROM downloads")?;
        let copies = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?))
        })?;
        for copy in copies {
            let (path, source, hash) = copy?;
            // The user has their own file of an online song's now ([`source_retired`]).
            let own = conn
                .prepare_cached(
                    "SELECT 1 FROM tracks WHERE path = ?1 AND device = '' AND missing = 0
                     AND path NOT IN (SELECT path FROM downloads)",
                )?
                .exists([&source])?;
            if own || !needed(&path, &source, &hash) {
                plan.remove.push(path.into());
            }
        }
        Ok(plan)
    }

    /// Those of `paths` that are downloaded copies of online songs, each with
    /// the source and the song's id there; `None`: the library no longer has
    /// the song, so it can't go back to streaming.
    pub fn online_copies(&self, paths: &[String]) -> Result<Vec<OnlineCopy>> {
        let conn = self.db();
        let mut copies = conn.prepare(
            "SELECT source, EXISTS (SELECT 1 FROM tracks WHERE tracks.path = source AND device = 'stream')
             FROM downloads WHERE path = ?1 AND source GLOB 'stream:*'",
        )?;
        let mut found = Vec::new();
        for path in paths {
            let of = |r: &Row| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?));
            if let Some((source, there)) = copies.query_row([path], of).optional()? {
                let at = streamed::at(&source).filter(|_| there);
                let at = at.map(|at| (at.source.as_str().into(), at.id.as_str().into()));
                found.push((path.clone(), at));
            }
        }
        Ok(found)
    }

    /// The artwork key of the catalog row `source`, if it shows any.
    pub fn download_art(&self, source: &str) -> Option<String> {
        self.db()
            .query_row("SELECT art FROM tracks WHERE path = ?1", [source], |r| {
                r.get(0)
            })
            .ok()
            .flatten()
    }

    /// Vorbis comments for an encoded copy of the catalog row `source`:
    /// what its owner's file says.
    pub fn download_tags(&self, source: &str) -> Vec<(String, String)> {
        const NAMES: [&str; 12] = [
            "TITLE",
            "ARTIST",
            "ALBUM",
            "ALBUMARTIST",
            "TRACKNUMBER",
            "DISCNUMBER",
            "DATE",
            "ORIGINALDATE",
            "GENRE",
            "MUSICBRAINZ_TRACKID",
            "MUSICBRAINZ_ALBUMID",
            "ISRC",
        ];
        let row = self.db().query_row(
            "SELECT title, artist, album, album_artist, track_no, disc_no, year, original_year,
                    genre, musicbrainz_recording, musicbrainz_album, isrc
             FROM tracks WHERE path = ?1",
            [source],
            |r| {
                (0..NAMES.len())
                    .map(|i| r.get::<_, Option<rusqlite::types::Value>>(i))
                    .collect::<rusqlite::Result<Vec<_>>>()
            },
        );
        let values = row.unwrap_or_default();
        NAMES
            .iter()
            .zip(values)
            .filter_map(|(name, value)| {
                let value = match value? {
                    rusqlite::types::Value::Text(text) => text,
                    rusqlite::types::Value::Integer(n) => n.to_string(),
                    _ => return None,
                };
                Some((name.to_string(), value))
            })
            .collect()
    }

    /// Notes the copy of `wanted` saved at `path`, and scans it into the
    /// library (adding the download folder, if no library folder holds it).
    /// Its cover goes next to it, as an encoded copy has none of its own.
    pub fn add_download(&self, path: &Path, wanted: &Wanted) -> Result<()> {
        let folder = self.download_folder();
        let art: Option<String> = self
            .db()
            .query_row(
                "SELECT art FROM tracks WHERE path = ?1",
                [&wanted.source],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if let (Some(key), Some(dir)) = (art, path.parent())
            && let Ok(image) = self.art_source(&key)
        {
            self.save_cover(&image, dir);
        }
        let conn = self.db();
        let text = path
            .to_str()
            .ok_or_else(|| Error::Other("file name is not UTF-8".into()))?;
        let mut hash = wanted.hash.clone();
        if streamed::at(&wanted.source).is_some() {
            let tx = db::write_tx(&conn)?;
            // It goes by its path from now on, as its copy does.
            let there = tx.execute(
                "UPDATE tracks SET audio_hash = path WHERE path = ?1 AND device = ?2",
                [&wanted.source, STREAM],
            )?;
            if there == 0 {
                let _ = std::fs::remove_file(path);
                return Err(Error::Other("it is no longer in the library".into()));
            }
            tx.execute(
                "INSERT OR REPLACE INTO stream_files (path, codec, bitrate) VALUES (?1, ?2, ?3)",
                params![wanted.source, wanted.codec, wanted.bitrate],
            )?;
            tx.commit()?;
            hash = Some(wanted.source.clone());
        }
        conn.execute(
            "INSERT OR REPLACE INTO downloads (path, source, hash, quality) VALUES (?1, ?2, ?3, ?4)",
            params![text, wanted.source, hash, quality_text(wanted.quality)],
        )?;
        // The copies it replaces (at another quality), kept playing until now.
        let replaced: Vec<String> = conn
            .prepare("SELECT path FROM downloads WHERE (source = ?1 OR hash = ?2) AND path != ?3")?
            .query_map(params![wanted.source, hash, text], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let roots = db::roots(&conn)?;
        if !roots.iter().any(|root| path.starts_with(root)) {
            std::fs::create_dir_all(&folder)?;
            let folder = std::fs::canonicalize(&folder)?;
            let folder = folder
                .to_str()
                .ok_or_else(|| Error::Other("folder name is not UTF-8".into()))?;
            conn.execute("INSERT OR IGNORE INTO roots (path) VALUES (?1)", [folder])?;
            self.roots_changed(&conn)?;
        } else {
            let _ = self.scanner.send(crate::scan::Request::Changed);
        }
        drop(conn);
        for old in replaced {
            self.remove_download(Path::new(&old))?;
        }
        Ok(())
    }

    /// Deletes the copy Motif downloaded to `path`, and its track. Does
    /// nothing to a file it didn't download.
    pub fn remove_download(&self, path: &Path) -> Result<()> {
        let conn = self.db();
        // Copies saved before the folder was resolved sit under it as set.
        let tops = [folder(&conn), folder_as_set(&conn)];
        let Some(text) = path.to_str() else {
            return Ok(());
        };
        let ours = conn
            .prepare("SELECT 1 FROM downloads WHERE path = ?1")?
            .exists([text])?;
        if !ours {
            return Ok(());
        }
        match std::fs::remove_file(path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
            _ => {}
        }
        // Folders it leaves empty go too (but for the cover added with it),
        // up to the download folder.
        let mut dir = path.parent();
        while let Some(d) = dir.filter(|d| tops.iter().any(|t| d.starts_with(t) && d != t)) {
            // Deleted by hand already: its parents may still be left empty.
            let entries = match std::fs::read_dir(d) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    dir = d.parent();
                    continue;
                }
                entries => entries?,
            };
            let left: Vec<_> = entries.flatten().map(|f| f.file_name()).collect();
            if let [only] = &left[..]
                && (only == "cover.jpg" || only == "cover.png")
            {
                let _ = std::fs::remove_file(d.join(only));
            }
            if std::fs::remove_dir(d).is_err() {
                break;
            }
            dir = d.parent();
        }
        conn.execute("DELETE FROM downloads WHERE path = ?1", [text])?;
        conn.execute("DELETE FROM tracks WHERE path = ?1 AND device = ''", [text])?;
        drop(conn);
        self.shared.update(|s| {
            s.tracks = s.tracks.saturating_sub(1);
            s.revision += 1;
        });
        Ok(())
    }

    /// The online songs the source can't send, as [`DownloadStatus::unavailable`] has them.
    pub fn set_download_unavailable(&self, sources: Vec<String>) {
        self.shared.status.send_if_modified(|s| {
            let changed = s.downloads.unavailable != sources;
            s.downloads.unavailable = sources;
            changed
        });
    }

    /// The streaming sources whose songs can be downloaded now; those of
    /// others are left out of every plan.
    pub fn set_downloadable(&self, sources: impl IntoIterator<Item = String>) {
        *self.shared.downloadable.lock().unwrap() = sources.into_iter().collect();
    }

    /// Keeps the scanner off the file about to be put at `path` while the
    /// answer lives, which is till [`Library::add_download`] has noted it: a
    /// copy of an online song scanned before would pass for the user's own
    /// file and end the song's streaming, here and on every linked engine.
    pub fn landing(&self, path: &Path) -> Landing {
        self.shared.landing.lock().unwrap().insert(path.into());
        Landing(self.clone(), path.into())
    }

    /// Says how downloading is going.
    pub fn set_download_status(&self, waiting: u32, error: Option<String>) {
        let folder = folder_as_set(&self.db()).to_string_lossy().into_owned();
        let mut now = DownloadStatus {
            folder,
            waiting,
            error,
            auto_mb: self.download_auto(),
            fetching: Vec::new(),
            unavailable: Vec::new(),
            received: 0,
            sent: 0,
        };
        self.shared.status.send_if_modified(|s| {
            now.fetching = std::mem::take(&mut s.downloads.fetching);
            now.unavailable = std::mem::take(&mut s.downloads.unavailable);
            (now.received, now.sent) = (s.downloads.received, s.downloads.sent);
            let changed = s.downloads != now;
            s.downloads = now;
            changed
        });
    }

    /// Shows the rates of what `transfers` counted over `over`, and counts
    /// from nothing again. Sends no change while nothing moves.
    pub fn publish_rates(&self, transfers: &Transfers, over: std::time::Duration) {
        let rate = |bytes: &AtomicU64| {
            let bytes = bytes.swap(0, Ordering::Relaxed);
            (bytes as f64 / over.as_secs_f64().max(0.001)) as u64
        };
        let (received, sent) = (rate(&transfers.down), rate(&transfers.up));
        self.shared.status.send_if_modified(|s| {
            let d = &mut s.downloads;
            let changed = (d.received, d.sent) != (received, sent);
            (d.received, d.sent) = (received, sent);
            changed
        });
    }

    /// Says how far track `source` is downloading; `None`: it no longer is.
    pub fn set_download_fetching(&self, source: &str, percent: Option<u8>) {
        self.shared.status.send_if_modified(|s| {
            let fetching = &mut s.downloads.fetching;
            let at = fetching.iter().position(|f| f.source == source);
            match (at, percent) {
                (Some(i), Some(percent)) if fetching[i].percent != percent => {
                    fetching[i].percent = percent
                }
                (Some(i), None) => drop(fetching.remove(i)),
                (None, Some(percent)) => fetching.push(Fetching {
                    source: source.into(),
                    percent,
                }),
                _ => return false,
            }
            true
        });
    }
}

/// A file on its way into the download folder ([`Library::landing`]).
pub struct Landing(Library, PathBuf);

impl Drop for Landing {
    fn drop(&mut self) {
        self.0.shared.landing.lock().unwrap().remove(&self.1);
    }
}

/// The codec and bitrate (kb/s) of `file`, going by its contents.
pub fn format_of(file: &Path) -> (Option<String>, Option<u32>) {
    let tags = crate::tags::read(file);
    (tags.codec, tags.bitrate)
}

/// Writes `tags` (Vorbis comments, as [`Library::download_tags`] gives them)
/// into `file` over what it says itself, whatever its format: the copy goes
/// in the album its song is in. Its other tags, and a picture it has, stay.
pub fn write_tags(file: &Path, tags: &[(String, String)]) -> Result<()> {
    let failed = |err: &dyn std::fmt::Display| Error::Other(format!("can't write its tags: {err}"));
    // By its contents: a file on its way may have no extension to go by.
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
    // Left as the file has them, they'd put it in another album than the song's.
    tag.remove_key(ItemKey::AlbumTitle);
    tag.remove_key(ItemKey::AlbumArtist);
    for (name, value) in tags {
        if name == "DATE" {
            if let Ok(date) = value.parse() {
                tag.set_date(date);
            }
        } else if let Some(key) = ItemKey::from_key(TagType::VorbisComments, name) {
            tag.insert_text(key, value.clone());
        }
    }
    tagged
        .save_to_path(file, WriteOptions::default())
        .map_err(|e| failed(&e))
}

/// An Opus file in the download folder that no download is noted for.
struct Orphan {
    path: String,
    album: String,
    title: String,
    artist: Option<String>,
    track: Option<u32>,
    disc: Option<u32>,
    ms: i64,
    /// Its own audio hash, once it has one.
    hash: Option<String>,
}

/// An [`Orphan`]'s linked engine's song.
struct Source {
    path: String,
    hash: String,
}

/// The one song of the linked engines `orphan` was encoded from, going by its
/// tags and length: none if several could be it. Not one its engine hasn't
/// hashed yet, as only the hash ties them once the engines are unlinked.
fn source_for(conn: &Connection, orphan: &Orphan) -> rusqlite::Result<Option<Source>> {
    let mut found: Vec<Source> = conn
        .prepare_cached(&format!(
            "SELECT path, audio_hash FROM tracks WHERE {} = ?1 AND title = ?2
             AND artist IS ?3 AND track_no IS ?4 AND disc_no IS ?5 AND abs(duration_ms - ?6) <= 2000
             AND path GLOB 'remote:*' AND audio_hash != '' AND missing = 0 ORDER BY audio_hash, path",
            db::ALBUM_KEY
        ))?
        .query_map(
            params![
                orphan.album,
                orphan.title,
                orphan.artist,
                orphan.track,
                orphan.disc,
                orphan.ms
            ],
            |r| {
                Ok(Source {
                    path: r.get(0)?,
                    hash: r.get(1)?,
                })
            },
        )?
        .collect::<rusqlite::Result<_>>()?;
    // The same audio on two engines is one song.
    found.dedup_by(|a, b| a.hash == b.hash);
    Ok(match found.len() {
        1 => found.pop(),
        _ => None,
    })
}

impl Library {
    /// Takes back the copies a database before this one made (the app was
    /// installed anew over its files): Opus files in the download folder that
    /// Motif encoded, each noted again as the copy of the one linked engine's
    /// song it matches, which it otherwise shows next to. Those songs join the
    /// Downloaded group too, in the same transaction: a copy no member needs is
    /// deleted. Not as albums, whose songs yet to come would be fetched.
    /// Returns how many.
    pub fn adopt_copies(&self) -> Result<usize> {
        // A file that moved may still be listed where it was.
        if self.status().scanning {
            return Ok(0);
        }
        let conn = self.db();
        let top = folder(&conn);
        let mut orphans: Vec<Orphan> = conn
            .prepare_cached(&format!(
                "SELECT path, {}, title, artist, track_no, disc_no, duration_ms, nullif(audio_hash, '')
                 FROM tracks WHERE device = '' AND missing = 0 AND codec = 'Opus' AND title IS NOT NULL
                 AND duration_ms IS NOT NULL AND path NOT IN (SELECT path FROM downloads) ORDER BY path",
                db::ALBUM_KEY
            ))?
            .query_map([], |r| {
                Ok(Orphan {
                    path: r.get(0)?,
                    album: r.get(1)?,
                    title: r.get(2)?,
                    artist: r.get(3)?,
                    track: r.get(4)?,
                    disc: r.get(5)?,
                    ms: r.get(6)?,
                    hash: r.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        orphans.retain(|o| Path::new(&o.path).starts_with(&top));
        let mut pairs = Vec::new();
        for orphan in orphans {
            if let Some(source) = source_for(&conn, &orphan)?
                && crate::transcode::is_ours(Path::new(&orphan.path))
            {
                pairs.push((orphan, source));
            }
        }
        if pairs.is_empty() {
            return Ok(0);
        }
        let tx = db::write_tx(&conn)?;
        let mut adopted = Vec::new();
        for (orphan, source) in pairs {
            // Taken out of the group. A second copy of a song does come back: left
            // out, it would once the first is taken out.
            let excluded = tx
                .prepare_cached("SELECT 1 FROM download_excluded WHERE path = ?1 OR hash = ?2")?
                .exists([&source.path, &source.hash])?;
            if excluded {
                continue;
            }
            // Its quality isn't known: it counts as the setting's.
            tx.execute(
                "INSERT INTO downloads (path, source, hash) VALUES (?1, ?2, ?3)",
                params![orphan.path, source.path, source.hash],
            )?;
            if orphan.hash.is_some() {
                take_hash(&tx, &orphan.path, &source.hash)?;
            }
            adopted.push(source);
        }
        let mut needed = std::collections::HashSet::new();
        for (member, hash, _) in members(&tx)? {
            for track in tracks_of(&tx, &member, hash.as_deref())? {
                needed.insert(track.path);
            }
        }
        for source in adopted.iter().filter(|s| !needed.contains(&s.path)) {
            tx.execute(
                "INSERT OR IGNORE INTO download_members (kind, key, hash) VALUES ('track', ?1, ?2)",
                [&source.path, &source.hash],
            )?;
        }
        tx.commit()?;
        drop(conn);
        if !adopted.is_empty() {
            tracing::info!(copies = adopted.len(), "took back downloads made before");
            self.shared.update(|s| s.revision += 1);
        }
        Ok(adopted.len())
    }

    /// Copies `image` to `dir` as its folder's cover, unless it has one.
    fn save_cover(&self, image: &Path, dir: &Path) {
        let Ok(bytes) = std::fs::read(image) else {
            return;
        };
        let ext = match image::guess_format(&bytes) {
            Ok(image::ImageFormat::Png) => "png",
            Ok(image::ImageFormat::Jpeg) => "jpg",
            _ => return,
        };
        let has = |name: &str| {
            ["jpg", "png"]
                .iter()
                .any(|e| dir.join(format!("{name}.{e}")).exists())
        };
        if !has("cover") && !has("folder") {
            let _ = std::fs::write(dir.join(format!("cover.{ext}")), bytes);
        }
    }
}

/// Forgets the downloaded copies whose files the scan found gone (marked
/// missing), as the user deleted them: the linked engine's row shows in
/// their place again, and a member still wanting them fetches them anew.
/// Returns how many.
pub(crate) fn forget_vanished(conn: &Connection) -> rusqlite::Result<usize> {
    let mut gone: Vec<String> = conn
        .prepare_cached(
            "SELECT d.path FROM downloads d JOIN tracks t ON t.path = d.path AND t.device = ''
             WHERE t.missing = 1",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    // Rows left in the download folder with no download behind them (a removal that missed them).
    let top = folder(conn);
    let orphans: Vec<String> = conn
        .prepare_cached(
            "SELECT path FROM tracks WHERE device = '' AND missing = 1
             AND path NOT IN (SELECT path FROM downloads)",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    gone.extend(
        orphans
            .into_iter()
            .filter(|p| Path::new(p).starts_with(&top)),
    );
    for path in &gone {
        conn.execute("DELETE FROM downloads WHERE path = ?1", [path])?;
        conn.execute("DELETE FROM tracks WHERE path = ?1 AND device = ''", [path])?;
    }
    Ok(gone.len())
}

/// Copies whose folder the storage gave another letter case (Android's
/// ignores case, so a copy saved under `band/` went into the `Band/` already
/// there, #421): each download with no track row takes the one track row in
/// the download folder that matches it but for case. Returns how many.
pub(crate) fn repoint_by_case(conn: &Connection) -> rusqlite::Result<usize> {
    let lost: Vec<String> = conn
        .prepare_cached("SELECT path FROM downloads WHERE path NOT IN (SELECT path FROM tracks WHERE device = '')")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if lost.is_empty() {
        return Ok(0);
    }
    let top = folder(conn);
    let mut by_case: std::collections::HashMap<String, Vec<String>> = Default::default();
    let mut stmt = conn.prepare_cached(
        "SELECT path FROM tracks WHERE device = '' AND path NOT IN (SELECT path FROM downloads)",
    )?;
    for path in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let path = path?;
        if Path::new(&path).starts_with(&top) {
            by_case.entry(path.to_lowercase()).or_default().push(path);
        }
    }
    let mut moved = 0;
    for path in lost {
        // Taken out of the map, so no two downloads take the same row.
        if let Some([found]) = by_case.remove(&path.to_lowercase()).as_deref() {
            conn.execute(
                "UPDATE downloads SET path = ?1 WHERE path = ?2",
                [found, &path],
            )?;
            moved += 1;
        }
    }
    Ok(moved)
}

/// The streamed song at `path` ended, as `held` (a linked engine's track or
/// the user's own file, with audio `hash`) is the same song: its copies are
/// that one's from now on, and so is its place in the group. A file of the
/// user's needs neither; the next plan deletes the copies.
pub(crate) fn source_retired(
    conn: &Connection,
    path: &str,
    held: &str,
    hash: Option<&str>,
) -> Result<()> {
    let own = conn
        .prepare_cached("SELECT 1 FROM tracks WHERE path = ?1 AND device = ''")?
        .exists([held])?;
    if !own {
        conn.execute(
            "INSERT OR IGNORE INTO download_members (kind, key, hash, quality)
             SELECT kind, ?2, ?3, quality FROM download_members WHERE kind = 'track' AND key = ?1",
            params![path, held, hash],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO download_excluded (path, hash)
             SELECT ?2, ?3 FROM download_excluded WHERE path = ?1",
            params![path, held, hash],
        )?;
    }
    conn.execute(
        "DELETE FROM download_members WHERE kind = 'track' AND key = ?1",
        [path],
    )?;
    conn.execute("DELETE FROM download_excluded WHERE path = ?1", [path])?;
    conn.execute("DELETE FROM stream_files WHERE path = ?1", [path])?;
    conn.execute(
        "UPDATE downloads SET source = ?2, hash = NULL WHERE source = ?1",
        [path, held],
    )?;
    match hash {
        Some(hash) => source_hashed(conn, held, hash),
        None => Ok(()),
    }
}

/// Once the linked engine's row `source` has its audio `hash`, the copies
/// downloaded from it before it had one take it too, in place of their own,
/// so they stand in for it.
pub(crate) fn source_hashed(conn: &Connection, source: &str, hash: &str) -> Result<()> {
    let copies: Vec<String> = conn
        .prepare_cached("SELECT path FROM downloads WHERE source = ?1 AND coalesce(hash, '') = ''")?
        .query_map([source], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for copy in copies {
        conn.execute(
            "UPDATE downloads SET hash = ?1 WHERE path = ?2",
            [hash, &copy],
        )?;
        take_hash(conn, &copy, hash)?;
    }
    Ok(())
}

/// Copies scanned with their own audio hash, though their source has one (it
/// may have come after the download, or the copy was scanned by an older
/// version), take the source's; so do those scanned just now, which would
/// show next to their source's row till hashed. Returns how many.
pub(crate) fn adopt_source_hashes(conn: &Connection) -> Result<usize> {
    let copies: Vec<(String, String)> = conn
        .prepare_cached(&format!(
            "SELECT d.path, {SOURCE_HASH} FROM downloads d JOIN tracks t ON t.path = d.path AND t.device = ''
             WHERE {SOURCE_HASH} IS NOT NULL AND t.audio_hash IS NOT ''
             AND t.audio_hash IS NOT {SOURCE_HASH}"
        ))?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (copy, hash) in &copies {
        conn.execute(
            "UPDATE downloads SET hash = ?1 WHERE path = ?2",
            [hash, copy],
        )?;
        take_hash(conn, copy, hash)?;
    }
    Ok(copies.len())
}

/// A downloaded copy `d`'s source audio hash: noted at download, else its
/// source's now.
const SOURCE_HASH: &str = "coalesce(nullif(d.hash, ''), (SELECT nullif(audio_hash, '') FROM tracks WHERE path = d.source))";

/// The copy at `path` takes audio hash `hash`, in place of its own.
fn take_hash(conn: &Connection, path: &str, hash: &str) -> Result<()> {
    // What its own hash keyed (plays, caches) follows it.
    conn.execute(
        "INSERT OR REPLACE INTO hash_moves (path, old) SELECT path, audio_hash FROM tracks
         WHERE path = ?1 AND device = '' AND coalesce(audio_hash, '') != ''",
        [path],
    )?;
    conn.execute(
        "UPDATE tracks SET audio_hash = ?1 WHERE path = ?2 AND device = ''",
        [hash, path],
    )?;
    db::move_hash(conn, path, hash)
}

/// The audio hash a downloaded copy at `path` takes: its source's.
pub(crate) fn source_hash(conn: &Connection, path: &str) -> Option<String> {
    conn.query_row(
        &format!("SELECT {SOURCE_HASH} FROM downloads d WHERE d.path = ?1"),
        [path],
        |r| r.get(0),
    )
    .optional()
    .ok()
    .flatten()
    .flatten()
}

/// The download folder as the user set it (else Music/Motif): what Settings shows.
fn folder_as_set(conn: &Connection) -> PathBuf {
    let set: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'download_folder'",
            [],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    set.map(PathBuf::from).unwrap_or_else(default_folder)
}

/// Where downloads are saved: [`folder_as_set`], resolved.
pub(crate) fn folder(conn: &Connection) -> PathBuf {
    let folder = folder_as_set(conn);
    // Resolved as roots are (links followed: macOS's /var, Android's /sdcard), so saved copies'
    // paths start with their root; the folder may not exist yet, so the part that does is.
    (folder.ancestors())
        .find_map(|a| {
            Some(
                std::fs::canonicalize(a)
                    .ok()?
                    .join(folder.strip_prefix(a).ok()?),
            )
        })
        .unwrap_or(folder)
}

fn default_folder() -> PathBuf {
    if cfg!(target_os = "android") {
        return PathBuf::from("/storage/emulated/0/Music/Motif");
    }
    let music = dirs::audio_dir().or_else(|| Some(dirs::home_dir()?.join("Music")));
    music.unwrap_or_default().join("Motif")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(name: &str) -> (Library, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("motif-downloads-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let library = Library::open(&dir).unwrap();
        let folder = dir.join("Motif");
        library
            .set_download_folder(folder.to_str().unwrap())
            .unwrap();
        // Its own scanner ends, once its scan at start-up is over, so it can't race a test's
        // rows or status; the test scans when it wants ([`scan_now`]).
        let (stopped, wait) = std::sync::mpsc::channel();
        let stop = crate::scan::Request::Stop(stopped);
        library.scanner.send(stop).unwrap();
        wait.recv().unwrap();
        (library, dir)
    }

    /// A track of linked engine `e`, as its catalog puts it here.
    fn remote(library: &Library, id: u32, title: &str, album: &str, hash: &str) -> String {
        let path = format!("remote:e:{id}");
        library
            .db()
            .execute(
                "INSERT INTO tracks (path, size, mtime, title, artist, album, track_no, codec, audio_hash, device)
                 VALUES (?1, 0, 0, ?2, 'Band', ?3, ?4, 'FLAC', ?5, 'e')",
                params![path, title, album, id, hash],
            )
            .unwrap();
        path
    }

    fn album(name: &str) -> Downloadable {
        Downloadable::Album {
            album: format!("Band\u{1f}{name}"),
        }
    }

    fn fetched(library: &Library) -> Vec<String> {
        let plan = library.download_plan(Quality::Original).unwrap();
        let mut sources: Vec<_> = plan.fetch.into_iter().map(|w| w.source).collect();
        sources.sort();
        sources
    }

    /// Downloads everything planned, as the server does (an empty file each).
    fn download(library: &Library) -> Vec<PathBuf> {
        let folder = library.download_folder();
        let mut saved = Vec::new();
        for wanted in library.download_plan(Quality::Original).unwrap().fetch {
            let path = folder.join(&wanted.name).with_extension("flac");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"").unwrap();
            library.add_download(&path, &wanted).unwrap();
            saved.push(path);
        }
        saved
    }

    /// Like [`download`], but the files are never made.
    fn download_unseen(library: &Library) -> Vec<PathBuf> {
        let folder = library.download_folder();
        let mut saved = Vec::new();
        for wanted in library.download_plan(Quality::Original).unwrap().fetch {
            let path = folder.join(&wanted.name).with_extension("flac");
            library.add_download(&path, &wanted).unwrap();
            saved.push(path);
        }
        saved
    }

    fn removed(library: &Library) -> Vec<PathBuf> {
        let mut removed = library.download_plan(Quality::Original).unwrap().remove;
        for path in &removed {
            library.remove_download(path).unwrap();
        }
        removed.sort();
        removed
    }

    #[test]
    fn a_cover_becomes_the_folders_image_unless_it_has_one() {
        let dir = std::env::temp_dir().join(format!("motif-putcover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let song = dir.join("01 Key.opus");
        assert!(!has_image(&dir), "a new album asks for its cover");
        assert!(!has_image(&dir.join("missing")));
        put_cover(&song, b"\x89PNG first").unwrap();
        // Safe to repeat, and another album track brings nothing new.
        put_cover(&song, b"\xff\xd8 second").unwrap();
        assert!(has_image(&dir));
        let kept = std::fs::read(dir.join("cover.png")).unwrap();
        let files = std::fs::read_dir(&dir).unwrap().count();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(kept, b"\x89PNG first");
        assert_eq!(files, 1);
    }

    #[test]
    fn adding_an_album_downloads_its_tracks_and_removing_it_deletes_them() {
        let (library, dir) = library("album");
        let a1 = remote(&library, 1, "One", "Alpha", "h1");
        let a2 = remote(&library, 2, "Two", "Alpha", "h2");
        remote(&library, 3, "Three", "Beta", "h3");
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        // Again: safe to repeat.
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        assert_eq!(fetched(&library), [a1, a2]);
        let plan = library.download_plan(Quality::Original).unwrap();
        assert_eq!(plan.fetch[0].name, Path::new("Band/Alpha/01 One"));
        let saved = download(&library);
        assert!(fetched(&library).is_empty(), "downloaded twice");
        assert!(removed(&library).is_empty());

        library
            .set_downloaded(&album("Alpha"), false, None)
            .unwrap();
        assert_eq!(removed(&library), saved);
        assert!(saved.iter().all(|p| !p.exists()));
        // Its folders went with it.
        assert!(!library.download_folder().join("Band").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_download_whose_folder_was_deleted_by_hand_is_forgotten() {
        let (library, dir) = library("gone");
        remote(&library, 1, "One", "Alpha", "h1");
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        let saved = download(&library);
        std::fs::remove_dir_all(library.download_folder().join("Band")).unwrap();

        library
            .set_downloaded(&album("Alpha"), false, None)
            .unwrap();
        assert_eq!(removed(&library), saved);
        // Forgotten, so not planned for removal again.
        assert!(removed(&library).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The copy of `source` at `path`, as the scanner has stored it (own hash `hash`).
    fn scanned_copy(library: &Library, path: &Path, hash: &str) {
        library
            .db()
            .execute(
                "INSERT INTO tracks (path, size, mtime, title, artist, album, track_no, audio_hash)
                 VALUES (?1, 0, 0, 'One', 'Band', 'Alpha', 1, ?2)",
                params![path.to_str().unwrap(), hash],
            )
            .unwrap();
    }

    #[test]
    fn a_copy_whose_file_vanished_is_dropped_so_its_source_shows_and_it_downloads_again() {
        let (library, dir) = library("vanished");
        let source = remote(&library, 1, "One", "Alpha", "h1");
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        let saved = download_unseen(&library);
        scanned_copy(&library, &saved[0], "h1");
        assert!(fetched(&library).is_empty());
        let shadowed = |library: &Library| -> bool {
            library
                .db()
                .query_row(
                    "SELECT shadowed FROM tracks WHERE path = ?1",
                    [&source],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert!(shadowed(&library), "the copy shows in its place");

        // The scanner marks it missing once the user deletes the folder.
        library
            .db()
            .execute(
                "UPDATE tracks SET missing = 1 WHERE path = ?1",
                [saved[0].to_str().unwrap()],
            )
            .unwrap();
        assert_eq!(forget_vanished(&library.db()).unwrap(), 1);
        // Again: nothing left to forget.
        assert_eq!(forget_vanished(&library.db()).unwrap(), 0);

        let copies: u32 = library
            .db()
            .query_row("SELECT count(*) FROM tracks WHERE device = ''", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(copies, 0);
        assert!(!shadowed(&library), "the linked engine's row shows again");
        assert_eq!(
            fetched(&library),
            [source],
            "still wanted, so fetched again"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_lists_the_engine_it_came_from_even_when_their_hashes_differ() {
        let (library, dir) = library("source-device");
        remote(&library, 1, "One", "Alpha", "h1");
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        let saved = download_unseen(&library);
        // Hashed as its own audio (an Opus copy of a FLAC), the source's not matching.
        scanned_copy(&library, &saved[0], "own");
        let crate::QueryResult::Tracks { tracks, .. } = library
            .query(protocol::LibraryQuery::Tracks {
                search: None,
                sort: vec![],
                filter: Default::default(),
                offset: 0,
                limit: 100,
            })
            .unwrap()
        else {
            panic!()
        };
        let copy = tracks
            .iter()
            .find(|t| t.track.id == saved[0].to_str().unwrap())
            .expect("the copy shows");
        assert!(
            copy.devices.contains(&"e".to_string()),
            "{:?}",
            copy.devices
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_scanned_with_its_own_hash_takes_the_one_its_source_gave_it() {
        let (library, dir) = library("adopt");
        remote(&library, 1, "One", "Alpha", "h1");
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        let saved = download_unseen(&library);
        scanned_copy(&library, &saved[0], "own");
        let hash = |library: &Library| -> String {
            library
                .db()
                .query_row(
                    "SELECT audio_hash FROM tracks WHERE path = ?1",
                    [saved[0].to_str().unwrap()],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(hash(&library), "own");
        adopt_source_hashes(&library.db()).unwrap();
        assert_eq!(hash(&library), "h1");
        assert_eq!(adopt_source_hashes(&library.db()).unwrap(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_the_storage_put_in_a_folder_of_another_case_takes_its_sources_hash() {
        // Android's storage ignores case: saved under "Band", found under "band" (#421).
        let (library, dir) = library("case");
        remote(&library, 1, "One", "Alpha", "h1");
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        let saved = download_unseen(&library);
        let folder = library.download_folder();
        let rel = saved[0].strip_prefix(&folder).unwrap().to_str().unwrap();
        let found = folder.join(rel.to_lowercase());
        assert_ne!(found, saved[0]);
        scanned_copy(&library, &found, "own");
        assert_eq!(repoint_by_case(&library.db()).unwrap(), 1);
        adopt_source_hashes(&library.db()).unwrap();
        let hash: String = library
            .db()
            .query_row(
                "SELECT audio_hash FROM tracks WHERE path = ?1",
                [found.to_str().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hash, "h1");
        assert!(fetched(&library).is_empty());
        assert_eq!(repoint_by_case(&library.db()).unwrap(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_downloaded_without_a_source_hash_takes_the_one_its_source_has_now() {
        let (library, dir) = library("adopt-late");
        let source = remote(&library, 1, "One", "Alpha", "h1");
        // The source had no hash when the copy was fetched.
        library
            .db()
            .execute(
                "UPDATE tracks SET audio_hash = NULL WHERE path = ?1",
                [&source],
            )
            .unwrap();
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        let saved = download_unseen(&library);
        scanned_copy(&library, &saved[0], "own");
        // It has one now, which the catalog merge never reported for this copy.
        library
            .db()
            .execute(
                "UPDATE tracks SET audio_hash = 'h1' WHERE path = ?1",
                [&source],
            )
            .unwrap();
        let version = |library: &Library| -> i64 {
            library
                .db()
                .query_row(
                    "SELECT version FROM tracks WHERE path = ?1",
                    [saved[0].to_str().unwrap()],
                    |r| r.get(0),
                )
                .unwrap()
        };
        let before = version(&library);
        adopt_source_hashes(&library.db()).unwrap();
        let hash: String = library
            .db()
            .query_row(
                "SELECT audio_hash FROM tracks WHERE path = ?1",
                [saved[0].to_str().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            version(&library) > before,
            "linked engines hear of the new hash"
        );
        assert_eq!(hash, "h1");
        assert_eq!(
            source_hash(&library.db(), saved[0].to_str().unwrap()).as_deref(),
            Some("h1")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An Opus file a database before this one knew as a copy: it is in the
    /// download folder, scanned as a song of its own. `by`: who encoded it.
    fn old_copy(library: &Library, id: u32, title: &str, album: &str, by: &str) -> PathBuf {
        let path = (library.download_folder()).join(format!("Band/{album}/{id:02} {title}.opus"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let tags = [("TITLE".to_string(), title.to_string())];
        let ogg = crate::transcode::OggOpus::new(Vec::new(), 2, 312, &tags).unwrap();
        let mut bytes = ogg.finish().unwrap();
        let at = bytes.windows(5).position(|w| w == b"Motif").unwrap();
        bytes[at..at + 5].copy_from_slice(by.as_bytes());
        std::fs::write(&path, bytes).unwrap();
        (library.db())
            .execute(
                "INSERT INTO tracks (path, size, mtime, title, artist, album, track_no, codec, audio_hash, duration_ms)
                 VALUES (?1, 1, 1, ?2, 'Band', ?3, ?4, 'Opus', ?5, 60000)",
                params![path.to_str(), title, album, id, format!("own{id}")],
            )
            .unwrap();
        path
    }

    /// As [`remote`], a minute long.
    fn minute(library: &Library, id: u32, title: &str, album: &str) -> String {
        let source = remote(library, id, title, album, &format!("h{id}"));
        (library.db())
            .execute(
                "UPDATE tracks SET duration_ms = 60400 WHERE path = ?1",
                [&source],
            )
            .unwrap();
        source
    }

    fn held(library: &Library) -> Vec<Downloadable> {
        let QueryResult::Downloaded { members, .. } = library.downloaded().unwrap() else {
            panic!("not the group");
        };
        members.into_iter().map(|m| m.member).collect()
    }

    fn sorted(mut members: Vec<Downloadable>) -> Vec<Downloadable> {
        members.sort_by_key(|m| format!("{m:?}"));
        members
    }

    fn run(library: &Library, sql: &str) {
        library.db().execute(sql, []).unwrap();
    }

    /// The song `remote:e:<id>` on another device too, at `path`.
    fn also_on(library: &Library, id: u32, device: &str, path: &str, hash: &str) {
        (library.db())
            .execute(
                "INSERT INTO tracks (path, device, size, mtime, title, artist, album, track_no, codec, audio_hash, duration_ms)
                 SELECT ?1, ?2, size, mtime, title, artist, album, track_no, codec, nullif(?3, ''), duration_ms
                 FROM tracks WHERE path = ?4",
                params![path, device, hash, format!("remote:e:{id}")],
            )
            .unwrap();
    }

    fn hash_at(library: &Library, path: &Path) -> String {
        (library.db())
            .query_row(
                "SELECT audio_hash FROM tracks WHERE path = ?1",
                [path.to_str()],
                |r| r.get(0),
            )
            .unwrap()
    }

    #[test]
    fn a_new_database_takes_back_the_copies_an_old_one_made() {
        let (library, dir) = library("adopt-new");
        minute(&library, 1, "One", "Alpha");
        minute(&library, 2, "Two", "Alpha");
        let one = old_copy(&library, 1, "One", "Alpha", "Motif");
        let two = old_copy(&library, 2, "Two", "Alpha", "Motif");
        assert_eq!(library.adopt_copies().unwrap(), 2);
        assert_eq!(hash_at(&library, &one), "h1", "the same song as its source");
        assert_eq!(hash_at(&library, &two), "h2");
        // As songs: whether more of the album is still to come isn't known.
        let songs = ["remote:e:1", "remote:e:2"].map(|p| Downloadable::Track { path: p.into() });
        assert_eq!(sorted(held(&library)), songs);
        assert_eq!(
            library.download_plan(Quality::Opus128).unwrap(),
            Plan::default()
        );
        assert_eq!(library.adopt_copies().unwrap(), 0, "safe to repeat");
        // It is a download again: taken out, it goes.
        for song in &songs {
            library.set_downloaded(song, false, None).unwrap();
        }
        assert_eq!(removed(&library), [one, two]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn part_of_an_album_comes_back_as_its_songs_and_fetches_no_more() {
        let (library, dir) = library("adopt-part");
        let one = minute(&library, 1, "One", "Alpha");
        minute(&library, 2, "Two", "Alpha");
        old_copy(&library, 1, "One", "Alpha", "Motif");
        assert_eq!(library.adopt_copies().unwrap(), 1);
        assert_eq!(held(&library), [Downloadable::Track { path: one }]);
        assert_eq!(
            library.download_plan(Quality::Opus128).unwrap(),
            Plan::default()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_taken_back_for_a_member_already_there_adds_none() {
        let (library, dir) = library("adopt-member");
        minute(&library, 1, "One", "Alpha");
        let band = Downloadable::Artist {
            name: "Band".into(),
        };
        library.set_downloaded(&band, true, None).unwrap();
        old_copy(&library, 1, "One", "Alpha", "Motif");
        assert_eq!(library.adopt_copies().unwrap(), 1);
        assert_eq!(held(&library), [band]);
        assert_eq!(
            library.download_plan(Quality::Opus128).unwrap(),
            Plan::default()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_a_sure_match_that_motif_made_is_taken_back() {
        let (library, dir) = library("adopt-unsure");
        // The user's own encode.
        minute(&library, 1, "One", "Alpha");
        old_copy(&library, 1, "One", "Alpha", "Other");
        // Another length: another recording.
        minute(&library, 2, "Two", "Beta");
        old_copy(&library, 2, "Two", "Beta", "Motif");
        run(
            &library,
            "UPDATE tracks SET duration_ms = 90000 WHERE path = 'remote:e:2'",
        );
        // Two songs it could be.
        minute(&library, 3, "Three", "Gamma");
        minute(&library, 4, "Three", "Gamma");
        run(
            &library,
            "UPDATE tracks SET track_no = 3 WHERE path = 'remote:e:4'",
        );
        old_copy(&library, 3, "Three", "Gamma", "Motif");
        // Outside the download folder.
        minute(&library, 5, "Five", "Delta");
        let inside = old_copy(&library, 5, "Five", "Delta", "Motif");
        let outside = dir.join("five.opus");
        std::fs::rename(&inside, &outside).unwrap();
        (library.db())
            .execute(
                "UPDATE tracks SET path = ?1 WHERE audio_hash = 'own5'",
                [outside.to_str()],
            )
            .unwrap();
        // Its source isn't hashed yet: nothing would keep the copy once unlinked.
        minute(&library, 7, "Seven", "Zeta");
        run(
            &library,
            "UPDATE tracks SET audio_hash = NULL WHERE path = 'remote:e:7'",
        );
        old_copy(&library, 7, "Seven", "Zeta", "Motif");
        // Only a media server has it.
        minute(&library, 8, "Eight", "Eta");
        also_on(&library, 8, "server:nd", "server:nd:8", "");
        run(&library, "DELETE FROM tracks WHERE path = 'remote:e:8'");
        old_copy(&library, 8, "Eight", "Eta", "Motif");
        // No linked engine has it.
        old_copy(&library, 6, "Six", "Epsilon", "Motif");
        assert_eq!(library.adopt_copies().unwrap(), 0);
        assert_eq!(held(&library), []);
        assert_eq!(
            library.download_plan(Quality::Opus128).unwrap(),
            Plan::default()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn copies_taken_back_outlive_the_link_to_their_engine() {
        let (library, dir) = library("adopt-unlinked");
        minute(&library, 1, "One", "Alpha");
        let copy = old_copy(&library, 1, "One", "Alpha", "Motif");
        // The scanner hasn't hashed it yet.
        run(
            &library,
            "UPDATE tracks SET audio_hash = NULL WHERE device = ''",
        );
        assert_eq!(library.adopt_copies().unwrap(), 1);
        run(&library, "DELETE FROM tracks WHERE device = 'e'");
        assert_eq!(removed(&library), Vec::<PathBuf>::new());
        // Taken out, it goes, link or not.
        let song = Downloadable::Track {
            path: copy.to_str().unwrap().into(),
        };
        library.set_downloaded(&song, false, None).unwrap();
        assert_eq!(removed(&library), [copy]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_download_whose_source_was_never_hashed_outlives_the_link() {
        let (library, dir) = library("unhashed-unlinked");
        let path = remote(&library, 1, "One", "Alpha", "");
        let song = Downloadable::Track { path: path.clone() };
        library.set_downloaded(&song, true, None).unwrap();
        (library.db())
            .execute(
                "INSERT INTO downloads (path, source) VALUES ('/copy.opus', ?1)",
                [&path],
            )
            .unwrap();
        run(&library, "DELETE FROM tracks WHERE device = 'e'");
        assert_eq!(removed(&library), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn songs_of_an_album_that_arrive_later_are_not_fetched() {
        let (library, dir) = library("adopt-later");
        minute(&library, 1, "One", "Alpha");
        old_copy(&library, 1, "One", "Alpha", "Motif");
        assert_eq!(library.adopt_copies().unwrap(), 1);
        minute(&library, 2, "Two", "Alpha");
        assert_eq!(
            library.download_plan(Quality::Opus128).unwrap(),
            Plan::default()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_song_on_more_devices_is_still_a_sure_match() {
        let (library, dir) = library("adopt-devices");
        minute(&library, 1, "One", "Alpha");
        also_on(&library, 1, "f", "remote:f:1", "h1");
        also_on(&library, 1, "server:nd", "server:nd:1", "");
        old_copy(&library, 1, "One", "Alpha", "Motif");
        assert_eq!(library.adopt_copies().unwrap(), 1);
        let song = Downloadable::Track {
            path: "remote:e:1".into(),
        };
        assert_eq!(held(&library), [song]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_song_taken_out_is_not_taken_back() {
        let (library, dir) = library("adopt-settled");
        minute(&library, 1, "One", "Alpha");
        old_copy(&library, 1, "One", "Alpha", "Motif");
        run(
            &library,
            "INSERT INTO download_excluded (path, hash) VALUES ('remote:e:1', 'h1')",
        );
        assert_eq!(library.adopt_copies().unwrap(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn two_copies_of_a_song_come_back_and_go_as_one() {
        let (library, dir) = library("adopt-twins");
        minute(&library, 1, "One", "Alpha");
        let one = old_copy(&library, 1, "One", "Alpha", "Motif");
        let twin = one.with_file_name("01 One (2).opus");
        std::fs::copy(&one, &twin).unwrap();
        (library.db())
            .execute(
                "INSERT INTO tracks (path, size, mtime, title, artist, album, track_no, codec, audio_hash, duration_ms)
                 SELECT ?1, size, mtime, title, artist, album, track_no, codec, 'twin', duration_ms
                 FROM tracks WHERE path = ?2",
                [twin.to_str(), one.to_str()],
            )
            .unwrap();
        assert_eq!(library.adopt_copies().unwrap(), 2);
        assert_eq!(removed(&library), Vec::<PathBuf>::new());
        take_out(&library, &one);
        assert_eq!(removed(&library), [twin, one], "neither rejoins");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Takes the song at `path` out of the group, as its menu does.
    fn take_out(library: &Library, path: &Path) {
        let song = Downloadable::Track {
            path: path.to_str().unwrap().into(),
        };
        library.set_downloaded(&song, false, None).unwrap();
    }

    #[test]
    fn a_song_added_from_one_engine_and_fetched_from_another_can_be_taken_out() {
        let (library, dir) = library("two-engines");
        minute(&library, 1, "One", "Alpha");
        also_on(&library, 1, "f", "remote:f:1", "h1");
        let song = Downloadable::Track {
            path: "remote:e:1".into(),
        };
        library.set_downloaded(&song, true, None).unwrap();
        run(&library, "DELETE FROM tracks WHERE device = 'e'");
        let copy = old_copy(&library, 1, "One", "Alpha", "Motif");
        run(
            &library,
            "UPDATE tracks SET audio_hash = 'h1' WHERE device = ''",
        );
        (library.db())
            .execute(
                "INSERT INTO downloads (path, source, hash) VALUES (?1, 'remote:f:1', 'h1')",
                [copy.to_str()],
            )
            .unwrap();
        take_out(&library, &copy);
        assert_eq!(held(&library), []);
        assert_eq!(removed(&library), [copy]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_member_whose_engine_is_gone_shows_as_its_copy_and_can_be_taken_out() {
        let (library, dir) = library("gone-members");
        minute(&library, 1, "One", "Alpha");
        let copy = old_copy(&library, 1, "One", "Alpha", "Motif");
        assert_eq!(library.adopt_copies().unwrap(), 1);
        // One that never got here.
        let two = Downloadable::Track {
            path: minute(&library, 2, "Two", "Alpha"),
        };
        library.set_downloaded(&two, true, None).unwrap();
        run(&library, "DELETE FROM tracks WHERE device = 'e'");
        let one = Downloadable::Track {
            path: copy.to_str().unwrap().into(),
        };
        assert_eq!(held(&library), [one.clone(), two.clone()]);
        library.set_downloaded(&two, false, None).unwrap();
        library.set_downloaded(&one, false, None).unwrap();
        assert_eq!(held(&library), []);
        assert_eq!(removed(&library), [copy]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_playlists_copies_outlive_the_link_unless_taken_out() {
        let (library, dir) = library("playlist-unlinked");
        minute(&library, 1, "One", "Alpha");
        let copy = old_copy(&library, 1, "One", "Alpha", "Motif");
        run(
            &library,
            "INSERT INTO playlists (id, name) VALUES ('p', 'P')",
        );
        // Its source was never hashed.
        run(
            &library,
            "INSERT INTO playlist_items (playlist, item, pos, file) VALUES ('p', 'i', 1, 'remote:e:1')",
        );
        let playlist = Downloadable::Playlist { id: "p".into() };
        library.set_downloaded(&playlist, true, None).unwrap();
        (library.db())
            .execute(
                "INSERT INTO downloads (path, source) VALUES (?1, 'remote:e:1')",
                [copy.to_str()],
            )
            .unwrap();
        run(&library, "DELETE FROM tracks WHERE device = 'e'");
        assert_eq!(removed(&library), Vec::<PathBuf>::new());
        take_out(&library, &copy);
        assert_eq!(removed(&library), [copy]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn auto_filled_copies_outlive_the_link_while_the_auto_fill_is_on() {
        let (library, dir) = library("auto-unlinked");
        minute(&library, 1, "One", "Alpha");
        let copy = old_copy(&library, 1, "One", "Alpha", "Motif");
        run(
            &library,
            "UPDATE tracks SET audio_hash = 'h1' WHERE device = ''",
        );
        run(
            &library,
            "INSERT INTO plays (track_path, played_at, hash) VALUES ('remote:e:1', 1, 'h1')",
        );
        (library.db())
            .execute(
                "INSERT INTO downloads (path, source, hash) VALUES (?1, 'remote:e:1', 'h1')",
                [copy.to_str()],
            )
            .unwrap();
        library.set_download_auto(Some(100)).unwrap();
        run(&library, "DELETE FROM tracks WHERE device = 'e'");
        assert_eq!(
            library.download_plan(Quality::Opus128).unwrap(),
            Plan::default()
        );
        library.set_download_auto(None).unwrap();
        assert_eq!(removed(&library), [copy]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_newest_mark_wins_when_a_copy_is_taken_back() {
        let (library, dir) = library("adopt-newest");
        // Before any mark, as the app does: it stamps those it finds anew.
        library.set_device("me").unwrap();
        let rate = |path: &str, rating| library.set_rating(&[path.into()], rating).unwrap();
        let heart = |path: &str, on| library.set_favourite(&[path.into()], on).unwrap();
        let mut copies = Vec::new();
        for id in 1..=3 {
            minute(&library, id, &format!("S{id}"), "Alpha");
            copies.push(old_copy(&library, id, &format!("S{id}"), "Alpha", "Motif"));
        }
        let copy = |id: usize| copies[id - 1].to_str().unwrap();
        // Rated again on the copy.
        rate("remote:e:1", Some(4));
        rate(copy(1), Some(9));
        // Marked on the copy, then rid of at the source.
        for path in [copy(2), "remote:e:2"] {
            rate(path, Some(5));
            heart(path, true);
        }
        rate("remote:e:2", None);
        heart("remote:e:2", false);
        // Only the copy: linked engines are told.
        heart(copy(3), true);
        let ops = || library.ops_since(&Default::default(), 1000).unwrap().len();
        let before = ops();
        assert_eq!(library.adopt_copies().unwrap(), 3);
        let marks = |hash: &str| {
            let marks = crate::ratings::marks(&library.db(), hash).unwrap();
            (marks.favourite, marks.rating)
        };
        assert_eq!(marks("h1"), (false, Some(9)));
        assert_eq!(marks("h2"), (false, None));
        assert_eq!(marks("h3"), (true, None));
        assert_eq!(ops(), before + 2, "the new rating and the heart");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nothing_is_taken_back_during_a_scan() {
        let (library, dir) = library("adopt-scanning");
        minute(&library, 1, "One", "Alpha");
        old_copy(&library, 1, "One", "Alpha", "Motif");
        library.shared.update(|s| s.scanning = true);
        assert_eq!(library.adopt_copies().unwrap(), 0);
        library.shared.update(|s| s.scanning = false);
        assert_eq!(library.adopt_copies().unwrap(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_taken_back_brings_its_marks_and_leaves_newer_ones() {
        let (library, dir) = library("adopt-marks");
        let mark = |path: &str, favourite, rating| {
            let path = [path.to_string()];
            library.set_favourite(&path, favourite).unwrap();
            library.set_rating(&path, rating).unwrap();
        };
        let marks = |hash: &str| {
            let marks = crate::ratings::marks(&library.db(), hash).unwrap();
            (marks.favourite, marks.rating)
        };
        minute(&library, 1, "One", "Alpha");
        let one = old_copy(&library, 1, "One", "Alpha", "Motif");
        mark(one.to_str().unwrap(), true, Some(8));
        // Rated 4 at its source, where the heart was never touched.
        minute(&library, 2, "Two", "Alpha");
        let two = old_copy(&library, 2, "Two", "Alpha", "Motif");
        mark(two.to_str().unwrap(), true, Some(8));
        library.set_rating(&["remote:e:2".into()], Some(4)).unwrap();
        assert_eq!(library.adopt_copies().unwrap(), 2);
        assert_eq!(marks("h1"), (true, Some(8)));
        assert_eq!(marks("h2"), (true, Some(4)));
        assert_eq!(marks("own1"), (false, None));
        // Its stamp came too: an older change from elsewhere doesn't win.
        let stamps: u32 = (library.db())
            .query_row(
                "SELECT count(*) FROM stamps WHERE key IN ('favourite/h1', 'rating/h1')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stamps, 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hashing_a_file_again_to_the_same_audio_keeps_its_marks() {
        let (library, dir) = library("rehash-marks");
        let path = ["/m/a.flac".to_string()];
        run(
            &library,
            "INSERT INTO tracks (path, size, mtime, title, audio_hash) VALUES ('/m/a.flac', 1, 1, 'A', 'h1')",
        );
        library.set_favourite(&path, true).unwrap();
        run(
            &library,
            "INSERT INTO hash_moves (path, old) VALUES ('/m/a.flac', 'h1')",
        );
        db::move_hash(&library.db(), &path[0], "h1").unwrap();
        assert!(
            crate::ratings::marks(&library.db(), "h1")
                .unwrap()
                .favourite
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Scans as the library's scanner does, the rows in `library` only.
    fn scan_now(library: &Library) {
        let mut conn = library.db();
        crate::scan::scan(&library.shared, &mut conn).unwrap();
    }

    fn copies(library: &Library) -> u32 {
        library
            .db()
            .query_row("SELECT count(*) FROM tracks WHERE device = ''", [], |r| {
                r.get(0)
            })
            .unwrap()
    }

    #[test]
    fn copies_are_forgotten_when_the_download_folder_is_emptied_but_not_when_it_is_gone() {
        let (library, dir) = library("emptied");
        emptied(library, dir);
    }

    /// The same where the folder's path goes through a link, as macOS's temp
    /// folder (`/var` is `/private/var`) and Android's `/sdcard` do.
    #[cfg(unix)]
    #[test]
    fn an_emptied_download_folder_reached_through_a_link_forgets_its_copies() {
        let (library, dir) = library("linked");
        std::fs::create_dir_all(dir.join("real")).unwrap();
        std::os::unix::fs::symlink(dir.join("real"), dir.join("link")).unwrap();
        let folder = dir.join("link/Motif");
        library
            .set_download_folder(folder.to_str().unwrap())
            .unwrap();
        // Shown as chosen, not resolved.
        library.set_download_status(0, None);
        assert_eq!(library.status().downloads.folder, folder.to_str().unwrap());
        emptied(library, dir);
    }

    fn emptied(library: Library, dir: PathBuf) {
        remote(&library, 1, "One", "Alpha", "h1");
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        let saved = download_unseen(&library);
        scanned_copy(&library, &saved[0], "h1");
        let folder = library.download_folder();

        // The folder itself is gone: a removed SD card, say, so nothing is judged.
        let _ = std::fs::remove_dir_all(&folder);
        scan_now(&library);
        assert_eq!(copies(&library), 1);

        // Its directory is there, with nothing in it: the user deleted the downloads.
        std::fs::create_dir_all(&folder).unwrap();
        scan_now(&library);
        assert_eq!(copies(&library), 0);
        assert_eq!(fetched(&library).len(), 1, "still wanted, so fetched again");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_row_in_the_download_folder_with_no_download_behind_it_is_dropped() {
        let (library, dir) = library("orphan");
        let folder = library.download_folder();
        let orphan = folder.join("Band/Alpha/01 One.opus");
        scanned_copy(&library, &orphan, "own");
        library
            .db()
            .execute(
                "UPDATE tracks SET missing = 1 WHERE path = ?1",
                [orphan.to_str().unwrap()],
            )
            .unwrap();
        // A file elsewhere that went missing stays: it may come back with its drive.
        library
            .db()
            .execute(
                "INSERT INTO tracks (path, size, mtime, title, missing) VALUES ('/mine/a.flac', 0, 0, 'A', 1)",
                [],
            )
            .unwrap();
        assert_eq!(forget_vanished(&library.db()).unwrap(), 1);
        assert_eq!(copies(&library), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_playlist_follows_its_edits() {
        let (library, dir) = library("playlist");
        let a1 = remote(&library, 1, "One", "Alpha", "h1");
        let a2 = remote(&library, 2, "Two", "Alpha", "h2");
        let device = "me";
        crate::playlists::create(&library.db(), device, "p", "Mix", std::slice::from_ref(&a1))
            .unwrap();
        let member = Downloadable::Playlist { id: "p".into() };
        library.set_downloaded(&member, true, None).unwrap();
        assert_eq!(fetched(&library), std::slice::from_ref(&a1));
        download(&library);
        crate::playlists::add(&library.db(), device, "p", "op", std::slice::from_ref(&a2)).unwrap();
        assert_eq!(fetched(&library), [a2]);
        download(&library);
        let first = crate::playlists::entries(&library.db(), "p").unwrap()[0]
            .item
            .clone();
        crate::playlists::remove(&library.db(), device, "p", &[first]).unwrap();
        let gone = removed(&library);
        assert_eq!(gone.len(), 1);
        assert!(gone[0].ends_with("Band/Alpha/01 One.flac"), "{gone:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_song_taken_out_of_a_downloaded_album_stays_out_until_downloaded_again() {
        let (library, dir) = library("exclude");
        let a1 = remote(&library, 1, "One", "Alpha", "h1");
        remote(&library, 2, "Two", "Alpha", "h2");
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        let saved = download(&library);
        // Taken out from its copy's row (twice: safe to repeat).
        let copy = Downloadable::Track {
            path: saved[0].to_str().unwrap().into(),
        };
        library.set_downloaded(&copy, false, None).unwrap();
        library.set_downloaded(&copy, false, None).unwrap();
        assert_eq!(removed(&library), [saved[0].clone()]);
        assert!(fetched(&library).is_empty(), "came back with its album");
        assert!(saved[1].exists());
        let QueryResult::Downloaded { members, excluded } = library.downloaded().unwrap() else {
            panic!("not the members");
        };
        assert_eq!(
            members,
            [DownloadMember {
                member: album("Alpha"),
                quality: None
            }]
        );
        assert_eq!(excluded, std::slice::from_ref(&a1));

        // Downloaded again.
        let song = Downloadable::Track { path: a1.clone() };
        library.set_downloaded(&song, true, None).unwrap();
        assert_eq!(fetched(&library), std::slice::from_ref(&a1));
        library.set_downloaded(&song, false, None).unwrap();
        assert!(fetched(&library).is_empty());
        // Taking the album out clears what was taken out of it.
        library
            .set_downloaded(&album("Alpha"), false, None)
            .unwrap();
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        assert_eq!(fetched(&library), [a1]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_track_another_member_needs_survives_removing_one() {
        let (library, dir) = library("shared");
        let a1 = remote(&library, 1, "One", "Alpha", "h1");
        remote(&library, 2, "Two", "Alpha", "h2");
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        let song = Downloadable::Track { path: a1 };
        library.set_downloaded(&song, true, None).unwrap();
        let saved = download(&library);
        assert_eq!(saved.len(), 2, "the shared track downloaded twice");
        library
            .set_downloaded(&album("Alpha"), false, None)
            .unwrap();
        let gone = removed(&library);
        assert_eq!(gone.len(), 1);
        assert!(gone[0].ends_with("02 Two.flac"), "{gone:?}");
        assert!(saved[0].exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_downloaded_before_its_source_was_hashed_takes_its_hash_once_it_comes() {
        use crate::catalog::{CatalogTrack, Change, Page};
        let (library, dir) = library("late-hash");
        let page = |from, audio_hash: Option<&str>| Page {
            epoch: "x".into(),
            from,
            changes: vec![Change {
                version: from + 1,
                id: 1,
                track: Some(CatalogTrack {
                    title: Some("One".into()),
                    artist: Some("Band".into()),
                    album: Some("Alpha".into()),
                    track_no: Some(1),
                    codec: Some("FLAC".into()),
                    audio_hash: audio_hash.map(Into::into),
                    ..Default::default()
                }),
            }],
        };
        library.merge_catalog("e", page(0, None)).unwrap();
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        let wanted = library
            .download_plan(Quality::Original)
            .unwrap()
            .fetch
            .remove(0);
        assert_eq!(wanted.hash, None);
        let copy = library.download_folder().join("01 One.opus");
        library.add_download(&copy, &wanted).unwrap();
        let copy = copy.to_str().unwrap();
        // Hashed by the scanner as its own audio, its source's being unknown.
        library
            .db()
            .execute(
                "INSERT INTO tracks (path, size, mtime, title, artist, album, track_no, audio_hash)
                 VALUES (?1, 0, 0, 'One', 'Band', 'Alpha', 1, 'pkt-b3:own')",
                [copy],
            )
            .unwrap();

        // The owner hashes it.
        library.merge_catalog("e", page(1, Some("h1"))).unwrap();
        let conn = library.db();
        let copy_hash: String = conn
            .query_row(
                "SELECT audio_hash FROM tracks WHERE path = ?1",
                [copy],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(copy_hash, "h1");
        let shadowed: bool = conn
            .query_row(
                "SELECT shadowed FROM tracks WHERE path = ?1",
                [&wanted.source],
                |r| r.get(0),
            )
            .unwrap();
        assert!(shadowed, "the linked engine's row still shows");
        drop(conn);
        assert!(fetched(&library).is_empty());
        assert!(removed(&library).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_artist_takes_in_later_albums_and_nothing_already_here() {
        let (library, dir) = library("artist");
        let a1 = remote(&library, 1, "One", "Alpha", "h1");
        // The user's own copy of track 2.
        remote(&library, 2, "Two", "Alpha", "h2");
        library
            .db()
            .execute(
                "INSERT INTO tracks (path, size, mtime, title, artist, album, audio_hash)
                 VALUES ('/mine/two.flac', 0, 0, 'Two', 'Band', 'Alpha', 'h2')",
                [],
            )
            .unwrap();
        let artist = Downloadable::Artist {
            name: "Band".into(),
        };
        library.set_downloaded(&artist, true, None).unwrap();
        assert_eq!(fetched(&library), std::slice::from_ref(&a1));
        let later = remote(&library, 3, "Three", "Gamma", "h3");
        assert_eq!(fetched(&library), [a1, later]);
        // Never the user's own file.
        library.set_downloaded(&artist, false, None).unwrap();
        assert!(
            library
                .download_plan(Quality::Original)
                .unwrap()
                .remove
                .is_empty()
        );
        let QueryResult::Downloaded { members, .. } = library.downloaded().unwrap() else {
            panic!()
        };
        assert!(members.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn play(library: &Library, path: &str, hash: &str, times: i64) {
        for at in 0..times {
            library
                .db()
                .execute(
                    "INSERT OR IGNORE INTO plays (track_path, played_at, hash) VALUES (?1, ?2, ?3)",
                    params![path, at, hash],
                )
                .unwrap();
        }
    }

    #[test]
    fn auto_fill_takes_the_most_played_up_to_the_cap_and_leaves_members_alone() {
        let (library, dir) = library("auto");
        let mb = |path: &str, n: i64| {
            library
                .db()
                .execute(
                    "UPDATE tracks SET size = ?1 WHERE path = ?2",
                    params![n * 1_000_000, path],
                )
                .unwrap();
        };
        let a1 = remote(&library, 1, "One", "Alpha", "h1");
        let b2 = remote(&library, 2, "Two", "Beta", "h2");
        let b3 = remote(&library, 3, "Three", "Beta", "h3");
        let b4 = remote(&library, 4, "Four", "Beta", "h4");
        for (path, size) in [(&a1, 50), (&b2, 4), (&b3, 4), (&b4, 4)] {
            mb(path, size);
        }
        // The manual member is played most, and alone is over the cap.
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        play(&library, &a1, "h1", 9);
        play(&library, "/elsewhere/two.flac", "h2", 3);
        play(&library, &b3, "h3", 2);
        play(&library, &b4, "h4", 1);
        // Off by default.
        assert_eq!(fetched(&library), std::slice::from_ref(&a1));

        library.set_download_auto(Some(9)).unwrap();
        library.set_download_auto(Some(9)).unwrap();
        assert_eq!(library.subscribe().borrow().downloads.auto_mb, Some(9));
        assert_eq!(fetched(&library), [a1.clone(), b2.clone(), b3.clone()]);
        download(&library);
        assert!(fetched(&library).is_empty());

        // Four overtakes Three, which goes; the album stays.
        play(&library, &b4, "h4", 5);
        assert_eq!(fetched(&library), std::slice::from_ref(&b4));
        let gone = removed(&library);
        assert_eq!(gone.len(), 1);
        assert!(gone[0].ends_with("03 Three.flac"), "{gone:?}");
        download(&library);

        // Taken out by hand, an auto copy stays out; Three fills its room.
        let two = Downloadable::Track { path: b2.clone() };
        library.set_downloaded(&two, false, None).unwrap();
        assert_eq!(removed(&library).len(), 1);
        assert_eq!(fetched(&library), std::slice::from_ref(&b3));
        download(&library);

        // Off again: only the auto copies go.
        library.set_download_auto(None).unwrap();
        assert_eq!(removed(&library).len(), 2);
        assert!(
            library
                .download_folder()
                .join("Band/Alpha/01 One.flac")
                .exists()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn names_are_safe_anywhere() {
        assert_eq!(safe("AC/DC"), "AC_DC");
        assert_eq!(safe(".."), "_");
        assert_eq!(safe(" What? "), "What_");
        assert_eq!(safe("Etc..."), "Etc");
    }
    #[test]
    fn transfer_rates_are_the_bytes_moved_per_second_and_drop_to_nothing_when_idle() {
        let (library, dir) = library("rates");
        let transfers = Transfers::default();
        let rates = |l: &Library| {
            let d = l.status().downloads;
            (d.received, d.sent)
        };
        // 3 MB in over two seconds, 0.5 MB out.
        for _ in 0..3 {
            transfers.received(1_000_000);
        }
        transfers.sent(500_000);
        library.publish_rates(&transfers, std::time::Duration::from_secs(2));
        assert_eq!(rates(&library), (1_500_000, 250_000));
        // Nothing moved since: nothing shown, and no change sent again.
        library.publish_rates(&transfers, std::time::Duration::from_secs(1));
        assert_eq!(rates(&library), (0, 0));
        let mut seen = library.subscribe();
        seen.mark_unchanged();
        library.publish_rates(&transfers, std::time::Duration::from_secs(1));
        assert!(!seen.has_changed().unwrap());
        // A status change keeps the rates.
        transfers.received(10);
        library.publish_rates(&transfers, std::time::Duration::from_secs(1));
        library.set_download_status(1, None);
        assert_eq!(rates(&library), (10, 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// What the plan fetches and at what quality, the setting being `default`.
    fn qualities(library: &Library, default: Quality) -> Vec<(String, Quality)> {
        let plan = library.download_plan(default).unwrap();
        let mut got: Vec<_> = plan
            .fetch
            .into_iter()
            .map(|w| (w.source, w.quality))
            .collect();
        got.sort_by(|a, b| a.0.cmp(&b.0));
        got
    }

    /// Downloads everything planned at `default`, as the server does.
    fn download_at(library: &Library, default: Quality) -> Vec<PathBuf> {
        let folder = library.download_folder();
        let mut saved = Vec::new();
        for wanted in library.download_plan(default).unwrap().fetch {
            let ext = match wanted.quality {
                Quality::Original => "flac",
                _ => "opus",
            };
            let path = folder.join(&wanted.name).with_extension(ext);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"").unwrap();
            library.add_download(&path, &wanted).unwrap();
            saved.push(path);
        }
        saved
    }

    #[test]
    fn overlapping_members_take_the_highest_quality_and_default_follows_the_setting() {
        let (library, dir) = library("quality-overlap");
        let a1 = remote(&library, 1, "One", "Alpha", "h1");
        let a2 = remote(&library, 2, "Two", "Alpha", "h2");
        let song = Downloadable::Track { path: a1.clone() };
        library
            .set_downloaded(&album("Alpha"), true, Some(Quality::Opus128))
            .unwrap();
        library
            .set_downloaded(&song, true, Some(Quality::Original))
            .unwrap();
        assert_eq!(
            qualities(&library, Quality::Opus96),
            [
                (a1.clone(), Quality::Original),
                (a2.clone(), Quality::Opus128)
            ]
        );
        // Back to the default: it follows the setting, and the song still wins its own.
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        assert_eq!(
            qualities(&library, Quality::Opus192),
            [
                (a1.clone(), Quality::Original),
                (a2.clone(), Quality::Opus192)
            ]
        );
        let members = match library.downloaded().unwrap() {
            QueryResult::Downloaded { members, .. } => members,
            other => panic!("{other:?}"),
        };
        let quality = |m: &Downloadable| members.iter().find(|d| d.member == *m).unwrap().quality;
        assert_eq!(quality(&album("Alpha")), None);
        assert_eq!(quality(&song), Some(Quality::Original));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_lossy_song_is_never_planned_above_what_it_is() {
        let (library, dir) = library("quality-lossy");
        let a1 = remote(&library, 1, "One", "Alpha", "h1");
        library
            .db()
            .execute(
                "UPDATE tracks SET codec = 'MP3', bitrate = 128 WHERE path = ?1",
                [&a1],
            )
            .unwrap();
        library
            .set_downloaded(&album("Alpha"), true, Some(Quality::Opus192))
            .unwrap();
        assert_eq!(
            qualities(&library, Quality::Opus96),
            [(a1, Quality::Original)]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn changing_a_members_quality_downloads_it_again_and_keeps_the_old_copy_until_replaced() {
        let (library, dir) = library("quality-change");
        let a1 = remote(&library, 1, "One", "Alpha", "h1");
        let a2 = remote(&library, 2, "Two", "Alpha", "h2");
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        let old = download_at(&library, Quality::Original);
        assert!(qualities(&library, Quality::Original).is_empty());

        // Safe to repeat.
        for _ in 0..2 {
            library
                .set_downloaded(&album("Alpha"), true, Some(Quality::Opus128))
                .unwrap();
        }
        assert_eq!(
            qualities(&library, Quality::Original),
            [(a1, Quality::Opus128), (a2, Quality::Opus128)]
        );
        // The old copies stay, playable, while the new ones come.
        assert!(removed(&library).is_empty());
        assert!(old.iter().all(|p| p.exists()));

        let new = download_at(&library, Quality::Original);
        assert!(
            old.iter().all(|p| !p.exists()),
            "the old copies were replaced"
        );
        assert!(new.iter().all(|p| p.exists()));
        assert!(qualities(&library, Quality::Original).is_empty());
        assert!(removed(&library).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_from_before_qualities_were_kept_counts_as_the_setting() {
        let (library, dir) = library("quality-legacy");
        let a1 = remote(&library, 1, "One", "Alpha", "h1");
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        download_at(&library, Quality::Opus256);
        library
            .db()
            .execute("UPDATE downloads SET quality = NULL", [])
            .unwrap();
        assert!(qualities(&library, Quality::Opus256).is_empty());
        library
            .set_downloaded(&album("Alpha"), true, Some(Quality::Original))
            .unwrap();
        assert_eq!(
            qualities(&library, Quality::Opus256),
            [(a1, Quality::Original)]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // Online songs (#376) in the group.

    const SONG: &str = "stream:archive:bh/01";

    fn streamed(id: &str, title: &str) -> protocol::StreamedSong {
        protocol::StreamedSong {
            track: protocol::TrackRef {
                source: "archive".into(),
                id: id.into(),
                title: Some(title.into()),
                artist: Some("Taper Band".into()),
                album: Some("Barton Hall".into()),
                // Not the fixture's (1 s): what a source says can be off.
                duration_ms: Some(60_000),
                ..Default::default()
            },
            album_artist: None,
            track_no: Some(3),
        }
    }

    /// A library with streamed songs "One" ([`SONG`]) and "Two", whose source can send them.
    fn online(name: &str) -> (Library, PathBuf) {
        let (library, dir) = library(name);
        library.set_downloadable(["archive".to_string()]);
        let songs = [streamed("bh/01", "One"), streamed("bh/02", "Two")];
        library.add_streamed(&songs).unwrap();
        (library, dir)
    }

    fn song(path: &str) -> Downloadable {
        Downloadable::Track { path: path.into() }
    }

    fn fixture(name: &str) -> PathBuf {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        fixtures.join(name)
    }

    /// Downloads what is planned at `default` as the server does, each from `from`: the copies.
    fn land(library: &Library, from: &str, default: Quality) -> Vec<PathBuf> {
        let folder = library.download_folder();
        let mut saved = Vec::new();
        for mut wanted in library.download_plan(default).unwrap().fetch {
            let to = folder.join(&wanted.name).with_extension("flac");
            let _landing = library.landing(&to);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(fixture(from), &to).unwrap();
            write_tags(&to, &library.download_tags(&wanted.source)).unwrap();
            (wanted.codec, wanted.bitrate) = format_of(&to);
            let plan = crate::transcode::plan(wanted.codec.as_deref(), wanted.bitrate, default);
            if plan.is_none() {
                wanted.quality = Quality::Original;
            }
            library.add_download(&to, &wanted).unwrap();
            saved.push(to);
        }
        rescanned(library);
        saved
    }

    const FLAC: &str = "Artist A/First Album/01 Opening.flac";

    /// Scans, hashes and retires, as the scanner does.
    fn rescanned(library: &Library) {
        scan_now(library);
        while crate::scan::hash_next(&library.shared, &library.db()) {}
        library.retire_streamed().unwrap();
    }

    fn shown(library: &Library) -> Vec<protocol::LibraryTrack> {
        let query = protocol::LibraryQuery::Tracks {
            search: None,
            sort: vec![],
            filter: Default::default(),
            offset: 0,
            limit: 100,
        };
        match library.query(query).unwrap() {
            QueryResult::Tracks { tracks, .. } => tracks,
            other => panic!("{other:?}"),
        }
    }

    fn ids(library: &Library) -> Vec<String> {
        shown(library).into_iter().map(|t| t.track.id).collect()
    }

    fn entries(library: &Library) -> Vec<protocol::LibraryTrack> {
        let query = protocol::LibraryQuery::PlaylistTracks { id: "p".into() };
        match library.query(query).unwrap() {
            QueryResult::PlaylistTracks { entries } => {
                entries.into_iter().map(|e| e.track).collect()
            }
            other => panic!("{other:?}"),
        }
    }

    fn playlist(library: &Library, paths: &[&str]) {
        let paths = paths.iter().map(|p| p.to_string()).collect();
        let (id, name) = ("p".into(), "p".into());
        let made = protocol::LibraryQuery::CreatePlaylist { id, name, paths };
        library.query(made).unwrap();
    }

    #[test]
    fn a_downloaded_online_song_plays_from_its_file_and_streams_again_once_removed() {
        let (library, dir) = online("online");
        let one = vec![SONG.to_string()];
        library.set_rating(&one, Some(8)).unwrap();
        playlist(&library, &[SONG]);
        library.set_downloaded(&song(SONG), true, None).unwrap();
        // Safe to repeat.
        library.set_downloaded(&song(SONG), true, None).unwrap();
        let plan = library.download_plan(Quality::Original).unwrap();
        assert_eq!(
            plan.fetch[0].name,
            Path::new("Taper Band/Barton Hall/03 One")
        );
        let copy = land(&library, FLAC, Quality::Original).remove(0);
        let file = copy.to_str().unwrap();

        let now = shown(&library);
        assert_eq!(now.len(), 2, "listed once, in the streamed one's place");
        let here = now.iter().find(|t| t.track.id == file).unwrap();
        assert_eq!(here.track.title.as_deref(), Some("One"));
        assert_eq!(here.rating, Some(8));
        // However it is asked for: as the playlist has it, or a page online.
        let as_listed = entries(&library).remove(0).track;
        for track in [&as_listed, &streamed("bh/01", "One").track] {
            assert_eq!(library.find(track).as_deref(), Some(copy.as_path()));
        }
        assert!(fetched(&library).is_empty(), "downloaded twice");
        assert!(removed(&library).is_empty());

        // What is done to it while it is here stays with the song.
        library.set_rating(&[file.to_string()], Some(4)).unwrap();
        library
            .query(protocol::LibraryQuery::AddToPlaylist {
                id: "p".into(),
                op: "again".into(),
                paths: vec![file.into()],
            })
            .unwrap();
        library.record_play(&here.track, 5_000).unwrap();

        library.set_downloaded(&song(file), false, None).unwrap();
        assert_eq!(removed(&library), std::slice::from_ref(&copy));
        assert!(!copy.exists());
        rescanned(&library);
        let now = shown(&library);
        assert_eq!(now.len(), 2);
        let back = now.iter().find(|t| t.track.id == SONG).unwrap();
        assert_eq!(back.rating, Some(4));
        let listed: Vec<_> = entries(&library).into_iter().map(|t| t.track.id).collect();
        assert_eq!(listed, [SONG, SONG]);
        let played = library.recently_played(0, 10).unwrap();
        let QueryResult::Played { plays, .. } = played else {
            panic!()
        };
        assert_eq!(plays[0].track.track.id, SONG);
        assert!(fetched(&library).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn members_take_in_the_online_songs_whose_source_can_send_them() {
        let (library, dir) = online("online-members");
        let mut other = streamed("v1", "Three");
        other.track.source = "elsewhere".into();
        library.add_streamed(&[other]).unwrap();
        playlist(&library, &["stream:archive:bh/02", "stream:elsewhere:v1"]);
        let list = Downloadable::Playlist { id: "p".into() };
        library.set_downloaded(&list, true, None).unwrap();
        assert_eq!(fetched(&library), ["stream:archive:bh/02"]);
        library.set_downloaded(&list, false, None).unwrap();
        let artist = Downloadable::Artist {
            name: "Taper Band".into(),
        };
        let album = Downloadable::Album {
            album: "Taper Band\u{1f}Barton Hall".into(),
        };
        for member in [artist, album] {
            library.set_downloaded(&member, true, None).unwrap();
            assert_eq!(fetched(&library), [SONG, "stream:archive:bh/02"]);
            library.set_downloaded(&member, false, None).unwrap();
        }
        // Turned off in Settings.
        library.set_downloaded(&song(SONG), true, None).unwrap();
        library.set_downloadable([]);
        assert!(fetched(&library).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_online_songs_quality_goes_by_the_file_its_source_sent() {
        let (library, dir) = online("online-quality");
        library.set_downloaded(&song(SONG), true, None).unwrap();
        // Not known before: what it is asked for at.
        assert_eq!(
            qualities(&library, Quality::Opus192),
            [(SONG.to_string(), Quality::Opus192)]
        );
        // Lossless, so it was encoded, and is again at another quality.
        land(&library, FLAC, Quality::Opus192);
        assert!(qualities(&library, Quality::Opus192).is_empty());
        let other = qualities(&library, Quality::Opus96);
        assert_eq!(other, [(SONG.to_string(), Quality::Opus96)]);
        // A low MP3 came as it is, and no quality changes that.
        let two = "stream:archive:bh/02";
        library.set_downloaded(&song(SONG), false, None).unwrap();
        removed(&library);
        library.set_downloaded(&song(two), true, None).unwrap();
        land(
            &library,
            "Artist B/Second Album/01 Beginning.mp3",
            Quality::Opus256,
        );
        for quality in [Quality::Opus256, Quality::Original] {
            assert!(qualities(&library, quality).is_empty(), "{quality:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_users_own_file_of_a_downloaded_online_song_stays_and_the_copy_goes() {
        let (library, dir) = online("online-own");
        playlist(&library, &[SONG]);
        let album = Downloadable::Album {
            album: "Taper Band\u{1f}Barton Hall".into(),
        };
        library.set_downloaded(&album, true, None).unwrap();
        library.set_downloaded(&song(SONG), true, None).unwrap();
        let copies = land(&library, FLAC, Quality::Original);
        assert_eq!(copies.len(), 2);
        // Bought since: the same song in a folder of the user's.
        let music = dir.join("music");
        std::fs::create_dir_all(&music).unwrap();
        let music = std::fs::canonicalize(music).unwrap();
        let own = music.join("one.flac");
        std::fs::copy(fixture("Artist A/First Album/02 Closing.flac"), &own).unwrap();
        write_tags(&own, &library.download_tags(SONG)).unwrap();
        // As long as the streamed song was said to be.
        library
            .db()
            .execute(
                "UPDATE tracks SET duration_ms = 1000 WHERE path = ?1",
                [SONG],
            )
            .unwrap();
        let root = music.to_string_lossy().into_owned();
        run(
            &library,
            &format!("INSERT INTO roots (path) VALUES ('{root}')"),
        );
        rescanned(&library);
        let one = copies.iter().find(|c| c.ends_with("03 One.flac")).unwrap();
        assert_eq!(removed(&library), std::slice::from_ref(one));
        assert!(own.exists());
        let own = own.to_str().unwrap();
        assert!(ids(&library).contains(&own.to_string()));
        assert_eq!(entries(&library)[0].track.id, own);
        // Nor does taking the group apart touch it.
        library.set_downloaded(&album, false, None).unwrap();
        removed(&library);
        assert!(Path::new(own).exists());
        assert!(!copies.iter().any(|c| c.exists()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_linked_engines_copy_takes_over_from_the_source_without_another_download() {
        let (library, dir) = online("online-linked");
        library.set_downloaded(&song(SONG), true, None).unwrap();
        let copy = land(&library, FLAC, Quality::Original).remove(0);
        run(
            &library,
            "INSERT INTO tracks (path, size, mtime, title, artist, album, track_no, duration_ms, codec, audio_hash, device)
             VALUES ('remote:e:1', 0, 0, 'One', 'Taper Band', 'Barton Hall', 3, 60000, 'FLAC', 'h1', 'e')",
        );
        library.retire_streamed().unwrap();
        assert!(fetched(&library).is_empty());
        assert!(removed(&library).is_empty());
        assert_eq!(hash_at(&library, &copy), "h1");
        assert_eq!(held(&library).len(), 1);
        library
            .set_downloaded(&song("remote:e:1"), false, None)
            .unwrap();
        assert_eq!(removed(&library), [copy]);
        assert!(ids(&library).contains(&"remote:e:1".to_string()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_on_its_way_into_the_folder_is_left_by_the_scanner_till_it_is_noted() {
        let (library, dir) = online("online-landing");
        library.set_downloaded(&song(SONG), true, None).unwrap();
        // The folder is scanned already.
        land(&library, FLAC, Quality::Original);
        let two = "stream:archive:bh/02";
        library.set_downloaded(&song(two), true, None).unwrap();
        let wanted = library.download_plan(Quality::Original).unwrap().fetch;
        let folder = library.download_folder();
        let to = folder.join(&wanted[0].name).with_extension("flac");
        let landing = library.landing(&to);
        std::fs::copy(fixture(FLAC), &to).unwrap();
        write_tags(&to, &library.download_tags(two)).unwrap();
        let text = to.to_string_lossy().into_owned();
        rescanned(&library);
        assert!(!ids(&library).contains(&text));
        library.add_download(&to, &wanted[0]).unwrap();
        drop(landing);
        // Listed once from the scan on, before its audio is looked at.
        scan_now(&library);
        assert_eq!(ids(&library).len(), 2);
        assert!(ids(&library).contains(&text));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn linked_engines_arent_told_of_an_online_songs_copy_and_keep_streaming_it() {
        let (library, dir) = online("online-catalog");
        let offered = || {
            let page = library.catalog_page(&Default::default(), 100).unwrap();
            page.changes.iter().filter(|c| c.track.is_some()).count()
        };
        remote(&library, 1, "Theirs", "Alpha", "h1");
        library.set_downloaded(&song(SONG), true, None).unwrap();
        library.set_downloaded(&album("Alpha"), true, None).unwrap();
        land(&library, FLAC, Quality::Original);
        assert_eq!(offered(), 1, "the linked engine's song, as before");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_song_removed_from_the_library_stays_while_its_download_does() {
        let (library, dir) = online("online-removed");
        library.set_downloaded(&song(SONG), true, None).unwrap();
        let copy = land(&library, FLAC, Quality::Original).remove(0);
        let both = [SONG.to_string(), "stream:archive:bh/02".to_string()];
        library.remove_streamed(&both).unwrap();
        assert_eq!(ids(&library), [copy.to_string_lossy()]);
        library.set_downloaded(&song(SONG), false, None).unwrap();
        removed(&library);
        assert_eq!(ids(&library), [SONG]);
        // Removed while it was on its way: no copy is left with no song to go back to.
        library.set_downloaded(&song(SONG), true, None).unwrap();
        let wanted = library.download_plan(Quality::Original).unwrap().fetch;
        library.remove_streamed(&both).unwrap();
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::copy(fixture(FLAC), &copy).unwrap();
        assert!(library.add_download(&copy, &wanted[0]).is_err());
        assert!(!copy.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn every_format_takes_the_songs_tags_and_keeps_the_picture_it_has() {
        let dir = crate::test_dir("download-tags");
        let tags = [
            ("TITLE", "Mexicali: Blues?"),
            ("ARTIST", "Taper Band"),
            ("ALBUM", "Barton Hall"),
            ("TRACKNUMBER", "3"),
            ("DATE", "1977-05-08"),
            (
                "MUSICBRAINZ_TRACKID",
                "0b0b0b0b-0000-4000-8000-000000000001",
            ),
        ]
        .map(|(name, value)| (name.to_string(), value.to_string()));
        let mut wav = b"RIFF\x24\x08\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
        wav.extend([0x40, 0x1f, 0, 0, 0x80, 0x3e, 0, 0, 2, 0, 16, 0]);
        wav.extend(b"data\0\x08\0\0");
        wav.extend([0; 2048]);
        std::fs::write(dir.join("w.wav"), wav).unwrap();
        for from in [
            fixture(FLAC),
            fixture("Artist B/Second Album/01 Beginning.mp3"),
            fixture("Artist B/Second Album/02 Ending.ogg"),
            dir.join("w.wav"),
        ] {
            // Named as a file on its way.
            let file = dir.join("x.part");
            std::fs::copy(&from, &file).unwrap();
            let had = crate::tags::read(&file).picture;
            write_tags(&file, &tags).unwrap();
            let t = crate::tags::read(&file);
            let from = from.display();
            assert_eq!(t.title.as_deref(), Some("Mexicali: Blues?"), "{from}");
            assert_eq!(t.artist.as_deref(), Some("Taper Band"), "{from}");
            assert_eq!(t.album.as_deref(), Some("Barton Hall"), "{from}");
            assert_eq!(t.album_artist, None, "{from}");
            assert_eq!((t.track_no, t.year), (Some(3), Some(1977)), "{from}");
            assert!(t.musicbrainz_recording.is_some(), "{from}");
            assert!(t.picture == had, "{from}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
