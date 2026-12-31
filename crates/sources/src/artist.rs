//! Artist pages online (#377): who the artist is on MusicBrainz (the one
//! picked for the name, else the one their songs' tags name, else the one
//! of that name), their picture and description from Wikidata, their
//! releases from MusicBrainz, and each source's artist page for what plays,
//! their popular songs and, where MusicBrainz lacks them, the rest.

use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use protocol::{ArtistOnline, OnlineArtist, OnlineAt, OnlineRelease, OnlineSong, ReleaseSection};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Item, Sources, Track,
    online::{COVER_ART, aliases, core, list, norm, text, title_key},
};

/// Pages of 100 releases read; enough for all but the most reissued.
// shortcut: an artist with more than 300 releases misses the rest; page on if that shows up.
const PAGES: u64 = 3;
/// How old a kept page gets before it is looked up anew (while it shows).
const KEEP: Duration = Duration::from_secs(3 * 24 * 3600);
/// Kept pages being looked up anew, so a page is asked for once at a time.
static REFRESHING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
/// Popular songs shown.
const POPULAR: usize = 10;
/// Release groups shown only with "Show all": not the artist's records as such.
const EXTRA: &[&str] = &[
    "remix",
    "demo",
    "dj-mix",
    "mixtape/street",
    "interview",
    "spokenword",
    "audiobook",
    "audio drama",
    "field recording",
];

/// What [`Sources::artist_online`] finds.
#[derive(Debug, Clone, PartialEq)]
pub enum ArtistFound {
    Page(ArtistOnline),
    /// Several MusicBrainz artists go by the name: which is it?
    Choose(Vec<OnlineArtist>),
}

enum Which {
    One(String),
    Several(Vec<OnlineArtist>),
    Nobody,
}

/// A page as kept on disk, with the pictures its art keys stand for.
#[derive(Serialize, Deserialize)]
struct Kept {
    at: u64,
    page: ArtistOnline,
    art: HashMap<String, String>,
}

impl Sources {
    /// Artist `name`'s page: MusicBrainz artist `chosen` if given, else the
    /// one credited on one of MusicBrainz releases `releases` (their songs'
    /// tags), else the one of that name. Kept: a page a few days old shows at
    /// once and is looked up anew in the background. Blocks on the network
    /// unless kept.
    pub fn artist_online(
        &self,
        name: &str,
        chosen: Option<&str>,
        releases: &[String],
    ) -> ArtistFound {
        let file = self.kept_file(name, chosen);
        // One kept while no source found them (one broken then) mustn't hide what a source ready now has.
        let ready = self
            .0
            .sources
            .iter()
            .any(|s| self.ready(s.as_ref()).is_ok());
        let kept = (file.as_ref().and_then(|f| self.kept(f)))
            .filter(|(page, _)| !page.on.is_empty() || !ready);
        match kept {
            Some((page, false)) => return ArtistFound::Page(page),
            // Old: shown at once, and looked up anew for next time.
            Some((page, true)) => {
                let file = file.clone().expect("a kept page has a file");
                if REFRESHING.lock().unwrap().insert(file.clone()) {
                    let (this, name) = (self.clone(), name.to_owned());
                    let (chosen, releases) = (chosen.map(str::to_owned), releases.to_vec());
                    std::thread::spawn(move || {
                        this.look_up(&name, chosen.as_deref(), &releases, Some(file.clone()));
                        REFRESHING.lock().unwrap().remove(&file);
                    });
                }
                return ArtistFound::Page(page);
            }
            None => {}
        }
        self.look_up(name, chosen, releases, file)
    }

    fn look_up(
        &self,
        name: &str,
        chosen: Option<&str>,
        releases: &[String],
        file: Option<PathBuf>,
    ) -> ArtistFound {
        let mut page = ArtistOnline {
            name: name.to_owned(),
            ..Default::default()
        };
        let mut names = vec![name.to_owned()];
        let found = match self.which(name, chosen, releases) {
            Ok(Which::Several(choices)) => return ArtistFound::Choose(choices),
            Ok(Which::One(id)) => self.musicbrainz_page(&mut page, &id, &mut names),
            Ok(Which::Nobody) => Ok(()),
            Err(why) => Err(why),
        };
        page.failed = found.err();
        self.sources_page(&mut page, &names);
        if page.failed.is_none()
            && let Some(file) = file
        {
            self.keep(&file, &page);
        }
        ArtistFound::Page(page)
    }

