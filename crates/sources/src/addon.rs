//! Motif's own copy of yt-dlp (#382), for when the system has no recent one:
//! fetched from yt-dlp's latest GitHub release and kept in the data
//! directory, with QuickJS-NG as its JS runtime on desktop. On Android the
//! companion app brings Python and QuickJS, and this copy is yt-dlp's
//! Python script.
//!
//! What runs is a trust boundary: the release's SHA2-256SUMS must carry a
//! good signature by yt-dlp's key pinned here, and every file fetched must
//! match its SHA-256 (QuickJS-NG's are pinned here, as it publishes none)
//! before it is put in place.

use std::{
    ffi::OsString,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime},
};

use pgp::composed::{Deserializable, DetachedSignature, SignedPublicKey};
use sha2::{Digest, Sha256};

/// yt-dlp's release signing key ("Simon Sawicki (yt-dlp signing key)",
/// AC0C BBE6 848D 6A87 3464 AF4E 57CF 6593 3B5A 7581), its repository's
/// `public.key`.
const KEY: &str = include_str!("yt-dlp.key");
const RELEASES: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/";
/// QuickJS-NG v0.18.0 (2026-11-01); its SHA-256s were taken when pinned.
const QUICKJS: &str = "https://github.com/quickjs-ng/quickjs/releases/download/v0.18.0/";
/// How often a copy in use is checked for updates at most.
const DAILY: Duration = Duration::from_secs(24 * 60 * 60);
/// How soon after a check a failing song checks again.
const AFTER_FAILING: Duration = Duration::from_secs(10 * 60);
/// The most bytes read of one file (yt-dlp's builds are about 40 MB).
const MAX_FILE: u64 = 256 << 20;
/// Its mtime is when the copy was last checked.
/// Touched when a check for an update ends well; holds when the release
/// installed was signed (seconds since 1970), so an older one isn't put back.
const STAMP: &str = "checked";
/// Where Android's script is unpacked, with the SHA-256 of its zip.
const UNPACKED: &str = "unpacked";
const UNPACKED_FROM: &str = ".sha256";
/// A yt-dlp plugin that keeps each YouTube player as its solver prepared it:
/// preparing one takes QuickJS 11 to 18 s on a desktop, using a kept one
/// about 1 s. yt-dlp has this switched off only because it never clears such
/// large files (5 MB a player); [`keep_players`] does. A yt-dlp that no longer
/// has it says so on stderr and goes on without.
const PLUGIN: &str = "\
from yt_dlp.extractor.youtube.jsc._builtin.ejs import EJSBaseJCP

EJSBaseJCP._ENABLE_PREPROCESSED_PLAYER_CACHE = True
";
/// Where yt-dlp keeps them, in its cache folder.
const PLAYERS: &str = "challenge-solver";
/// How many are kept: YouTube serves a few at once, new ones every day or two.
const KEPT_PLAYERS: usize = 4;
/// Where to get the Android companion app.
pub const COMPANION_PAGE: &str = "https://github.com/m-g-w-abel/motif/releases/latest";

/// The yt-dlp build for this platform, in yt-dlp's release.
fn asset() -> Option<&'static str> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    match (os, arch) {
        ("android", _) => Some("yt-dlp"),
        ("linux", "x86_64") => Some("yt-dlp_linux"),
        ("linux", "aarch64") => Some("yt-dlp_linux_aarch64"),
        ("macos", _) => Some("yt-dlp_macos"),
        ("windows", "x86_64") => Some("yt-dlp.exe"),
        ("windows", "aarch64") => Some("yt-dlp_arm64.exe"),
        _ => None,
    }
}

