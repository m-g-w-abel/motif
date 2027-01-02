//! Online songs of the Downloaded group (downloads.rs runs it): the file each
//! one's source has is fetched from its site into the [`files::Store`](crate::files::Store),
//! encoded where that gains something at the download quality, tagged as the
//! library knows the song, and moved into the download folder. A metered
//! network pauses it, and a lost connection is gone on from.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use library::{
    Library,
    downloads::{self as copies, Wanted},
    transcode::{self, Encode, OggOpus},
};
use sources::{Fetch, NotSaved, Sources};
use tokio::task::spawn_blocking;

use crate::{
    Pairing,
    downloads::{self, Covers, Failed},
};

/// How long the first lost connection waits to be tried again, and the next
/// one twice that; after them the song waits with the others that failed.
const WAIT: Duration = Duration::from_secs(2);
const TRIES: u32 = 3;

/// How long a song its source won't send isn't asked for again.
const ASK_AGAIN: Duration = Duration::from_secs(60 * 60);

/// What downloading online songs keeps between tries.
pub(crate) struct Online {
    pub sources: Sources,
    /// Files begun and not in the download folder yet, by song, and whether
    /// each is whole. Dropping one deletes what came of it.
    begun: Mutex<HashMap<String, (Fetch, bool)>>,
    /// The songs their source wouldn't send: when, and why.
    refused: Mutex<HashMap<String, (Instant, String)>>,
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(|e| e.into_inner())
}

impl Online {
    pub(crate) fn new(sources: Sources) -> Self {
        Self {
            sources,
            begun: Mutex::default(),
            refused: Mutex::default(),
        }
    }

    /// Forgets the songs that aren't in `planned` any more.
    pub(crate) fn keep(&self, planned: &[Wanted]) {
        let still = |song: &String| planned.iter().any(|w| w.source == *song);
        lock(&self.begun).retain(|song, _| still(song));
        lock(&self.refused).retain(|song, (at, _)| at.elapsed() < ASK_AGAIN && still(song));
    }

    /// Takes the songs their source won't send out of `planned`: which, and why one of them.
    pub(crate) fn take_refused(&self, planned: &mut Vec<Wanted>) -> (Vec<String>, Option<String>) {
        let refused = lock(&self.refused);
        planned.retain(|w| !refused.contains_key(&w.source));
        let why = refused.values().max_by_key(|(at, _)| *at);
        let why = why.map(|(_, why)| why.clone());
        drop(refused);
        (self.refused(), why)
    }

    /// The songs their source won't send.
    pub(crate) fn refused(&self) -> Vec<String> {
        let mut songs: Vec<_> = lock(&self.refused).keys().cloned().collect();
        songs.sort();
        songs
    }
}

/// Downloads `wanted`, song `at` (its source and id there), into the download folder: where it went.
pub(crate) async fn download(
    library: &Library,
    pairing: &Pairing,
    remote: &crate::art::Remote,
    covers: &Covers,
    online: &Online,
    wanted: &Wanted,
    at: (String, String),
) -> Result<PathBuf, Failed> {
    let (mut tries, mut wait) = (0, WAIT);
    let fetched = loop {
        downloads::network(pairing, true).await;
        library.set_download_fetching(&wanted.source, Some(0));
        let fetched = fetch(library, pairing, online, wanted, &at).await;
        library.set_download_fetching(&wanted.source, None);
        match fetched {
            Ok(fetched) => break fetched,
            Err(NotSaved::Stopped) => {}
            Err(NotSaved::Never(why)) => return Err(refuse(online, wanted, why)),
            Err(NotSaved::Later(why)) => {
                tries += 1;
                if tries == TRIES {
                    return Err(why.into());
                }
                tokio::time::sleep(wait).await;
                wait *= 2;
            }
        }
    };
    let sources = Some(&online.sources);
    let cover = downloads::cover(library, pairing, remote, covers, sources, wanted).await;
    let (library, to_make) = (library.clone(), wanted.clone());
    let finished = spawn_blocking(move || {
        let made = finish(&library, &fetched, to_make, cover.as_deref());
        (fetched, made)
    });
    let (fetched, made) = finished.await.map_err(|e| Failed::from(e.to_string()))?;
    match made {
        Ok(to) => Ok(to),
        // It isn't what the source said it is, and wouldn't be the next time.
        Err(Unfinished::Bad(why)) => Err(refuse(online, wanted, why)),
        Err(Unfinished::Unsaved(why)) => {
            lock(&online.begun).insert(wanted.source.clone(), (fetched, true));
            Err(why.into())
        }
    }
}

