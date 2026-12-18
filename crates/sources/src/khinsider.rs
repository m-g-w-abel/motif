//! A game-music archive (#379): search, albums (organised by game) and
//! songs, scraped from its pages, in MP3 or, where offered, FLAC. The site
//! sits behind Cloudflare's challenge, which the user passes in a browser;
//! the sign-in is that browser's User-Agent and `cf_clearance` cookie, sent
//! on Motif's own requests. Motif never solves the challenge itself.
//!
//! A song's id is its page's path, an album's the album page's path. When
//! the pages stop looking as expected the source says it is broken.

use std::{
    io::{self, Cursor, Read, Seek},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use engine::{ByteSource, Opened};
use protocol::{SourceKind, SourceStatus};

use crate::{Album, Item, SignedIn, Source, Track, online::client};

const HOST: &str = "downloads.khinsider.com";
const ALBUMS: &str = "/game-soundtracks/album/";
/// Between requests to the site's pages; files come from another host.
const SPACING: Duration = Duration::from_millis(1500);

/// Why a request got no usable answer.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Fail {
    /// Cloudflare's challenge came instead of the page.
    Challenged,
    /// The page isn't what it was: the site changed.
    Changed(String),
    Other(String),
}

impl From<Fail> for String {
    fn from(fail: Fail) -> String {
        match fail {
            Fail::Challenged => "the site wants its check passed again".into(),
            Fail::Changed(what) | Fail::Other(what) => what,
        }
    }
}

/// What the user's browser earned.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Clearance {
    pub(crate) user_agent: String,
    pub(crate) cookie: String,
}

impl Clearance {
    /// What a browser's Network tab gives: a request copied as cURL, or its
    /// raw headers (the cookie is HttpOnly, so no console command reads it).
    /// Falls back to [`Clearance::parse`]'s two lines.
    pub(crate) fn parse_any(text: &str) -> Result<Self, String> {
        let after = |key: &str, stop: &[char]| -> Option<String> {
            let at = text.to_ascii_lowercase().find(key)? + key.len();
            let rest = text[at..].trim_start();
            let end = rest.find(stop).unwrap_or(rest.len());
            Some(rest[..end].trim().to_owned()).filter(|v| !v.is_empty())
        };
        let found = after("user-agent:", &['\'', '"', '\n', '\r']).zip(after(
            "cf_clearance=",
            &[';', '\'', '"', '\n', '\r', ' ', '\\'],
        ));
        match found {
            Some((user_agent, value)) => Ok(Self {
                user_agent,
                cookie: format!("cf_clearance={value}"),
            }),
            None => Self::parse(text),
        }
    }

    /// Two lines: the browser's User-Agent, then the `cf_clearance` value
    /// (or the whole `cf_clearance=…` pair).
    pub(crate) fn parse(secret: &str) -> Result<Self, String> {
        let mut lines = secret.lines().map(str::trim).filter(|l| !l.is_empty());
        let (Some(user_agent), Some(cookie), None) = (lines.next(), lines.next(), lines.next())
        else {
            return Err(
                "paste two lines: the browser's User-Agent, then its cf_clearance cookie".into(),
            );
        };
        let cookie = cookie.strip_prefix("cf_clearance=").unwrap_or(cookie);
        Ok(Self {
            user_agent: user_agent.into(),
            cookie: format!("cf_clearance={cookie}"),
        })
    }
}

pub(crate) type Pages = Box<dyn Fn(&str, Option<&str>) -> Result<String, Fail> + Send + Sync>;

/// Pages asked for politely: spaced apart, and how the last went noted so
/// the source can say it is blocked or broken. Shared by the sources that
/// scrape a site behind the browser check (#379, #388).
pub(crate) struct Paced {
    pages: Pages,
    /// When the site's last page was asked for.
    last: Mutex<Option<Instant>>,
    /// How the last request went.
    health: Mutex<Option<Fail>>,
}

impl Paced {
    pub(crate) fn new(pages: Pages) -> Self {
        Self {
            pages,
            last: Mutex::default(),
            health: Mutex::default(),
        }
    }