/// The QuickJS-NG build for this platform and its SHA-256; none on Android,
/// whose companion app has one.
fn quickjs() -> Option<(&'static str, &'static str)> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    Some(match (os, arch) {
        ("linux", "x86_64") => (
            "qjs-linux-x86_64",
            "85ded23b9fabe8c1644fc40a8d2bbdd71157affcbd807359c618cc717ee24d7d",
        ),
        ("linux", "aarch64") => (
            "qjs-linux-aarch64",
            "2c005c7171424a598d31c53c8dc4a0ae2e4958eb6fbb37908c885a307c78187c",
        ),
        ("macos", "aarch64") => (
            "qjs-darwin-arm64",
            "91fe89916d3b0a6c01c4dc8382a99c3c1fd91ecfc214aa81ca051902bcce590d",
        ),
        ("macos", "x86_64") => (
            "qjs-darwin-x86_64",
            "fa2c5dc78095daff566b32fab995ced12927875253b84216b91b834af2ef2b74",
        ),
        ("windows", "x86_64") => (
            "qjs-windows-x86_64.exe",
            "ff03398d74ea6e6bd3a8e58058f7003225abcac229d7d57775b7aaae812a49c7",
        ),
        _ => return None,
    })
}

/// What the Android companion app brings: its Python (`libpython.so`),
/// that Python's home (unpacked into Motif's own files) and QuickJS.
#[derive(Debug, Clone, PartialEq)]
pub struct Companion {
    pub python: PathBuf,
    pub home: PathBuf,
    pub quickjs: PathBuf,
    /// Its temporary files' folder.
    pub tmp: PathBuf,
}

impl Companion {
    /// The companion app whose native libraries are in `lib`, its Python
    /// unpacked into `files` (once per `version` of the app), with `tmp`
    /// for temporary files.
    pub fn unpacked(lib: &Path, version: &str, files: &Path, tmp: &Path) -> Result<Self, String> {
        /// Unpacks that failed, by folder and version: not tried again
        /// (each try rewrites tens of MB) until the companion changes.
        static FAILED: Mutex<Vec<(PathBuf, String, String)>> = Mutex::new(Vec::new());
        let into = files.join("ytdlp-python");
        let stamp = into.join(".version");
        // Held while unpacking: everything asking at once waits for one unpack.
        let mut failed = FAILED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((.., err)) = failed.iter().find(|(i, v, _)| *i == into && v == version) {
            return Err(err.clone());
        }
        if std::fs::read_to_string(&stamp).ok().as_deref() != Some(version) {
            let _ = std::fs::remove_dir_all(&into);
            let unpacked = unpack(&lib.join("libpython.zip.so"), &into)
                .and_then(|()| std::fs::write(&stamp, version).map_err(|e| e.to_string()));
            if let Err(err) = unpacked {
                failed.push((into, version.to_owned(), err.clone()));
                return Err(err);
            }
        }
        Ok(Self {
            python: lib.join("libpython.so"),
            home: into.join("usr"),
            quickjs: lib.join("libqjs.so"),
            tmp: tmp.to_owned(),
        })
    }
}

/// Unpacks zip file `zip` into `into`, its symlinks as symlinks. Nothing
/// may land outside `into`, nor point out of it, nor overwrite anything.
fn unpack(zip: &Path, into: &Path) -> Result<(), String> {
    let file = std::fs::File::open(zip).map_err(|e| format!("{}: {e}", zip.display()))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(into).map_err(|e| e.to_string())?;
    let real = into.canonicalize().map_err(|e| e.to_string())?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let shown = entry.name().map(|n| n.into_owned()).unwrap_or_default();
        let name = entry
            .enclosed_name()
            .ok_or_else(|| format!("{shown} would land outside"))?;
        if entry.is_dir() {
            folder(into, &real, &name).map_err(|e| format!("{shown}: {e}"))?;
            continue;
        }
        let parent = folder(into, &real, name.parent().unwrap_or(Path::new("")))
            .map_err(|e| format!("{shown}: {e}"))?;
        let path = parent.join(name.file_name().unwrap_or_default());
        if entry.is_symlink() {
            let mut target = String::new();
            entry
                .read_to_string(&mut target)
                .map_err(|e| e.to_string())?;
            let inside = name.parent().unwrap_or(Path::new("")).join(&target);
            if Path::new(&target).is_absolute() || !stays_inside(&inside) {
                return Err(format!("{shown} points outside"));
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &path).map_err(|e| e.to_string())?;
            continue;
        }
        // Never through a link already there.
        let mut out = std::fs::File::create_new(&path).map_err(|e| format!("{shown}: {e}"))?;
        std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(mode & 0o755);
            std::fs::set_permissions(&path, mode).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Folder `rel` in `into` (really at `real`), made where missing: an error
/// if it is reached through a link that leads outside (links pointing
/// within, one through another, can).
fn folder(into: &Path, real: &Path, rel: &Path) -> Result<PathBuf, String> {
    let mut at = into.to_owned();
    for part in rel.components() {
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_symlink() => {
                let to = at.canonicalize().map_err(|e| e.to_string())?;
                if !to.starts_with(real) || !to.is_dir() {
                    return Err("a link leads outside".into());
                }
            }
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err("not a folder".into()),
            Err(_) => std::fs::create_dir(&at).map_err(|e| e.to_string())?,
        }
    }
    Ok(at)
}

