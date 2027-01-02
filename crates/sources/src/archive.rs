//! The Internet Archive (#387): its audio items and the Live Music Archive's
//! concerts (`etree`). An item is an album; a song's id is `<item>/<name of its
//! file without the extension>`, as the archive keeps each in several formats
//! and which one plays is picked when it is opened. No account, no key.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io,
    sync::{Arc, Mutex, MutexGuard, OnceLock, Weak},
    time::{Duration, Instant},
};

use engine::Opened;
use protocol::{SourceKind, SourceStatus};
use serde_json::Value;

use crate::{
    Album, Item, SongFile, Source, Track,
    online::{MAX_REST, client, list, retry_after, text},
    ranged::Ranged,
};

const SITE: &str = "https://archive.org";

/// Items shown for a search.
const FOUND: &str = "20";

/// Left out of a search: what can't be played without borrowing it, and the
/// collections of what isn't music. Audiobooks and shows people upload to the
/// community's collection can't be told from music there, so those remain.
const MUSIC: &str = "mediatype:(audio OR etree) AND NOT access-restricted-item:true \
    AND NOT collection:(podcasts OR podcasts_mirror OR audio_podcast OR audio_bookspoetry \
    OR librivoxaudio OR radioprograms OR oldtimeradio OR audio_religion OR audio_news OR audio_tech)";

/// How long the archive has to answer: a search online waits for it.
const TIMEOUT: Duration = Duration::from_secs(10);

/// How long it is left alone once it fails, if it doesn't say.
const REST: Duration = Duration::from_secs(30);

const CHANGED: &str = "its answers have changed; Motif needs an update";

/// Why the archive gave nothing.
#[derive(Debug, Clone, PartialEq)]
enum No {
    /// The site doesn't work now, for any item.
    Site(String, Duration),
    /// This item can't be had.
    Item(&'static str),
}

pub struct Archive {
    site: String,
    host: OnceLock<Weak<crate::Host>>,
    /// Held while asking: one request at a time.
    turn: Mutex<()>,
    searches: Mutex<HashMap<String, Vec<Item>>>,
    items: Mutex<HashMap<String, Arc<Release>>>,
    /// The files opened last, by URL: the song playing, and the ones around it.
    files: Mutex<VecDeque<(String, Arc<Ranged>)>>,
    /// Why it doesn't work, and until when it isn't asked again.
    broken: Mutex<Option<(String, Instant)>>,
}

/// An item, read: what it is and its songs in order.
#[derive(Debug, PartialEq)]
struct Release {
    title: String,
    artist: String,
    year: Option<u16>,
    /// Its date as written into its songs' files.
    date: Option<String>,
    /// Its picture's file, if one is named as a cover.
    cover: Option<String>,
    songs: Vec<Song>,
}

#[derive(Debug, PartialEq)]
struct Song {
    /// Its files' name without the extension, folders included.
    stem: String,
    title: String,
    artist: String,
    duration_ms: Option<u64>,
    /// What of it can play, best first.
    files: Vec<File>,
}

#[derive(Debug, Clone, PartialEq)]
struct File {
    name: String,
    /// Better sorts higher: lossless and seldom big, other lossless, lossy.
    grade: u8,
    original: bool,
    size: u64,
}

/// Who an item is by that doesn't say.
const UNKNOWN: &str = "Unknown artist";
const RESTRICTED_ITEM: &str = "the Internet Archive only lends this out";
const NOTHING: &str = "nothing in it can play";
const GONE: &str = "it is no longer on the Internet Archive";

impl Archive {
    pub fn online() -> Self {
        Self::at(SITE.into())
    }

    fn at(site: String) -> Self {
        Self {
            site,
            host: OnceLock::new(),
            turn: Mutex::default(),
            searches: Mutex::default(),
            items: Mutex::default(),
            files: Mutex::default(),
            broken: Mutex::default(),
        }
    }

    fn host(&self) -> Option<crate::Sources> {
        Some(crate::Sources(self.host.get()?.upgrade()?))
    }

    /// What `read` makes of the answer at `url`, kept in `cache` as `key`.
    /// Blocks on the network, after whoever is asking now.
    fn ask<T: Clone>(
        &self,
        cache: &Mutex<HashMap<String, T>>,
        key: &str,
        url: &str,
        read: impl Fn(&Value) -> Result<T, No>,
    ) -> Result<T, String> {
        let held = || lock(cache).get(key).cloned();
        if let Some(held) = held() {
            return Ok(held);
        }
        let _turn = lock(&self.turn);
        // Whoever was before may have asked just this.
        if let Some(held) = held() {
            return Ok(held);
        }
        let found = fetch(url).and_then(|answer| read(&answer));
        let broken = match &found {
            Err(No::Site(why, rest)) => {
                tracing::warn!(why, "the Internet Archive doesn't work");
                Some((why.clone(), Instant::now() + *rest))
            }
            _ => None,
        };
        let was = std::mem::replace(&mut *lock(&self.broken), broken.clone());
        // Settings shows it as it is now.
        if was.is_some() != broken.is_some()
            && let Some(host) = self.host()
        {
            host.publish();
        }
        let found = found.map_err(|no| match no {
            No::Site(why, _) => why,
            No::Item(why) => why.to_owned(),
        })?;
        let mut cache = lock(cache);
        // shortcut: forgets everything at 64 answers; an LRU if searches repeat across that.
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.insert(key.to_owned(), found.clone());
        Ok(found)
    }