    /// Asks for a page, paced, and notes how it went.
    pub(crate) fn page(&self, path: &str, secret: Option<&str>) -> Result<String, String> {
        {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(wait) = last.and_then(|t| SPACING.checked_sub(t.elapsed())) {
                std::thread::sleep(wait);
            }
            *last = Some(Instant::now());
        }
        let got = (self.pages)(path, secret);
        self.note(got.as_ref().err());
        got.map_err(String::from)
    }

    /// Records a failure, or that a request worked (a bad network doesn't
    /// make the source broken, so only the site's own answers count).
    pub(crate) fn note(&self, fail: Option<&Fail>) {
        let mut health = self.health.lock().unwrap_or_else(|e| e.into_inner());
        match fail {
            None => *health = None,
            Some(Fail::Other(_)) => {}
            Some(fail) => *health = Some(fail.clone()),
        }
    }

    /// Reports `parsed` as the site changing when it didn't parse.
    pub(crate) fn parsed<T>(&self, parsed: Result<T, String>) -> Result<T, String> {
        if let Err(what) = &parsed {
            self.note(Some(&Fail::Changed(what.clone())));
        }
        parsed
    }

    pub(crate) fn status(&self) -> SourceStatus {
        match &*self.health.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(Fail::Challenged) => SourceStatus::Blocked,
            Some(Fail::Changed(reason)) => SourceStatus::Broken {
                reason: reason.clone(),
            },
            _ => SourceStatus::Working,
        }
    }
}

/// How a source's pages are fetched from `host`: with the user's browser
/// check, a challenge in return being [`Fail::Challenged`].
pub(crate) fn fetch(host: &'static str) -> Pages {
    Box::new(move |path, secret| {
        let clearance = secret.and_then(|s| Clearance::parse(s).ok());
        let bytes = http(
            &format!("https://{host}{path}"),
            host,
            clearance.as_ref(),
            Duration::from_secs(20),
        )?;
        let page = String::from_utf8_lossy(&bytes).into_owned();
        match is_challenge(&page) {
            true => Err(Fail::Challenged),
            false => Ok(page),
        }
    })
}

pub struct Khinsider {
    paced: Paced,
}

impl Default for Khinsider {
    fn default() -> Self {
        Self::with(fetch(HOST))
    }
}

impl Khinsider {
    pub(crate) fn with(pages: Pages) -> Self {
        Self {
            paced: Paced::new(pages),
        }
    }

    fn page(&self, path: &str, secret: Option<&str>) -> Result<String, String> {
        self.paced.page(path, secret)
    }

    fn note(&self, fail: Option<&Fail>) {
        self.paced.note(fail)
    }

    fn parsed<T>(&self, parsed: Result<T, String>) -> Result<T, String> {
        self.paced.parsed(parsed)
    }

    /// The URL of song `id`'s best file: FLAC if offered.
    fn file(&self, id: &str, secret: Option<&str>) -> Result<String, String> {
        let page = self.page(&checked(id)?, secret)?;
        self.parsed(file_url(&page))
    }
}