/// Whether relative path `path` stays in its folder, `..` and all.
fn stays_inside(path: &Path) -> bool {
    let mut depth = 0i32;
    for part in path.components() {
        match part {
            std::path::Component::Normal(_) => depth += 1,
            std::path::Component::ParentDir => depth -= 1,
            std::path::Component::CurDir => {}
            _ => return false,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

/// Unpacks yt-dlp's Python script `zip`, whose SHA-256 is `sha`, into `dir`
/// unless it is there: Python keeps its compiled modules only for files, and
/// compiled all of them again for each song run from the zip.
fn unpack_script(dir: &Path, zip: &Path, sha: &str) -> Result<(), String> {
    let into = dir.join(UNPACKED);
    if std::fs::read_to_string(into.join(UNPACKED_FROM)).is_ok_and(|from| from == sha) {
        return Ok(());
    }
    let new = dir.join(".unpacked.new");
    // Gone first: a release that won't unpack runs from its zip, never as the last one.
    for old in [&into, &new] {
        if old.exists() {
            std::fs::remove_dir_all(old).map_err(|e| e.to_string())?;
        }
    }
    unpack(zip, &new)?;
    std::fs::write(new.join(UNPACKED_FROM), sha).map_err(|e| e.to_string())?;
    std::fs::rename(&new, &into).map_err(|e| e.to_string())
}

/// The arguments that make yt-dlp `version` in `dir` keep the YouTube players
/// it prepared, the oldest and other versions' (which may not fit) deleted.
/// Only the players and what else yt-dlp caches go there, never cookies.
pub(crate) fn keep_players(dir: &Path, version: &str) -> std::io::Result<[OsString; 6]> {
    let plugins = dir.join("plugins");
    let plugin = plugins.join("motif/yt_dlp_plugins/extractor/motif.py");
    if std::fs::read(&plugin).ok().as_deref() != Some(PLUGIN.as_bytes()) {
        install(&plugin, PLUGIN.as_bytes(), &sha256(PLUGIN.as_bytes()))
            .map_err(std::io::Error::other)?;
    }
    let caches = dir.join("cache");
    let cache = caches.join(version);
    for other in std::fs::read_dir(&caches).into_iter().flatten().flatten() {
        if other.path() != cache {
            let _ = std::fs::remove_dir_all(other.path());
        }
    }
    let mut players: Vec<_> = (std::fs::read_dir(cache.join(PLAYERS)).into_iter())
        .flatten()
        .flatten()
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f.path())))
        .collect();
    players.sort();
    for (_, old) in players.iter().rev().skip(KEPT_PLAYERS) {
        let _ = std::fs::remove_file(old);
    }
    Ok([
        "--cache-dir".into(),
        cache.into(),
        // The user's own plugins too, as without this.
        "--plugin-dirs".into(),
        "default".into(),
        "--plugin-dirs".into(),
        plugins.into(),
    ])
}

type FindCompanion = Box<dyn Fn() -> Option<Companion> + Send + Sync>;
static COMPANION: OnceLock<FindCompanion> = OnceLock::new();

/// Sets how the Android companion app is found (the app asks Android).
pub fn set_companion(find: impl Fn() -> Option<Companion> + Send + Sync + 'static) {
    let _ = COMPANION.set(Box::new(find));
}

