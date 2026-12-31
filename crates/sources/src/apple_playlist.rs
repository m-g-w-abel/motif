//! Apple Music playlists by link, read from the playlist's public web page.
//! Apple Music is no source: nothing of it plays here, so each song is looked
//! for on the sources that do ([`crate::online`]).
//!
//! The page carries its data as JSON, at most 300 songs of it. The rest is
//! only on an API that wants Apple's own web player's token, which Motif
//! leaves alone: a longer playlist is read as far as the page goes, and says so.

use std::{io::Read, sync::OnceLock};

use reqwest::{Url, blocking::Client, redirect};
use serde_json::Value;

use crate::online::client_builder;

/// Whose playlists these are, in the imported ones' ids: never change it.
pub(crate) const ID: &str = "apple-music";
const HOST: &str = "music.apple.com";
/// The most read of a page: 300 songs take under 2 MB.
const MAX_PAGE: u64 = 10 << 20;

pub(crate) const CHANGED: &str = "Apple Music's page isn't as Motif knows it: it may have changed, and an update of Motif may fix it";
const HIDDEN: &str = "Apple Music shows no playlist at this link. If it is yours, share it (Share → Copy Link) and paste that link; if not, check the link";
const EMPTY: &str = "Apple Music shows no songs in this playlist";

/// A playlist as its page lists it.
#[derive(Debug, PartialEq)]
pub(crate) struct Listing {
    pub id: String,
    pub name: String,
    pub songs: Vec<Song>,
    /// Songs the page counts but doesn't list.
    pub hidden: u32,
    /// The playlist goes on after `songs`, for the page doesn't say how long.
    pub cut: bool,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Song {
    /// Apple's own.
    pub id: String,
    pub title: String,
    /// All of them, as shown.
    pub artist: String,
    /// Each one.
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
}

/// The address of the page of the playlist `link` names, if it is one of
/// Apple Music's: rebuilt from its parts, so nothing else of `link` is kept.
pub(crate) fn link(link: &str) -> Option<String> {
    let url = Url::parse(link).ok()?;
    let web = matches!(url.scheme(), "https" | "http") && url.port().is_none();
    if !web || url.host_str() != Some(HOST) {
        return None;
    }
    let parts: Vec<_> = url.path_segments()?.filter(|p| !p.is_empty()).collect();
    let at = parts.iter().take(2).position(|p| *p == "playlist")?;
    let id = *parts[at + 1..].last()?;
    if parts[0] == "library" {
        return Some(format!("https://{HOST}/library/playlist/"));
    }
    let safe = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    let rest = id.strip_prefix("pl.")?;
    if rest.is_empty() || !rest.bytes().all(safe) {
        return None;
    }
    // Any country shows it; without one Apple picks this too.
    let country = (parts[0].len() == 2 && at == 1).then_some(parts[0]);
    let country = country.filter(|c| c.bytes().all(|b| b.is_ascii_alphabetic()));
    let country = country.unwrap_or("us");
    Some(format!("https://{HOST}/{country}/playlist/{id}"))
}

fn trusted(url: &Url) -> bool {
    url.scheme() == "https" && url.host_str() == Some(HOST) && url.port().is_none()
}

/// The page at `url`, asking no site but Apple Music's.
pub(crate) fn fetch(url: &str) -> Result<String, String> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    let url = Url::parse(url).map_err(|e| e.to_string())?;
    // In its owner's own library: anyone else is sent to the front page.
    if !trusted(&url) || url.path().starts_with("/library/") {
        return Err(HIDDEN.into());
    }
    let client = CLIENT.get_or_init(|| {
        // An address without the playlist's name in it is sent to the one with.
        let on = redirect::Policy::custom(|to| match trusted(to.url()) {
            true if to.previous().len() < 5 => to.follow(),
            _ => to.error("led away from Apple Music"),
        });
        let client = client_builder().redirect(on).build();
        client.map_err(|e| e.to_string())
    });
    let failed = |why: String| format!("Apple Music didn't answer: {why}");
    let response = (client.as_ref()?.get(url).send()).map_err(|e| failed(e.to_string()))?;
    let status = response.status();
    if matches!(status.as_u16(), 404 | 410) {
        return Err(HIDDEN.into());
    }
    if !status.is_success() {
        return Err(failed(status.to_string()));
    }
    let mut page = String::new();
    // One over the limit is cut short, and so isn't as known.
    let read = response.take(MAX_PAGE).read_to_string(&mut page);
    read.map_err(|e| failed(e.to_string()))?;
    Ok(page)
}