    fn item(&self, id: &str) -> Result<Arc<Release>, String> {
        // Remote clients send ids: only an item's name goes into the URL.
        let named = |b: u8| b.is_ascii_alphanumeric() || b"._-".contains(&b);
        if id.is_empty() || !id.bytes().all(named) || id.starts_with('.') {
            return Err("that isn't an item of the Internet Archive".into());
        }
        let url = format!("{}/metadata/{id}", self.site);
        self.ask(&self.items, id, &url, |found| {
            read_item(found).map(Arc::new)
        })
    }

    /// The item of song `id`, its name, and the song's place on it.
    fn song<'a>(&self, id: &'a str) -> Result<(&'a str, Arc<Release>, usize), String> {
        let (item, stem) = id.split_once('/').ok_or("not a song")?;
        let release = self.item(item)?;
        let at = release.songs.iter().position(|s| s.stem == stem);
        Ok((
            item,
            release,
            at.ok_or("the song is no longer in its item")?,
        ))
    }
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(|e| e.into_inner())
}

fn fetch(url: &str) -> Result<Value, No> {
    let failed = |why: String| No::Site(why, REST);
    let answer = (client().map_err(failed)?.get(url).timeout(TIMEOUT).send()).map_err(|err| {
        tracing::debug!(%err, "can't ask the Internet Archive");
        failed("can't be reached; check the internet connection, or try again later".into())
    })?;
    let status = answer.status();
    if !status.is_success() {
        let rest = retry_after(&answer).unwrap_or(REST).min(MAX_REST);
        return Err(No::Site(
            format!("it answered {status}; try again later"),
            rest,
        ));
    }
    let body =
        (answer.text()).map_err(|_| failed("it stopped answering; try again later".into()))?;
    serde_json::from_str(&body).map_err(|_| failed(CHANGED.into()))
}

/// The archive's query for music with every word of `search` in its title or
/// its artist's name; `None` where there is no word. A search of everything
/// it knows of an item finds mostly podcasts that mention the words.
fn query(search: &str) -> Option<String> {
    let words = search
        .split_whitespace()
        .map(|w| w.replace(['"', '\\'], ""));
    let asked: String = words
        .filter(|w| w.contains(char::is_alphanumeric))
        .map(|w| format!("(title:\"{w}\" OR creator:\"{w}\") AND "))
        .collect();
    (!asked.is_empty()).then(|| asked + MUSIC)
}

/// `found[key]`, which the archive gives as a text or a list of them.
fn texts(found: &Value, key: &str) -> Option<String> {
    let all = match &found[key] {
        Value::Array(all) => {
            let all: Vec<_> = all.iter().filter_map(Value::as_str).collect();
            all.join(", ")
        }
        one => one.as_str().unwrap_or_default().trim().to_owned(),
    };
    (!all.is_empty()).then_some(all)
}

/// An item's title and artist: "Artist - Title" is split where it names no artist.
fn names(found: &Value) -> (String, String) {
    let title = texts(found, "title").unwrap_or_else(|| text(found, "identifier"));
    match texts(found, "creator") {
        Some(artist) => (title, artist),
        None => match title.split_once(" - ") {
            Some((artist, title)) => (title.trim().to_owned(), artist.trim().to_owned()),
            None => (title, UNKNOWN.to_owned()),
        },
    }
}

/// `text` as far as it is a date: "1977-05-08T00:00:00Z" is "1977-05-08",
/// "1977-05-XX" and "1977-05-00" are "1977".
fn date(text: &str) -> Option<String> {
    let number = |at: std::ops::Range<usize>| text.get(at)?.parse::<u16>().ok().filter(|n| *n > 0);
    let year = number(0..4)?;
    let day = || {
        let (month, day) = (number(5..7)?, number(8..10)?);
        let dashes = [4, 7].iter().all(|at| text.as_bytes()[*at] == b'-');
        (dashes && month <= 12 && day <= 31).then(|| format!("{year:04}-{month:02}-{day:02}"))
    };
    Some(day().unwrap_or_else(|| format!("{year:04}")))
}

fn year(found: &Value) -> Option<u16> {
    text(found, "date").get(..4)?.parse().ok()
}