/// The Android companion app, if this device needs one and has it.
pub(crate) fn companion() -> Option<Companion> {
    COMPANION.get().and_then(|find| find())
}

type Fetch = Box<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;

/// Motif's own copy, in `dir`.
pub struct AddOn {
    pub(crate) dir: PathBuf,
    fetch: Fetch,
    asset: Option<&'static str>,
    quickjs: Option<(&'static str, &'static str)>,
    doing: Mutex<Doing>,
    listeners: Mutex<Vec<Box<dyn Fn() + Send + Sync>>>,
}

#[derive(Default)]
struct Doing {
    updating: bool,
    error: Option<String>,
}

static ADD_ON: OnceLock<Arc<AddOn>> = OnceLock::new();

/// Keeps Motif's own copy in `dir`, for this run.
pub(crate) fn init(dir: PathBuf) {
    let _ = ADD_ON.set(Arc::new(AddOn::new(dir, Box::new(download))));
}

/// Motif's own copy, once [`init`] has said where it goes.
pub(crate) fn add_on() -> Option<&'static Arc<AddOn>> {
    ADD_ON.get()
}

impl AddOn {
    fn new(dir: PathBuf, fetch: Fetch) -> Self {
        Self {
            dir,
            fetch,
            asset: asset(),
            quickjs: quickjs(),
            doing: Mutex::default(),
            listeners: Mutex::default(),
        }
    }

    /// The yt-dlp it fetched, if it has.
    pub(crate) fn program(&self) -> Option<PathBuf> {
        let path = self.dir.join(self.asset?);
        path.is_file().then_some(path)
    }

    /// Android's script unpacked, if it is.
    pub(crate) fn script(&self) -> Option<PathBuf> {
        let path = self.dir.join(UNPACKED).join("__main__.py");
        path.is_file().then_some(path)
    }

    /// The QuickJS it fetched, if it has.
    pub(crate) fn quickjs(&self) -> Option<PathBuf> {
        let path = self.dir.join(self.quickjs?.0);
        path.is_file().then_some(path)
    }

    /// Whether it can be fetched here: a build for this platform, and on
    /// Android the companion app to run it.
    pub(crate) fn can_fetch(&self) -> bool {
        self.asset.is_some() && (!cfg!(target_os = "android") || companion().is_some())
    }

    /// Whether it is fetching now, and why it last failed.
    pub(crate) fn doing(&self) -> (bool, Option<String>) {
        let doing = self.lock();
        (doing.updating, doing.error.clone())
    }

    /// Calls `listener` whenever [`AddOn::doing`] changes.
    pub(crate) fn listen(&self, listener: impl Fn() + Send + Sync + 'static) {
        self.listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(listener));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Doing> {
        self.doing.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Tells its listeners to look again.
    pub(crate) fn tell(&self) {
        for listener in self
            .listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            listener();
        }
    }

    /// Fetches it, or updates it if the release has a newer one, on a
    /// thread of its own. Nothing more happens while one runs.
    pub(crate) fn update_soon(self: &Arc<Self>) {
        let this = self.clone();
        let started = std::thread::Builder::new()
            .name("yt-dlp update".into())
            .spawn(move || {
                if let Err(err) = this.update() {
                    tracing::warn!(%err, "can't update yt-dlp");
                }
            });
        if let Err(err) = started {
            tracing::warn!(%err, "can't update yt-dlp");
        }
    }

    /// [`AddOn::update_soon`] if it wasn't checked in `since`.
    fn update_unless_checked(self: &Arc<Self>, since: Duration) {
        let checked = std::fs::metadata(self.dir.join(STAMP)).and_then(|m| m.modified());
        let due = checked.map_or(true, |at| {
            SystemTime::now().duration_since(at).unwrap_or_default() > since
        });
        if due && self.program().is_some() {
            self.update_soon();
        }
    }

    /// A song plays through it: checks for an update at most once a day.
    pub(crate) fn played(self: &Arc<Self>) {
        self.update_unless_checked(DAILY);
    }

