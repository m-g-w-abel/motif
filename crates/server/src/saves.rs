//! Saves songs sources stream as files (`library::saves` says which): one at
//! a time, as sites ask for little at once. Each is fetched to a hidden file in
//! the save folder, tagged there, and renamed into place, so no half of one
//! is ever a song. Waits for an unmetered network as downloads do. A song that
//! lost its connection waits behind the others and goes on from what it has.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use library::{Library, saves};
use protocol::Saving;
use sources::{Fetch, NotSaved, Sources};
use tokio::task::spawn_blocking;

use crate::{Pairing, downloads, online_art};

/// How long the first lost connection waits to be tried again; each after it twice that, at most [`LONGEST`].
const WAIT: Duration = Duration::from_secs(2);
const LONGEST: Duration = Duration::from_secs(60);

/// The biggest cover written into a file: every song of an album holds it.
const COVER_SIZE: u32 = 1000;

pub(crate) async fn run(library: Library, pairing: Pairing, sources: Sources) {
    let left = library.clone();
    let _ = spawn_blocking(move || clear_left(&left.save_folder())).await;
    let mut status = library.subscribe();
    // Those begun and not whole yet. Dropping one deletes what came of it.
    let mut begun: HashMap<String, Fetch> = HashMap::new();
    let mut behind: HashSet<String> = HashSet::new();
    let mut wait = WAIT;
    loop {
        let seen = status.borrow_and_update().saves.revision;
        let listed = library.clone();
        let songs = match spawn_blocking(move || listed.to_save()).await {
            Ok(Ok(songs)) => songs,
            Ok(Err(err)) => {
                tracing::warn!(%err, "can't tell which songs to save");
                Vec::new()
            }
            Err(_) => return,
        };
        let asked: HashSet<&str> = songs.iter().map(|s| s.path.as_str()).collect();
        begun.retain(|path, _| asked.contains(path.as_str()));
        behind.retain(|path| asked.contains(path.as_str()));
        if behind.len() == songs.len() {
            behind.clear();
        }
        let Some(song) = songs.into_iter().find(|s| !behind.contains(&s.path)) else {
            wait = WAIT;
            if (status.wait_for(|s| s.saves.revision != seen).await).is_err() {
                return;
            }
            continue;
        };
        if !downloads::allowed(&pairing) {
            tokio::select! {
                () = downloads::network(&pairing, true) => {}
                _ = status.wait_for(|s| s.saves.revision != seen) => {}
            }
            continue;
        }
        let path = song.path.clone();
        let fetch = begun.remove(&path);
        let (fetch, saved) = save(&library, &pairing, &sources, song, fetch).await;
        library.set_save_fetching(&path, None);
        match saved {
            Ok(()) => wait = WAIT,
            Err(NotSaved::Stopped) => {
                begun.extend(fetch.map(|f| (path, f)));
            }
            Err(NotSaved::Never(why)) => {
                tracing::info!(why, path, "not saved");
                if let Err(err) = library.save_failed(&path, &why) {
                    tracing::warn!(%err, "can't note a song that wasn't saved");
                }
            }
            Err(NotSaved::Later(why)) => {
                tracing::info!(why, path, "not saved yet");
                library.set_save_error(why);
                begun.extend(fetch.map(|f| (path.clone(), f)));
                behind.insert(path);
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(LONGEST);
            }
        }
    }
}

/// Saves `song`, going on with `fetch` if it was begun: that, if it isn't whole yet, and how it went.
async fn save(
    library: &Library,
    pairing: &Pairing,
    sources: &Sources,
    song: Saving,
    fetch: Option<Fetch>,
) -> (Option<Fetch>, Result<(), NotSaved>) {
    let stop = Arc::new(AtomicBool::new(false));
    let path = song.path.clone();
    let mut work = {
        let (library, sources, stop) = (library.clone(), sources.clone(), stop.clone());
        spawn_blocking(move || {
            let mut fetch = match fetch.map_or_else(|| begin(&library, &sources, &song), Ok) {
                Ok(fetch) => fetch,
                Err(why) => return (None, Err(why)),
            };
            let fetched = fetch.run(|percent| {
                let goes_on = !stop.load(Ordering::Relaxed);
                if goes_on {
                    library.set_save_fetching(&song.path, Some(percent));
                }
                goes_on
            });
            let saved = fetched.and_then(|()| finish(&library, &sources, &song, &fetch));
            (Some(fetch), saved)
        })
    };
    let done = tokio::select! {
        done = &mut work => done,
        () = downloads::network(pairing, false) => stopped(&stop, work).await,
        () = cancelled(library, &path) => stopped(&stop, work).await,
    };
    done.unwrap_or_else(|_| {
        let why = "Motif couldn't save it (see its log)";
        (None, Err(NotSaved::Never(why.into())))
    })
}