    fn which(
        &self,
        name: &str,
        chosen: Option<&str>,
        releases: &[String],
    ) -> Result<Which, String> {
        if let Some(id) = chosen {
            return Ok(Which::One(id.to_owned()));
        }
        let musicbrainz = &self.0.musicbrainz;
        for release in releases {
            let Ok(found) =
                musicbrainz.ask(&format!("release/{release}"), &[("inc", "artist-credits")])
            else {
                continue;
            };
            for part in list(&found, "artist-credit") {
                let artist = &part["artist"];
                let names = [
                    text(part, "name"),
                    text(artist, "name"),
                    text(artist, "sort-name"),
                ];
                if names.iter().any(|n| norm(n) == norm(name)) && !text(artist, "id").is_empty() {
                    return Ok(Which::One(text(artist, "id")));
                }
            }
        }
        let found = musicbrainz.ask(
            "artist",
            &[("query", name), ("dismax", "true"), ("limit", "10")],
        )?;
        let mut same: Vec<OnlineArtist> = list(&found, "artists")
            .filter(|a| {
                let mut known = vec![text(a, "name"), text(a, "sort-name")];
                known.extend(aliases(a));
                known.iter().any(|n| norm(n) == norm(name))
            })
            .map(|a| {
                let about = text(a, "disambiguation");
                OnlineArtist {
                    name: text(a, "name"),
                    about: (!about.is_empty()).then_some(about),
                    musicbrainz: Some(text(a, "id")),
                    on: Vec::new(),
                }
            })
            .collect();
        Ok(match same.len() {
            0 => Which::Nobody,
            1 => Which::One(same.remove(0).musicbrainz.unwrap_or_default()),
            _ => Which::Several(same),
        })
    }

    /// Fills `page` from MusicBrainz artist `id` and Wikidata, adding the
    /// names they go by to `names`.
    fn musicbrainz_page(
        &self,
        page: &mut ArtistOnline,
        id: &str,
        names: &mut Vec<String>,
    ) -> Result<(), String> {
        let musicbrainz = &self.0.musicbrainz;
        let artist = musicbrainz.ask(&format!("artist/{id}"), &[("inc", "aliases+url-rels")])?;
        page.musicbrainz = Some(id.to_owned());
        let shown = text(&artist, "name");
        if !shown.is_empty() {
            page.name = shown.clone();
            names.push(shown);
        }
        names.extend(aliases(&artist));
        let about = text(&artist, "disambiguation");
        page.about = (!about.is_empty()).then_some(about);
        let wikidata = list(&artist, "relations")
            .filter(|r| text(r, "type") == "wikidata")
            .find_map(|r| {
                r["url"]["resource"]
                    .as_str()?
                    .rsplit('/')
                    .next()
                    .map(str::to_owned)
            });
        if let Some(item) = wikidata {
            self.wikidata(page, &item);
        }

        let mut groups: Vec<Group> = Vec::new();
        for at in 0..PAGES {
            let offset = (at * 100).to_string();
            let found = musicbrainz.ask(
                "release",
                &[
                    ("artist", id),
                    ("inc", "release-groups+media"),
                    ("limit", "100"),
                    ("offset", &offset),
                ],
            )?;
            add(&mut groups, &found, false);
            if (at + 1) * 100 >= found["release-count"].as_u64().unwrap_or(0) {
                break;
            }
        }
        // Others' releases they are on; the page is still worth showing without them.
        if let Ok(found) = musicbrainz.ask(
            "release",
            &[
                ("track_artist", id),
                ("inc", "release-groups+media"),
                ("limit", "100"),
            ],
        ) {
            add(&mut groups, &found, true);
        }
        groups.sort_by(|a, b| b.date.cmp(&a.date));
        page.releases = groups.into_iter().map(|g| g.release(self)).collect();
        Ok(())
    }