    /// A song failed through it: checks for an update now, unless it did
    /// just now.
    pub(crate) fn failed(self: &Arc<Self>) {
        self.update_unless_checked(AFTER_FAILING);
    }

    /// Fetches it, or updates it if the release has a newer one; blocks on
    /// the network. `Ok(false)`: another update was running.
    pub(crate) fn update(&self) -> Result<bool, String> {
        {
            let mut doing = self.lock();
            if doing.updating {
                return Ok(false);
            }
            doing.updating = true;
        }
        self.tell();
        let done = self.fetch_all();
        {
            let mut doing = self.lock();
            doing.updating = false;
            doing.error = done.as_ref().err().cloned();
        }
        self.tell();
        done.map(|()| true)
    }

    fn fetch_all(&self) -> Result<(), String> {
        let asset = self.asset.ok_or("yt-dlp has no build for this device")?;
        if cfg!(target_os = "android") && companion().is_none() {
            return Err("install the yt-dlp add-on app first".into());
        }
        let sums = (self.fetch)(&format!("{RELEASES}SHA2-256SUMS"))?;
        let signature = (self.fetch)(&format!("{RELEASES}SHA2-256SUMS.sig"))?;
        let signed = verify(&sums, &signature)?;
        let stamp = self.dir.join(STAMP);
        let had = std::fs::read_to_string(&stamp)
            .ok()
            .and_then(|s| s.parse::<u32>().ok());
        if had.is_some_and(|had| signed < had) {
            return Err("yt-dlp's release is older than the one installed; not installed".into());
        }
        let sums = String::from_utf8(sums).map_err(|_| "yt-dlp's checksums aren't text")?;
        let want =
            hash_for(&sums, asset).ok_or(format!("yt-dlp's checksums don't list {asset}"))?;
        self.put(asset, &format!("{RELEASES}{asset}"), &want)?;
        if cfg!(target_os = "android")
            && let Err(err) = unpack_script(&self.dir, &self.dir.join(asset), &want)
        {
            tracing::warn!(%err, "can't unpack yt-dlp; run from its zip");
        }
        if let Some((name, want)) = self.quickjs {
            self.put(name, &format!("{QUICKJS}{name}"), want)?;
        }
        std::fs::write(stamp, signed.to_string()).map_err(|e| e.to_string())
    }

    /// Fetches `url` into `name` unless it is there with SHA-256 `want`.
    fn put(&self, name: &str, url: &str, want: &str) -> Result<(), String> {
        let path = self.dir.join(name);
        if std::fs::read(&path).is_ok_and(|have| sha256(&have) == want) {
            return Ok(());
        }
        install(&path, &(self.fetch)(url)?, want)
    }
}

/// Puts `bytes` at `path`, ready to run, if their SHA-256 is `want`; else
/// leaves what is there.
fn install(path: &Path, bytes: &[u8], want: &str) -> Result<(), String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    if sha256(bytes) != want.to_ascii_lowercase() {
        return Err(format!("{name} doesn't match its checksum; not installed"));
    }
    let dir = path.parent().ok_or("no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let new = dir.join(format!(".{name}.new"));
    std::fs::write(&new, bytes).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }
    std::fs::rename(&new, path).map_err(|e| {
        let _ = std::fs::remove_file(&new);
        format!("can't replace {name}: {e}")
    })
}

/// Whether `signature` is a good signature of `sums` by yt-dlp's key.
/// Checks `signature` on `sums` against yt-dlp's key: when it was signed,
/// in seconds since 1970.
fn verify(sums: &[u8], signature: &[u8]) -> Result<u32, String> {
    let (key, _) = SignedPublicKey::from_string(KEY).map_err(|e| format!("yt-dlp's key: {e}"))?;
    let signature = DetachedSignature::from_bytes(signature)
        .map_err(|e| format!("yt-dlp's checksums have no signature: {e}"))?;
    signature
        .verify(&key, sums)
        .map_err(|_| "yt-dlp's checksums aren't signed by yt-dlp; not installed")?;
    let signed = signature.signature.created();
    signed
        .map(|t| t.as_secs())
        .ok_or_else(|| "yt-dlp's signature isn't dated".into())
}

