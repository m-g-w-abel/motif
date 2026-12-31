//! Album pages online (#378): an album's editions and track list from
//! MusicBrainz, each song with the source that streams it; where
//! MusicBrainz lacks the album, a source's track list.

use protocol::{AlbumPage, AlbumPageTrack, Edition, SourceRef, StreamedSong};
use serde_json::Value;

use crate::{
    Sources,
    online::{COVER_ART, core, credit, list, overlaps, text, title_key},
};

impl Sources {
    /// Album `title` by `artist`: MusicBrainz release group `group` if
    /// given, else the one of that title and artist; its release `edition`
    /// if given, else the first of `owned` (the releases the library's songs
    /// are tagged with) it has, else its most common. Its songs play as
    /// [`Sources::album_online`] finds them. Blocks on the network.
    pub fn album_page(
        &self,
        artist: &str,
        title: &str,
        group: Option<&str>,
        edition: Option<&str>,
        owned: &[String],
        on: &[SourceRef],
    ) -> AlbumPage {
        let mut page = AlbumPage {
            title: title.to_owned(),
            artist: artist.to_owned(),
            ..Default::default()
        };
        let found = match group {
            Some(group) => Ok(Some(group.to_owned())),
            // Its songs are its own, whatever record goes by its title.
            None if self.only_itself(on) => Ok(None),
            None => self.group_of(artist, title),
        };
        match found {
            Ok(Some(group)) => {
                if let Err(why) = self.musicbrainz_album(&mut page, &group, edition, owned) {
                    page.failed = Some(why);
                }
            }
            Ok(None) => {}
            Err(why) => page.failed = Some(why),
        }
        let streamed = (self.album_online(&page.artist, &page.title, on)).unwrap_or_else(|why| {
            page.source_failed = Some(why);
            Vec::new()
        });
        if page.tracks.is_empty() {
            // MusicBrainz lacks it: the source's track list as it is.
            page.tracks = (streamed.into_iter())
                .map(|song| AlbumPageTrack {
                    title: song.track.title.clone().unwrap_or_default(),
                    artist: song.track.artist.clone().unwrap_or_default(),
                    duration_ms: song.track.duration_ms,
                    disc: 1,
                    no: song.track_no.unwrap_or_default(),
                    musicbrainz: None,
                    plays: Some(song),
                })
                .collect();
        } else {
            plays(&mut page, streamed);
        }
        if page.art.is_none() {
            page.art = (page.tracks.iter()).find_map(|t| t.plays.as_ref()?.track.art.clone());
        }
        page
    }

    /// The MusicBrainz release group of `title` by `artist`, if it has one.
    fn group_of(&self, artist: &str, title: &str) -> Result<Option<String>, String> {
        let quoted = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let query = format!(
            "releasegroup:\"{}\" AND artist:\"{}\"",
            quoted(title),
            quoted(artist)
        );
        let found =
            (self.0.musicbrainz).ask("release-group", &[("query", &query), ("limit", "10")])?;
        Ok(list(&found, "release-groups")
            .find(|g| core(&text(g, "title")) == core(title) && overlaps(&credit(g).names, artist))
            .map(|g| text(g, "id")))
    }

    /// Fills `page` with release group `group`'s editions and the chosen
    /// one's tracks.
    fn musicbrainz_album(
        &self,
        page: &mut AlbumPage,
        group: &str,
        edition: Option<&str>,
        owned: &[String],
    ) -> Result<(), String> {
        let musicbrainz = &self.0.musicbrainz;
        page.musicbrainz = Some(group.to_owned());
        page.art = Some(self.art_key(format!("{COVER_ART}release-group/{group}/front-500")));
        // shortcut: the first 100 editions; an album reissued more than that misses the rest.
        let found = musicbrainz.ask(
            "release",
            &[("release-group", group), ("inc", "media"), ("limit", "100")],
        )?;
        page.editions = list(&found, "releases").map(edition_of).collect();
        // Earliest first, a year alone after that year's dated ones; undated ones last.
        let when = |e: &Edition| (e.date.is_empty(), format!("{:9<10}", e.date));
        page.editions.sort_by_key(when);
        let Some(chosen) = pick(&page.editions, edition, owned) else {
            return Ok(());
        };
        page.edition = Some(chosen.clone());
        let release = musicbrainz.ask(
            &format!("release/{chosen}"),
            &[("inc", "recordings+artist-credits+release-groups")],
        )?;
        let shown = credit(&release).shown;
        if !shown.is_empty() {
            page.artist = shown;
        }
        let group = &release["release-group"];
        let title = text(group, "title");
        if !title.is_empty() {
            page.title = title;
        }
        page.year = text(group, "first-release-date")
            .get(..4)
            .and_then(|y| y.parse().ok());
        for medium in list(&release, "media") {
            let disc = medium["position"].as_u64().unwrap_or(1) as u32;
            for track in list(medium, "tracks") {
                let by = credit(track).shown;
                page.tracks.push(AlbumPageTrack {
                    title: text(track, "title"),
                    artist: if by.is_empty() {
                        page.artist.clone()
                    } else {
                        by
                    },
                    duration_ms: track["length"].as_u64(),
                    disc,
                    no: track["position"].as_u64().unwrap_or_default() as u32,
                    musicbrainz: track["recording"]["id"].as_str().map(Into::into),
                    plays: None,
                });
            }
        }
        Ok(())
    }
}