fn read_search(site: &str, found: &Value) -> Result<Vec<Item>, No> {
    let found = found["response"]["docs"].as_array();
    let found = found.ok_or_else(|| No::Site(CHANGED.into(), REST))?;
    // By the archive's names for formats: "VBR MP3", "24bit Flac", "Ogg Vorbis"…
    let plays = |item: &&Value| {
        list(item, "format").filter_map(Value::as_str).any(|f| {
            ["MP3", "Flac", "Vorbis", "Opus", "WAVE", "AIFF", "Audio"]
                .iter()
                .any(|known| f.contains(known))
        })
    };
    Ok((found.iter().filter(plays))
        .map(|item| {
            let (title, artist) = names(item);
            let id = text(item, "identifier");
            Item::Album(Album {
                art: Some(format!("{site}/services/img/{id}")),
                year: year(item),
                id,
                title,
                artist,
                ..Default::default()
            })
        })
        .collect())
}

fn read_item(found: &Value) -> Result<Release, No> {
    let about = &found["metadata"];
    // An item it doesn't have is `{}`; one taken down is dark.
    if found.as_object().is_some_and(|f| f.is_empty()) || found["is_dark"] == true {
        return Err(No::Item(GONE));
    }
    if !about.is_object() || !found["files"].is_array() {
        return Err(No::Site(CHANGED.into(), REST));
    }
    if text(about, "access-restricted-item") == "true" {
        return Err(No::Item(RESTRICTED_ITEM));
    }
    let (title, artist) = names(about);
    // Its songs' titles are the studio's: the date tells them apart, in the
    // library (which knows songs by artist and title) and when scrobbled.
    let live = (text(about, "mediatype") == "etree")
        .then(|| text(about, "date"))
        .filter(|date| !date.is_empty())
        .map(|date| format!(" (Live {})", date.get(..10).unwrap_or(&date)));
    // Each song's files, by the name of the one the archive made the others from.
    let made_from: HashMap<&str, &str> = list(found, "files")
        .filter(|f| f["source"] == "derivative")
        .filter_map(|f| Some((f["name"].as_str()?, f["original"].as_str()?)))
        .filter(|(_, from)| is_audio(from))
        .collect();
    let uploaded: HashSet<&str> = (list(found, "files").filter_map(|f| f["name"].as_str()))
        .filter(|name| is_audio(name) && !made_from.contains_key(name))
        .map(stem)
        .collect();
    let mut songs: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for file in list(found, "files") {
        let Some(mut name) = file["name"].as_str().filter(|n| is_audio(n)) else {
            continue;
        };
        // A few steps at most, as the names could go round in a circle.
        for _ in 0..4 {
            name = made_from.get(name).unwrap_or(&name);
        }
        // Uploaded beside the others, named as the archive names those it makes.
        let of = (stem(name).rsplit_once('_'))
            .filter(|(of, rate)| uploaded.contains(of) && (*rate == "vbr" || is_bitrate(rate)))
            .map_or(stem(name), |(of, _)| of);
        songs.entry(of).or_default().push(file);
    }
    let mut numbered = Vec::new();
    for (stem, files) in songs {
        let mut playable: Vec<_> = files.iter().filter_map(|f| Some((file(f)?, *f))).collect();
        playable.sort_by_key(|(f, _)| std::cmp::Reverse((f.grade, f.original, f.size)));
        if playable.is_empty() {
            continue;
        }
        let tag = |key: &str| files.iter().find_map(|f| texts(f, key));
        // Not a Shorten file's: the archive has those wrong.
        let duration_ms = playable.iter().find_map(|(_, f)| length(f));
        let title = tag("title").unwrap_or_else(|| title_of(stem));
        let no = tag("track").and_then(|t| t.split('/').next()?.trim().parse::<u32>().ok());
        let song = Song {
            stem: stem.to_owned(),
            title: title + live.as_deref().unwrap_or_default(),
            artist: (tag("artist").or_else(|| tag("creator"))).unwrap_or_else(|| artist.clone()),
            duration_ms,
            files: playable.into_iter().map(|(f, _)| f).collect(),
        };
        numbered.push((no, song));
    }
    if numbered.is_empty() {
        return Err(No::Item(NOTHING));
    }
    // By number where that says it all; it starts again on each disc, whose files sort by name.
    let mut seen = HashSet::new();
    if (numbered.iter()).all(|(no, _)| no.is_some() && seen.insert(*no)) {
        numbered.sort_by_key(|(no, _)| *no);
    }
    let cover = list(found, "files").filter_map(|f| f["name"].as_str());
    let cover = cover.into_iter().find(|name| {
        let name = name.to_lowercase();
        (name.ends_with(".jpg") || name.ends_with(".png"))
            && ["cover", "front", "folder"]
                .iter()
                .any(|n| stem(&name).ends_with(n))
    });
    Ok(Release {
        title,
        artist,
        year: year(about),
        date: date(&text(about, "date")),
        cover: cover.map(Into::into),
        songs: numbered.into_iter().map(|(_, song)| song).collect(),
    })
}

