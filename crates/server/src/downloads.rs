//! Downloads the Downloaded group (#245): fetches the linked engines'
//! tracks and online songs (online.rs) its members take in
//! ([`Library::download_plan`]) whole into the
//! [`files::Store`] at the download quality, moves each into the download
//! folder, where the library scans it in, and deletes the copies no member
//! needs any more. Waits for an unmetered network unless mobile data is
//! allowed. Follows the library as it changes; what failed is tried
//! again later. Safe to stop at any point: it carries on where it was.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use futures_util::{StreamExt as _, stream::FuturesUnordered};

use library::{
    Library,
    downloads::{self, Wanted},
};
use protocol::{TrackKeys, TrackRef};

use crate::{
    Pairing, files,
    online::{self, Online},
};

/// The biggest cover kept with a download, unless the setting wants it whole.
const COVER_SIZE: u32 = 500;

/// Songs downloaded at once (#313): the owner encodes each on a core of its own.
const AT_ONCE: usize = 3;

/// How long a failed download waits to be tried again.
const RETRY: Duration = Duration::from_secs(60);

pub(crate) async fn run(library: Library, pairing: Pairing, sources: sources::Sources) {
    let online = Online::new(sources);
    let remote = crate::art::Remote::new();
    let covers = Covers::default();
    let mut status = library.subscribe();
    let mut links = pairing.subscribe();
    let mut pruned = false;
    // Downloading now, by source: they carry on while the plan is made again.
    let (mut flying, mut busy) = (FuturesUnordered::new(), HashSet::new());
    loop {
        links.borrow_and_update();
        // Play counts and the cap move what the auto-fill takes.
        let changes =
            |s: &protocol::LibraryStatus| (s.revision, s.playlists, s.plays, s.downloads.auto_mb);
        let seen = changes(&status.borrow_and_update());
        let planned = {
            let library = library.clone();
            let quality = pairing.download_quality();
            library.set_downloadable(online.sources.downloadable());
            // Not while songs download: a file just saved isn't noted as a copy yet.
            let idle = flying.is_empty();
            tokio::task::spawn_blocking(move || {
                if idle && let Err(err) = library.adopt_copies() {
                    tracing::warn!(%err, "can't take back earlier downloads");
                }
                library.download_plan(quality)
            })
            .await
        };
        let mut plan = match planned {
            Ok(Ok(plan)) => plan,
            Ok(Err(err)) => {
                library.set_download_status(0, Some(err.to_string()));
                Default::default()
            }
            Err(_) => return,
        };
        for path in &plan.remove {
            match library.remove_download(path) {
                Ok(()) => tracing::info!(path = %path.display(), "removed a download"),
                Err(err) => {
                    tracing::warn!(%err, path = %path.display(), "can't delete a download");
                }
            }
        }
        if !pruned {
            let keep: Vec<_> = plan
                .fetch
                .iter()
                .filter_map(|w| source(&w.source))
                .collect();
            pairing.store().prune(&keep);
            pruned = true;
        }
        online.keep(&plan.fetch);
        // Why the source won't send one of them, while nothing else fails.
        let (gone, why) = online.take_refused(&mut plan.fetch);
        library.set_download_unavailable(gone);
        let mut total = plan.fetch.len();
        let mut next: VecDeque<_> = (plan.fetch.into_iter())
            .filter(|w| !busy.contains(&w.source))
            .collect();
        let mut error = why;
        loop {
            while flying.len() < AT_ONCE {
                let Some(wanted) = next.pop_front() else {
                    break;
                };
                busy.insert(wanted.source.clone());
                flying.push(fetch(&library, &pairing, &remote, &covers, &online, wanted));
            }
            // Not the plan's total less those done: one from the plan before may finish
            // now, and counting it would show 0 while another is still coming.
            library.set_download_status((next.len() + flying.len()) as u32, error.clone());
            let Some((wanted, downloaded)) = flying.next().await else {
                break;
            };
            busy.remove(&wanted.source);
            match downloaded {
                Ok(path) => tracing::info!(path = %path.display(), "downloaded"),
                Err(failed) => {
                    let err = failed.why;
                    tracing::info!(%err, source = wanted.source, "not downloaded");
                    error = Some(err);
                    // Every other one fails the same way; a link coming up plans again.
                    match (wanted.online(), failed.refused) {
                        (Some(_), true) => {
                            total = total.saturating_sub(1);
                            library.set_download_unavailable(online.refused());
                        }
                        (Some((site, _)), false) => {
                            next.retain(|w| w.online().is_none_or(|(s, _)| s != site));
                        }
                        (None, _) if pairing.net().is_none() => {
                            next.retain(|w| w.online().is_some());
                        }
                        (None, _) => {}
                    }
                }
            }
            // Its members changed meanwhile (or it was scanned in): plan again.
            if changes(&status.borrow()) != seen {
                break;
            }
        }
        if !flying.is_empty() {
            continue;
        }
        // Changed meanwhile: the count stands until the new plan sets it, as Android
        // stops the app's download service at 0 and can't always start it again.
        if error.is_some() || changes(&status.borrow()) == seen {
            let waiting = match error {
                Some(_) => total as u32,
                None => 0,
            };
            library.set_download_status(waiting, error);
        }
        tokio::select! {
            changed = status.wait_for(|s| changes(s) != seen) => {
                if changed.is_err() {
                    return;
                }
            }
            // A link coming up (just after starting) is worth trying again for.
            _ = links.changed() => {}
            () = tokio::time::sleep(RETRY) => {}
        }
    }
}

