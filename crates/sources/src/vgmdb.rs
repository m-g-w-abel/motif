//! A game-music database's pages as metadata (#388): albums with their song
//! lists and credits, for where MusicBrainz has gaps. It has no audio: its
//! songs are looked for on the sources that play ([`Source::metadata_only`]).
//! Behind the same browser check as the game-music archive (#379), so it
//! takes the same sign-in, and says it is blocked or broken the same way.
//!
//! An album's id is its page's path (`/album/123`). The page parsers are
//! tested on pages saved in `testdata/` (see `vgmdb_LICENSE`).

use std::io;

use engine::Opened;
use protocol::{SignInKind, SourceKind, SourceStatus};

use crate::{
    Album, Item, SignedIn, Source, Track,
    khinsider::{Clearance, Paced, Pages, between, clock, fetch, text},
};

const HOST: &str = "vgmdb.net";
const ALBUMS: &str = "/album/";
/// How many names of one credit are kept.
const NAMES: usize = 8;
/// Credits that name who an album is by, best first.
const BY: [&str; 6] = [
    "composer",
    "composed by",
    "music",
    "arranger",
    "performer",
    "vocals",
];

pub struct Vgmdb {
    paced: Paced,
}

impl Default for Vgmdb {
    fn default() -> Self {
        Self::with(fetch(HOST))
    }
}

impl Vgmdb {
    pub(crate) fn with(pages: Pages) -> Self {
        Self {
            paced: Paced::new(pages),
        }
    }
}

impl Source for Vgmdb {
    fn id(&self) -> &'static str {
        "vgmdb"
    }

    fn name(&self) -> &'static str {
        "VGMdb"
    }

    fn metadata_only(&self) -> bool {
        true
    }

    fn kind(&self) -> SourceKind {
        SourceKind::OtherWeb
    }

    fn needs_sign_in(&self) -> bool {
        true
    }

    fn sign_in_kind(&self) -> Option<SignInKind> {
        Some(SignInKind::Clearance)
    }

    fn status(&self) -> SourceStatus {
        self.paced.status()
    }

    fn sign_in(&self, credential: &str) -> Result<SignedIn, String> {
        let c = Clearance::parse_any(credential)?;
        let secret = format!("{}\n{}", c.user_agent, c.cookie);
        // The front page shows whether the site takes it.
        self.paced.page("/", Some(&secret))?;
        Ok(SignedIn {
            user: "Browser check passed".into(),
            secret,
        })
    }

    fn search(&self, query: &str, secret: Option<&str>) -> Result<Vec<Item>, String> {
        let url = reqwest::Url::parse_with_params("https://x/search", [("q", query)])
            .map_err(|e| e.to_string())?;
        let page = self
            .paced
            .page(&format!("/search?{}", url.query().unwrap_or("")), secret)?;
        let albums = self.paced.parsed(search_results(&page))?;
        Ok(albums.into_iter().map(Item::Album).collect())
    }

    fn album(&self, id: &str, secret: Option<&str>) -> Result<Album, String> {
        let page = self.paced.page(&checked(id)?, secret)?;
        self.paced.parsed(album_page(id, &page))
    }

    fn open(&self, _: &str, _: Option<&str>) -> io::Result<Opened> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// `id` as a path on the site's album pages, and nothing else.
fn checked(id: &str) -> Result<String, String> {
    let number = id.strip_prefix(ALBUMS).unwrap_or("");
    match !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) {
        true => Ok(id.to_owned()),
        false => Err(format!("{id:?} isn't a page of this source")),
    }
}

// --- Parsing (the pages, saved as testdata) --------------------------------

/// The English reading of a name that comes in several languages, else its text.
fn english(html: &str) -> String {
    between(html, "lang=\"en\"", "</span>")
        .and_then(|s| s.split_once('>'))
        .map_or_else(|| text(html), |(_, name)| text(name))
}

fn search_results(page: &str) -> Result<Vec<Album>, String> {
    let Some(results) = between(page, "id=\"albumresults\"", "id=\"artistresults\"") else {
        return Err("the search page has changed".into());
    };
    Ok(results
        .split("<tr rel=")
        .skip(1)
        .filter_map(|row| {
            let link = between(row, "class=\"albumtitle", "</a>")?;
            let id = between(link, "href=\"https://vgmdb.net", "\"")?;
            let title = english(link.split_once('>')?.1);
            (checked(id).is_ok() && !title.is_empty()).then(|| Album {
                id: id.to_owned(),
                title,
                ..Default::default()
            })
        })
        .collect())
}

