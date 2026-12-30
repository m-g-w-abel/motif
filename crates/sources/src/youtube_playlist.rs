//! Playlists by link (#389), read from YouTube Music's own listing: a
//! hundred songs a request, each with the title, artists, album, cover and
//! length YouTube Music has for it, so no song needs looking up. Read here
//! rather than by rustypipe, which doesn't say which songs are greyed out.

use serde_json::Value;

use crate::{
    Playlist, PlaylistLink, Track,
    youtube::{big_cover, video_id},
    ytdlp::is_youtube,
};

/// The most requests for one playlist: YouTube's longest have 5,000 songs.
const PAGES: usize = 60;

pub(crate) const CHANGED: &str = "YouTube Music answered in a way Motif doesn't know: it may have changed, and an update of Motif may fix it";
const HIDDEN: &str = "YouTube Music doesn't show this playlist. If it is yours, set it to Unlisted or Public in YouTube Music; if not, check the link";
const OWN: &str = "YouTube shows Liked songs and Watch later only to you. Put the songs in a playlist that is Unlisted or Public, and paste its link";

const UNAVAILABLE: &str = "Not available on YouTube";
const LIVE: &str = "A live stream";

/// Which playlist, or song of one, `link` is, if it names a playlist.
pub(crate) fn link(link: &str) -> Option<PlaylistLink> {
    if !is_youtube(link) {
        return None;
    }
    let mut url = reqwest::Url::parse(link).ok()?;
    let list = url.query_pairs().find(|(k, _)| k == "list")?.1.into_owned();
    let fits = (list.bytes()).all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if list.is_empty() || !fits {
        return None;
    }
    if video_id(link).is_none() {
        return Some(PlaylistLink::Playlist(list));
    }
    // The song's own link: yt-dlp would take the whole playlist with it.
    let rest: Vec<_> = (url.query_pairs().into_owned())
        .filter(|(k, _)| k != "list" && k != "index")
        .collect();
    url.set_query(None);
    if !rest.is_empty() {
        url.query_pairs_mut().extend_pairs(rest);
    }
    // A mix ("RD…") is made up as it plays, but for YouTube Music's own lists.
    let mix = list.starts_with("RD") && !list.starts_with("RDCLAK");
    let playlist =
        (!mix && !own(&list)).then(|| format!("https://music.youtube.com/playlist?list={list}"));
    Some(PlaylistLink::Song {
        link: url.into(),
        playlist,
    })
}

/// Liked songs (YouTube Music's, YouTube's) and Watch later, which nobody
/// else can be shown.
fn own(list: &str) -> bool {
    matches!(list, "LM" | "LL" | "WL")
}

/// Playlist `id`, by asking `browse` for its page (`None`) and then for
/// each continuation it names.
pub(crate) fn read(
    id: &str,
    mut browse: impl FnMut(Option<&str>) -> Result<Value, String>,
) -> Result<Playlist, String> {
    if own(id) {
        return Err(OWN.into());
    }
    let page = browse(None)?;
    if page["contents"].is_null() {
        let hidden = page["microformat"]["microformatDataRenderer"]["noindex"] == true;
        return Err(if hidden { HIDDEN } else { CHANGED }.into());
    }
    let columns = &page["contents"]["twoColumnBrowseResultsRenderer"];
    let sections = &columns["secondaryContents"]["sectionListRenderer"]["contents"];
    let header = &columns["tabs"][0]["tabRenderer"]["content"]["sectionListRenderer"]["contents"]
        [0]["musicResponsiveHeaderRenderer"];
    let shelf = (sections.as_array().into_iter().flatten())
        .find_map(|s| s["musicPlaylistShelfRenderer"]["contents"].as_array());
    let mut songs = Vec::new();
    let mut next = match shelf {
        Some(items) => songs_of(items, &mut songs),
        None if header.is_null() => return Err(CHANGED.into()),
        None => None,
    };
    let mut pages = 1;
    while let Some(token) = next {
        if pages == PAGES {
            return Err("this playlist is too long to read".into());
        }
        pages += 1;
        let page = browse(Some(&token))?;
        let items = page["onResponseReceivedActions"][0]["appendContinuationItemsAction"]
            ["continuationItems"]
            .as_array();
        next = songs_of(items.ok_or(CHANGED)?, &mut songs);
    }
    if songs.is_empty() {
        return Err("YouTube Music shows no songs in this playlist".into());
    }
    // "176 tracks" between its views and length; private and deleted ones count.
    let count = (header["secondSubtitle"]["runs"].as_array().into_iter())
        .flatten()
        .find_map(|run| {
            let (n, what) = run["text"].as_str()?.split_once(' ')?;
            let songs = what.starts_with("track") || what.starts_with("song");
            n.replace(',', "").parse::<usize>().ok().filter(|_| songs)
        });
    let name = match text(&header["title"]) {
        // An album's playlist has no header.
        name if name.is_empty() => songs[0].0.album.clone(),
        name => Some(name),
    };
    Ok(Playlist {
        id: id.into(),
        name: name.unwrap_or_else(|| "YouTube playlist".into()),
        hidden: count.unwrap_or(0).saturating_sub(songs.len()) as u32,
        songs,
    })
}