impl Source for Khinsider {
    fn id(&self) -> &'static str {
        "khinsider"
    }

    fn name(&self) -> &'static str {
        "KHinsider"
    }

    fn kind(&self) -> SourceKind {
        SourceKind::LosslessWeb
    }

    /// It plays once the browser's check has been passed (the sign-in).
    fn needs_sign_in(&self) -> bool {
        true
    }

    fn sign_in_kind(&self) -> Option<protocol::SignInKind> {
        Some(protocol::SignInKind::Clearance)
    }

    fn status(&self) -> SourceStatus {
        self.paced.status()
    }

    fn sign_in(&self, credential: &str) -> Result<SignedIn, String> {
        let c = Clearance::parse_any(credential)?;
        let secret = format!("{}\n{}", c.user_agent, c.cookie);
        // The front page shows whether the site takes it.
        self.page("/", Some(&secret))?;
        Ok(SignedIn {
            user: "Browser check passed".into(),
            secret,
        })
    }

    fn search(&self, query: &str, secret: Option<&str>) -> Result<Vec<Item>, String> {
        let path = reqwest::Url::parse_with_params("https://x/search", [("search", query)])
            .map_err(|e| e.to_string())?;
        let page = self.page(&format!("/search?{}", path.query().unwrap_or("")), secret)?;
        let albums = self.parsed(search_results(&page))?;
        Ok(albums.into_iter().map(Item::Album).collect())
    }

    fn album(&self, id: &str, secret: Option<&str>) -> Result<Album, String> {
        let page = self.page(&checked(id)?, secret)?;
        self.parsed(album_page(id, &page))
    }

    fn track(&self, id: &str, secret: Option<&str>) -> Result<Track, String> {
        let album = id.rsplit_once('/').map_or(id, |(album, _)| album);
        let album = self.album(album, secret)?;
        album
            .tracks
            .into_iter()
            .find(|t| t.id == id)
            .ok_or_else(|| "that song isn't on its album's page".into())
    }

    fn open(&self, id: &str, secret: Option<&str>) -> io::Result<Opened> {
        let url = self.file(id, secret).map_err(io::Error::other)?;
        let bytes = self.bytes(&url, secret)?;
        Ok(Opened::Bytes(Box::new(Held(Cursor::new(bytes)))))
    }

    /// Writes the file the site offers (FLAC if it has one) to `to` with the
    /// file's own extension added, and returns that path.
    fn save(&self, id: &str, to: &Path, secret: Option<&str>) -> io::Result<PathBuf> {
        let url = self.file(id, secret).map_err(io::Error::other)?;
        let bytes = self.bytes(&url, secret)?;
        let to = appended(to, extension(&url));
        let part = appended(&to, "part");
        std::fs::write(&part, bytes)?;
        std::fs::rename(&part, &to)?;
        Ok(to)
    }
}

impl Khinsider {
    fn bytes(&self, url: &str, secret: Option<&str>) -> io::Result<Vec<u8>> {
        let clearance = secret.and_then(|s| Clearance::parse(s).ok());
        http(url, HOST, clearance.as_ref(), Duration::from_secs(300)).map_err(|fail| {
            self.note(Some(&fail));
            io::Error::other(String::from(fail))
        })
    }
}

/// A song held whole in memory (a song is a few MB, a FLAC some tens).
struct Held(Cursor<Vec<u8>>);

impl Read for Held {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}
impl Seek for Held {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        self.0.seek(to)
    }
}
impl ByteSource for Held {
    fn byte_len(&self) -> u64 {
        self.0.get_ref().len() as u64
    }
}

pub(crate) fn http(
    url: &str,
    host: &str,
    clearance: Option<&Clearance>,
    timeout: Duration,
) -> Result<Vec<u8>, Fail> {
    use reqwest::header::{COOKIE, USER_AGENT};
    let other = |e: reqwest::Error| Fail::Other(e.to_string());
    let mut ask = client().map_err(Fail::Other)?.get(url).timeout(timeout);
    // The cookie goes to the site only, never to the file host.
    if let Some(c) = clearance {
        ask = ask.header(USER_AGENT, &c.user_agent);
        if is_host(url, host) {
            ask = ask.header(COOKIE, &c.cookie);
        }
    }
    let response = ask.send().map_err(other)?;
    let status = response.status();
    if status == reqwest::StatusCode::FORBIDDEN || response.headers().contains_key("cf-mitigated") {
        return Err(Fail::Challenged);
    }
    if !status.is_success() {
        return Err(Fail::Other(format!("the site answered {status}")));
    }
    response.bytes().map(|b| b.to_vec()).map_err(other)
}

/// Whether `url` is on `host`, https, exactly (not a look-alike).
pub(crate) fn is_host(url: &str, host: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| u.scheme() == "https" && u.host_str() == Some(host))
}

pub(crate) fn is_challenge(page: &str) -> bool {
    page.contains("/cdn-cgi/challenge-platform") || page.contains("<title>Just a moment")
}