/// Notes that the source of `wanted` won't send it.
fn refuse(online: &Online, wanted: &Wanted, why: String) -> Failed {
    let name = wanted.name.file_name().unwrap_or_default();
    let why = format!("{}: {why}", name.to_string_lossy());
    lock(&online.refused).insert(wanted.source.clone(), (Instant::now(), why.clone()));
    let refused = true;
    Failed { why, refused }
}

/// Fetches the file of `wanted`, going on with what there is of it, till it
/// is whole or the network becomes metered.
async fn fetch(
    library: &Library,
    pairing: &Pairing,
    online: &Online,
    wanted: &Wanted,
    (source, id): &(String, String),
) -> Result<Fetch, NotSaved> {
    let begun = lock(&online.begun).remove(&wanted.source);
    let begun = match begun {
        Some((whole, true)) => return Ok(whole),
        begun => begun.map(|(fetch, _)| fetch),
    };
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let store = pairing.store();
    let mut work = {
        let (library, sources, stop) = (library.clone(), online.sources.clone(), stop.clone());
        let (source, id, song) = (source.clone(), id.clone(), wanted.source.clone());
        spawn_blocking(move || {
            let begin = || {
                let file = sources.file(&source, &id)?;
                let to = store.online(&source, &id, &file.extension);
                let made = to.parent().map(std::fs::create_dir_all);
                made.transpose()
                    .map_err(|err| NotSaved::Later(format!("can't store it here: {err}")))?;
                Ok(Fetch::new(file, to))
            };
            let mut fetch = match begun.map_or_else(begin, Ok) {
                Ok(fetch) => fetch,
                Err(why) => return (None, Err(why)),
            };
            let transfers = store.transfers();
            let fetched = fetch.run(|percent, bytes| {
                transfers.received(bytes);
                let goes_on = !stop.load(Ordering::Relaxed);
                if goes_on {
                    library.set_download_fetching(&song, Some(percent));
                }
                goes_on
            });
            (Some(fetch), fetched)
        })
    };
    let done = tokio::select! {
        done = &mut work => done,
        () = downloads::network(pairing, false) => {
            stop.store(true, Ordering::Relaxed);
            work.await
        }
    };
    match done {
        Ok((Some(whole), Ok(()))) => Ok(whole),
        Ok((begun, fetched)) => {
            let begun = begun.map(|fetch| (wanted.source.clone(), (fetch, false)));
            lock(&online.begun).extend(begun);
            Err(fetched.err().unwrap_or(NotSaved::Stopped))
        }
        Err(err) => Err(NotSaved::Later(err.to_string())),
    }
}

/// Why a fetched file isn't a download yet.
enum Unfinished {
    /// It can't be read.
    Bad(String),
    /// It can't be put in its place now.
    Unsaved(String),
}

/// Makes the copy of `wanted` out of its whole file, and takes it into the library: where it went.
fn finish(
    library: &Library,
    fetched: &Fetch,
    mut wanted: Wanted,
    cover: Option<&[u8]>,
) -> Result<PathBuf, Unfinished> {
    let mut tags = library.download_tags(&wanted.source);
    // What only the source knows.
    let track_no = fetched.file.track_no.map(|n| n.to_string());
    for (name, value) in [
        ("TRACKNUMBER", track_no),
        ("DATE", fetched.file.date.clone()),
    ] {
        if let Some(value) = value.filter(|_| tags.iter().all(|(n, _)| n != name)) {
            tags.push((name.into(), value));
        }
    }
    (wanted.codec, wanted.bitrate) = copies::format_of(fetched.path());
    let kbps = transcode::plan(wanted.codec.as_deref(), wanted.bitrate, wanted.quality);
    let (made, ext) = match kbps {
        Some(kbps) => {
            let to = fetched.path().with_extension("encoded");
            encode(fetched.path(), &to, kbps, &tags)?;
            (to, "opus")
        }
        None => {
            wanted.quality = protocol::Quality::Original;
            let tagged = copies::write_tags(fetched.path(), &tags);
            tagged.map_err(|err| Unfinished::Bad(err.to_string()))?;
            (fetched.path().to_owned(), fetched.file.extension.as_str())
        }
    };
    let folder = library.download_folder();
    let landing = |to: &Path| library.landing(to);
    let (to, _landing) = downloads::save(&made, &folder, &wanted.name, ext, true, landing)
        .map_err(Unfinished::Unsaved)?;
    downloads::note(library, &to, cover, &wanted).map_err(Unfinished::Unsaved)?;
    Ok(to)
}