    /// The picture and description Wikidata item `item` has, if any.
    fn wikidata(&self, page: &mut ArtistOnline, item: &str) {
        const API: &str = "https://www.wikidata.org/w/api.php";
        let ask = |params: &[(&str, &str)]| {
            let url = reqwest::Url::parse_with_params(API, params).map_err(|e| e.to_string())?;
            self.0.musicbrainz.other(url.as_str())
        };
        let found = ask(&[
            ("action", "wbgetentities"),
            ("ids", item),
            ("props", "descriptions"),
            ("languages", "en"),
            ("format", "json"),
        ]);
        // shortcut: English descriptions only; follow the UI's language once it has others.
        if let Some(about) = found.ok().and_then(|f| {
            f["entities"][item]["descriptions"]["en"]["value"]
                .as_str()
                .map(str::to_owned)
        }) {
            page.about = Some(about);
        }
        let found = ask(&[
            ("action", "wbgetclaims"),
            ("entity", item),
            ("property", "P18"),
            ("format", "json"),
        ]);
        let file = found.ok().and_then(|f| {
            f["claims"]["P18"][0]["mainsnak"]["datavalue"]["value"]
                .as_str()
                .map(str::to_owned)
        });
        if let Some(file) = file
            && let Ok(mut url) =
                reqwest::Url::parse("https://commons.wikimedia.org/wiki/Special:FilePath")
        {
            if let Ok(mut path) = url.path_segments_mut() {
                path.push(&file);
            }
            url.set_query(Some("width=1000"));
            page.picture = Some(self.art_key(url.into()));
        }
    }

    /// `songs` with the lengths their source's artist page left out looked
    /// up, all at once; a song it can't look up stays without.
    fn with_lengths(&self, source: &str, songs: Vec<Track>) -> Vec<Track> {
        std::thread::scope(|scope| {
            let asked: Vec<_> = (songs.into_iter())
                .map(|song| {
                    scope.spawn(move || match song.duration_ms {
                        Some(_) => song,
                        None => {
                            let found = self.call(source, |s, secret| s.track(&song.id, secret));
                            Track {
                                duration_ms: found.ok().and_then(|t| t.duration_ms),
                                ..song
                            }
                        }
                    })
                })
                .collect();
            asked.into_iter().filter_map(|a| a.join().ok()).collect()
        })
    }

    /// Adds what the sources' artist pages have to `page`: where its
    /// releases play, popular songs, a picture and description where it
    /// lacks them, and the releases themselves where MusicBrainz has none.
    fn sources_page(&self, page: &mut ArtistOnline, names: &[String]) {
        // By the name MusicBrainz has them by, if it does.
        let name = page.name.clone();
        let known: Vec<String> = names.iter().map(|n| norm(n)).collect();
        let sources: Vec<_> = (self.0.sources.iter())
            .filter(|s| s.stands_in() && self.ready(s.as_ref()).is_ok())
            .cloned()
            .collect();
        let from_musicbrainz = page.musicbrainz.is_some();
        for source in sources {
            let id = source.id();
            let Ok(found) = self.call(id, |s, secret| s.search(&name, secret)) else {
                continue;
            };
            let Some(theirs) = found.into_iter().find_map(|item| match item {
                Item::Artist(a) if known.contains(&norm(&a.name)) => Some(a),
                _ => None,
            }) else {
                continue;
            };
            let Ok(artist) = self.call(id, |s, secret| s.artist(&theirs.id, secret)) else {
                continue;
            };
            let at = |item: &str| OnlineAt {
                source: id.into(),
                name: source.name().into(),
                id: item.into(),
            };
            page.on.push(at(&artist.id));
            if page.picture.is_none() {
                page.picture = artist.picture.map(|url| self.art_key(url));
            }
            if page.about.is_none() {
                page.about = artist.about;
            }
            if page.popular.is_empty() {
                let mut seen = Vec::new();
                let popular: Vec<Track> = (artist.popular.into_iter())
                    // A song's music video is the same song.
                    .filter(|t| {
                        let title = core(&t.title);
                        let again = seen.contains(&title);
                        seen.push(title);
                        !again
                    })
                    .take(POPULAR)
                    .collect();
                page.popular = self
                    .with_lengths(id, popular)
                    .into_iter()
                    .map(|t| OnlineSong {
                        plays: vec![at(&t.id)],
                        art: t.art.map(|url| self.art_key(url)),
                        title: t.title,
                        artist: t.artist,
                        album: t.album,
                        duration_ms: t.duration_ms,
                        ..Default::default()
                    })
                    .collect();
            }
            for album in artist.albums {
                if !from_musicbrainz {
                    page.releases.push(OnlineRelease {
                        on: vec![at(&album.id)],
                        art: album.art.map(|url| self.art_key(url)),
                        title: album.title,
                        section: album.section,
                        year: album.year,
                        ..Default::default()
                    });
                    continue;
                }
                // The release of that title, brackets aside, this source isn't on yet: the very
                // title first, then their own records before remixes and others' records.
                let best = (page.releases.iter_mut())
                    .filter(|r| {
                        title_key(&r.title) == title_key(&album.title)
                            && !r.on.iter().any(|o| o.source == id)
                    })
                    .min_by_key(|r| {
                        (
                            norm(&r.title) != norm(&album.title),
                            r.extra,
                            r.section == ReleaseSection::AppearsOn,
                        )
                    });
                if let Some(release) = best {
                    release.on.push(at(&album.id));
                }
            }
        }
        if !from_musicbrainz {
            page.releases.sort_by_key(|r| std::cmp::Reverse(r.year));
        }
    }