/// The playlist in the `page` of [`link`]'s address.
pub(crate) fn read(page: &str) -> Result<Listing, String> {
    listing(page).ok_or(CHANGED)?.map_err(Into::into)
}

/// `None` where the page isn't as known.
fn listing(page: &str) -> Option<Result<Listing, &'static str>> {
    let (_, data) = page.split_once(r#"id="serialized-server-data""#)?;
    let (data, _) = data.split_once('>')?.1.split_once("</script>")?;
    let data: Value = serde_json::from_str(data).ok()?;
    let data = &data["data"][0]["data"];
    let sections = data["sections"].as_array()?;
    let items = |kind: &str| {
        let section = sections.iter().find(|s| s["itemKind"] == kind)?;
        section["items"].as_array()
    };
    let header = items("containerDetailHeaderLockup")?.first()?;
    let songs = items("trackLockup")?.iter().map(song);
    let songs: Vec<_> = songs.collect::<Option<_>>()?;
    if songs.is_empty() {
        return Some(Err(EMPTY));
    }
    let cut = !data["nextIntent"].is_null();
    let count = (page.split_once(r#""music:song_count""#))
        .and_then(|(_, tag)| tag.split_once('>')?.0.split('"').nth(1)?.parse().ok())
        .unwrap_or(songs.len());
    Some(Ok(Listing {
        id: id(header)?,
        name: header["title"].as_str()?.trim().to_owned(),
        hidden: count.saturating_sub(songs.len()) as u32,
        songs,
        cut,
    }))
}

fn id(item: &Value) -> Option<String> {
    let id = item["contentDescriptor"]["identifiers"]["storeAdamID"].as_str()?;
    (!id.is_empty()).then(|| id.to_owned())
}

fn song(item: &Value) -> Option<Song> {
    let titles = |links: &str| -> Vec<String> {
        (item[links].as_array().into_iter().flatten())
            .filter_map(|link| Some(link["title"].as_str()?.to_owned()))
            .collect()
    };
    Some(Song {
        id: id(item)?,
        title: item["title"].as_str()?.to_owned(),
        artist: item["artistName"].as_str()?.to_owned(),
        artists: titles("subtitleLinks"),
        album: titles("tertiaryLinks").into_iter().next(),
        duration_ms: item["duration"].as_u64(),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::json;

    use super::*;

    /// A playlist's page as Apple's are, listing `songs` (id, title, artists,
    /// seconds) and counting `count`.
    pub(crate) fn page(songs: &[(&str, &str, &[&str], u64)], count: usize, more: bool) -> String {
        let items: Vec<_> = (songs.iter())
            .map(|(id, title, artists, seconds)| {
                let links: Vec<_> = artists.iter().map(|a| json!({"title": a})).collect();
                json!({
                    "title": title, "artistName": artists.join(" & "), "duration": seconds * 1000,
                    "subtitleLinks": links, "tertiaryLinks": [{"title": "Hits"}],
                    "contentDescriptor": {"kind": "song", "identifiers": {"storeAdamID": id}},
                })
            })
            .collect();
        let mut data = json!({"data": [{"data": {"sections": [
            {"itemKind": "containerDetailHeaderLockup", "items": [{
                "title": "Trip", "subtitleLinks": [{"title": "Some One"}],
                "contentDescriptor": {"kind": "playlist", "identifiers": {"storeAdamID": "pl.u-abc"}},
            }]},
            {"itemKind": "trackLockup", "items": items},
            {"itemKind": "bubbleLockup", "items": [{"title": "Band"}]},
        ]}}]});
        if more {
            data["data"][0]["data"]["nextIntent"] = json!({"url": "/v1/x?offset=300"});
        }
        format!(
            r#"<html><head><meta property="og:title" content="Trip by Some One on Apple Music">
            <meta property="music:song_count" content="{count}"></head><body>
            <script type="application/json" id="serialized-server-data">{data}</script></body></html>"#
        )
    }

    #[test]
    fn a_playlists_link_names_its_page_wherever_it_was_copied() {
        for (given, page) in [
            (
                "https://music.apple.com/gb/playlist/my-trip/pl.u-abC1",
                "gb/playlist/pl.u-abC1",
            ),
            (
                "https://music.apple.com/gb/playlist/pl.u-abC1",
                "gb/playlist/pl.u-abC1",
            ),
            (
                "https://music.apple.com/playlist/my-trip/pl.u-abC1/",
                "us/playlist/pl.u-abC1",
            ),
            (
                "http://music.apple.com/de/playlist/%C3%BCber/pl.0f1?l=en&ls=1#x",
                "de/playlist/pl.0f1",
            ),
        ] {
            assert_eq!(
                link(given),
                Some(format!("https://music.apple.com/{page}")),
                "{given}"
            );
        }
        for other in [
            "https://music.apple.com/gb/album/hits/123?i=456",
            "https://music.apple.com/gb/song/one/456",
            "https://music.apple.com/gb/playlist/trip",
            "https://music.apple.com/gb/playlist/trip/pl.",
            "https://music.apple.com/gb/playlist/trip/pl.u-a%2F..%2Fb",
            "https://music.apple.com.example.org/gb/playlist/trip/pl.u-abC1",
            "https://example.org/gb/playlist/trip/pl.u-abC1",
            "https://music.apple.com:8443/gb/playlist/trip/pl.u-abC1",
            "ftp://music.apple.com/gb/playlist/trip/pl.u-abC1",
            "pl.u-abC1",
        ] {
            assert_eq!(link(other), None, "{other}");
        }
    }

    #[test]
    fn a_playlist_only_its_owner_sees_says_to_share_it() {
        let page = link("https://music.apple.com/library/playlist/p.aBc1").unwrap();
        // Told from the address: nothing is asked.
        assert_eq!(fetch(&page), Err(HIDDEN.into()));
    }

    #[test]
    fn a_redirect_leads_nowhere_but_apple_music() {
        let ok = |url: &str| trusted(&Url::parse(url).unwrap());
        assert!(ok("https://music.apple.com/us/playlist/trip/pl.u-abC1"));
        for url in [
            "http://music.apple.com/us/playlist/trip/pl.u-abC1",
            "https://music.apple.com:444/x",
            "https://apple.com/x",
            "https://127.0.0.1/x",
        ] {
            assert!(!ok(url), "{url}");
        }
    }

    #[test]
    fn a_page_gives_the_playlist_in_order_without_its_owners_name() {
        let found = read(&page(
            &[
                ("11", "One (feat. Two) [Mix]", &["Band"], 219),
                ("12", "Duet", &["Ann", "Bob"], 90),
                ("11", "One (feat. Two) [Mix]", &["Band"], 219),
            ],
            3,
            false,
        ))
        .unwrap();
        assert_eq!((&*found.id, &*found.name), ("pl.u-abc", "Trip"));
        assert_eq!((found.hidden, found.cut), (0, false));
        let ids: Vec<_> = found.songs.iter().map(|s| &*s.id).collect();
        assert_eq!(ids, ["11", "12", "11"]);
        assert_eq!(
            found.songs[1],
            Song {
                id: "12".into(),
                title: "Duet".into(),
                artist: "Ann & Bob".into(),
                artists: vec!["Ann".into(), "Bob".into()],
                album: Some("Hits".into()),
                duration_ms: Some(90_000),
            }
        );
    }

    #[test]
    fn songs_the_page_lacks_are_told_of() {
        let one: &[(&str, &str, &[&str], u64)] = &[("11", "One", &["Band"], 219)];
        assert_eq!(read(&page(one, 4, false)).unwrap().hidden, 3);
        // Where it goes on, the page's own count is of what it lists.
        let cut = read(&page(one, 1, true)).unwrap();
        assert!(cut.cut && cut.hidden == 0);
    }

    #[test]
    fn a_page_that_isnt_as_known_is_an_error_never_a_short_playlist() {
        let good = page(
            &[("11", "One", &["Band"], 219), ("12", "Two", &["Band"], 90)],
            2,
            false,
        );
        assert!(read(&good).is_ok());
        for bad in [
            "<html></html>".to_owned(),
            good.replace("serialized-server-data", "other"),
            good.replace("</script>", ""),
            good.replace("trackLockup", "songRow"),
            // One song without what it is known by.
            good.replace(r#""title":"Two""#, r#""name":"Two""#),
            good.replace(r#""storeAdamID":"12""#, r#""id":"12""#),
        ] {
            assert_eq!(read(&bad), Err(CHANGED.into()), "{bad}");
        }
        assert_eq!(read(&page(&[], 0, false)), Err(EMPTY.into()));
    }
}