/// Encodes `from` at `kbps` as the Ogg Opus file `to`.
fn encode(from: &Path, to: &Path, kbps: u32, tags: &[(String, String)]) -> Result<(), Unfinished> {
    let unsaved = |err: std::io::Error| {
        Unfinished::Unsaved(match err.kind() {
            std::io::ErrorKind::StorageFull => "the disk is full".into(),
            _ => format!("can't store it here: {err}"),
        })
    };
    let mut encode = Encode::open(from, Duration::ZERO, kbps).map_err(Unfinished::Bad)?;
    let file = std::io::BufWriter::new(std::fs::File::create(to).map_err(unsaved)?);
    let channels = encode.channels() as u8;
    let mut ogg = OggOpus::new(file, channels, encode.pre_skip(), tags).map_err(unsaved)?;
    while let Some(packet) = encode.packet().map_err(Unfinished::Bad)? {
        ogg.packet(&packet.data, packet.frames).map_err(unsaved)?;
    }
    ogg.finish().map_err(unsaved)?;
    Ok(())
}

/// Those of `paths` that are downloads of online songs the library or their
/// source no longer has. One whose source can't be asked now isn't told of,
/// as a linked engine's that is away isn't. Blocks on the network.
pub(crate) fn only_here(
    library: &Library,
    sources: &Sources,
    paths: &[String],
) -> Result<Vec<String>, library::Error> {
    let mut away = std::collections::HashSet::new();
    let mut only = library.online_copies(paths)?;
    only.retain(|(_, at)| {
        let Some((source, id)) = at else { return true };
        if away.contains(source) {
            return false;
        }
        match sources.file(source, id) {
            Err(NotSaved::Never(_)) => true,
            Err(_) => {
                away.insert(source.clone());
                false
            }
            Ok(_) => false,
        }
    });
    Ok(only.into_iter().map(|(path, _)| path).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::{tracks, until, wav};
    use protocol::{
        Downloadable, LibraryQuery, PairingCommand, Quality, QualityFor, StreamedSong, TrackRef,
    };
    use sources::{SongFile, Source};
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::Arc,
    };

    /// A source whose songs are files at `site`, but `gone`, which it no longer has.
    struct Shelf(String);

    impl Source for Shelf {
        fn id(&self) -> &'static str {
            "shelf"
        }
        fn name(&self) -> &'static str {
            "Shelf"
        }
        fn open(&self, _: &str, _: Option<&str>) -> std::io::Result<engine::Opened> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
        fn downloads(&self) -> bool {
            true
        }
        fn song_file(&self, id: &str, _: Option<&str>) -> Result<SongFile, String> {
            match id {
                "gone" => Err("it is no longer there".into()),
                _ => Ok(SongFile {
                    url: format!("{}/{id}", self.0),
                    extension: "wav".into(),
                    track_no: Some(7),
                    date: Some("1977-05-08".into()),
                }),
            }
        }
    }

    /// A site whose every file is `body`. It sends the first `cuts` answers half
    /// and hangs up, and keeps an answer going slowly while `slow`.
    fn site(body: Vec<u8>, cuts: usize, slow: Arc<AtomicBool>) -> (String, Arc<Mutex<Vec<usize>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let from_where: Arc<Mutex<Vec<usize>>> = Arc::default();
        let asked = from_where.clone();
        std::thread::spawn(move || {
            for (n, mut stream) in listener.incoming().flatten().enumerate() {
                let lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let from = lines
                    .map_while(Result::ok)
                    .take_while(|l| !l.is_empty())
                    .find_map(|l| {
                        let l = l.to_ascii_lowercase();
                        let from = l.strip_prefix("range: bytes=")?.trim_end_matches('-');
                        from.parse::<usize>().ok()
                    })
                    .unwrap_or(0);
                asked.lock().unwrap().push(from);
                let total = body.len();
                let head = match from {
                    0 => "HTTP/1.1 200 OK\r\n".into(),
                    _ => format!(
                        "HTTP/1.1 206 x\r\nContent-Range: bytes {from}-{}/{total}\r\n",
                        total - 1
                    ),
                };
                let head = format!(
                    "{head}Connection: close\r\nContent-Length: {}\r\n\r\n",
                    total - from
                );
                let _ = stream.write_all(head.as_bytes());
                let end = if n < cuts { total / 2 } else { total };
                for part in body[from..end].chunks(16 << 10) {
                    if stream.write_all(part).is_err() {
                        break;
                    }
                    if slow.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        });
        (url, from_where)
    }

    fn song(id: &str, title: &str) -> StreamedSong {
        StreamedSong {
            track: TrackRef {
                source: "shelf".into(),
                id: id.into(),
                title: Some(title.into()),
                artist: Some("Taper Band".into()),
                album: Some("Barton Hall".into()),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// A library and the job running at `quality`: it, its pairing and the download folder.
    async fn downloading(
        name: &str,
        site: String,
        quality: Quality,
    ) -> (Library, Pairing, PathBuf) {
        let (library, dir) = crate::files::tests::library(name, &[]).await;
        let pairing = Pairing::in_memory();
        let of = QualityFor::Download;
        pairing
            .command(PairingCommand::SetQuality { of, quality })
            .unwrap();
        let path = dir.join("Motif").to_string_lossy().into_owned();
        library
            .query(LibraryQuery::SetDownloadFolder { path })
            .unwrap();
        let sources = Sources::offline(vec![Arc::new(Shelf(site))]);
        tokio::spawn(downloads::run(library.clone(), pairing.clone(), sources));
        let folder = library.download_folder();
        (library, pairing, folder)
    }

    fn set(library: &Library, member: &Downloadable, downloaded: bool) {
        let member = member.clone();
        library
            .query(LibraryQuery::SetDownloaded {
                member,
                downloaded,
                quality: None,
            })
            .unwrap();
    }

    fn album() -> Downloadable {
        Downloadable::Album {
            album: "Taper Band\u{1f}Barton Hall".into(),
        }
    }

    /// The songs in `folder`, by name.
    fn songs_in(folder: &Path) -> Vec<String> {
        let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
        let mut names: Vec<_> = files
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn listed(library: &Library) -> Vec<(String, String)> {
        let mut songs: Vec<_> = tracks(library)
            .into_iter()
            .map(|t| (t.title.unwrap_or_default(), t.id))
            .collect();
        songs.sort();
        songs
    }

    /// The title, track number and year of `file`, once it is scanned in.
    fn tags_of(
        library: &Library,
        file: &Path,
    ) -> Option<(Option<String>, Option<u32>, Option<u32>)> {
        let paths = vec![file.to_string_lossy().into_owned()];
        let found = library.query(LibraryQuery::Lookup { paths }).unwrap();
        let protocol::QueryResult::Tracks { mut tracks, .. } = found else {
            panic!()
        };
        let t = tracks.pop()?;
        Some((t.track.title, t.track_no, t.year))
    }

    /// What is fetched and not in the download folder yet.
    fn parts(pairing: &Pairing) -> usize {
        let at = pairing.store().online("shelf", "1", "wav");
        songs_in(at.parent().unwrap())
            .iter()
            .filter(|name| name.starts_with("online-"))
            .count()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_album_downloads_past_a_lost_connection_and_over_no_file_there_and_streams_again() {
        let (site, asked) = site(wav(2), 1, Arc::default());
        let (library, pairing, folder) = downloading("on-album", site, Quality::Original).await;
        let there = folder.join("Taper Band/Barton Hall");
        std::fs::create_dir_all(&there).unwrap();
        std::fs::write(there.join("One.wav"), "the user's own").unwrap();
        let songs = [song("1", "One"), song("2", "Two")];
        library.add_streamed(&songs).unwrap();
        set(&library, &album(), true);
        let files = ["One (2).wav", "Two.wav"].map(|f| there.join(f));
        until("downloaded", || files.iter().all(|f| f.exists())).await;
        until("scanned in", || {
            let here =
                |path: &PathBuf| listed(&library).iter().any(|(_, id)| Path::new(id) == path);
            files.iter().all(here)
        })
        .await;
        let own = || std::fs::read(there.join("One.wav")).unwrap();
        assert_eq!(own(), b"the user's own");
        // The lost one went on from where it was.
        let asked = asked.lock().unwrap().clone();
        assert!(asked.len() == 3 && asked[2] > 0, "{asked:?}");
        until("none waiting", || library.status().downloads.waiting == 0).await;
        assert_eq!(library.status().downloads.error, None);
        assert_eq!(parts(&pairing), 0);
        assert_eq!(library.find(&songs[0].track).unwrap(), files[0]);
        // Tagged, with what only the source knew.
        let tags = tags_of(&library, &files[1]);
        assert_eq!(tags, Some((Some("Two".into()), Some(7), Some(1977))));

        set(&library, &album(), false);
        until("deleted", || !files.iter().any(|f| f.exists())).await;
        assert_eq!(own(), b"the user's own");
        let back = ["stream:shelf:1", "stream:shelf:2"];
        until("streamed again", || {
            let now = listed(&library);
            back.iter().all(|id| now.iter().any(|(_, at)| at == id))
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_lossless_file_is_encoded_at_the_download_quality_with_its_tags() {
        let (site, _) = site(wav(2), 0, Arc::default());
        let (library, pairing, folder) = downloading("on-opus", site, Quality::Opus96).await;
        library.add_streamed(&[song("1", "One")]).unwrap();
        set(&library, &album(), true);
        let file = folder.join("Taper Band/Barton Hall/One.opus");
        until("downloaded", || file.exists()).await;
        until("none waiting", || library.status().downloads.waiting == 0).await;
        until("scanned in", || tags_of(&library, &file).is_some()).await;
        let tags = tags_of(&library, &file);
        assert_eq!(tags, Some((Some("One".into()), Some(7), Some(1977))));
        assert_eq!(copies::format_of(&file).0.as_deref(), Some("Opus"));
        assert_eq!(parts(&pairing), 0);
        let plan = library.download_plan(Quality::Opus96).unwrap();
        assert_eq!(plan, Default::default(), "nothing to do again");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_song_that_is_gone_says_so_and_isnt_waited_for() {
        let (site, _) = site(wav(1), 0, Arc::default());
        let (library, _pairing, folder) = downloading("on-gone", site, Quality::Original).await;
        let songs = [song("gone", "Gone"), song("2", "Two")];
        library.add_streamed(&songs).unwrap();
        set(&library, &album(), true);
        let two = folder.join("Taper Band/Barton Hall/Two.wav");
        until("the other downloaded", || two.exists()).await;
        until("none waiting", || library.status().downloads.waiting == 0).await;
        let status = library.status().downloads;
        assert_eq!(status.unavailable, ["stream:shelf:gone"]);
        assert_eq!(status.error.as_deref(), Some("Gone: it is no longer there"));
        // Out of the group, it is no trouble any more.
        set(&library, &album(), false);
        until("forgotten", || {
            let status = library.status().downloads;
            status.unavailable.is_empty() && status.error.is_none()
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_metered_network_pauses_it_and_nothing_half_done_reaches_the_folder() {
        let slow = Arc::new(AtomicBool::new(true));
        let (site, asked) = site(wav(6), 0, slow.clone());
        let (library, pairing, folder) = downloading("on-pause", site, Quality::Original).await;
        library.add_streamed(&[song("1", "One")]).unwrap();
        set(&library, &album(), true);
        let fetching = || {
            let fetching = library.status().downloads.fetching;
            fetching.iter().any(|f| f.percent > 0)
        };
        until("fetching", fetching).await;
        pairing.set_metered(true);
        until("paused", || library.status().downloads.fetching.is_empty()).await;
        assert_eq!(library.status().downloads.waiting, 1);
        assert_eq!(parts(&pairing), 1, "what came stays to go on from");
        assert_eq!(songs_in(&folder), [""; 0], "and causes no rescans");
        pairing.set_metered(false);
        slow.store(false, Ordering::Relaxed);
        let file = folder.join("Taper Band/Barton Hall/One.wav");
        until("goes on", || file.exists()).await;
        assert!(asked.lock().unwrap()[1] > 0);
        until("tidied", || parts(&pairing) == 0).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_a_killed_download_left_goes() {
        let (library, _dir) = crate::files::tests::library("on-left", &[]).await;
        let pairing = Pairing::in_memory();
        let left = pairing.store().online("shelf", "1", "flac");
        std::fs::create_dir_all(left.parent().unwrap()).unwrap();
        std::fs::write(&left, "half").unwrap();
        let sources = Sources::offline(vec![]);
        tokio::spawn(downloads::run(library, pairing, sources));
        until("the leftover gone", || !left.exists()).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_copy_is_only_here_once_its_source_or_the_library_lost_the_song() {
        let (library, dir) = crate::files::tests::library("on-only", &[]).await;
        let path = dir.join("Motif").to_string_lossy().into_owned();
        library
            .query(LibraryQuery::SetDownloadFolder { path })
            .unwrap();
        library.set_downloadable(["shelf".to_string()]);
        let songs = [song("gone", "Gone"), song("2", "Two")];
        library.add_streamed(&songs).unwrap();
        set(&library, &album(), true);
        let mut paths = vec!["/music/own.flac".to_string()];
        for wanted in library.download_plan(Quality::Original).unwrap().fetch {
            let to = library
                .download_folder()
                .join(&wanted.name)
                .with_extension("wav");
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::write(&to, wav(1)).unwrap();
            library.add_download(&to, &wanted).unwrap();
            paths.push(to.to_string_lossy().into_owned());
        }
        let sources = Sources::offline(vec![Arc::new(Shelf(String::new()))]);
        let only = only_here(&library, &sources, &paths).unwrap();
        assert!(only.len() == 1 && only[0].ends_with("Gone.wav"), "{only:?}");
    }
}