fn edition_of(release: &Value) -> Edition {
    let media: Vec<_> = list(release, "media").collect();
    let mut formats: Vec<(String, usize)> = Vec::new();
    for medium in &media {
        let format = text(medium, "format");
        let format = if format.is_empty() {
            "Unknown".to_owned()
        } else {
            format
        };
        match formats.iter_mut().find(|(f, _)| *f == format) {
            Some((_, n)) => *n += 1,
            None => formats.push((format, 1)),
        }
    }
    let format = (formats.into_iter())
        .map(|(f, n)| if n > 1 { format!("{n}×{f}") } else { f })
        .collect::<Vec<_>>()
        .join(" + ");
    let about = text(release, "disambiguation");
    let country = text(release, "country");
    Edition {
        id: text(release, "id"),
        title: text(release, "title"),
        date: text(release, "date"),
        country: (!country.is_empty()).then_some(country),
        format,
        tracks: media
            .iter()
            .filter_map(|m| m["track-count"].as_u64())
            .sum::<u64>() as u32,
        about: (!about.is_empty()).then_some(about),
    }
}

/// The edition to show: `asked` if it is one, else the first of `owned`,
/// else the earliest with the track count most editions share (the
/// smaller where as many do).
fn pick(editions: &[Edition], asked: Option<&str>, owned: &[String]) -> Option<String> {
    let has = |id: &str| editions.iter().any(|e| e.id == id);
    if let Some(asked) = asked.filter(|a| has(a)) {
        return Some(asked.to_owned());
    }
    if let Some(owned) = owned.iter().find(|o| has(o)) {
        return Some(owned.clone());
    }
    let mut tally: Vec<(u32, usize)> = Vec::new();
    for e in editions {
        match tally.iter_mut().find(|(c, _)| *c == e.tracks) {
            Some((_, n)) => *n += 1,
            None => tally.push((e.tracks, 1)),
        }
    }
    let (count, _) = (tally.into_iter()).max_by_key(|(c, n)| (*n, std::cmp::Reverse(*c)))?;
    editions
        .iter()
        .find(|e| e.tracks == count)
        .map(|e| e.id.clone())
}