    /// Where artist `name`'s page (as `chosen`) is kept, if anywhere.
    fn kept_file(&self, name: &str, chosen: Option<&str>) -> Option<PathBuf> {
        let key = format!("{}\n{}", norm(name), chosen.unwrap_or_default());
        let hash = blake3::hash(key.as_bytes()).to_hex();
        Some(
            self.0
                .artists
                .as_ref()?
                .join(format!("{}.json", &hash[..32])),
        )
    }

    /// The page kept in `file`, and whether it's old.
    fn kept(&self, file: &PathBuf) -> Option<(ArtistOnline, bool)> {
        let kept: Kept = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
        // The pictures' keys stand for their URLs again.
        for url in kept.art.into_values() {
            self.art_key(url);
        }
        Some((kept.page, now().saturating_sub(kept.at) > KEEP.as_secs()))
    }

    fn keep(&self, file: &PathBuf, page: &ArtistOnline) {
        let keys = (page.picture.iter())
            .chain(page.releases.iter().filter_map(|r| r.art.as_ref()))
            .chain(page.popular.iter().filter_map(|s| s.art.as_ref()));
        let art = keys
            .filter_map(|key| Some((key.clone(), self.online_art(key)?)))
            .collect();
        let kept = Kept {
            at: now(),
            page: page.clone(),
            art,
        };
        let written = file
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(file, serde_json::to_vec(&kept).unwrap_or_default()));
        if let Err(err) = written {
            tracing::warn!(%err, "can't keep an artist page");
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A MusicBrainz release group, from the releases found of it.
struct Group {
    id: String,
    title: String,
    primary: String,
    secondary: Vec<String>,
    date: String,
    /// Each release's status (official, bootleg…), where known.
    statuses: Vec<String>,
    /// Each release's song count.
    counts: Vec<u32>,
    /// Someone else's release they are on.
    appears: bool,
}

/// Adds the release groups of `found`'s releases to `groups`.
fn add(groups: &mut Vec<Group>, found: &Value, appears: bool) {
    for release in list(found, "releases") {
        let group = &release["release-group"];
        let id = text(group, "id");
        if id.is_empty() {
            continue;
        }
        let at = match groups.iter().position(|g| g.id == id) {
            // Their own release found again among those they are on.
            Some(at) if appears && !groups[at].appears => continue,
            Some(at) => at,
            None => {
                groups.push(Group {
                    title: text(group, "title"),
                    primary: text(group, "primary-type").to_lowercase(),
                    secondary: list(group, "secondary-types")
                        .filter_map(|t| t.as_str().map(str::to_lowercase))
                        .collect(),
                    date: text(group, "first-release-date"),
                    statuses: Vec::new(),
                    counts: Vec::new(),
                    appears,
                    id,
                });
                groups.len() - 1
            }
        };
        let group = &mut groups[at];
        let status = text(release, "status").to_lowercase();
        // Pseudo-releases are translations of a real one's track list.
        if !status.is_empty() && status != "pseudo-release" {
            group.statuses.push(status);
        }
        let count: u64 = list(release, "media")
            .filter_map(|m| m["track-count"].as_u64())
            .sum();
        if count > 0 {
            group.counts.push(count as u32);
        }
    }
}

impl Group {
    fn release(self, sources: &Sources) -> OnlineRelease {
        let has = |kind: &str| self.secondary.iter().any(|s| s == kind);
        let section = if self.appears {
            ReleaseSection::AppearsOn
        } else if has("live") {
            ReleaseSection::Live
        } else if has("compilation") {
            ReleaseSection::Compilations
        } else if self.primary == "single" || self.primary == "ep" {
            ReleaseSection::Singles
        } else {
            ReleaseSection::Albums
        };
        let bootleg = !self.statuses.is_empty() && self.statuses.iter().all(|s| s == "bootleg");
        // The usual edition's: the most releases' count, the smaller where as many.
        let mut tally: HashMap<u32, usize> = HashMap::new();
        for count in &self.counts {
            *tally.entry(*count).or_default() += 1;
        }
        let tracks = (tally.into_iter())
            .max_by_key(|(count, seen)| (*seen, std::cmp::Reverse(*count)))
            .map(|(count, _)| count);
        OnlineRelease {
            extra: bootleg || self.secondary.iter().any(|s| EXTRA.contains(&s.as_str())),
            year: self.date.get(..4).and_then(|y| y.parse().ok()),
            tracks,
            art: Some(sources.art_key(format!("{COVER_ART}release-group/{}/front-500", self.id))),
            musicbrainz: Some(self.id),
            title: self.title,
            section,
            on: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, sync::Arc};

    use serde_json::json;

    use super::*;
    use crate::{
        Artist,
        online::tests::{Fake, album, answer, host, musicbrainz, song},
    };

    fn release(
        group: &str,
        title: &str,
        kind: &str,
        secondary: &[&str],
        date: &str,
        status: &str,
        tracks: u32,
    ) -> Value {
        json!({"status": status, "media": [{"track-count": tracks}],
            "release-group": {"id": group, "title": title, "primary-type": kind,
                "secondary-types": secondary, "first-release-date": date}})
    }

    /// Nirvana on MusicBrainz, with a Wikidata item, and their releases.
    fn nirvana() -> Vec<(&'static str, Value)> {
        vec![
            (
                "artist/mb-nirvana?",
                json!({"id": "mb-nirvana", "name": "Nirvana", "disambiguation": "90s US grunge band",
                    "relations": [{"type": "wikidata", "url": {"resource": "https://www.wikidata.org/wiki/Q11649"}}]}),
            ),
            (
                "release?artist=mb-nirvana",
                json!({"release-count": 5, "releases": [
                    release("rg-nevermind", "Nevermind", "Album", &[], "1991-09-24", "Official", 12),
                    release("rg-nevermind", "Nevermind", "Album", &[], "1991-09-24", "Official", 12),
                    release("rg-nevermind", "Nevermind", "Album", &[], "1991-09-24", "Official", 25),
                    release("rg-unplugged", "MTV Unplugged in New York", "Album", &["Live"], "1994-11-01", "Official", 14),
                    release("rg-teen", "Smells Like Teen Spirit", "Single", &[], "1991-09-10", "Official", 3),
                    release("rg-teen-mix", "Smells Like Teen Spirit (Remixes)", "Single", &["Remix"], "2005-01-01", "Official", 2),
                    release("rg-boot", "Live at the Paramount (boot)", "Album", &["Live"], "1992-01-01", "Bootleg", 18),
                    release("rg-bleach", "Bleach", "Album", &[], "1989-06-15", "Official", 11),
                ]}),
            ),
            (
                "release?track_artist=mb-nirvana",
                json!({"releases": [
                    release("rg-nevermind", "Nevermind", "Album", &[], "1991-09-24", "Official", 12),
                    release("rg-various", "Grunge Hits", "Album", &["Compilation"], "2001-01-01", "Official", 20),
                ]}),
            ),
            (
                "wbgetentities",
                json!({"entities": {"Q11649": {"descriptions": {"en": {"value": "American rock band"}}}}}),
            ),
            (
                "wbgetclaims",
                json!({"claims": {"P18": [{"mainsnak": {"datavalue": {"value": "Nirvana around 1992.jpg"}}}]}}),
            ),
        ]
    }

    fn youtube() -> Arc<Fake> {
        Arc::new(Fake {
            id: "yt",
            answers: HashMap::from([answer(
                "Nirvana",
                vec![
                    Item::Track(song("s0", "Nirvana", "Someone", 100.0)),
                    Item::Artist(Artist {
                        id: "UC-nirvana".into(),
                        name: "Nirvana".into(),
                        ..Default::default()
                    }),
                ],
            )]),
            artists: HashMap::from([(
                "UC-nirvana".to_owned(),
                Artist {
                    id: "UC-nirvana".into(),
                    name: "Nirvana".into(),
                    albums: vec![
                        album("yt-nevermind", "Nevermind (Remastered)", "Nirvana", vec![]),
                        album(
                            "yt-nevermind-deluxe",
                            "Nevermind (Deluxe)",
                            "Nirvana",
                            vec![],
                        ),
                        album("yt-teen", "Smells Like Teen Spirit", "Nirvana", vec![]),
                        album("yt-other", "Something MusicBrainz Lacks", "Nirvana", vec![]),
                    ],
                    popular: vec![
                        // An artist's page may not say how long its songs are.
                        Track {
                            duration_ms: None,
                            ..song("teen", "Smells Like Teen Spirit", "Nirvana", 0.0)
                        },
                        song(
                            "teen-video",
                            "Smells Like Teen Spirit (Official Music Video)",
                            "Nirvana",
                            279.0,
                        ),
                    ],
                    picture: Some("https://yt/nirvana.jpg".into()),
                    about: Some("Nirvana was an American rock band…".into()),
                },
            )]),
            tracks: HashMap::from([(
                "teen".to_owned(),
                song("teen", "Smells Like Teen Spirit", "Nirvana", 301.0),
            )]),
            ..Default::default()
        })
    }

    fn page(found: ArtistFound) -> ArtistOnline {
        match found {
            ArtistFound::Page(page) => page,
            ArtistFound::Choose(choices) => panic!("asked to choose from {choices:?}"),
        }
    }

    #[test]
    fn a_page_has_musicbrainz_releases_in_sections_wikidata_and_what_plays_them() {
        let mut answers = nirvana();
        // Their songs' tags name a release credited to them.
        answers.push((
            "release/rel-1?",
            json!({"artist-credit": [{"name": "Nirvana", "artist": {"id": "mb-nirvana", "name": "Nirvana"}}]}),
        ));
        let (musicbrainz, log) = musicbrainz(&answers, 0, 1);
        let sources = host(&[youtube()], musicbrainz);
        let page = page(sources.artist_online("nirvana", None, &["rel-1".into()]));
        assert!(
            !log.lock()
                .unwrap()
                .iter()
                .any(|(_, url)| url.contains("artist?")),
            "the tags name them: no search by name"
        );
        assert_eq!(page.name, "Nirvana");
        assert_eq!(page.musicbrainz.as_deref(), Some("mb-nirvana"));
        assert_eq!(page.about.as_deref(), Some("American rock band"));
        let picture = sources
            .online_art(page.picture.as_deref().unwrap())
            .unwrap();
        assert_eq!(
            picture,
            "https://commons.wikimedia.org/wiki/Special:FilePath/Nirvana%20around%201992.jpg?width=1000"
        );

        let got: Vec<_> = (page.releases.iter())
            .map(|r| (r.title.as_str(), r.section, r.extra, r.year, r.tracks))
            .collect();
        use ReleaseSection::*;
        assert_eq!(
            got,
            [
                (
                    "Smells Like Teen Spirit (Remixes)",
                    Singles,
                    true,
                    Some(2005),
                    Some(2)
                ),
                ("Grunge Hits", AppearsOn, false, Some(2001), Some(20)),
                (
                    "MTV Unplugged in New York",
                    Live,
                    false,
                    Some(1994),
                    Some(14)
                ),
                (
                    "Live at the Paramount (boot)",
                    Live,
                    true,
                    Some(1992),
                    Some(18)
                ),
                ("Nevermind", Albums, false, Some(1991), Some(12)),
                (
                    "Smells Like Teen Spirit",
                    Singles,
                    false,
                    Some(1991),
                    Some(3)
                ),
                ("Bleach", Albums, false, Some(1989), Some(11)),
            ],
            "newest first, the usual edition's song count"
        );
        let nevermind = &page.releases[4];
        assert_eq!(
            nevermind.on.len(),
            1,
            "on the source by its title, brackets aside, once"
        );
        assert_eq!(nevermind.on[0].id, "yt-nevermind");
        let ids = |at: usize| {
            page.releases[at]
                .on
                .iter()
                .map(|o| o.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(5), ["yt-teen"], "the very title before a remix of it");
        assert!(ids(0).is_empty());
        assert!(
            page.releases
                .iter()
                .all(|r| r.title != "Something MusicBrainz Lacks")
        );

        assert_eq!(page.on[0].id, "UC-nirvana");
        assert_eq!(page.popular.len(), 1, "a song's video is the same song");
        assert_eq!(page.popular[0].plays[0].id, "teen");
        assert_eq!(
            page.popular[0].duration_ms,
            Some(301_000),
            "its length looked up where the page lacks it"
        );
        assert_eq!(page.failed, None);
    }

    #[test]
    fn a_name_several_artists_share_asks_which_until_one_is_chosen() {
        let mut answers = nirvana();
        answers.push((
            "artist?",
            json!({"artists": [
                {"id": "mb-nirvana", "name": "Nirvana", "disambiguation": "90s US grunge band"},
                {"id": "mb-uk", "name": "Nirvana", "disambiguation": "60s band from the UK"},
                {"id": "mb-other", "name": "Nirvana Tribute"},
            ]}),
        ));
        let (musicbrainz, _) = musicbrainz(&answers, 0, 1);
        let sources = host(&[youtube()], musicbrainz);
        let ArtistFound::Choose(choices) = sources.artist_online("Nirvana", None, &[]) else {
            panic!("no choice asked for");
        };
        let ids: Vec<_> = choices
            .iter()
            .map(|c| c.musicbrainz.as_deref().unwrap())
            .collect();
        assert_eq!(ids, ["mb-nirvana", "mb-uk"], "only those of that very name");
        assert_eq!(choices[1].about.as_deref(), Some("60s band from the UK"));

        let page = page(sources.artist_online("Nirvana", Some("mb-nirvana"), &[]));
        assert_eq!(page.releases.len(), 7);
    }

    #[test]
    fn an_artist_musicbrainz_lacks_has_the_sources_page() {
        let (musicbrainz, _) = musicbrainz(&[("artist?", json!({"artists": []}))], 0, 1);
        let source = youtube();
        let page = page(host(&[source], musicbrainz).artist_online("Nirvana", None, &[]));
        assert_eq!(page.musicbrainz, None);
        assert_eq!(
            page.about.as_deref(),
            Some("Nirvana was an American rock band…")
        );
        assert!(page.picture.is_some());
        let titles: Vec<_> = page.releases.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Nevermind (Remastered)",
                "Nevermind (Deluxe)",
                "Smells Like Teen Spirit",
                "Something MusicBrainz Lacks"
            ]
        );
        assert_eq!(page.releases[0].on[0].id, "yt-nevermind");
        assert_eq!(page.failed, None);
    }

    #[test]
    fn musicbrainz_unreachable_still_shows_the_sources_and_says_why() {
        let sources = Sources::build(
            None,
            vec![youtube() as Arc<dyn crate::Source>],
            crate::MusicBrainz::offline(),
            None,
        );
        let page = page(sources.artist_online("Nirvana", None, &[]));
        assert!(page.failed.is_some());
        assert_eq!(page.releases.len(), 4);
        assert_eq!(page.popular.len(), 1);
    }

    #[test]
    fn a_page_is_kept_with_its_pictures_and_comes_back_without_asking_again() {
        let dir = std::env::temp_dir().join(format!("motif-artist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let kept = || Some(dir.clone());
        let (first, _) = musicbrainz(&nirvana(), 0, 1);
        let shown = page(
            Sources::build(
                None,
                vec![youtube() as Arc<dyn crate::Source>],
                first,
                kept(),
            )
            .artist_online("Nirvana", Some("mb-nirvana"), &[]),
        );

        let (second, log) = musicbrainz(&[], 0, 1);
        let again = Sources::build(None, vec![], second, kept());
        let back = page(again.artist_online("nirvana", Some("mb-nirvana"), &[]));
        assert_eq!(back, shown);
        assert!(log.lock().unwrap().is_empty(), "nothing asked again");
        assert!(
            again.online_art(back.picture.as_deref().unwrap()).is_some(),
            "its pictures still serve"
        );

        // Days later: the old page shows at once while a new one is looked up.
        let file = std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let mut old: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        old["at"] = json!(0);
        std::fs::write(&file, old.to_string()).unwrap();
        let (third, log) = musicbrainz(&nirvana(), 0, 1);
        let later = Sources::build(None, vec![], third, kept());
        let stale = page(later.artist_online("Nirvana", Some("mb-nirvana"), &[]));
        assert_eq!(stale, shown, "the kept page, without waiting");
        let at = || {
            let kept: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            kept["at"].as_u64().unwrap()
        };
        for _ in 0..100 {
            if at() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(at() > 0, "kept anew in the background");
        assert!(!log.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_page_kept_while_no_source_found_them_is_looked_up_anew_once_one_can() {
        let dir =
            std::env::temp_dir().join(format!("motif-artist-nosource-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let kept = || Some(dir.clone());
        // The video site broken (no source ready): the page has MusicBrainz's releases, none streamable.
        let (first, _) = musicbrainz(&nirvana(), 0, 1);
        let alone = page(Sources::build(None, vec![], first, kept()).artist_online(
            "Nirvana",
            Some("mb-nirvana"),
            &[],
        ));
        assert!(alone.on.is_empty() && alone.releases.iter().all(|r| r.on.is_empty()));

        let (second, log) = musicbrainz(&nirvana(), 0, 1);
        let fixed = Sources::build(
            None,
            vec![youtube() as Arc<dyn crate::Source>],
            second,
            kept(),
        );
        let fresh = page(fixed.artist_online("Nirvana", Some("mb-nirvana"), &[]));
        assert!(
            !log.lock().unwrap().is_empty(),
            "asked anew, not the kept page"
        );
        assert_eq!(fresh.on.len(), 1);
        assert!(fresh.releases.iter().any(|r| !r.on.is_empty()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_release_only_others_put_out_is_appears_on_but_their_own_stays_theirs() {
        let mut groups = Vec::new();
        add(
            &mut groups,
            &json!({"releases": [release("a", "Own", "Album", &[], "2000", "Official", 9)]}),
            false,
        );
        add(
            &mut groups,
            &json!({"releases": [
                release("a", "Own", "Album", &[], "2000", "Official", 9),
                release("b", "Theirs", "Album", &["Remix"], "2001", "Official", 9),
            ]}),
            true,
        );
        let (musicbrainz, _) = musicbrainz(&[], 0, 1);
        let sources = host(&[], musicbrainz);
        let got: Vec<_> = (groups.into_iter())
            .map(|g| g.release(&sources))
            .map(|r| (r.title, r.section, r.extra))
            .collect();
        assert_eq!(
            got,
            [
                ("Own".to_owned(), ReleaseSection::Albums, false),
                ("Theirs".to_owned(), ReleaseSection::AppearsOn, true)
            ]
        );
    }
}