/// `id` as a path on the site's album pages, and nothing else.
fn checked(id: &str) -> Result<String, String> {
    match id.starts_with(ALBUMS) && !id.contains("..") && !id.contains("//") {
        true => Ok(id.to_owned()),
        false => Err(format!("{id:?} isn't a page of this source")),
    }
}

/// `path` with `.ext` added (a dot in the name is part of the name).
fn appended(path: &Path, ext: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(ext);
    name.into()
}

fn extension(url: &str) -> &'static str {
    match url.to_ascii_lowercase().ends_with(".flac") {
        true => "flac",
        false => "mp3",
    }
}

// --- Parsing (the pages, saved as testdata) --------------------------------

fn search_results(page: &str) -> Result<Vec<Album>, String> {
    let rows: Vec<Album> = cells(page, "albumList")
        .into_iter()
        .filter_map(|row| {
            let link = row.iter().find_map(|c| {
                link(c).filter(|(href, text)| href.starts_with(ALBUMS) && !text.is_empty())
            })?;
            Some(Album {
                id: link.0,
                title: link.1,
                ..Default::default()
            })
        })
        .collect();
    // A search that finds nothing says so on a page that is still its own.
    match rows.is_empty() && !page.contains("pageContent") {
        true => Err("the search page has changed".into()),
        false => Ok(rows),
    }
}

fn album_page(id: &str, page: &str) -> Result<Album, String> {
    let title = between(page, "<h2>", "</h2>")
        .map(text)
        .filter(|t| !t.is_empty());
    let art = between(page, "class=\"albumImage\"", "</div>")
        .and_then(|d| between(d, "href=\"", "\""))
        .map(str::to_owned);
    let mut tracks = Vec::new();
    for row in cells(page, "songlist") {
        let Some((href, name)) = row
            .iter()
            .find_map(|c| link(c).filter(|(h, _)| h.starts_with(ALBUMS) && h.ends_with(".mp3")))
        else {
            continue;
        };
        let duration = row.iter().find_map(|c| clock(&text(c)));
        tracks.push((href, name, duration));
    }
    let (Some(title), false) = (title, tracks.is_empty()) else {
        return Err("the album page has changed".into());
    };
    Ok(Album {
        id: id.to_owned(),
        // Albums are organised by game: the game stands in for the artist.
        artist: title.clone(),
        tracks: tracks
            .into_iter()
            .map(|(href, name, duration_ms)| Track {
                id: href,
                title: name,
                artist: title.clone(),
                album: Some(title.clone()),
                duration_ms,
                art: art.clone(),
            })
            .collect(),
        title,
    })
}

/// The best file on a song's page: its FLAC if there is one, else its MP3.
fn file_url(page: &str) -> Result<String, String> {
    let links: Vec<&str> = page
        .split("href=\"")
        .skip(1)
        .filter_map(|s| s.split('"').next())
        .filter(|u| u.starts_with("https://"))
        .collect();
    let find = |ext: &str| links.iter().find(|u| u.to_ascii_lowercase().ends_with(ext));
    find(".flac")
        .or(find(".mp3"))
        .map(|u| decode(u))
        .ok_or_else(|| "the song page has changed".into())
}

/// The cells of each row of the table with this id or class, each cell's inner HTML.
fn cells<'a>(page: &'a str, table: &str) -> Vec<Vec<&'a str>> {
    let Some(start) = page
        .find(&format!("id=\"{table}\""))
        .or_else(|| page.find(&format!("class=\"{table}\"")))
    else {
        return Vec::new();
    };
    let body = &page[start..];
    let body = &body[..body.find("</table>").unwrap_or(body.len())];
    body.split("<tr")
        .skip(1)
        .map(|row| {
            row.split("<td")
                .skip(1)
                .filter_map(|c| {
                    c.split_once('>')
                        .map(|(_, c)| c.split("</td>").next().unwrap_or(c))
                })
                .collect()
        })
        .collect()
}