/// Who `page` credits, by the first of [`BY`] it has: those people's names.
fn credited(page: &str) -> Vec<String> {
    let rows: Vec<(String, Vec<String>)> = page
        .split("<tr class=\"maincred\">")
        .skip(1)
        .filter_map(|row| {
            let row = row.split("</tr>").next()?;
            let (label, people) = row.split_once("</td>")?;
            let names = people
                .split("<a href=\"/artist/")
                .skip(1)
                .filter_map(|a| a.split_once('>')?.1.split("</a>").next())
                .map(english)
                .filter(|n| !n.is_empty())
                .take(NAMES)
                .collect();
            Some((english(label).to_lowercase(), names))
        })
        .collect();
    BY.iter()
        .find_map(|by| {
            rows.iter()
                .find(|(label, names)| label == by && !names.is_empty())
        })
        .map(|(_, names)| names.clone())
        .unwrap_or_default()
}

fn album_page(id: &str, page: &str) -> Result<Album, String> {
    let title = between(page, "<h1>", "</h1>")
        .map(english)
        .filter(|t| !t.is_empty());
    // The first tab only: the others are the same songs in other languages.
    let list = between(page, "id=\"tracklist\"", "<b class=\"rbot\">")
        .and_then(|list| list.split("class=\"tl\"").nth(1));
    let (Some(title), Some(list)) = (title, list) else {
        return Err("the album page has changed".into());
    };
    let art = between(page, "id=\"coverart\"", ")")
        .and_then(|c| between(c, "url('", "'"))
        .map(str::to_owned);
    let artist = credited(page).into_iter().next().unwrap_or_default();
    let tracks = list
        .split("<tr class=\"rolebit\">")
        .skip(1)
        .enumerate()
        .filter_map(|(at, row)| {
            let mut cells = row
                .split("<td")
                .skip(1)
                .filter_map(|c| c.split_once('>')?.1.split("</td>").next());
            let (_number, name, time) = (cells.next()?, cells.next()?, cells.next()?);
            Some(Track {
                id: format!("{id}#{}", at + 1),
                title: text(name),
                artist: artist.clone(),
                album: Some(title.clone()),
                duration_ms: clock(&text(time)),
                art: art.clone(),
            })
        })
        .collect();
    Ok(Album {
        id: id.to_owned(),
        title,
        artist,
        tracks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::khinsider::{Fail, is_host};

    const SEARCH: &str = include_str!("testdata/vgmdb_search.html");
    const NONE: &str = include_str!("testdata/vgmdb_search_none.html");
    const FF8: &str = include_str!("testdata/vgmdb_album_ff8.html");
    const MILLION: &str = include_str!("testdata/vgmdb_album_million.html");
    const LOGGED_IN: &str = include_str!("testdata/vgmdb_album_logged_in.html");
    const CHALLENGE: &str = include_str!("testdata/khinsider_challenge.html");

    /// A source whose pages are these, by what the path starts with.
    fn site(pages: &'static [(&'static str, &'static str)]) -> Vgmdb {
        Vgmdb::with(Box::new(move |path, _| {
            let page = pages
                .iter()
                .find(|(p, _)| path.starts_with(p))
                .map_or("<html></html>", |(_, page)| page);
            match crate::khinsider::is_challenge(page) {
                true => Err(Fail::Challenged),
                false => Ok(page.to_owned()),
            }
        }))
    }

    #[test]
    fn search_lists_albums_by_their_english_titles() {
        let found = site(&[("/search", SEARCH)]).search("vagran", None).unwrap();
        let albums: Vec<_> = found
            .iter()
            .map(|i| match i {
                Item::Album(a) => (a.id.as_str(), a.title.as_str()),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(albums.len(), 8);
        assert_eq!(
            albums[0],
            ("/album/71068", "The Vagrant Original Game Soundtrack")
        );
        assert_eq!(
            albums[7],
            ("/album/307", "VAGRANTSTORY Original Soundtrack")
        );
    }

    #[test]
    fn no_results_is_empty_not_broken() {
        let source = site(&[("/search", NONE)]);
        assert!(source.search("zzzz", None).unwrap().is_empty());
        assert_eq!(source.status(), SourceStatus::Working);
    }

    #[test]
    fn an_album_has_its_songs_with_times_and_who_it_is_by() {
        let source = site(&[(ALBUMS, MILLION)]);
        let album = source.album("/album/49938", None).unwrap();
        assert_eq!(album.title, "Million Star / Girls Dead Monster");
        // The composer, not the arranger or performers.
        assert_eq!(album.artist, "Jun Maeda");
        let songs: Vec<_> = album
            .tracks
            .iter()
            .map(|t| (t.title.as_str(), t.duration_ms, t.artist.as_str()))
            .collect();
        assert_eq!(
            songs,
            [
                ("Million Star", Some(293_000), "Jun Maeda"),
                ("Million Star (Instrumental)", Some(292_000), "Jun Maeda"),
            ]
        );
        assert_eq!(album.tracks[1].id, "/album/49938#2");
        assert_eq!(album.tracks[1].album.as_deref(), Some(album.title.as_str()));
        assert!(
            album.tracks[0]
                .art
                .as_deref()
                .unwrap()
                .ends_with("49938-1435312029.jpg"),
            "{:?}",
            album.tracks[0].art
        );
    }

    #[test]
    fn apostrophes_decode_and_the_composer_is_who_it_is_by() {
        let album = site(&[(ALBUMS, FF8)]).album("/album/79", None).unwrap();
        assert_eq!(album.artist, "Nobuo Uematsu", "not the performer Faye Wong");
        assert_eq!(album.tracks.len(), 13);
        assert_eq!(album.tracks[2].title, "Don't be Afraid");
        assert_eq!(album.tracks[11].duration_ms, Some(801_000));
    }

    #[test]
    fn the_logged_in_page_with_two_tracklist_languages_lists_each_song_once() {
        let album = site(&[(ALBUMS, LOGGED_IN)])
            .album("/album/122703", None)
            .unwrap();
        assert_eq!(album.tracks.len(), 1, "the Japanese tab repeats the song");
        assert_eq!(
            album.tracks[0].title,
            "Yume ni Kakeru Rainbow (Brand New Ver.)"
        );
        assert_eq!(album.tracks[0].duration_ms, Some(332_000));
        assert_eq!(album.artist, "Tsukasa Yatoki");
    }

    #[test]
    fn a_challenge_shows_the_source_as_blocked() {
        let source = site(&[("/", CHALLENGE)]);
        assert!(source.search("x", None).is_err());
        assert_eq!(source.status(), SourceStatus::Blocked);
    }

    #[test]
    fn a_changed_site_shows_the_source_as_broken_then_recovers() {
        let source = site(&[("/", "<html><h1>Oops</h1></html>")]);
        assert!(
            source
                .album("/album/1", None)
                .unwrap_err()
                .contains("changed")
        );
        assert!(matches!(source.status(), SourceStatus::Broken { .. }));
        assert!(source.search("x", None).is_err());
        let fixed = site(&[(ALBUMS, MILLION)]);
        fixed.paced.note(Some(&Fail::Changed("x".into())));
        fixed.album("/album/49938", None).unwrap();
        assert_eq!(fixed.status(), SourceStatus::Working);
    }

    #[test]
    fn it_signs_in_with_a_pasted_curl_command_and_keeps_two_lines() {
        let source = site(&[("/", "<html>front</html>")]);
        let curl = "curl 'https://vgmdb.net/' -H 'user-agent: Mozilla/5.0 X' -b 'a=1; cf_clearance=tok.en'";
        let signed = source.sign_in(curl).unwrap();
        assert_eq!(signed.secret, "Mozilla/5.0 X\ncf_clearance=tok.en");
        assert!(source.sign_in("curl 'https://vgmdb.net/'").is_err());
    }

    #[test]
    fn the_cookie_goes_to_vgmdb_only() {
        assert!(is_host("https://vgmdb.net/album/1", HOST));
        for url in [
            "https://vgmdb.net.evil.example/album/1",
            "http://vgmdb.net/album/1",
            "https://evil.example/vgmdb.net",
            "https://vgmdb.net@evil.example/x",
            "https://notvgmdb.net/",
        ] {
            assert!(!is_host(url, HOST), "{url}");
        }
    }

    #[test]
    fn only_album_pages_are_asked_for_and_nothing_plays() {
        let source = site(&[]);
        for id in [
            "/search",
            "/album/",
            "/album/12/../x",
            "https://evil.example/album/1",
            "/album/1x",
        ] {
            assert!(source.album(id, None).is_err(), "{id}");
        }
        assert!(source.metadata_only());
        assert!(source.open("/album/1#1", None).is_err());
    }
}