/// The SHA-256 SHA2-256SUMS lists for file `name`.
fn hash_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        let file = file.trim_start().trim_start_matches('*');
        (file == name && hash.len() == 64).then(|| hash.to_ascii_lowercase())
    })
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `url`'s body, at most [`MAX_FILE`] bytes.
fn download(url: &str) -> Result<Vec<u8>, String> {
    let response = crate::online::client()?
        .get(url)
        .timeout(Duration::from_secs(10 * 60))
        .send()
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("{url} answered {}", response.status()));
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(format!("{url} is too big"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUMS: &[u8] = include_bytes!("testdata/SHA2-256SUMS");
    const SIGNATURE: &[u8] = include_bytes!("testdata/SHA2-256SUMS.sig");

    #[test]
    fn yt_dlps_signed_checksums_are_believed_and_nothing_else() {
        verify(SUMS, SIGNATURE).unwrap();
        let mut changed = SUMS.to_vec();
        changed[0] ^= 1;
        assert!(verify(&changed, SIGNATURE).is_err(), "a changed checksum");
        assert!(verify(SUMS, b"not a signature").is_err());
        assert!(verify(SUMS, &SIGNATURE[..SIGNATURE.len() - 8]).is_err());
    }

    #[test]
    fn a_files_checksum_is_found_by_its_whole_name() {
        let sums = std::str::from_utf8(SUMS).unwrap();
        assert_eq!(
            hash_for(sums, "yt-dlp_linux").as_deref(),
            Some("57fb976d662123be366065e364f0f4a8924007c2988c7b1ca3b309201333cc7a")
        );
        assert_ne!(
            hash_for(sums, "yt-dlp_linux"),
            hash_for(sums, "yt-dlp_linux.zip")
        );
        assert_eq!(hash_for(sums, "yt-dlp_lin"), None);
        assert_eq!(hash_for("abc  yt-dlp\n", "yt-dlp"), None, "not a SHA-256");
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("motif-addon-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn only_a_file_matching_its_checksum_is_installed() {
        let path = scratch("install").join("yt-dlp");
        let good = sha256(b"new");
        assert!(install(&path, b"tampered", &good).is_err());
        assert!(!path.exists(), "nothing installed");
        install(&path, b"new", &good.to_ascii_uppercase()).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        install(&path, b"newer", &sha256(b"newer")).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"newer", "replaced");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = path.metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111, "runs");
        }
    }

    /// An add-on fetching from `files` (URL ends → bytes), noting what it asked.
    fn served(name: &str, files: Vec<(&'static str, Vec<u8>)>) -> (AddOn, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        let fetch = move |url: &str| {
            log.lock().unwrap().push(url.to_owned());
            files
                .iter()
                .find(|(end, _)| url.ends_with(end))
                .map(|(_, bytes)| bytes.clone())
                .ok_or_else(|| format!("{url}: 404"))
        };
        let mut add_on = AddOn::new(scratch(name), Box::new(fetch));
        (add_on.asset, add_on.quickjs) = (Some("yt-dlp_linux"), None);
        (add_on, asked)
    }

    #[test]
    fn a_release_older_than_the_one_installed_isnt_put_back() {
        let (add_on, asked) = served(
            "older",
            vec![("SUMS", SUMS.to_vec()), ("SUMS.sig", SIGNATURE.to_vec())],
        );
        std::fs::create_dir_all(&add_on.dir).unwrap();
        let signed = verify(SUMS, SIGNATURE).unwrap();
        std::fs::write(add_on.dir.join(STAMP), (signed + 1).to_string()).unwrap();
        let err = add_on.update().unwrap_err();
        assert!(err.contains("older"), "{err}");
        assert_eq!(asked.lock().unwrap().len(), 2, "the program isn't fetched");
    }

    #[test]
    fn checksums_not_signed_by_yt_dlp_fetch_nothing() {
        let mut forged = SUMS.to_vec();
        forged.extend_from_slice(b"\n");
        let (add_on, asked) = served(
            "forged",
            vec![("SUMS", forged), ("SUMS.sig", SIGNATURE.to_vec())],
        );
        let err = add_on.update().unwrap_err();
        assert!(err.contains("signed"), "{err}");
        assert_eq!(asked.lock().unwrap().len(), 2, "the program isn't fetched");
        assert!(add_on.program().is_none());
        assert_eq!(add_on.doing(), (false, Some(err)), "shown");
    }

    #[test]
    fn a_program_not_matching_the_signed_checksum_isnt_installed() {
        let (add_on, _) = served(
            "mismatch",
            vec![
                ("SUMS", SUMS.to_vec()),
                ("SUMS.sig", SIGNATURE.to_vec()),
                ("yt-dlp_linux", b"#!/bin/sh\necho evil\n".to_vec()),
            ],
        );
        let err = add_on.update().unwrap_err();
        assert!(err.contains("checksum"), "{err}");
        assert!(add_on.program().is_none());
        assert!(!add_on.dir.join(STAMP).exists(), "not counted as checked");
    }

    /// A zip of `entries`: (name, contents, a symlink).
    fn zipped(name: &str, entries: &[(&str, &str, bool)]) -> PathBuf {
        use std::io::Write;
        let path = scratch(name).with_extension("zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, contents, link) in entries {
            if *link {
                zip.add_symlink(*name, *contents, options).unwrap();
            } else {
                zip.start_file(*name, options.unix_permissions(0o755))
                    .unwrap();
                zip.write_all(contents.as_bytes()).unwrap();
            }
        }
        zip.finish().unwrap();
        path
    }

    // Symlinks are made on Unix only; the companion is Android's.
    #[cfg(unix)]
    #[test]
    fn the_companions_python_unpacks_with_its_symlinks_once_per_version() {
        let lib = scratch("companion-lib");
        std::fs::create_dir_all(&lib).unwrap();
        let zip = zipped(
            "python",
            &[
                ("usr/lib/libz.so.1", "z", false),
                ("usr/lib/libz.so", "libz.so.1", true),
                ("usr/bin/python3", "#!", false),
            ],
        );
        std::fs::rename(&zip, lib.join("libpython.zip.so")).unwrap();
        let files = scratch("companion-files");
        let companion = Companion::unpacked(&lib, "7-1", &files, Path::new("/tmp")).unwrap();
        assert_eq!(companion.python, lib.join("libpython.so"));
        assert_eq!(companion.home, files.join("ytdlp-python/usr"));
        let home = &companion.home;
        assert_eq!(
            std::fs::read_to_string(home.join("lib/libz.so")).unwrap(),
            "z"
        );
        assert!(home.join("lib/libz.so").is_symlink());
        std::fs::write(home.join("lib/libz.so.1"), "changed").unwrap();
        Companion::unpacked(&lib, "7-1", &files, Path::new("/tmp")).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("lib/libz.so.1")).unwrap(),
            "changed",
            "kept"
        );
        Companion::unpacked(&lib, "8-2", &files, Path::new("/tmp")).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("lib/libz.so.1")).unwrap(),
            "z",
            "a new version"
        );
    }

    // Symlinks are made on Unix only; the companion is Android's.
    #[cfg(unix)]
    #[test]
    fn nothing_unpacks_outside_its_folder() {
        for (name, entries) in [
            ("escape", vec![("../evil", "x", false)]),
            ("absolute-link", vec![("usr/lib/x", "/etc/passwd", true)]),
            ("climbing-link", vec![("usr/x", "../../x", true)]),
            // Each link stays within as written, but through the first the
            // second climbs out.
            (
                "chained-links",
                vec![
                    ("a/b", "..", true),
                    ("a/b/c", "..", true),
                    ("a/b/c/motif-chained-escape", "x", false),
                ],
            ),
        ] {
            let into = scratch(&format!("unpack-{name}"));
            let err = unpack(&zipped(name, &entries), &into).unwrap_err();
            assert!(err.contains("outside"), "{name}: {err}");
            assert!(!into.join("../evil").exists());
            assert!(!into.join("../motif-chained-escape").exists());
        }
        let into = scratch("unpack-inside");
        unpack(&zipped("inside", &[("usr/lib/x", "../bin/y", true)]), &into).unwrap();
        assert!(into.join("usr/lib/x").is_symlink(), "a link within stays");
    }

    #[test]
    fn a_companion_that_wont_unpack_isnt_tried_again_until_it_changes() {
        let lib = scratch("broken-lib");
        let files = scratch("broken-files");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(lib.join("libpython.zip.so"), "not a zip").unwrap();
        assert!(Companion::unpacked(&lib, "1", &files, Path::new("/tmp")).is_err());
        let zip = zipped("mended", &[("usr/bin/python3", "#!", false)]);
        std::fs::rename(&zip, lib.join("libpython.zip.so")).unwrap();
        assert!(
            Companion::unpacked(&lib, "1", &files, Path::new("/tmp")).is_err(),
            "tried again"
        );
        Companion::unpacked(&lib, "2", &files, Path::new("/tmp")).unwrap();
        assert!(files.join("ytdlp-python/usr/bin/python3").exists());
    }

    #[test]
    fn the_script_unpacks_once_per_release_and_a_broken_one_runs_from_its_zip() {
        let dir = scratch("script");
        std::fs::create_dir_all(&dir).unwrap();
        let main = dir.join(UNPACKED).join("__main__.py");
        let read = || std::fs::read_to_string(&main).ok();
        let one = zipped("script-one", &[("__main__.py", "one", false)]);
        unpack_script(&dir, &one, "1").unwrap();
        assert_eq!(read().as_deref(), Some("one"));
        std::fs::write(&main, "kept").unwrap();
        unpack_script(&dir, &one, "1").unwrap();
        assert_eq!(read().as_deref(), Some("kept"), "the same release");
        let two = zipped("script-two", &[("__main__.py", "two", false)]);
        unpack_script(&dir, &two, "2").unwrap();
        assert_eq!(read().as_deref(), Some("two"));
        std::fs::write(&two, "not a zip").unwrap();
        assert!(unpack_script(&dir, &two, "3").is_err());
        assert_eq!(read(), None, "never an older release than the zip");
    }

    #[test]
    fn the_newest_players_are_kept_for_the_yt_dlp_that_runs() {
        let dir = scratch("players");
        let args = keep_players(&dir, "2026.12.12").unwrap();
        let cache = dir.join("cache").join("2026.12.12");
        let players = cache.join(PLAYERS);
        assert!(args.contains(&cache.into_os_string()));
        std::fs::create_dir_all(&players).unwrap();
        for age in 0..KEPT_PLAYERS as u64 + 2 {
            let file = std::fs::File::create(players.join(format!("{age}.json"))).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age * 60))
                .unwrap();
        }
        keep_players(&dir, "2026.12.12").unwrap();
        let mut left: Vec<_> = (std::fs::read_dir(&players).unwrap())
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["0.json", "1.json", "2.json", "3.json"]);
        keep_players(&dir, "2026.12.30").unwrap();
        assert!(!players.exists(), "another yt-dlp may read them otherwise");
    }

    /// Fetches the real release and QuickJS: `cargo test -p sources -- --ignored`.
    #[test]
    #[ignore = "fetches yt-dlp and QuickJS-NG from GitHub (about 45 MB)"]
    fn the_latest_release_installs_and_runs() {
        let dir = scratch("real");
        let add_on = AddOn::new(dir.clone(), Box::new(download));
        assert!(add_on.update().unwrap());
        let program = add_on.program().unwrap();
        let version = std::process::Command::new(&program)
            .arg("--version")
            .output()
            .unwrap();
        assert!(version.status.success());
        let quickjs = add_on.quickjs().unwrap();
        let ran = std::process::Command::new(quickjs)
            .args(["-e", "print(6*7)"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&ran.stdout).trim(), "42");
        let modified = program.metadata().unwrap().modified().unwrap();
        add_on.update().unwrap();
        assert_eq!(
            program.metadata().unwrap().modified().unwrap(),
            modified,
            "up to date: not fetched again"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