async fn stopped<T>(
    stop: &AtomicBool,
    work: tokio::task::JoinHandle<T>,
) -> Result<T, tokio::task::JoinError> {
    stop.store(true, Ordering::Relaxed);
    work.await
}

/// Waits until the song at `path` is no longer to be saved.
async fn cancelled(library: &Library, path: &str) {
    let mut status = library.subscribe();
    while library.saving(path) {
        let seen = status.borrow_and_update().saves.revision;
        if (status.wait_for(|s| s.saves.revision != seen).await).is_err() {
            return;
        }
    }
}

/// Deletes what saves cut off by the app's end left in `folder`: no [`Fetch`] was there to.
fn clear_left(folder: &std::path::Path) {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    for file in files.map(|f| f.path()).filter(|f| saves::is_part(f)) {
        if let Err(err) = std::fs::remove_file(&file) {
            tracing::warn!(%err, file = %file.display(), "can't delete what a save left");
        }
    }
}

/// Asks the source for `song`'s file, to be fetched into the save folder.
fn begin(library: &Library, sources: &Sources, song: &Saving) -> Result<Fetch, NotSaved> {
    let track = &song.song.track;
    let file = sources.file(&track.source, &track.id)?;
    let folder = library.save_folder();
    // Resolved, as library folders are: what is saved in it is scanned at that path.
    let folder = std::fs::create_dir_all(&folder)
        .and_then(|()| std::fs::canonicalize(&folder))
        .map_err(|err| NotSaved::Never(format!("can't use {}: {err}", folder.display())))?;
    Ok(Fetch::new(file, folder.join(saves::part_name(&song.path))))
}

/// Tags the whole file, puts it in its place and takes it into the library.
fn finish(
    library: &Library,
    sources: &Sources,
    song: &Saving,
    fetch: &Fetch,
) -> Result<(), NotSaved> {
    let never = |err: library::Error| NotSaved::Never(err.to_string());
    let extra = saves::Extra {
        track_no: fetch.file.track_no,
        date: fetch.file.date.clone(),
        cover: (song.song.track.art.as_deref()).and_then(|key| cover(library, sources, key)),
    };
    saves::write_tags(fetch.path(), &song.song, &extra).map_err(never)?;
    if !library.saving(&song.path) {
        return Err(NotSaved::Stopped);
    }
    let folder = fetch.path().parent().unwrap_or(fetch.path());
    let name = saves::file_name(&song.song, &extra);
    let to = downloads::save(fetch.path(), folder, &name, &fetch.file.extension, true)
        .map_err(|failed| NotSaved::Never(downloads::unsaved(failed)))?;
    library.add_saved(&song.path, &to).map_err(never)?;
    tracing::info!(to = %to.display(), "saved a song as a file");
    Ok(())
}