/// `320kb` and the like.
fn is_bitrate(text: &str) -> bool {
    (text.strip_suffix("kb")).is_some_and(|rate| rate.parse::<u16>().is_ok())
}

/// A file's name without its extension.
fn stem(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, extension)) if !extension.contains('/') => stem,
        _ => name,
    }
}

fn extension(name: &str) -> String {
    name.rsplit('.').next().unwrap_or_default().to_lowercase()
}

/// Whether file `name` is a song's, played here or not (Shorten).
fn is_audio(name: &str) -> bool {
    grade(name, "").is_some() || extension(name) == "shn"
}

/// How good file `name` is, if it plays: FLAC, other lossless files, lossy ones.
fn grade(name: &str, format: &str) -> Option<u8> {
    match extension(name).as_str() {
        "flac" => Some(2),
        "wav" | "aif" | "aiff" => Some(1),
        "m4a" if format.contains("Lossless") => Some(1),
        "mp3" | "ogg" | "opus" | "m4a" => Some(0),
        _ => None,
    }
}

/// `found` as a file to play, unless it is locked or a 30 s sample.
fn file(found: &Value) -> Option<File> {
    let (name, format) = (text(found, "name"), text(found, "format"));
    if text(found, "private") == "true" || format.contains("Sample") {
        return None;
    }
    Some(File {
        grade: grade(&name, &format)?,
        original: found["source"] == "original",
        size: text(found, "size").parse().unwrap_or(0),
        name,
    })
}

/// A file's length: "325.72", "05:25" or "1:05:25".
fn length(found: &Value) -> Option<u64> {
    let seconds = (text(found, "length").split(':')).try_fold(0.0, |sum, part| {
        Some(sum * 60.0 + part.parse::<f64>().ok()?)
    })?;
    (seconds > 0.0).then_some((seconds * 1000.0).round() as u64)
}

/// A title from a file's name: "disc 1/01 - Not_the_End" is "Not the End".
fn title_of(stem: &str) -> String {
    let name = stem.rsplit('/').next().unwrap_or(stem).replace('_', " ");
    let rest = name.trim_start_matches(|c: char| c.is_ascii_digit());
    let title = rest.trim_start_matches([' ', '-', '.', ')']);
    // "1979" and "7th Son" are no track numbers.
    match name.len() - rest.len() <= 2 && title.len() < rest.len() && !title.is_empty() {
        true => title.to_owned(),
        false => name,
    }
}

/// Which of a song's files, best first, plays.
fn pick(files: &[File], smallest: bool) -> Option<&File> {
    match smallest {
        true => files.iter().min_by_key(|f| f.size),
        false => files.first(),
    }
}

impl Source for Archive {
    fn id(&self) -> &'static str {
        "archive"
    }

    fn name(&self) -> &'static str {
        "Internet Archive"
    }

    fn kind(&self) -> SourceKind {
        SourceKind::LosslessWeb
    }

    fn stands_in(&self) -> bool {
        false
    }

    fn status(&self) -> SourceStatus {
        match &*lock(&self.broken) {
            Some((reason, until)) if Instant::now() < *until => SourceStatus::Broken {
                reason: reason.clone(),
            },
            _ => SourceStatus::Working,
        }
    }

    fn attach(&self, host: &crate::Sources) {
        let _ = self.host.set(Arc::downgrade(&host.0));
    }

    fn search(&self, search: &str, _: Option<&str>) -> Result<Vec<Item>, String> {
        let Some(query) = query(search) else {
            return Ok(Vec::new());
        };
        let mut params = vec![
            ("q", query.as_str()),
            ("rows", FOUND),
            ("output", "json"),
            // The recordings people go for: by its own order, those rank among the rest.
            ("sort[]", "downloads desc"),
        ];
        let fields = ["identifier", "title", "creator", "date", "format"];
        params.extend(fields.map(|field| ("fl[]", field)));
        let url = format!("{}/advancedsearch.php", self.site);
        let url = reqwest::Url::parse_with_params(&url, params).map_err(|e| e.to_string())?;
        self.ask(&self.searches, &query, url.as_str(), |found| {
            read_search(&self.site, found)
        })
    }

    fn album(&self, id: &str, _: Option<&str>) -> Result<Album, String> {
        let release = self.item(id)?;
        let art = match &release.cover {
            Some(cover) => self.file_url(id, cover),
            None => format!("{}/services/img/{id}", self.site),
        };
        Ok(Album {
            id: id.to_owned(),
            title: release.title.clone(),
            artist: release.artist.clone(),
            tracks: (release.songs.iter())
                .map(|song| release.track(id, song))
                .collect(),
            year: release.year,
            art: Some(art),
            ..Default::default()
        })
    }

    fn track(&self, id: &str, _: Option<&str>) -> Result<Track, String> {
        let (item, release, at) = self.song(id)?;
        Ok(release.track(item, &release.songs[at]))
    }

    fn open(&self, id: &str, _: Option<&str>) -> io::Result<Opened> {
        let (item, release, at) = self.song(id).map_err(io::Error::other)?;
        let smallest = self.host().is_some_and(|host| host.wants_smallest());
        let file = pick(&release.songs[at].files, smallest).ok_or(io::ErrorKind::NotFound)?;
        let opened = self.file(self.file_url(item, &file.name));
        if opened.is_err() {
            // Its files may have changed since: looked up anew the next time.
            lock(&self.items).remove(item);
        }
        Ok(Opened::Bytes(Box::new(opened?.reader())))
    }

    fn downloads(&self) -> bool {
        true
    }

    fn song_file(&self, id: &str, _: Option<&str>) -> Result<SongFile, String> {
        let (item, release, at) = self.song(id)?;
        let file = release.songs[at].files.first().ok_or(NOTHING)?;
        Ok(SongFile {
            url: self.file_url(item, &file.name),
            extension: extension(&file.name),
            track_no: Some(at as u32 + 1),
            date: release.date.clone(),
        })
    }
}