/// Waits until downloads are `allowed` on this network: not metered, or
/// mobile data is allowed ([`protocol::NetState::downloads_on_metered`]).
pub(crate) async fn network(pairing: &Pairing, allowed: bool) {
    let mut state = pairing.subscribe();
    let _ = state
        .wait_for(|p| (!p.net.metered || p.net.downloads_on_metered) == allowed)
        .await;
}

/// The linked engine and its id for the catalog row `source`.
fn source(source: &str) -> Option<(String, i64)> {
    let (key, id) = source.strip_prefix("remote:")?.split_once(':')?;
    Some((key.into(), id.parse().ok()?))
}

/// The album folders whose cover a song downloading now fetches: by folder, its source.
pub(crate) type Covers = Mutex<HashMap<PathBuf, String>>;

/// Why a song wasn't downloaded.
pub(crate) struct Failed {
    pub why: String,
    /// Its source won't send it, rather than can't now.
    pub refused: bool,
}

impl From<String> for Failed {
    fn from(why: String) -> Self {
        let refused = false;
        Self { why, refused }
    }
}

/// Downloads `wanted`, paused while the network is metered (unless mobile
/// data is allowed), carrying on from what it has when that ends.
async fn fetch(
    library: &Library,
    pairing: &Pairing,
    remote: &crate::art::Remote,
    covers: &Covers,
    online: &Online,
    wanted: Wanted,
) -> (Wanted, Result<PathBuf, Failed>) {
    let downloaded = match wanted.online() {
        Some(at) => online::download(library, pairing, remote, covers, online, &wanted, at).await,
        None => loop {
            network(pairing, true).await;
            tokio::select! {
                result = download(library, pairing, remote, covers, &wanted) => {
                    break result.map_err(Into::into);
                }
                () = network(pairing, false) => {
                    library.set_download_fetching(&wanted.source, None);
                }
            }
        },
    };
    // Its album's cover is saved with it, or another song may fetch it.
    let mut covers = covers.lock().unwrap_or_else(|e| e.into_inner());
    covers.retain(|_, by| *by != wanted.source);
    drop(covers);
    (wanted, downloaded)
}