/// Gives each of `page`'s tracks the song of `streamed` of its title (as
/// [`title_key`] has it), else the one in its place of about its length;
/// each song once, named, numbered and pictured as the page has it.
fn plays(page: &mut AlbumPage, mut streamed: Vec<StreamedSong>) {
    let mut found: Vec<Option<StreamedSong>> = vec![None; page.tracks.len()];
    for (track, found) in page.tracks.iter().zip(&mut found) {
        let key = title_key(&track.title);
        let at = streamed
            .iter()
            .position(|s| title_key(s.track.title.as_deref().unwrap_or_default()) == key);
        *found = at.map(|at| streamed.remove(at));
    }
    for (track, found) in page.tracks.iter().zip(&mut found) {
        if found.is_some() {
            continue;
        }
        let at = streamed.iter().position(|s| {
            s.track_no == Some(track.no)
                && matches!((s.track.duration_ms, track.duration_ms), (Some(a), Some(b)) if a.abs_diff(b) <= 3000)
        });
        *found = at.map(|at| streamed.remove(at));
    }
    for (track, found) in page.tracks.iter_mut().zip(found) {
        let Some(mut song) = found else { continue };
        song.track.title = Some(track.title.clone());
        song.track.album = Some(page.title.clone());
        song.track.keys.musicbrainz_recording = track.musicbrainz.clone();
        // An album's songs on a source may have no picture of their own: the album's cover shows (and is kept, added).
        if song.track.art.is_none() {
            song.track.art = page.art.clone();
        }
        song.album_artist = Some(page.artist.clone());
        song.track_no = Some(track.no);
        track.plays = Some(song);
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, sync::Arc};

    use serde_json::json;

    use super::*;
    use crate::{
        Item,
        online::tests::{Fake, album, answer, at, host, musicbrainz, song},
    };

    fn release(id: &str, date: &str, country: &str, media: Value) -> Value {
        json!({"id": id, "title": "Hits", "date": date, "country": country, "media": media})
    }

    /// Band's "Hits" on MusicBrainz: three 2-song editions and a 3-song deluxe.
    fn hits() -> Vec<(&'static str, Value)> {
        let track = |no: u32, title: &str, rec: &str| {
            json!({"position": no, "title": title, "length": 100_000 + no * 1000,
                "recording": {"id": rec}})
        };
        let lookup = |tracks: Vec<Value>| {
            json!({"title": "Hits",
                "artist-credit": [{"name": "Band", "artist": {"id": "a-band", "name": "Band"}}],
                "release-group": {"id": "rg-hits", "title": "Hits", "first-release-date": "1999-05-01"},
                "media": [{"position": 1, "format": "CD", "tracks": tracks}]})
        };
        vec![
            (
                "release-group?",
                json!({"release-groups": [
                    {"id": "rg-other", "title": "Hits", "artist-credit": [{"name": "Someone Else", "artist": {"name": "Someone Else"}}]},
                    {"id": "rg-hits", "title": "Hits", "artist-credit": [{"name": "Band", "artist": {"name": "Band"}}]},
                ]}),
            ),
            (
                "release?release-group=rg-hits",
                json!({"releases": [
                    release("rel-deluxe", "2009", "XW", json!([{"format": "CD", "track-count": 2}, {"format": "CD", "track-count": 1}])),
                    release("rel-us", "1999-06-01", "US", json!([{"format": "CD", "track-count": 2}])),
                    release("rel-uk", "1999-05-01", "GB", json!([{"format": "Vinyl", "track-count": 2}])),
                    release("rel-jp", "", "JP", json!([{"format": "CD", "track-count": 2}])),
                    // Only the year known: after that year's dated ones.
                    release("rel-ca", "1999", "CA", json!([{"format": "Cassette", "track-count": 2}])),
                ]}),
            ),
            (
                "release/rel-uk?",
                lookup(vec![track(1, "One", "rec-1"), track(2, "Two", "rec-2")]),
            ),
            (
                "release/rel-deluxe?",
                lookup(vec![
                    track(1, "One", "rec-1"),
                    track(2, "Two", "rec-2"),
                    track(3, "Three (Demo)", "rec-3"),
                ]),
            ),
        ]
    }

    /// A source with Band's Hits, songs out of order and one MusicBrainz lacks.
    fn source() -> Arc<Fake> {
        Arc::new(Fake {
            id: "direct",
            answers: HashMap::from([answer(
                "Band Hits",
                vec![Item::Album(album("al", "Hits", "Band", vec![]))],
            )]),
            albums: HashMap::from([(
                "al".to_owned(),
                album(
                    "al",
                    "Hits",
                    "Band",
                    vec![
                        song("t2", "TWO", "Band", 101.0),
                        song("t1", "One", "Band", 100.0),
                        song("tx", "Bonus", "Band", 50.0),
                    ],
                ),
            )]),
            ..Default::default()
        })
    }

    fn tracks(page: &AlbumPage) -> Vec<(u32, u32, &str, Option<&str>)> {
        (page.tracks.iter())
            .map(|t| {
                (
                    t.disc,
                    t.no,
                    t.title.as_str(),
                    t.plays.as_ref().map(|p| p.track.id.as_str()),
                )
            })
            .collect()
    }

    #[test]
    fn an_album_shows_its_most_common_edition_earliest_with_what_streams_each_song() {
        let (musicbrainz, log) = musicbrainz(&hits(), 0, 1);
        let sources = host(&[source()], musicbrainz);
        let page = sources.album_page("band", "hits", None, None, &[], &[]);
        assert_eq!(page.musicbrainz.as_deref(), Some("rg-hits"));
        assert_eq!(
            (page.title.as_str(), page.artist.as_str(), page.year),
            ("Hits", "Band", Some(1999))
        );
        let editions: Vec<_> = page
            .editions
            .iter()
            .map(|e| (e.id.as_str(), e.format.as_str(), e.tracks))
            .collect();
        assert_eq!(
            editions,
            [
                ("rel-uk", "Vinyl", 2),
                ("rel-us", "CD", 2),
                ("rel-ca", "Cassette", 2),
                ("rel-deluxe", "2×CD", 3),
                ("rel-jp", "CD", 2)
            ]
        );
        assert_eq!(page.edition.as_deref(), Some("rel-uk"));
        assert_eq!(
            tracks(&page),
            [(1, 1, "One", Some("t1")), (1, 2, "Two", Some("t2"))]
        );
        // Named, numbered and keyed as MusicBrainz has it, so added it joins the album.
        let two = page.tracks[1].plays.as_ref().unwrap();
        assert_eq!(
            (
                two.track.title.as_deref(),
                two.track.album.as_deref(),
                two.album_artist.as_deref(),
                two.track_no
            ),
            (Some("Two"), Some("Hits"), Some("Band"), Some(2))
        );
        assert_eq!(
            two.track.keys.musicbrainz_recording.as_deref(),
            Some("rec-2")
        );
        assert!(page.art.is_some());
        assert!(page.failed.is_none());
        assert!(
            !log.lock()
                .unwrap()
                .iter()
                .any(|(_, url)| url.contains("rg-other"))
        );
    }

    #[test]
    fn the_edition_asked_for_else_the_libraries_shows_and_a_song_no_source_has_plays_nothing() {
        let (musicbrainz, _) = musicbrainz(&hits(), 0, 1);
        let sources = host(&[source()], musicbrainz);
        let owned = ["rel-elsewhere".to_owned(), "rel-deluxe".to_owned()];
        let page = sources.album_page("Band", "Hits", Some("rg-hits"), None, &owned, &[]);
        assert_eq!(page.edition.as_deref(), Some("rel-deluxe"));
        assert_eq!(
            tracks(&page),
            [
                (1, 1, "One", Some("t1")),
                (1, 2, "Two", Some("t2")),
                (1, 3, "Three (Demo)", None)
            ]
        );
        let page = sources.album_page("Band", "Hits", Some("rg-hits"), Some("rel-uk"), &owned, &[]);
        assert_eq!(page.edition.as_deref(), Some("rel-uk"));
        assert_eq!(page.tracks.len(), 2);
        // An edition it doesn't have is the default.
        let page = sources.album_page("Band", "Hits", Some("rg-hits"), Some("rel-gone"), &[], &[]);
        assert_eq!(page.edition.as_deref(), Some("rel-uk"));
    }

    /// In the Aeroplane Over the Sea as MusicBrainz (title, length) and YouTube Music (title, length) have it.
    const AEROPLANE: [(&str, u64, &str, u64); 6] = [
        (
            "The King of Carrot Flowers, Pt. One",
            120_426,
            "King of Carrot Flowers Pt. 1",
            121_000,
        ),
        (
            "The King of Carrot Flowers, Pts. Two & Three",
            186_280,
            "King of Carrot Flowers Pts. 2 & 3",
            187_000,
        ),
        ("Two\u{2010}Headed Boy", 266_106, "Two-Headed Boy", 267_000),
        ("[untitled]", 136_026, "[untitled]", 137_000),
        // Named alike nowhere: the same place and length.
        ("Ghost (Remix)", 248_573, "A Spirit", 249_000),
        (
            "Two\u{2010}Headed Boy, Pt. Two",
            313_973,
            "Two-Headed Boy Pt. 2",
            314_000,
        ),
    ];

    #[test]
    fn a_song_is_matched_however_the_source_spells_its_part_and_else_by_place_and_length() {
        let mut page = AlbumPage {
            title: "In the Aeroplane Over the Sea".into(),
            artist: "Neutral Milk Hotel".into(),
            ..Default::default()
        };
        page.tracks = (AEROPLANE.iter().enumerate())
            .map(|(i, (title, ms, _, _))| AlbumPageTrack {
                title: (*title).into(),
                duration_ms: Some(*ms),
                disc: 1,
                no: i as u32 + 1,
                ..Default::default()
            })
            .collect();
        let streamed = (AEROPLANE.iter().enumerate())
            .map(|(i, (_, _, title, ms))| StreamedSong {
                track: protocol::TrackRef {
                    source: "yt".into(),
                    id: format!("y{}", i + 1),
                    title: Some((*title).into()),
                    duration_ms: Some(*ms),
                    ..Default::default()
                },
                album_artist: None,
                track_no: Some(i as u32 + 1),
            })
            // The source lists them in another order.
            .rev()
            .collect();
        plays(&mut page, streamed);
        let got: Vec<_> = (page.tracks.iter())
            .map(|t| t.plays.as_ref().map(|p| p.track.id.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                Some("y1"),
                Some("y2"),
                Some("y3"),
                Some("y4"),
                Some("y5"),
                Some("y6")
            ]
        );
    }

    #[test]
    fn songs_of_another_length_in_that_place_are_not_taken_for_each_other() {
        let mut page = AlbumPage {
            tracks: vec![AlbumPageTrack {
                title: "Intro".into(),
                duration_ms: Some(60_000),
                no: 1,
                ..Default::default()
            }],
            ..Default::default()
        };
        let other = StreamedSong {
            track: protocol::TrackRef {
                id: "y1".into(),
                title: Some("Outro".into()),
                duration_ms: Some(200_000),
                ..Default::default()
            },
            album_artist: None,
            track_no: Some(1),
        };
        plays(&mut page, vec![other]);
        assert!(page.tracks[0].plays.is_none());
    }

    #[test]
    fn a_streamed_song_without_a_picture_has_the_albums_cover() {
        let (musicbrainz, _) = musicbrainz(&hits(), 0, 1);
        let sources = host(&[source()], musicbrainz);
        let page = sources.album_page("Band", "Hits", None, None, &[], &[]);
        let art: Vec<_> = (page.tracks.iter())
            .map(|t| t.plays.as_ref().unwrap().track.art.clone())
            .collect();
        assert_eq!(art, [page.art.clone(), page.art.clone()]);
    }

    #[test]
    fn a_page_plays_from_where_the_album_is_known_to_be() {
        let mut fake = Arc::into_inner(source()).unwrap();
        fake.answers.clear();
        let sources = host(&[Arc::new(fake)], musicbrainz(&hits(), 0, 1).0);
        let page = |on: &[SourceRef]| sources.album_page("Band", "Hits", None, None, &[], on);
        let nowhere = page(&[]);
        assert_eq!(tracks(&nowhere), [(1, 1, "One", None), (1, 2, "Two", None)]);
        assert!(nowhere.source_failed.is_none());
        assert_eq!(
            tracks(&page(&[at("direct", "al")])),
            [(1, 1, "One", Some("t1")), (1, 2, "Two", Some("t2"))]
        );
    }

    #[test]
    fn a_page_says_a_source_couldnt_be_asked() {
        let mut fake = Arc::into_inner(source()).unwrap();
        fake.down = true;
        let sources = host(&[Arc::new(fake)], musicbrainz(&hits(), 0, 1).0);
        let page = sources.album_page("Band", "Hits", None, None, &[], &[]);
        assert_eq!(page.tracks.len(), 2);
        assert_eq!(page.source_failed.as_deref(), Some("Fake: offline"));
        assert!(page.failed.is_none(), "MusicBrainz answered");
    }

    #[test]
    fn an_album_musicbrainz_lacks_is_the_sources_track_list() {
        let (musicbrainz, _) = musicbrainz(&[], 0, 1);
        let sources = host(&[source()], musicbrainz);
        let page = sources.album_page("Band", "Hits", None, None, &[], &[]);
        assert_eq!((page.musicbrainz.as_ref(), page.editions.len()), (None, 0));
        assert_eq!(
            tracks(&page),
            [
                (1, 1, "TWO", Some("t2")),
                (1, 2, "One", Some("t1")),
                (1, 3, "Bonus", Some("tx"))
            ]
        );
        assert!(page.failed.is_none());
    }

    #[test]
    fn musicbrainz_unreachable_still_shows_the_source_and_says_why() {
        let sources = host(&[source()], crate::MusicBrainz::offline());
        let page = sources.album_page("Band", "Hits", Some("rg-hits"), None, &[], &[]);
        assert_eq!(page.failed.as_deref(), Some("offline"));
        assert_eq!(page.tracks.len(), 3);
    }
}