/// The first link in `html`: its href and its text.
fn link(html: &str) -> Option<(String, String)> {
    let href = between(html, "href=\"", "\"")?;
    Some((decode(href), text(html)))
}

pub(crate) fn between<'a>(s: &'a str, from: &str, to: &str) -> Option<&'a str> {
    let s = &s[s.find(from)? + from.len()..];
    s.find(to).map(|end| &s[..end])
}

/// `html` as text: tags dropped, entities decoded.
pub(crate) fn text(html: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in html.chars() {
        match c {
            '<' => tag = true,
            '>' => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    decode(out.trim())
}

pub(crate) fn decode(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// `3:21` or `1:02:03` as milliseconds.
pub(crate) fn clock(s: &str) -> Option<u64> {
    let mut secs = 0u64;
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    for p in parts {
        secs = secs * 60 + p.parse::<u64>().ok()?;
    }
    Some(secs * 1000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const SEARCH: &str = include_str!("testdata/khinsider_search.html");
    const NONE: &str = include_str!("testdata/khinsider_none.html");
    const ALBUM: &str = include_str!("testdata/khinsider_album.html");
    const SONG: &str = include_str!("testdata/khinsider_song.html");
    const CHALLENGE: &str = include_str!("testdata/khinsider_challenge.html");

    /// A source whose pages are these, by what the path starts with.
    fn site(pages: &'static [(&'static str, &'static str)]) -> Khinsider {
        Khinsider::with(Box::new(move |path, _| {
            let page = pages
                .iter()
                .find(|(p, _)| path.starts_with(p))
                .map_or("<html></html>", |(_, page)| page);
            match is_challenge(page) {
                true => Err(Fail::Challenged),
                false => Ok(page.to_owned()),
            }
        }))
    }

    #[test]
    fn search_lists_albums_with_entities_decoded() {
        let found = site(&[("/search", SEARCH)]).search("chrono", None).unwrap();
        let titles: Vec<_> = found
            .iter()
            .map(|i| match i {
                Item::Album(a) => (a.id.as_str(), a.title.as_str()),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            titles,
            [
                ("/game-soundtracks/album/chrono-trigger", "Chrono Trigger"),
                (
                    "/game-soundtracks/album/chrono-cross-original-soundtrack",
                    "Chrono Cross & Radical Dreamers"
                ),
            ]
        );
    }

    #[test]
    fn no_results_is_empty_not_broken() {
        let source = site(&[("/search", NONE)]);
        assert!(source.search("zzzz", None).unwrap().is_empty());
        assert_eq!(source.status(), SourceStatus::Working);
    }

    #[test]
    fn album_page_gives_songs_with_times_and_the_game_as_artist() {
        let source = site(&[(ALBUMS, ALBUM)]);
        let album = source
            .album("/game-soundtracks/album/chrono-trigger", None)
            .unwrap();
        assert_eq!(album.title, "Chrono Trigger");
        assert_eq!(album.tracks.len(), 2, "the totals row is no song");
        let second = &album.tracks[1];
        assert_eq!(second.title, "Memories of Green & Gold");
        assert_eq!(second.duration_ms, Some(201_000));
        assert_eq!(second.artist, "Chrono Trigger");
        assert_eq!(
            second.id,
            "/game-soundtracks/album/chrono-trigger/1-02%2520Memories%2520of%2520Green.mp3"
        );
        assert!(second.art.as_deref().unwrap().ends_with("cover.jpg"));
        // A song is found through its album's page.
        assert_eq!(source.track(&second.id, None).unwrap(), *second);
    }

    #[test]
    fn a_song_prefers_its_flac() {
        let url = file_url(SONG).unwrap();
        assert!(
            url.ends_with("1-02 Memories.flac") || url.ends_with("%20Memories.flac"),
            "{url}"
        );
        let mp3_only = SONG.replace(".flac", ".txt");
        assert!(file_url(&mp3_only).unwrap().ends_with(".mp3"));
        assert_eq!(extension(&url), "flac");
    }

    #[test]
    fn a_challenge_shows_the_source_as_blocked() {
        let source = site(&[("/", CHALLENGE)]);
        assert!(source.search("x", None).is_err());
        assert_eq!(source.status(), SourceStatus::Blocked);
    }

    #[test]
    fn a_changed_site_shows_the_source_as_broken_then_recovers() {
        let source = site(&[(ALBUMS, "<html><h2>Oops</h2></html>")]);
        let err = source.album("/game-soundtracks/album/x", None).unwrap_err();
        assert!(err.contains("changed"), "{err}");
        assert!(matches!(source.status(), SourceStatus::Broken { .. }));
        // The song page, too.
        assert!(
            source
                .file("/game-soundtracks/album/x/y.mp3", None)
                .is_err()
        );
        let fixed = site(&[(ALBUMS, ALBUM)]);
        fixed.note(Some(&Fail::Changed("x".into())));
        fixed.album("/game-soundtracks/album/x", None).unwrap();
        assert_eq!(fixed.status(), SourceStatus::Working);
    }

    #[test]
    fn the_cookie_goes_to_the_sites_own_host_only() {
        assert!(is_host("https://downloads.khinsider.com/a.flac", HOST));
        for url in [
            "https://downloads.khinsider.com.evil.example/x.flac",
            "http://downloads.khinsider.com/x",
            "https://evil.example/downloads.khinsider.com",
            "https://downloads.khinsider.com@evil.example/x",
        ] {
            assert!(!is_host(url, HOST), "{url}");
        }
    }

    #[test]
    fn a_dot_in_the_name_is_kept_when_saving() {
        let to = Path::new("/m/Vol. 2");
        assert_eq!(appended(to, "flac"), Path::new("/m/Vol. 2.flac"));
        assert_eq!(
            appended(&appended(to, "flac"), "part"),
            Path::new("/m/Vol. 2.flac.part")
        );
    }

    #[test]
    fn ids_outside_the_albums_are_refused() {
        let source = site(&[]);
        for id in [
            "/search",
            "https://evil.example/game-soundtracks/album/x",
            "/game-soundtracks/album/../x",
        ] {
            assert!(source.album(id, None).is_err(), "{id}");
        }
    }

    #[test]
    fn a_request_copied_as_curl_or_headers_gives_the_sign_in() {
        let curl = "curl 'https://downloads.khinsider.com/' \\\n  -H 'accept: text/html' \\\n  -H 'cookie: a=1; cf_clearance=tok-en.1_2; b=2' \\\n  -H 'user-agent: Mozilla/5.0 (X11) Firefox/1' \\\n  --compressed";
        let headers = "GET / HTTP/2\nCookie: cf_clearance=tok-en.1_2\nUser-Agent: Mozilla/5.0 (X11) Firefox/1\n";
        for text in [curl, headers] {
            let c = Clearance::parse_any(text).unwrap();
            assert_eq!(c.cookie, "cf_clearance=tok-en.1_2", "{text}");
            assert_eq!(c.user_agent, "Mozilla/5.0 (X11) Firefox/1", "{text}");
        }
        // No cookie in it: not taken for a sign-in.
        assert!(Clearance::parse_any("curl 'x' -H 'user-agent: A'").is_err());
        assert!(Clearance::parse_any("").is_err());
    }

    #[test]
    fn the_sign_in_is_two_lines() {
        let c = Clearance::parse("Mozilla/5.0 X\ncf_clearance=abc").unwrap();
        assert_eq!(
            (c.user_agent.as_str(), c.cookie.as_str()),
            ("Mozilla/5.0 X", "cf_clearance=abc")
        );
        assert_eq!(
            Clearance::parse("Mozilla/5.0 X\nabc\n").unwrap().cookie,
            "cf_clearance=abc"
        );
        assert!(Clearance::parse("abc").is_err());
        assert!(Clearance::parse("a\nb\nc").is_err());
    }

    #[test]
    fn it_ranks_with_the_lossless_sources() {
        let source: Arc<dyn Source> = Arc::new(site(&[]));
        assert_eq!(source.kind(), SourceKind::LosslessWeb);
    }
}