/// Picture `key`, from the library or else its site. A song is saved without one rather than not at all.
fn cover(library: &Library, sources: &Sources, key: &str) -> Option<Vec<u8>> {
    if library.art_image(key, None).is_err() {
        online_art::fetch(sources, library, key);
    }
    let image = library.art_image(key, Some(COVER_SIZE));
    image
        .inspect_err(|err| tracing::warn!(%err, key, "no cover for a saved song"))
        .ok()
        .map(|(bytes, _)| bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::{tracks, until, wav};
    use protocol::{LibraryQuery, StreamedSong, TrackRef};
    use sources::{SongFile, Source};
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        path::{Path, PathBuf},
        sync::Mutex,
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
        fn saves(&self) -> bool {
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

    /// A library with a folder of its own and the job running: it, its pairing and the folder.
    async fn saving(name: &str, site: String) -> (Library, Pairing, PathBuf) {
        let (library, dir) = crate::files::tests::library(name, &[]).await;
        let pairing = Pairing::in_memory();
        let sources = Sources::offline(vec![Arc::new(Shelf(site))]);
        tokio::spawn(run(library.clone(), pairing.clone(), sources));
        let folder = std::fs::canonicalize(dir.join("music")).unwrap();
        (library, pairing, folder)
    }

    fn ask(library: &Library, songs: &[StreamedSong]) {
        let songs = songs.to_vec();
        library.query(LibraryQuery::SaveAsFiles { songs }).unwrap();
    }

    fn parts(folder: &Path) -> usize {
        let names = std::fs::read_dir(folder).unwrap().flatten();
        names
            .filter(|e| e.path().extension().is_some_and(|x| x == "part"))
            .count()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_album_is_saved_past_a_lost_connection_and_over_no_file_there() {
        let (site, asked) = site(wav(2), 1, Arc::default());
        let (library, _pairing, folder) = saving("save-album", site).await;
        let album = folder.join("Taper Band/Barton Hall");
        std::fs::create_dir_all(&album).unwrap();
        std::fs::write(album.join("07 One.wav"), "the user's own").unwrap();
        let songs = [song("1", "One"), song("2", "Two")];
        library.add_streamed(&songs).unwrap();
        ask(&library, &songs);
        until("saved", || library.status().saves.waiting == 0).await;
        assert_eq!(
            std::fs::read(album.join("07 One.wav")).unwrap(),
            b"the user's own"
        );
        let mut held: Vec<_> = (tracks(&library).into_iter())
            .filter(|t| t.artist.is_some())
            .map(|t| (t.title.unwrap(), PathBuf::from(t.id)))
            .collect();
        held.sort();
        let files = ["07 One (2).wav", "07 Two.wav"].map(|f| album.join(f));
        assert_eq!(
            held,
            [
                ("One".into(), files[0].clone()),
                ("Two".into(), files[1].clone())
            ],
            "once each, as files"
        );
        // The other song went first, and the lost one from where it was.
        let asked = asked.lock().unwrap();
        assert_eq!(asked[..2], [0, 0]);
        assert!(asked[2] > 0, "{asked:?}");
        assert_eq!(parts(&folder), 0);
        assert_eq!(library.status().saves.error, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_song_that_is_gone_says_so_and_the_others_are_saved() {
        let (site, _) = site(wav(1), 0, Arc::default());
        let (library, _pairing, _) = saving("save-gone", site).await;
        ask(&library, &[song("gone", "Gone"), song("2", "Two")]);
        until("done", || library.status().saves.waiting == 0).await;
        assert_eq!(library.status().saves.failed, 1);
        let protocol::QueryResult::Saves { saves } = library.query(LibraryQuery::Saves).unwrap()
        else {
            panic!()
        };
        assert_eq!(saves[0].error.as_deref(), Some("it is no longer there"));
        assert_eq!(tracks(&library).len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_metered_network_pauses_it_and_cancelling_leaves_nothing_behind() {
        let slow = Arc::new(AtomicBool::new(true));
        let (site, asked) = site(wav(6), 0, slow.clone());
        let (library, pairing, folder) = saving("save-pause", site).await;
        ask(&library, &[song("1", "One"), song("2", "Two")]);
        let fetching = || !library.status().saves.fetching.is_empty();
        until("fetching", fetching).await;
        pairing.set_metered(true);
        until("paused", || !fetching()).await;
        assert_eq!(library.status().saves.waiting, 2);
        assert_eq!(parts(&folder), 1, "what came stays to go on from");
        pairing.set_metered(false);
        until("goes on", fetching).await;
        assert!(asked.lock().unwrap()[1] > 0);
        let paths = vec!["stream:shelf:1".into()];
        library.query(LibraryQuery::CancelSaves { paths }).unwrap();
        slow.store(false, Ordering::Relaxed);
        until("the other saved", || library.status().saves.waiting == 0).await;
        assert_eq!(parts(&folder), 0);
        let titles: Vec<_> = tracks(&library).into_iter().map(|t| t.title).collect();
        assert_eq!(titles, [Some("Two".into())]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_a_killed_save_left_goes_and_the_users_part_files_stay() {
        let (library, dir) = crate::files::tests::library("save-left", &[]).await;
        let folder = dir.join("music");
        let left = folder.join(saves::part_name("stream:shelf:1"));
        let mine = [
            "film.part",
            ".motif-mine.part",
            ".motif-0123456789abcdef.part.flac",
        ]
        .map(|name| folder.join(name));
        for file in mine.iter().chain([&left]) {
            std::fs::write(file, "half").unwrap();
        }
        let sources = Sources::offline(vec![]);
        tokio::spawn(run(library.clone(), Pairing::in_memory(), sources));
        until("the leftover gone", || !left.exists()).await;
        assert!(mine.iter().all(|file| file.exists()));
    }
}