impl Archive {
    fn file_url(&self, item: &str, name: &str) -> String {
        let mut url = self.site.clone();
        if let Ok(mut parsed) = reqwest::Url::parse(&self.site) {
            if let Ok(mut path) = parsed.path_segments_mut() {
                path.extend(["download", item]).extend(name.split('/'));
            }
            url = parsed.into();
        }
        url
    }

    /// The file at `url`: one of those opened last, else opened now.
    fn file(&self, url: String) -> io::Result<Arc<Ranged>> {
        let held = (lock(&self.files).iter()).find_map(|(of, f)| (*of == url).then(|| f.clone()));
        if let Some(held) = held {
            return Ok(held);
        }
        let file = Arc::new(Ranged::open(&url)?);
        let mut files = lock(&self.files);
        files.push_back((url, file.clone()));
        if files.len() > 3 {
            files.pop_front();
        }
        Ok(file)
    }
}

impl Release {
    fn track(&self, item: &str, song: &Song) -> Track {
        Track {
            id: format!("{item}/{}", song.stem),
            title: song.title.clone(),
            artist: song.artist.clone(),
            album: Some(self.title.clone()),
            duration_ms: song.duration_ms,
            art: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU16, Ordering};

    use engine::audio::decoder;

    use super::*;
    use crate::servers::tests::serve;

    const CONCERT: &str = "gd1977-05-08.shure57.stevenson.29303.flac16";
    const SHORTEN: &str = "gd77-05-08.maizner.hicks.5002.sbeok.shnf";
    const RESTRICTED: &str = "gd69-02-05.sbd.cotsman.8993.sbeok.shnf";

    /// Real answers of the archive (2026-12-31), cut to a few songs and fields.
    fn item(id: &str) -> Value {
        let items: Value =
            serde_json::from_str(include_str!("samples/archive_items.json")).unwrap();
        items[id].clone()
    }

    fn songs(release: &Release) -> Vec<(&str, &str, Option<u64>)> {
        (release.songs.iter())
            .map(|s| (s.title.as_str(), s.artist.as_str(), s.duration_ms))
            .collect()
    }

    fn best(release: &Release) -> Vec<&str> {
        (release.songs.iter())
            .map(|s| pick(&s.files, false).unwrap().name.as_str())
            .collect()
    }

    fn smallest(release: &Release) -> Vec<&str> {
        (release.songs.iter())
            .map(|s| pick(&s.files, true).unwrap().name.as_str())
            .collect()
    }

    #[test]
    fn a_concerts_songs_show_once_each_dated_and_play_the_flac() {
        let found = read_item(&item(CONCERT)).unwrap();
        assert_eq!(
            (found.title.as_str(), found.artist.as_str(), found.year),
            (
                "Grateful Dead Live at Barton Hall - Cornell University on 1977-05-08",
                "Grateful Dead",
                Some(1977)
            )
        );
        assert_eq!(
            songs(&found),
            [
                ("Turning (Live 1977-05-08)", "Grateful Dead", Some(39_800)),
                (
                    "Minglewood Blues (Live 1977-05-08)",
                    "Grateful Dead",
                    Some(323_810)
                ),
            ]
        );
        assert_eq!(
            best(&found),
            ["gd1977-05-08d01t01.flac", "gd1977-05-08d01t02.flac"]
        );
        assert_eq!(
            smallest(&found),
            ["gd1977-05-08d01t01.ogg", "gd1977-05-08d01t02.ogg"]
        );
    }

    #[test]
    fn shorten_isnt_played_nor_its_wrong_length_believed() {
        let found = read_item(&item(SHORTEN)).unwrap();
        assert_eq!(
            best(&found),
            ["gd77-05-08aud-d1t01.mp3", "gd77-05-08aud-d1t02.mp3"]
        );
        // The .shn is listed as 180.4 s, the .ogg as 325.72 s.
        assert_eq!(found.songs[0].duration_ms, Some(325_000));
    }

    #[test]
    fn a_song_without_a_title_goes_by_its_file_and_flac_goes_before_the_bigger_wav() {
        let found = read_item(&item("20210528cactusjack")).unwrap();
        assert_eq!(
            songs(&found),
            [
                ("Not the End", UNKNOWN, Some(562_670)),
                ("She Got Me", UNKNOWN, Some(720_380)),
            ]
        );
        assert_eq!(best(&found), ["01 Not the End.flac", "02 She Got Me.flac"]);
    }

    #[test]
    fn what_a_file_that_isnt_played_says_of_the_song_is_used() {
        // The .flac that plays has no title: the .wav it was made from does.
        let found = read_item(&item("miles-davis-kind-of-blue-1959")).unwrap();
        assert_eq!(
            songs(&found),
            [
                ("So What", "Miles Davis", Some(565_430)),
                ("Freddie Freeloader", "Miles Davis", Some(589_070)),
            ]
        );
    }

    #[test]
    fn the_original_mp3_goes_before_those_made_from_it() {
        let found = read_item(&item("BSCOMP0018")).unwrap();
        assert_eq!(found.songs.len(), 2);
        assert_eq!(
            best(&found)[0],
            "01-BradSucks-YoureNotGoingAnywhere_192kb.mp3"
        );
        assert_eq!(
            smallest(&found)[0],
            "01-BradSucks-YoureNotGoingAnywhere_64kb.mp3"
        );
        assert_eq!(found.songs[1].artist, "Josh Woodward");
    }

    #[test]
    fn an_mp3_uploaded_beside_its_flac_is_the_same_song() {
        let file = |name: &str| serde_json::json!({ "name": name, "source": "original", "size": "9", "length": "60" });
        let found = read_item(&serde_json::json!({
            "metadata": { "title": "Ghosts", "creator": "NIN" },
            "files": [
                file("01_Ghosts.flac"), file("01_Ghosts_320kb.mp3"), file("02_Ghosts.flac"),
                // Named so, but of nothing else here.
                file("03_Ghosts_vbr.mp3"), file("04_Ghosts.flac"), file("04_Ghosts_demo.mp3"),
            ],
        }))
        .unwrap();
        let stems: Vec<_> = found.songs.iter().map(|s| s.stem.as_str()).collect();
        let songs = [
            "01_Ghosts",
            "02_Ghosts",
            "03_Ghosts_vbr",
            "04_Ghosts",
            "04_Ghosts_demo",
        ];
        assert_eq!(stems, songs);
        assert_eq!(best(&found)[0], "01_Ghosts.flac");
    }

    #[test]
    fn songs_go_by_track_number_with_the_items_cover() {
        let mut jamendo = item("jamendo-031187");
        // Unpadded names sort 10 before 2.
        for file in jamendo["files"].as_array_mut().unwrap() {
            for key in ["name", "original"] {
                if let Some(name) = file[key].as_str() {
                    file[key] = name.trim_start_matches('0').into();
                }
            }
        }
        let found = read_item(&jamendo).unwrap();
        let titles: Vec<_> = found.songs.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Dropping out of School",
                "Certain Death",
                "You're not Going Anywhere"
            ]
        );
        assert_eq!(found.cover.as_deref(), Some("cover.jpg"));
        assert_eq!(found.artist, "Brad Sucks");
    }

    #[test]
    fn lent_gone_and_unplayable_items_say_so() {
        for (item, why) in [
            (item(RESTRICTED), RESTRICTED_ITEM),
            (item("GratefulDead_875"), NOTHING),
            (serde_json::json!({}), GONE),
            (serde_json::json!({"is_dark": true, "metadata": {}}), GONE),
        ] {
            assert_eq!(read_item(&item), Err(No::Item(why)));
        }
    }

    #[test]
    fn a_search_finds_items_that_can_play_named_as_well_as_they_can_be() {
        let found: Value =
            serde_json::from_str(include_str!("samples/archive_search.json")).unwrap();
        let found = read_search(SITE, &found).unwrap();
        let albums: Vec<_> = found
            .iter()
            .map(|item| match item {
                Item::Album(a) => (a.title.as_str(), a.artist.as_str(), a.year),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            albums,
            [
                (
                    "RONDINO (On the Theme by Beethoven)",
                    "Fritz Kreisler, Carl Lamson, Kreisler, Beethoven",
                    Some(1928)
                ),
                ("Miles Davis: Kind of Blue", UNKNOWN, None),
                ("Out of It", "Brad Sucks", Some(2008)),
                (
                    "Grateful Dead Live at Barton Hall - Cornell University on 1977-05-08",
                    "Grateful Dead",
                    Some(1977)
                ),
            ]
        );
    }

    #[test]
    fn a_search_asks_for_every_word_and_nothing_of_the_query_language() {
        let asked = query("guess who's \"a) OR mess\" \\ - 1977-05-08").unwrap();
        for word in ["guess", "who's", "a)", "OR", "mess", "1977-05-08"] {
            assert!(
                asked.contains(&format!("(title:\"{word}\" OR creator:\"{word}\") AND ")),
                "{word}: {asked}"
            );
        }
        assert_eq!(asked.matches("title:").count(), 6, "{asked}");
        assert_eq!(query(" \"\" - "), None);
    }

    /// The archive with the sampled items, every file a 440 Hz tone; `status`
    /// is what it answers with, and each request is counted.
    fn site(status: Arc<AtomicU16>, asked: Arc<Mutex<Vec<String>>>) -> String {
        serve(move |_, target, _, _| {
            asked.lock().unwrap().push(target.to_owned());
            let status = status.load(Ordering::Relaxed);
            let json = |body: String| (status, "application/json", body.into_bytes());
            if target.starts_with("/advancedsearch.php") {
                json(include_str!("samples/archive_search.json").into())
            } else if let Some(id) = target.strip_prefix("/metadata/") {
                json(match item(id) {
                    Value::Null => "{}".into(),
                    found => found.to_string(),
                })
            } else if target == "/download/20210528cactusjack/01%20Not%20the%20End.flac" {
                (200, "audio/flac", crate::tone::wav(440.0))
            } else {
                (404, "text/plain", Vec::new())
            }
        })
    }

    fn archive() -> (Arc<Archive>, Arc<AtomicU16>, Arc<Mutex<Vec<String>>>) {
        let (status, asked) = (Arc::new(AtomicU16::new(200)), Arc::default());
        let site = site(status.clone(), Arc::clone(&asked));
        (Arc::new(Archive::at(site)), status, asked)
    }

    #[test]
    fn a_song_of_an_album_plays_and_seeks_and_its_item_is_asked_for_once() {
        let (archive, _, asked) = archive();
        let album = archive.album("20210528cactusjack", None).unwrap();
        let id = album.tracks[0].id.clone();
        assert_eq!(id, "20210528cactusjack/01 Not the End");
        assert_eq!(archive.track(&id, None).unwrap(), album.tracks[0]);
        let source = archive.clone();
        let stream = engine::Source::Stream {
            name: "archive".into(),
            open: Arc::new(move || source.open(&id, None)),
            streamed: tokio::sync::watch::channel(None).1,
            observe: None,
        };
        let mut song = decoder::open(&stream, &decoder::all()).unwrap();
        let reached = song.seek(Duration::from_secs(1)).unwrap();
        assert!((0.9..=1.0).contains(&reached.as_secs_f64()), "{reached:?}");
        let mut out = Vec::new();
        while song.decode(&mut out).unwrap() {}
        assert!(
            (43_000..48_000).contains(&out.len()),
            "a second left: {}",
            out.len()
        );
        let asked = asked.lock().unwrap();
        assert_eq!(
            asked.iter().filter(|t| t.starts_with("/metadata/")).count(),
            1
        );
    }

    #[test]
    fn mobile_data_set_to_the_lowest_quality_opens_the_smallest_file() {
        let (archive, _, asked) = archive();
        let sources = crate::Sources::offline(vec![archive.clone()]);
        let file = |metered, mobile_data| {
            sources.set_metered(metered);
            sources.set_ranking(protocol::Ranking {
                mobile_data,
                ..Default::default()
            });
            let _ = archive.open("BSCOMP0018/01-BradSucks-YoureNotGoingAnywhere_192kb", None);
            let opened = asked.lock().unwrap().last().unwrap().clone();
            opened.rsplit('_').next().unwrap().to_owned()
        };
        use protocol::MobileData::{LowestQuality, Stream};
        assert_eq!(file(true, LowestQuality), "64kb.mp3");
        assert_eq!(file(false, LowestQuality), "192kb.mp3");
        assert_eq!(file(true, Stream), "192kb.mp3");
    }

    #[test]
    fn the_file_to_download_is_the_best_one_even_on_mobile_data() {
        let (archive, _, _) = archive();
        let sources = crate::Sources::offline(vec![archive.clone()]);
        sources.set_metered(true);
        sources.set_ranking(protocol::Ranking {
            mobile_data: protocol::MobileData::LowestQuality,
            ..Default::default()
        });
        let file = |id| archive.song_file(id, None).unwrap();
        // The .wav is bigger, not better.
        let lossless = file("20210528cactusjack/02 She Got Me");
        assert!((lossless.url).ends_with("/download/20210528cactusjack/02%20She%20Got%20Me.flac"));
        assert_eq!(lossless.extension, "flac");
        assert_eq!(lossless.track_no, Some(2));
        let lossy = file("BSCOMP0018/01-BradSucks-YoureNotGoingAnywhere_192kb");
        assert!(lossy.url.ends_with("_192kb.mp3"));
        assert_eq!(lossy.extension, "mp3");
        assert!(archive.song_file("20210528cactusjack/gone", None).is_err());
    }

    #[test]
    fn a_date_is_written_as_far_as_it_is_known() {
        for (given, written) in [
            ("1977-05-08", Some("1977-05-08")),
            ("1977-05-08T00:00:00Z", Some("1977-05-08")),
            ("1977-05-XX", Some("1977")),
            ("1977-00-00", Some("1977")),
            ("2008", Some("2008")),
            ("ca. 1950", None),
            ("", None),
        ] {
            assert_eq!(date(given).as_deref(), written, "{given}");
        }
    }

    #[test]
    fn an_id_that_isnt_an_items_never_reaches_the_site() {
        let (archive, _, asked) = archive();
        for id in ["../advancedsearch.php/x", "a?b/x", "", "/x", "a b/x"] {
            assert!(archive.open(id, None).is_err(), "{id}");
        }
        assert!(asked.lock().unwrap().is_empty());
        assert!(archive.open("20210528cactusjack/gone", None).is_err());
        assert_eq!(
            archive.status(),
            SourceStatus::Working,
            "only that song is gone"
        );
    }

    #[test]
    fn an_outage_shows_in_settings_until_the_site_answers_again() {
        let (archive, status, asked) = archive();
        status.store(503, Ordering::Relaxed);
        assert!(archive.search("grateful dead", None).is_err());
        assert!(matches!(archive.status(), SourceStatus::Broken { .. }));
        // Its rest over, it is asked again.
        archive.broken.lock().unwrap().as_mut().unwrap().1 = Instant::now();
        assert_eq!(archive.status(), SourceStatus::Working);
        status.store(200, Ordering::Relaxed);
        for _ in 0..2 {
            assert_eq!(archive.search("grateful dead", None).unwrap().len(), 4);
        }
        assert_eq!(archive.status(), SourceStatus::Working);
        assert_eq!(
            asked.lock().unwrap().len(),
            2,
            "the same search is asked once"
        );
    }

    #[test]
    fn a_site_that_answers_otherwise_than_it_did_is_broken_not_a_crash() {
        for body in [
            "<html>Sorry</html>",
            "[]",
            r#"{"error":"no"}"#,
            r#"{"response":{"docs":7}}"#,
        ] {
            let archive = Archive::at(serve(move |_, _, _, _| (200, "text/html", body.into())));
            assert!(archive.search("grateful dead", None).is_err(), "{body}");
            let SourceStatus::Broken { reason } = archive.status() else {
                panic!("broken by {body}");
            };
            assert_eq!(reason, CHANGED);
        }
        let archive = Archive::at(serve(|_, _, _, _| {
            (200, "", r#"{"metadata":{},"file":[]}"#.into())
        }));
        assert!(archive.album("x", None).is_err());
        assert!(matches!(archive.status(), SourceStatus::Broken { .. }));
    }

    /// Plays for real: `cargo test -p sources archive -- --ignored --nocapture`.
    #[test]
    #[ignore = "reaches archive.org"]
    fn a_real_concert_is_found_plays_and_seeks() {
        let archive = Arc::new(Archive::online());
        let found = archive.search("grateful dead 1977-05-08", None).unwrap();
        assert!(
            found
                .iter()
                .any(|i| matches!(i, Item::Album(a) if a.id == CONCERT))
        );
        for (item, seconds) in [(CONCERT, 323.81), (SHORTEN, 474.35)] {
            let song = archive.album(item, None).unwrap().tracks[1].id.clone();
            let source = archive.clone();
            let stream = engine::Source::Stream {
                name: "archive".into(),
                open: Arc::new(move || source.open(&song, None)),
                streamed: tokio::sync::watch::channel(None).1,
                observe: None,
            };
            let asked = Instant::now();
            let mut song = decoder::open(&stream, &decoder::all()).unwrap();
            let mut out = Vec::new();
            song.decode(&mut out).unwrap();
            eprintln!("{item}: sound after {:?}", asked.elapsed());
            let asked = Instant::now();
            let to = Duration::from_secs_f64(seconds - 10.0);
            let reached = song.seek(to).unwrap();
            out.clear();
            while song.decode(&mut out).unwrap() {}
            eprintln!(
                "{item}: sought and heard to the end after {:?}",
                asked.elapsed()
            );
            let rate = (song.sample_rate() as usize * song.channels()) as f64;
            let end = reached.as_secs_f64() + out.len() as f64 / rate;
            assert!((end - seconds).abs() < 1.0, "{item}: ended at {end}");
        }
    }
}