/// Adds the songs among a page's `items` to `songs`; the token of the next
/// page, if there is one.
fn songs_of(items: &[Value], songs: &mut Vec<(Track, Option<&'static str>)>) -> Option<String> {
    let mut next = None;
    for item in items {
        let more = &item["continuationItemRenderer"]["continuationEndpoint"];
        if let Some(token) = more["continuationCommand"]["token"].as_str() {
            next = Some(token.to_owned());
        }
        songs.extend(song(&item["musicResponsiveListItemRenderer"]));
    }
    next
}

/// A row's song, and why it can't play, if it can't.
fn song(row: &Value) -> Option<(Track, Option<&'static str>)> {
    let column =
        |i: usize| &row["flexColumns"][i]["musicResponsiveListItemFlexColumnRenderer"]["text"];
    let title = text(column(0));
    if title.is_empty() {
        return None;
    }
    let id = row["playlistItemData"]["videoId"].as_str();
    // One a run, with " & " or ", " between.
    let artists: Vec<_> = (column(1)["runs"].as_array().into_iter().flatten())
        .filter_map(|run| run["text"].as_str())
        .filter(|name| !matches!(name.trim(), "&" | ","))
        .collect();
    let length =
        text(&row["fixedColumns"][0]["musicResponsiveListItemFixedColumnRenderer"]["text"]);
    let covers = &row["thumbnail"]["musicThumbnailRenderer"]["thumbnail"]["thumbnails"];
    let live = (row["badges"].as_array().into_iter().flatten())
        .any(|badge| !badge["liveBadgeRenderer"].is_null());
    let grey = row["musicItemRendererDisplayPolicy"]
        .as_str()
        .is_some_and(|policy| policy.ends_with("GREY_OUT"));
    let left_out = match () {
        _ if live => Some(LIVE),
        _ if grey || id.is_none() => Some(UNAVAILABLE),
        _ => None,
    };
    let track = Track {
        id: id.unwrap_or_default().into(),
        title,
        artist: match artists.is_empty() {
            true => "Unknown artist".into(),
            false => artists.join(", "),
        },
        album: Some(text(column(2))).filter(|album| !album.is_empty()),
        duration_ms: seconds(&length).map(|s| s * 1000),
        art: (covers.as_array().into_iter().flatten())
            .max_by_key(|c| c["width"].as_u64())
            .and_then(|c| c["url"].as_str())
            .map(big_cover),
    };
    Some((track, left_out))
}

/// The words of a text of YouTube's.
fn text(text: &Value) -> String {
    (text["runs"].as_array().into_iter().flatten())
        .filter_map(|run| run["text"].as_str())
        .collect()
}

/// "3:36" or "1:02:03" in seconds.
fn seconds(length: &str) -> Option<u64> {
    (length.split(':')).try_fold(0, |sum, part| Some(sum * 60 + part.parse::<u64>().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(name: &str) -> Value {
        let text = match name {
            "playlist" => include_str!("samples/playlist.json"),
            "next" => include_str!("samples/playlist_next.json"),
            "album" => include_str!("samples/playlist_album.json"),
            "private" => include_str!("samples/playlist_private.json"),
            _ => panic!("{name}"),
        };
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn a_playlists_link_names_it_wherever_it_was_copied() {
        for url in [
            "https://www.youtube.com/playlist?list=PLabc-_123",
            "https://music.youtube.com/playlist?list=PLabc-_123&si=x",
            "https://m.youtube.com/playlist?si=x&list=PLabc-_123",
            "https://youtube.com/watch?list=PLabc-_123",
        ] {
            assert_eq!(
                link(url),
                Some(PlaylistLink::Playlist("PLabc-_123".into())),
                "{url}"
            );
        }
        for url in [
            "https://www.youtube.com/watch?v=h6vj8Ryu0LI",
            "https://youtu.be/h6vj8Ryu0LI?si=x",
            "https://www.youtube.com/playlist",
            "https://www.youtube.com/playlist?list=",
            "https://www.youtube.com/playlist?list=PL/../x",
            "https://example.org/playlist?list=PLabc",
            "PLabc",
        ] {
            assert_eq!(link(url), None, "{url}");
        }
    }

    #[test]
    fn a_songs_link_stays_the_song_and_offers_its_playlist() {
        let of = |url: &str| match link(url) {
            Some(PlaylistLink::Song { link, playlist }) => (link, playlist),
            other => panic!("{url}: {other:?}"),
        };
        let playlist = Some("https://music.youtube.com/playlist?list=PLabc".to_owned());
        assert_eq!(
            of("https://www.youtube.com/watch?v=h6vj8Ryu0LI&list=PLabc&index=4&t=9"),
            (
                "https://www.youtube.com/watch?v=h6vj8Ryu0LI&t=9".into(),
                playlist.clone()
            )
        );
        assert_eq!(
            of("https://youtu.be/h6vj8Ryu0LI?list=PLabc"),
            ("https://youtu.be/h6vj8Ryu0LI".into(), playlist)
        );
        // A mix made up for one listener, and lists only their owner sees.
        for list in ["RDAMVMh6vj8Ryu0LI", "RDh6vj8Ryu0LI", "WL", "LL", "LM"] {
            let url = format!("https://music.youtube.com/watch?v=h6vj8Ryu0LI&list={list}");
            assert_eq!(
                of(&url),
                ("https://music.youtube.com/watch?v=h6vj8Ryu0LI".into(), None)
            );
        }
        // YouTube Music's own playlists are lists like any other.
        assert!(
            of("https://music.youtube.com/watch?v=h6vj8Ryu0LI&list=RDCLAK5uy_x")
                .1
                .is_some()
        );
    }

    #[test]
    fn every_page_is_read_in_order_with_what_is_left_out() {
        let mut asked = Vec::new();
        let found = read("PLsample", |token| {
            asked.push(token.map(str::to_owned));
            Ok(sample(if token.is_none() { "playlist" } else { "next" }))
        })
        .unwrap();
        // Not the "RELATED" continuation, which is of other playlists.
        assert_eq!(asked, [None, Some("TOKEN2".to_owned())]);
        assert_eq!((&*found.id, &*found.name), ("PLsample", "Road Trip"));
        let songs: Vec<_> = (found.songs.iter())
            .map(|(t, out)| (&*t.id, &*t.title, &*t.artist, t.album.as_deref(), *out))
            .collect();
        assert_eq!(
            songs,
            [
                (
                    "3tPdWByDZqs",
                    "White Lies (feat. G Herbo)",
                    "FattMack",
                    Some("White Lies"),
                    None
                ),
                (
                    "iakwYCP3ASg",
                    "Okay",
                    "Lil Baby, Lil Durk",
                    Some("The Voice of the Heroes"),
                    None
                ),
                (
                    "sy1ZZnZXggY",
                    "Moneybagg Yo - Right Now",
                    "TehBraves",
                    None,
                    None
                ),
                (
                    "jwM12p0CCW4",
                    "Make tha Trap Say Aye",
                    "OJ Da Juiceman",
                    Some("The Otha Side of the Trap"),
                    Some(UNAVAILABLE)
                ),
                (
                    "-nPItP-QNYY",
                    "Get Away",
                    "Young Dolph",
                    Some("Paper Route Frank"),
                    None
                ),
                // In it twice.
                (
                    "3tPdWByDZqs",
                    "White Lies (feat. G Herbo)",
                    "FattMack",
                    Some("White Lies"),
                    None
                ),
            ]
        );
        let first = &found.songs[0].0;
        assert_eq!(first.duration_ms, Some(169_000));
        let art = first.art.as_deref().unwrap();
        assert!(art.ends_with("=w1200-h1200-l90-rj"), "{art}");
        assert_eq!(found.hidden, 3, "YouTube counts 9 and lists 6");
    }

    #[test]
    fn an_albums_playlist_has_no_name_of_its_own_so_takes_the_albums() {
        let found = read("OLAK5uy_x", |_| Ok(sample("album"))).unwrap();
        assert_eq!((&*found.name, found.hidden), ("Rausch (Deluxe)", 0));
        assert_eq!(found.songs.len(), 2);
    }

    #[test]
    fn a_private_playlist_says_what_to_do() {
        let why = read("PLsample", |_| Ok(sample("private"))).unwrap_err();
        assert!(why.contains("Unlisted or Public"), "{why}");
        for own in ["LM", "LL", "WL"] {
            let why = read(own, |_| panic!("asked")).unwrap_err();
            assert_eq!(why, OWN);
        }
    }

    #[test]
    fn a_page_that_fails_or_changed_is_an_error_never_a_short_playlist() {
        let page = |token: Option<&str>, next: Result<Value, String>| match token {
            None => Ok(sample("playlist")),
            Some(_) => next,
        };
        let fails = read("PLsample", |t| page(t, Err("offline".into())));
        assert_eq!(fails, Err("offline".into()));
        let changed = read("PLsample", |t| page(t, Ok(serde_json::json!({"new": 1}))));
        assert_eq!(changed, Err(CHANGED.into()));
        let changed = read("PLsample", |_| Ok(serde_json::json!({"contents": {}})));
        assert_eq!(changed, Err(CHANGED.into()));
        // A page naming itself as the next one.
        let mut asked = 0;
        let endless = read("PLsample", |_| {
            asked += 1;
            Ok(sample("playlist"))
        });
        assert!(endless.is_err() && asked <= PAGES);
    }

    /// Reads YouTube for real: `cargo test -p sources -- --ignored playlist`.
    #[test]
    #[ignore = "reaches YouTube Music"]
    fn a_long_playlist_is_read_whole() {
        use crate::Source;
        let youtube = crate::YouTube::new(std::env::temp_dir().join("motif-yt-list"));
        for id in [
            "PL5dDx681T4bR7ZF1IuWzOv1omlRbE7PiJ",
            "PLbZIPy20-1pN7mqjckepWF78ndb6ci_qi",
        ] {
            let since = std::time::Instant::now();
            let found = youtube.playlist(id, None).unwrap();
            let out = found.songs.iter().filter(|s| s.1.is_some()).count();
            println!(
                "{}: {} songs, {out} left out, {} hidden, {:?}",
                found.name,
                found.songs.len(),
                found.hidden,
                since.elapsed()
            );
            assert!(found.songs.len() > 100, "more than a page");
            assert!(found.songs.iter().all(|(t, _)| t.duration_ms.is_some()));
        }
        let none = youtube.playlist("PLnotarealplaylistidxxxxxxxxxxxxxxx", None);
        assert_eq!(none, Err(HIDDEN.into()));
    }
}