/// Downloads `wanted` into the download folder: where it went.
async fn download(
    library: &Library,
    pairing: &Pairing,
    remote: &crate::art::Remote,
    covers: &Covers,
    wanted: &Wanted,
) -> Result<PathBuf, String> {
    let track = TrackRef {
        source: "local".into(),
        id: wanted.source.clone(),
        keys: TrackKeys {
            audio_hash: wanted.hash.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    let copies: Vec<_> = (library.copies(&track).into_iter())
        .filter(|(key, _)| pairing.syncs_with(key))
        .collect();
    if copies.is_empty() {
        return Err("no linked engine has it".into());
    }
    // The plan's, already the original where encoding gains nothing, so a
    // stream of the original being fetched is shared.
    let quality = wanted.quality;
    let tags = library.download_tags(&wanted.source);
    let cover = cover(library, pairing, remote, covers, None, wanted).await;
    let (source, told) = (wanted.source.clone(), library.clone());
    let tell = move |share: f32| told.set_download_fetching(&source, Some((share * 100.0) as u8));
    tell(0.0);
    let fetched = files::fetch_whole(pairing, &copies, quality, &tags, wanted.length, tell).await;
    library.set_download_fetching(&wanted.source, None);
    let (fetched, encoded) = fetched?;
    let ext = match encoded {
        true => "opus".into(),
        false => wanted.extension(),
    };
    let folder = library.download_folder();
    let (library, wanted, store) = (library.clone(), wanted.clone(), pairing.store());
    tokio::task::spawn_blocking(move || {
        let landing = |to: &Path| library.landing(to);
        let (to, _landing) = save(&fetched, &folder, &wanted.name, &ext, encoded, landing)?;
        match encoded {
            true => {
                let _ = std::fs::remove_file(fetched.with_extension("have"));
            }
            false => store.release(&fetched),
        }
        note(&library, &to, cover.as_deref(), &wanted)?;
        Ok(to)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Takes the copy of `wanted` saved at `to` into the library, with its album's cover.
pub(crate) fn note(
    library: &Library,
    to: &Path,
    cover: Option<&[u8]>,
    wanted: &Wanted,
) -> Result<(), String> {
    if let Some(image) = cover
        && let Err(err) = library::downloads::put_cover(to, image)
    {
        tracing::debug!(%err, "can't save the cover");
    }
    library.add_download(to, wanted).map_err(|e| e.to_string())
}

/// The cover to keep as the image of `wanted`'s album folder: its art as its
/// owner shows it (embedded or a folder image), whatever the copy was encoded
/// as, and no matter how big, never inside each file. Fetched from its owner,
/// or for an online song from its site (`online`), if not here yet; at most
/// [`COVER_SIZE`] unless the setting wants the original. Only one song of an
/// album fetches it (the same again if it was paused).
pub(crate) async fn cover(
    library: &Library,
    pairing: &Pairing,
    remote: &crate::art::Remote,
    covers: &Covers,
    online: Option<&sources::Sources>,
    wanted: &Wanted,
) -> Option<Vec<u8>> {
    let source = &wanted.source;
    let album = library.download_folder().join(&wanted.name);
    let first = album.parent().is_some_and(|dir| {
        let mut covers = covers.lock().unwrap_or_else(|e| e.into_inner());
        let by = covers.entry(dir.to_path_buf());
        !downloads::has_image(dir) && *by.or_insert_with(|| source.clone()) == *source
    });
    if !first {
        return None;
    }
    let Some(key) = library.download_art(source) else {
        tracing::warn!(
            source,
            "no cover for a download: its catalog row has no art"
        );
        return None;
    };
    if let Some(sources) = online {
        let (sources, library, key) = (sources.clone(), library.clone(), key.clone());
        let fetch = move || crate::online_art::fetch(&sources, &library, &key);
        let _ = tokio::task::spawn_blocking(fetch).await;
    }
    let mut image = None;
    // An online song's is kept here as its site has it.
    let size = (online.is_none() || !pairing.full_size_covers()).then_some(COVER_SIZE);
    if pairing.full_size_covers() && online.is_none() {
        // The original (the art route's copy is the small one); the small
        // one below if the owner can't send it.
        match remote.full_cover(pairing, library, &key).await {
            Ok(bytes) => image = Some(bytes),
            Err(err) => tracing::warn!(%err, key, "no full-size cover for a download"),
        }
    }
    if image.is_none() {
        if let Err(err) = remote.cover(pairing, library, &key).await {
            tracing::warn!(%err, key, "no cover for a download: not fetched");
        }
        let library = library.clone();
        let small = tokio::task::spawn_blocking(move || {
            let small = library.art_image(&key, size);
            small.inspect_err(|err| tracing::warn!(%err, key, "no cover for a download: not read"))
        });
        image = small.await.ok()?.ok().map(|(bytes, _)| bytes);
    }
    image
}

/// Saves `fetched` as `folder/name.ext`, or under the next [`free`] name:
/// where it went, with what `landing` answered for that before it was there.
pub(crate) fn save<T>(
    fetched: &Path,
    folder: &Path,
    name: &Path,
    ext: &str,
    encoded: bool,
    landing: impl FnOnce(&Path) -> T,
) -> Result<(PathBuf, T), String> {
    // Songs downloading together may share a name (#361): one picks it and
    // writes it at a time, so none takes the path another just picked.
    static SAVING: Mutex<()> = Mutex::new(());
    let _saving = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    let to = free(&in_folders_there(folder, name), ext);
    let landing = landing(&to);
    let saved = match encoded {
        true => place(fetched, &to),
        // The original's file may be open for playing too: it stays for that.
        false => share(fetched, &to),
    };
    match saved {
        Ok(()) => Ok((to, landing)),
        Err(err) => Err(match err.kind() {
            std::io::ErrorKind::StorageFull => "the disk is full".to_string(),
            _ => format!("can't save {}: {err}", to.display()),
        }),
    }
}

/// `folder/name`, each folder of `name` spelt as one already there that
/// differs only in case: the storage may ignore case (Android's does) and put
/// the copy there anyway, and the path noted must be the one it scans (#421).
fn in_folders_there(folder: &Path, name: &Path) -> PathBuf {
    let mut at = folder.to_path_buf();
    let mut parts = name.components().peekable();
    while let Some(part) = parts.next() {
        let part = part.as_os_str();
        let wanted = part.to_string_lossy().to_lowercase();
        let there = match parts.peek() {
            Some(_) => std::fs::read_dir(&at).ok().and_then(|entries| {
                let names: Vec<_> = entries.flatten().map(|e| e.file_name()).collect();
                let same = names.iter().find(|n| n.as_os_str() == part);
                same.or_else(|| {
                    names
                        .iter()
                        .find(|n| n.to_string_lossy().to_lowercase() == wanted)
                })
                .cloned()
            }),
            // The file's own name: [`free`] picks it.
            None => None,
        };
        at.push(there.as_deref().unwrap_or(part));
    }
    at
}

/// `name.ext`, or `name (2).ext` and so on if that is taken.
fn free(name: &Path, ext: &str) -> PathBuf {
    let with = |suffix: String| {
        let mut file = name.as_os_str().to_owned();
        file.push(format!("{suffix}.{ext}"));
        PathBuf::from(file)
    };
    (1..)
        .map(|n| {
            with(if n == 1 {
                String::new()
            } else {
                format!(" ({n})")
            })
        })
        .find(|path| !path.exists())
        .unwrap_or_else(|| with(String::new()))
}

/// Copies `from` to `to`, by a hard link on the same disk.
fn share(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::hard_link(from, to).is_ok() {
        return Ok(());
    }
    let copied = std::fs::copy(from, to).map(|_| ());
    if copied.is_err() {
        let _ = std::fs::remove_file(to);
    }
    copied
}

/// Moves `from` to `to`: renamed on the same disk, else copied.
fn place(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let copied = std::fs::copy(from, to).and_then(|_| std::fs::remove_file(from));
    if copied.is_err() {
        let _ = std::fs::remove_file(to);
    }
    copied
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::{library, until, wav};
    use protocol::{Downloadable, LibraryQuery, PairingCommand, Quality, QualityFor};

    /// A, holding `files`, and B, linked to it with A's catalog and B's
    /// downloads running: B's library, the pairing, the folders.
    async fn linked(name: &str, files: &[(&str, Vec<u8>)]) -> (Library, Pairing, Vec<PathBuf>) {
        linked_at(name, files, None).await
    }

    /// As [`linked`], downloading at `quality` from the first plan on: set after,
    /// a plan made before it could download at the default first.
    async fn linked_at(
        name: &str,
        files: &[(&str, Vec<u8>)],
        quality: Option<Quality>,
    ) -> (Library, Pairing, Vec<PathBuf>) {
        let (a, b) = (Pairing::in_memory(), Pairing::in_memory());
        for p in [&a, &b] {
            p.command(PairingCommand::SetInternet { allowed: false })
                .unwrap();
        }
        let (library_a, dir_a) = library(&format!("{name}-a"), files).await;
        let dir_b = std::env::temp_dir().join(format!("motif-dl-{name}-b-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir_b);
        let library_b = Library::open(&dir_b).unwrap();
        let folder = dir_b.join("Music/Motif").to_string_lossy().into_owned();
        library_b
            .query(LibraryQuery::SetDownloadFolder { path: folder })
            .unwrap();
        // Hashed, so the catalog carries the audio hash.
        until("hashed", || {
            library_a.status().hashing == 0 && !library_a.status().scanning
        })
        .await;
        library_a.set_device(a.engine_key()).unwrap();
        library_b.set_device(b.engine_key()).unwrap();
        b.link("A", a.engine_key(), &[]).unwrap();
        tokio::spawn(crate::links::run(
            b.clone(),
            0,
            Some(library_b.clone()),
            None,
        ));
        until("B bound", || b.iroh_port().is_some()).await;
        let at_b = format!("127.0.0.1:{}", b.iroh_port().unwrap());
        a.link("B", b.engine_key(), &[at_b]).unwrap();
        tokio::spawn(crate::links::run(
            a.clone(),
            0,
            Some(library_a.clone()),
            None,
        ));
        let want = files.len();
        until("A's catalog on B", || {
            crate::files::tests::tracks(&library_b).len() == want
        })
        .await;
        if let Some(quality) = quality {
            b.command(PairingCommand::SetQuality {
                of: QualityFor::Download,
                quality,
            })
            .unwrap();
        }
        let sources = sources::Sources::offline(vec![]);
        tokio::spawn(run(library_b.clone(), b.clone(), sources));
        (library_b, b, vec![dir_a, dir_b])
    }

    /// The copies Motif downloaded (not their covers).
    fn downloaded(library: &Library) -> Vec<PathBuf> {
        let audio = |p: &PathBuf| p.extension().is_some_and(|e| e == "wav" || e == "opus");
        walk(&library.download_folder())
            .into_iter()
            .filter(audio)
            .collect()
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .flat_map(|e| match e.path().is_dir() {
                true => walk(&e.path()),
                false => vec![e.path()],
            })
            .collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_downloaded_track_plays_from_here_and_goes_when_taken_out() {
        let file = wav(3);
        // The original, so it can be compared.
        let (library, _pairing, dirs) =
            linked_at("track", &[("a.wav", file.clone())], Some(Quality::Original)).await;
        let remote = crate::files::tests::tracks(&library).remove(0);
        let member = Downloadable::Track {
            path: remote.id.clone(),
        };
        let set = |downloaded| LibraryQuery::SetDownloaded {
            member: member.clone(),
            downloaded,
            quality: None,
        };
        library.query(set(true)).unwrap();
        until("downloaded", || downloaded(&library).len() == 1).await;
        let copy = downloaded(&library).remove(0);
        assert_eq!(std::fs::read(&copy).unwrap(), file);
        // Scanned in with the source's audio, so it plays from here.
        until("scanned in", || {
            library
                .find(&remote)
                .is_some_and(|p| p.starts_with(library.download_folder()))
        })
        .await;
        // The count stands while the scan-in plans again.
        until("none waiting", || library.status().downloads.waiting == 0).await;
        let status = library.status();
        assert_eq!(status.downloads.error, None);
        assert!(status.downloads.fetching.is_empty());

        library.query(set(false)).unwrap();
        until("deleted", || !copy.exists()).await;
        assert!(
            library
                .find(&remote)
                .is_none_or(|p| p.to_string_lossy().starts_with("remote:"))
        );
        for dir in dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_copy_the_database_forgot_is_taken_back() {
        // Titled: a copy is known again by its tags.
        let mut file = wav(3);
        file.extend_from_slice(b"LIST\x10\0\0\0INFOINAM\x04\0\0\0Song");
        let size = (file.len() as u32 - 8).to_le_bytes();
        file[4..8].copy_from_slice(&size);
        let (library, _pairing, dirs) =
            linked_at("adopt", &[("a.wav", file)], Some(Quality::Opus128)).await;
        let remote = crate::files::tests::tracks(&library).remove(0);
        let set = |downloaded| LibraryQuery::SetDownloaded {
            member: Downloadable::Track {
                path: remote.id.clone(),
            },
            downloaded,
            quality: None,
        };
        library.query(set(true)).unwrap();
        until("downloaded", || downloaded(&library).len() == 1).await;
        until("none waiting", || library.status().downloads.waiting == 0).await;
        let copy = downloaded(&library).remove(0);
        let encoded = std::fs::read(&copy).unwrap();
        library.query(set(false)).unwrap();
        until("deleted", || !copy.exists()).await;

        // The file alone, as a new install finds it.
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::write(&copy, &encoded).unwrap();
        library.query(LibraryQuery::Rescan).unwrap();
        let held = || match library.query(LibraryQuery::Downloaded).unwrap() {
            protocol::QueryResult::Downloaded { members, .. } => members.len(),
            other => panic!("{other:?}"),
        };
        until("taken back", || held() == 1).await;
        until("plays from here", || {
            library.find(&remote).as_deref() == Some(copy.as_path())
        })
        .await;
        assert_eq!(std::fs::read(&copy).unwrap(), encoded, "not fetched again");
        assert_eq!(downloaded(&library).len(), 1);
        for dir in dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_track_being_played_downloads_again_after_it_was_taken_out() {
        let file = wav(3);
        let (library, pairing, dirs) = linked_at(
            "shared",
            &[("a.wav", file.clone())],
            Some(Quality::Original),
        )
        .await;
        let remote = crate::files::tests::tracks(&library).remove(0);
        // Open for playing, as the player holds the current and next tracks.
        let copies = library.copies(&remote);
        let source =
            crate::files::source(pairing.clone(), copies, tokio::runtime::Handle::current());
        let engine::Source::Stream { open, .. } = &source else {
            panic!("not a stream");
        };
        let open = open.clone();
        let playing = tokio::task::spawn_blocking(move || open().map_err(|e| e.to_string()))
            .await
            .unwrap()
            .unwrap();
        let set = |downloaded| LibraryQuery::SetDownloaded {
            member: Downloadable::Track {
                path: remote.id.clone(),
            },
            downloaded,
            quality: None,
        };
        library.query(set(true)).unwrap();
        until("downloaded", || downloaded(&library).len() == 1).await;
        let copy = downloaded(&library).remove(0);
        library.query(set(false)).unwrap();
        until("deleted", || !copy.exists()).await;
        // Still playing: the download shares that fetch again.
        library.query(set(true)).unwrap();
        until("downloaded again", || downloaded(&library).len() == 1).await;
        assert_eq!(std::fs::read(&downloaded(&library)[0]).unwrap(), file);
        assert_eq!(library.status().downloads.error, None);
        drop(playing);
        for dir in dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn off_the_original_quality_a_lossless_track_downloads_as_opus_with_its_audio() {
        let (library, _pairing, dirs) = linked("opus", &[("a.wav", wav(3))]).await;
        let remote = crate::files::tests::tracks(&library).remove(0);
        let member = Downloadable::Track {
            path: remote.id.clone(),
        };
        library
            .query(LibraryQuery::SetDownloaded {
                member,
                downloaded: true,
                quality: None,
            })
            .unwrap();
        until("downloaded", || downloaded(&library).len() == 1).await;
        assert_eq!(downloaded(&library)[0].extension().unwrap(), "opus");
        // The copy shares the source's audio hash: one track, played from here.
        let copy = downloaded(&library)[0].to_string_lossy().into_owned();
        let hash = || {
            let paths = vec![copy.clone()];
            let Ok(protocol::QueryResult::Tracks { tracks, .. }) =
                library.query(LibraryQuery::Lookup { paths })
            else {
                return None;
            };
            tracks.first()?.track.keys.audio_hash.clone()
        };
        until("hashed", || hash().is_some()).await;
        assert!(remote.keys.audio_hash.is_some());
        assert_eq!(hash(), remote.keys.audio_hash);
        assert_eq!(library.find(&remote).unwrap().to_string_lossy(), copy);
        for dir in dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn downloads_wait_on_a_metered_network_until_it_is_allowed_or_unmetered() {
        let (library, pairing, dirs) = linked("metered", &[("a.wav", wav(3))]).await;
        pairing.set_metered(true);
        let remote = crate::files::tests::tracks(&library).remove(0);
        library
            .query(LibraryQuery::SetDownloaded {
                member: Downloadable::Track { path: remote.id },
                downloaded: true,
                quality: None,
            })
            .unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(downloaded(&library).is_empty());
        assert_eq!(library.status().downloads.waiting, 1);
        pairing
            .command(PairingCommand::SetDownloadsOnMetered { allowed: true })
            .unwrap();
        until("downloaded on mobile data", || {
            downloaded(&library).len() == 1
        })
        .await;
        for dir in dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_download_that_failed_for_want_of_a_connection_goes_ahead_when_one_comes() {
        let (library, pairing, dirs) = linked("startup", &[("a.wav", wav(3))]).await;
        // As just after starting: the links aren't up yet.
        let net = pairing.net().unwrap();
        pairing.set_net(None);
        let remote = crate::files::tests::tracks(&library).remove(0);
        library
            .query(LibraryQuery::SetDownloaded {
                member: Downloadable::Track { path: remote.id },
                downloaded: true,
                quality: None,
            })
            .unwrap();
        until("failed", || library.status().downloads.error.is_some()).await;
        pairing.set_net(Some(&net));
        // Well under the minute a failure waits to be tried again.
        until("downloaded once connected", || {
            downloaded(&library).len() == 1
        })
        .await;
        for dir in dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn songs_download_three_at_a_time() {
        let files: Vec<_> = (1..=5).map(|n| (format!("{n}.wav"), wav(15 + n))).collect();
        let files: Vec<_> = files.iter().map(|(n, f)| (n.as_str(), f.clone())).collect();
        let (library, pairing, dirs) = linked("together", &files).await;
        let mut status = library.subscribe();
        // Untagged: all five are one album, so one plan takes them all.
        let album = "\u{1f}".to_string();
        library
            .query(LibraryQuery::SetDownloaded {
                member: Downloadable::Album { album },
                downloaded: true,
                quality: None,
            })
            .unwrap();
        let (mut most, mut paused) = (0, false);
        tokio::time::timeout(Duration::from_secs(60), async {
            while downloaded(&library).len() < 5 {
                let fetching = status.borrow_and_update().downloads.fetching.len();
                most = most.max(fetching);
                // A metered network pauses every one, and they carry on together.
                if fetching == 3 && !paused {
                    paused = true;
                    pairing.set_metered(true);
                    until("all paused", || {
                        library.status().downloads.fetching.is_empty()
                    })
                    .await;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    assert!(library.status().downloads.fetching.is_empty());
                    pairing.set_metered(false);
                }
                status.changed().await.unwrap();
            }
        })
        .await
        .expect("all downloaded");
        assert_eq!(most, 3);
        assert!(paused);
        for dir in dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn songs_of_the_same_name_downloading_together_keep_a_file_each() {
        // Untagged and the same length, in three folders: one album, one
        // name, three audio hashes, fetched at once.
        let files: Vec<_> = (0..3u8)
            .map(|n| {
                let mut file = wav(3);
                *file.last_mut().unwrap() ^= n + 1;
                (format!("{n}/a.wav"), file)
            })
            .collect();
        let files: Vec<_> = files.iter().map(|(n, f)| (n.as_str(), f.clone())).collect();
        let (library, pairing, dirs) = linked("same-name", &files).await;
        let mut status = library.subscribe();
        library
            .query(LibraryQuery::SetDownloaded {
                member: Downloadable::Album {
                    album: "\u{1f}".into(),
                },
                downloaded: true,
                quality: None,
            })
            .unwrap();
        let mut seen = false;
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let waiting = status.borrow_and_update().downloads.waiting;
                seen |= waiting > 0;
                if seen && waiting == 0 {
                    break;
                }
                status.changed().await.unwrap();
            }
        })
        .await
        .expect("downloaded");
        let mut names: Vec<_> = downloaded(&library)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["Unknown (2).opus", "Unknown (3).opus", "Unknown.opus"]
        );
        // Each has its own downloads row: nothing is left to fetch.
        let plan = library.download_plan(pairing.download_quality()).unwrap();
        assert!(plan.fetch.is_empty());
        for dir in dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn songs_saved_at_once_under_one_name_keep_a_file_each() {
        let dir = std::env::temp_dir().join(format!("motif-dl-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        const THREADS: usize = 8;
        for round in 0..20 {
            let start = std::sync::Barrier::new(THREADS);
            std::thread::scope(|s| {
                for n in 0..THREADS {
                    let (start, dir) = (&start, &dir);
                    s.spawn(move || {
                        let fetched = dir.join(format!("{round}-{n}"));
                        std::fs::write(&fetched, [n as u8]).unwrap();
                        start.wait();
                        save(
                            &fetched,
                            dir,
                            Path::new("Album/01 Song"),
                            "opus",
                            n % 2 == 0,
                            |_| (),
                        )
                        .unwrap();
                    });
                }
            });
            let mut kept: Vec<_> = walk(&dir.join("Album"))
                .iter()
                .map(|p| std::fs::read(p).unwrap()[0])
                .collect();
            kept.sort();
            assert_eq!(
                kept,
                (0..THREADS as u8).collect::<Vec<_>>(),
                "round {round}"
            );
            let _ = std::fs::remove_dir_all(dir.join("Album"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_copy_goes_into_the_folder_already_there_in_another_case() {
        let dir = std::env::temp_dir().join(format!("motif-dl-case-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("My Band/Other")).unwrap();
        let fetched = dir.join("fetched");
        std::fs::write(&fetched, b"x").unwrap();
        let to = save(
            &fetched,
            &dir,
            Path::new("my band/Album/01 Song"),
            "opus",
            true,
            |_| (),
        )
        .unwrap()
        .0;
        assert_eq!(to, dir.join("My Band/Album/01 Song.opus"));
        // Listed, not `exists()`: that is true either way where case is ignored (Windows, macOS).
        let bands: Vec<_> = (std::fs::read_dir(&dir).unwrap().flatten())
            .map(|e| e.file_name())
            .filter(|n| n.eq_ignore_ascii_case("my band"))
            .collect();
        assert_eq!(bands, ["My Band"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn songs_stay_waiting_while_the_plan_is_made_again_between_them() {
        let files = [("a.wav", wav(3)), ("b.wav", wav(4))];
        let (library, _pairing, dirs) = linked("waiting", &files).await;
        let mut status = library.subscribe();
        for remote in crate::files::tests::tracks(&library) {
            library
                .query(LibraryQuery::SetDownloaded {
                    member: Downloadable::Track { path: remote.id },
                    downloaded: true,
                    quality: None,
                })
                .unwrap();
        }
        // Nothing waits (the app's service would stop) before both are here.
        let mut seen = false;
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let waiting = status.borrow_and_update().downloads.waiting;
                seen |= waiting > 0;
                if seen && waiting == 0 {
                    break;
                }
                status.changed().await.unwrap();
            }
        })
        .await
        .expect("downloaded");
        assert_eq!(downloaded(&library).len(), 2);
        for dir in dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
