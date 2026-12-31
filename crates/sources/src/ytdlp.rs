//! yt-dlp, which plays YouTube and other sites (#382): found here, a
//! link's songs looked up, and a song fetched whole by it into a file that
//! is read as it grows.

use std::{
    collections::{HashMap, VecDeque},
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use engine::ByteSource;
use protocol::SourceStatus;
use serde_json::Value;

use crate::{Album, Item, Track};

/// The oldest yt-dlp that solves YouTube's JS challenges with an outside
/// JS runtime (EJS); older ones fail on most songs.
const OLDEST: (u32, u32, u32) = (2025, 11, 12);
/// The oldest Node yt-dlp runs its challenge solver with.
const OLDEST_NODE: u32 = 22;
/// How long a fetch may go without a new byte before a read waits no more.
const STALL: Duration = Duration::from_secs(30);
/// How often a read waiting for bytes looks again.
const POLL: Duration = Duration::from_millis(25);
/// How often [`Fetches::fetched`] looks whether a fetch has ended.
const FETCH_POLL: Duration = Duration::from_millis(250);
/// The most of a song of no known size fetched whole before it plays: a
/// stream that goes on (a live one slipping past) mustn't fill the disk.
const MAX_WHOLE: u64 = 1 << 30;
/// How long looking a link up may take (a linked engine asking waits as long).
const LOOK_UP: Duration = Duration::from_secs(90);

/// A recent yt-dlp here, and the JS runtime it runs, if any.
#[derive(Debug, Clone, PartialEq)]
pub struct YtDlp {
    program: PathBuf,
    /// The script `program` runs: yt-dlp's, run by the Android companion's
    /// Python.
    script: Option<PathBuf>,
    env: Vec<(&'static str, PathBuf)>,
    /// For `--js-runtimes`: `deno:/path`, `node:/path` or `quickjs:/path`.
    /// YouTube needs one; most other sites don't.
    js: Option<String>,
    pub(crate) version: String,
    /// The folder of Motif's own copy ([`crate::addon`]), which updates
    /// itself; none for the system's.
    pub(crate) own: Option<PathBuf>,
    /// How it signs in to YouTube, if it does (#404).
    sign_in: Option<SignIn>,
}

/// What yt-dlp's bot check is said as (#404).
pub const BOT_CHECK: &str =
    "YouTube wants this device to sign in. Try again later, or sign in under Settings → Sources";

/// Whether YouTube's bot check stopped the last YouTube song yt-dlp tried.
static BOT_CHECKED: AtomicBool = AtomicBool::new(false);

/// Whether YouTube is asking this device to sign in: its bot check stopped
/// the last YouTube song tried (none has played since).
pub fn bot_checked() -> bool {
    BOT_CHECKED.load(Ordering::Relaxed)
}

/// Forgets the bot check, as a new sign-in may pass it.
pub fn forget_bot_check() {
    BOT_CHECKED.store(false, Ordering::Relaxed);
}

/// The browsers yt-dlp reads cookies from (`--cookies-from-browser`).
const BROWSERS: [(&str, &str); 9] = [
    ("brave", "Brave"),
    ("chrome", "Chrome"),
    ("chromium", "Chromium"),
    ("edge", "Edge"),
    ("firefox", "Firefox"),
    ("opera", "Opera"),
    ("safari", "Safari"),
    ("vivaldi", "Vivaldi"),
    ("whale", "Whale"),
];

/// YouTube's login cookies: one of them is there once signed in.
const LOGIN: [&str; 3] = ["SAPISID", "__Secure-1PAPISID", "__Secure-3PAPISID"];

/// `browser`'s name, as shown.
fn browser_name(browser: &str) -> &str {
    BROWSERS
        .iter()
        .find(|(id, _)| *id == browser)
        .map_or(browser, |(_, name)| name)
}

/// The browsers with a cookie store in their usual place on this
/// computer, the ones yt-dlp finds by name.
pub fn browsers() -> Vec<&'static str> {
    dirs::home_dir()
        .map(|home| browsers_in(&home))
        .unwrap_or_default()
}

/// [`browsers`], with `home` the user's home folder.
fn browsers_in(home: &Path) -> Vec<&'static str> {
    (BROWSERS.iter())
        .filter(|(id, _)| cookie_stores(id).iter().any(|dir| home.join(dir).is_dir()))
        .map(|(id, _)| *id)
        .collect()
}

/// Where yt-dlp looks for `browser`'s profiles, under the home folder.
fn cookie_stores(browser: &str) -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        match browser {
            "brave" => &["Library/Application Support/BraveSoftware/Brave-Browser"],
            "chrome" => &["Library/Application Support/Google/Chrome"],
            "chromium" => &["Library/Application Support/Chromium"],
            "edge" => &["Library/Application Support/Microsoft Edge"],
            "firefox" => &["Library/Application Support/Firefox"],
            "opera" => &["Library/Application Support/com.operasoftware.Opera"],
            "safari" => &[
                "Library/Containers/com.apple.Safari/Data/Library/Cookies",
                "Library/Cookies",
            ],
            "vivaldi" => &["Library/Application Support/Vivaldi"],
            "whale" => &["Library/Application Support/Naver/Whale"],
            _ => &[],
        }
    } else if cfg!(windows) {
        match browser {
            "brave" => &["AppData/Local/BraveSoftware/Brave-Browser/User Data"],
            "chrome" => &["AppData/Local/Google/Chrome/User Data"],
            "chromium" => &["AppData/Local/Chromium/User Data"],
            "edge" => &["AppData/Local/Microsoft/Edge/User Data"],
            "firefox" => &["AppData/Roaming/Mozilla/Firefox/Profiles"],
            "opera" => &["AppData/Roaming/Opera Software/Opera Stable"],
            "vivaldi" => &["AppData/Local/Vivaldi/User Data"],
            "whale" => &["AppData/Local/Naver/Naver Whale/User Data"],
            _ => &[],
        }
    } else if cfg!(target_os = "android") {
        &[]
    } else {
        match browser {
            "brave" => &[".config/BraveSoftware/Brave-Browser"],
            "chrome" => &[".config/google-chrome"],
            "chromium" => &[".config/chromium", "snap/chromium/common/chromium"],
            "edge" => &[".config/microsoft-edge"],
            "firefox" => &[
                ".mozilla/firefox",
                "snap/firefox/common/.mozilla/firefox",
                ".var/app/org.mozilla.firefox/.mozilla/firefox",
            ],
            "opera" => &[".config/opera"],
            "vivaldi" => &[".config/vivaldi"],
            "whale" => &[".config/naver-whale"],
            _ => &[],
        }
    }
}

/// How yt-dlp signs in to YouTube (#404): what the YouTube Music source's
/// sign-in keeps in the keyring, and passes to yt-dlp for YouTube's pages only.
#[derive(Debug, Clone, PartialEq)]
pub enum SignIn {
    /// `--cookies-from-browser`: that browser's own sign-in, read each run.
    Browser(String),
    /// `--cookies`: a cookies.txt (imported, or made by Android's sign-in
    /// page), only its YouTube cookies.
    Cookies(String),
}

impl SignIn {
    /// A credential or the secret kept of one: `browser:<name>`, or a
    /// cookies.txt's text.
    pub fn parse(credential: &str) -> Result<SignIn, String> {
        if let Some(browser) = credential.strip_prefix("browser:") {
            if cfg!(target_os = "android") {
                return Err("there's no browser to read on Android: sign in instead".into());
            }
            return match BROWSERS.iter().find(|(id, _)| *id == browser) {
                Some((id, _)) => Ok(SignIn::Browser((*id).into())),
                None => Err(format!("yt-dlp can't read {browser:?}'s sign-in")),
            };
        }
        let youtube = |line: &&str| {
            let domain = line.split('\t').next().unwrap_or_default();
            let domain = domain.strip_prefix("#HttpOnly_").unwrap_or(domain);
            line.split('\t').count() == 7
                && (domain.trim_start_matches('.') == "youtube.com"
                    || domain.ends_with(".youtube.com"))
        };
        let kept: Vec<&str> = credential.lines().map(str::trim).filter(youtube).collect();
        if kept.is_empty() {
            return Err(
                "that file has no YouTube cookies: export them from a browser signed in to YouTube"
                    .into(),
            );
        }
        let login = |line: &&str| {
            line.split('\t')
                .nth(5)
                .is_some_and(|name| LOGIN.contains(&name))
        };
        if !kept.iter().any(login) {
            return Err("those cookies aren't signed in to YouTube: export them from a browser signed in to YouTube".into());
        }
        Ok(SignIn::Cookies(format!(
            "# Netscape HTTP Cookie File\n{}\n",
            kept.join("\n")
        )))
    }

    /// What is kept in the keyring, read back by [`SignIn::parse`].
    pub fn secret(&self) -> String {
        match self {
            SignIn::Browser(id) => format!("browser:{id}"),
            SignIn::Cookies(text) => text.clone(),
        }
    }

    /// How Settings says it: "Signed in to YouTube …".
    pub fn user(&self) -> String {
        match self {
            SignIn::Browser(id) => format!("through {}", browser_name(id)),
            SignIn::Cookies(_) => "with imported cookies".into(),
        }
    }
}

/// Whether `url` is one of YouTube's pages: the only ones yt-dlp gets
/// YouTube's sign-in for.
pub fn is_youtube(url: &str) -> bool {
    let host = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned));
    host.is_some_and(|h| {
        ["youtube.com", "youtu.be"]
            .iter()
            .any(|d| h == *d || h.ends_with(&format!(".{d}")))
    })
}

/// A cookies.txt written for one run of yt-dlp, only this user can read;
/// deleted once dropped.
#[derive(Debug)]
struct Jar(PathBuf);

impl Jar {
    fn write(at: PathBuf, cookies: &str) -> io::Result<Jar> {
        let _ = std::fs::remove_file(&at);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        std::io::Write::write_all(&mut options.open(&at)?, cookies.as_bytes())?;
        Ok(Jar(at))
    }
}

impl Drop for Jar {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The files that make up a yt-dlp to run, each with when it changed.
type Key = Vec<Option<(PathBuf, SystemTime)>>;
/// What was found last, by [`Key`]: finding it runs it, too slow for every
/// [`crate::Source::status`].
type Found = Option<(Key, Result<YtDlp, SourceStatus>)>;
static FOUND: Mutex<Found> = Mutex::new(None);

impl YtDlp {
    /// The yt-dlp to run, or what is missing: a recent one on `PATH`, else
    /// Motif's own copy.
    pub fn find() -> Result<YtDlp, SourceStatus> {
        let system = on_path("yt-dlp");
        let own = own_copy();
        let stamp = |p: &PathBuf| Some((p.clone(), p.metadata().ok()?.modified().ok()?));
        let key: Key = [system.as_ref(), own.as_ref().map(|o| &o.program)]
            .into_iter()
            .chain(own.iter().map(|o| o.script.as_ref()))
            .map(|p| p.and_then(stamp))
            .collect();
        let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((was, found)) = &*found
            && *was == key
        {
            return found.clone();
        }
        let now = Self::check(system, own);
        *found = Some((key, now.clone()));
        now
    }

    fn check(system: Option<PathBuf>, own: Option<YtDlp>) -> Result<YtDlp, SourceStatus> {
        let js = system_js();
        let mut too_old = None;
        if let Some(program) = system {
            let ytdlp = YtDlp {
                program,
                script: None,
                env: Vec::new(),
                js: js.clone(),
                version: String::new(),
                own: None,
                sign_in: None,
            };
            match ytdlp.output("--version") {
                Some(version) if recent_enough(&version) => {
                    return Ok(YtDlp { version, ..ytdlp });
                }
                Some(version) => too_old = Some(version),
                None => {}
            }
        }
        if let Some(own) = own {
            return match own.output("--version") {
                Some(version) => Ok(YtDlp {
                    version,
                    js: js.or(own.js.clone()),
                    ..own
                }),
                None => Err(SourceStatus::Broken {
                    reason: "Motif's copy of yt-dlp doesn't run; update it in Settings → Sources"
                        .into(),
                }),
            };
        }
        Err(match too_old {
            Some(version) => SourceStatus::Broken {
                reason: format!(
                    "yt-dlp {version} is too old; Motif needs {}.{:02}.{:02} or newer",
                    OLDEST.0, OLDEST.1, OLDEST.2
                ),
            },
            None => SourceStatus::NeedsAddOn {
                add_on: "yt-dlp".into(),
            },
        })
    }

    /// What `--version` and the like print, trimmed, if it runs.
    fn output(&self, arg: &str) -> Option<String> {
        let mut command = self.command();
        command.arg(arg).stdin(Stdio::null()).stderr(Stdio::null());
        let out = command.output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (out.status.success() && !text.is_empty()).then_some(text)
    }

    /// Whether it has a JS runtime to solve YouTube's challenges with.
    pub fn has_js(&self) -> bool {
        self.js.is_some()
    }

    /// The song or songs at `url`, as yt-dlp sees them: a playlist's songs
    /// listed without looking each up. Blocks on the network.
    /// `jar` is where its sign-in's cookies may be written for the while.
    pub fn look_up(&self, url: &str, jar: &Path) -> Result<Item, String> {
        let mut command = self.command();
        let _jar = self
            .sign_in(&mut command, jar)
            .map_err(|e| format!("can't sign in: {e}"))?;
        command.args(["--no-warnings", "-J", "--flat-playlist", "--", url]);
        let out = output_within(command, LOOK_UP).map_err(|e| format!("can't run yt-dlp: {e}"))?;
        if !out.status.success() {
            return Err(last_error(&String::from_utf8_lossy(&out.stderr)));
        }
        parse_info(&out.stdout)
    }

    /// Whether yt-dlp reads `browser`'s cookies here and they are signed in
    /// to YouTube. Run with no URL, it reaches nothing: it writes all the
    /// browser's cookies to `jar`, read and deleted at once.
    pub fn check_browser(&self, browser: &str, jar: &Path) -> Result<(), String> {
        let name = browser_name(browser);
        // yt-dlp reads it first: an empty one isn't a cookies file.
        let file = Jar::write(jar.to_owned(), "# Netscape HTTP Cookie File\n")
            .map_err(|e| format!("can't check {name}'s sign-in: {e}"))?;
        let mut command = self.command();
        command
            .args(["--cookies-from-browser", browser])
            .arg("--cookies")
            .arg(&file.0);
        let out = output_within(command, LOOK_UP).map_err(|e| format!("can't run yt-dlp: {e}"))?;
        let cookies = std::fs::read_to_string(&file.0).unwrap_or_default();
        drop(file);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if let Some(error) = stderr.lines().rfind(|l| l.starts_with("ERROR:")) {
            let error = error.trim_start_matches("ERROR:").trim();
            return Err(format!("couldn't read {name}'s cookies: {error}"));
        }
        // yt-dlp takes the keyring's first "<name> Safe Storage" key, which may
        // be another app's: every cookie then decrypts to nothing.
        let undecrypted = cookies.lines().any(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            fields.len() == 7 && LOGIN.contains(&fields[5]) && fields[6].is_empty()
        });
        if undecrypted {
            return Err(format!(
                "couldn't decrypt {name}'s cookies: yt-dlp got the wrong key from the system keyring \
                 (another app may keep one named \"{name} Safe Storage\" too); import a cookies.txt instead"
            ));
        }
        match SignIn::parse(&cookies) {
            Ok(_) => Ok(()),
            Err(_) => Err(format!("{name} isn't signed in to YouTube")),
        }
    }

    /// The same, signing in to YouTube as `sign_in` says.
    pub fn signed_in(self, sign_in: Option<SignIn>) -> Self {
        Self { sign_in, ..self }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.script).envs(self.env.iter().cloned());
        command.arg("--ignore-config");
        if let Some(js) = &self.js {
            command.args(["--js-runtimes", js]);
        }
        // Its version isn't known yet when it is asked for it.
        if let Some(dir) = self.own.as_ref().filter(|_| !self.version.is_empty()) {
            match crate::addon::keep_players(dir, &self.version) {
                Ok(args) => {
                    command.args(args);
                }
                Err(err) => tracing::warn!(%err, "YouTube songs will start slowly"),
            }
        }
        command
    }

    /// Adds the sign-in to `command`: its cookies written to `jar`, kept
    /// while the returned [`Jar`] is.
    fn sign_in(&self, command: &mut Command, jar: &Path) -> io::Result<Option<Jar>> {
        match &self.sign_in {
            None => Ok(None),
            Some(SignIn::Browser(browser)) => {
                command.args(["--cookies-from-browser", browser]);
                Ok(None)
            }
            Some(SignIn::Cookies(cookies)) => {
                let jar = Jar::write(jar.to_owned(), cookies)?;
                command.arg("--cookies").arg(&jar.0);
                Ok(Some(jar))
            }
        }
    }

    /// Starts fetching `url`'s audio, as `format` picks it, whole into `to`:
    /// the fetch, once yt-dlp has found the stream and said its size. A
    /// stream of no known size (most sites' HLS) is fetched to its end
    /// first.
    pub fn fetch(&self, url: &str, format: &str, to: &Path) -> io::Result<Download> {
        let fetched = self.start(url, format, to);
        if is_youtube(url) {
            match &fetched {
                Ok(_) => forget_bot_check(),
                Err(e) if e.to_string() == BOT_CHECK => BOT_CHECKED.store(true, Ordering::Relaxed),
                Err(_) => {}
            }
        }
        if let Some(add_on) = crate::addon::add_on() {
            // Motif's own copy updates itself as it is used, and when it fails.
            match &fetched {
                Ok(_) if self.own.is_some() => add_on.played(),
                Err(_) if self.own.is_some() => add_on.failed(),
                _ => {}
            }
            // What Settings shows may have changed (a copy replaced or broken).
            add_on.tell();
        }
        fetched
    }

    fn start(&self, url: &str, format: &str, to: &Path) -> io::Result<Download> {
        let _ = std::fs::remove_file(to);
        let mut command = self.command();
        let jar = self.sign_in(&mut command, &to.with_extension("cookies"))?;
        let mut child = command
            // No ffmpeg fixups: the engine reads the stream as it comes.
            .args([
                "--no-playlist",
                "--no-part",
                "--no-mtime",
                "--fixup",
                "never",
            ])
            .args(["-f", format])
            // Fragments (most sites' HLS) four at once: a cold song comes about 2.5× sooner.
            .args(["--concurrent-fragments", "4"])
            // A live stream never ends: it can't be fetched whole.
            .args(["--match-filter", "!is_live"])
            .args(["--print", "before_dl:%(filesize|NA)s %(abr|NA)s"])
            .arg("--no-simulate")
            .arg("-o")
            .arg(to)
            .args(["--", url])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let child = Arc::new(Mutex::new(child));
        let done = Arc::new(Mutex::new(None));
        let (said, size) = std::sync::mpsc::channel();
        let (watched, ended) = (child.clone(), done.clone());
        std::thread::Builder::new()
            .name("yt-dlp".into())
            .spawn(move || {
                let mut line = String::new();
                if let Some(out) = stdout {
                    let _ = BufReader::new(out).read_line(&mut line);
                }
                let _ = said.send(line.trim().to_owned());
                let mut errors = String::new();
                if let Some(mut err) = stderr {
                    let _ = err.read_to_string(&mut errors);
                }
                let status = watched.lock().unwrap_or_else(|e| e.into_inner()).wait();
                // The cookies go as soon as yt-dlp does.
                drop(jar);
                let result = match status {
                    Ok(status) if status.success() => Ok(()),
                    _ => Err(last_error(&errors)),
                };
                *ended.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            })?;
        let mut fetch = Download {
            path: to.to_owned(),
            len: 0,
            kbps: None,
            child,
            done,
        };
        // Its size, then the bitrate it picked (#402), "NA" for either it doesn't know.
        let said = size.recv_timeout(Duration::from_secs(60)).map(|line| {
            let mut words = line.split_whitespace();
            let size = words.next().unwrap_or_default().to_owned();
            fetch.kbps = words
                .next()
                .and_then(|abr| abr.parse::<f64>().ok())
                .map(|k| k.round() as u32);
            size
        });
        match said {
            Ok(said) if said.parse::<u64>().is_ok() => {
                fetch.len = said.parse().unwrap_or_default();
                Ok(fetch)
            }
            // shortcut: no known size (an approximate one would cut it short) plays once fetched whole; streams as it grows if the engine learns unknown lengths.
            Ok(said) if said == "NA" => {
                fetch.whole(MAX_WHOLE)?;
                fetch.len = fetch.here();
                Ok(fetch)
            }
            Ok(_) => {
                // It said nothing: it failed, and is ending.
                let waited = Instant::now();
                while fetch.ended().is_none() && waited.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(POLL);
                }
                Err(io::Error::other(
                    fetch.ended().and_then(Result::err).unwrap_or_else(|| {
                        "yt-dlp found no audio stream (live ones can't play)".into()
                    }),
                ))
            }
            Err(_) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "yt-dlp took over a minute to find the stream",
            )),
        }
    }
}

/// A song yt-dlp fetches whole into a file. Stops it and deletes the file
/// once dropped (when nothing reads it).
pub struct Download {
    path: PathBuf,
    len: u64,
    /// The bitrate of the stream it picked, if it said.
    kbps: Option<u32>,
    child: Arc<Mutex<Child>>,
    /// How yt-dlp ended, once it has.
    done: Arc<Mutex<Option<Result<(), String>>>>,
}

impl Fetch for Download {
    fn ended(&self) -> Option<Result<(), String>> {
        self.done.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn is_whole(&self) -> bool {
        self.here() >= self.len
    }
}

impl Download {
    /// A reader of the song from its start.
    pub fn reader(self: &Arc<Self>) -> Reader {
        Reader {
            download: self.clone(),
            file: None,
            pos: 0,
        }
    }

    /// Bytes in the file now.
    fn here(&self) -> u64 {
        self.path.metadata().map_or(0, |m| m.len())
    }

    /// Waits for the fetch to end well: an error if it fails, stalls or
    /// grows past `max` bytes.
    fn whole(&self, max: u64) -> io::Result<()> {
        let (mut had, mut since) = (0, Instant::now());
        loop {
            match self.ended() {
                Some(Ok(())) => return Ok(()),
                Some(Err(err)) => return Err(io::Error::other(err)),
                None => {}
            }
            let here = self.here();
            if here > max {
                return Err(io::Error::other("too long to fetch whole (a live stream?)"));
            }
            if here != had {
                (had, since) = (here, Instant::now());
            } else if since.elapsed() > STALL {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the song stopped coming",
                ));
            }
            std::thread::sleep(POLL);
        }
    }
}

/// A song being fetched whole into a file, which goes with it.
pub trait Fetch {
    /// How the fetch ended, if it has.
    fn ended(&self) -> Option<Result<(), String>>;
    /// Whether all of the song is in the file, once the fetch ended well.
    fn is_whole(&self) -> bool;
}

/// Songs being fetched, by key, each with what its source keeps of it
/// (`T`), shared by every stream of each.
pub struct Fetches<T, D = Download> {
    /// Where songs are fetched to.
    dir: PathBuf,
    songs: Mutex<HashMap<String, (Weak<D>, T)>>,
    /// The songs opened last, kept a while with no stream open: the engine
    /// opens a song, drops it and opens it again to find its decoder, and
    /// going back a song or two should not fetch it again.
    kept: Mutex<VecDeque<Arc<D>>>,
    /// One fetch starting per song at a time: a second open (a preload and
    /// a play, a retry) waits for it and shares it.
    starting: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Numbers each fetch's file.
    pub(crate) count: AtomicU64,
}

impl<T: Clone, D: Fetch> Fetches<T, D> {
    /// Fetches songs into `dir`, emptied first (a crash leaves files there).
    pub fn new(dir: PathBuf) -> Self {
        let _ = std::fs::remove_dir_all(&dir);
        Self {
            dir,
            songs: Mutex::default(),
            kept: Mutex::default(),
            starting: Mutex::default(),
            count: AtomicU64::new(0),
        }
    }

    /// Song `key` being fetched, or fetched from now by `start` into the
    /// file it is given, and what was kept with it.
    pub fn get(
        &self,
        key: &str,
        start: impl FnOnce(&Path) -> io::Result<(D, T)>,
    ) -> io::Result<(Arc<D>, T)> {
        let gate = {
            let mut starting = self.starting.lock().unwrap_or_else(|e| e.into_inner());
            starting.retain(|_, gate| Arc::strong_count(gate) > 1);
            starting.entry(key.to_owned()).or_default().clone()
        };
        let _one = gate.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(held) = self.held(key) {
            return Ok(held);
        }
        let (download, kept) = start(&self.scratch()?)?;
        let download = Arc::new(download);
        let mut songs = self.songs.lock().unwrap_or_else(|e| e.into_inner());
        songs.retain(|_, (d, _)| d.strong_count() > 0);
        songs.insert(key.to_owned(), (Arc::downgrade(&download), kept.clone()));
        drop(songs);
        self.keep(&download);
        Ok((download, kept))
    }

    /// Song `key`, if it is being fetched or kept and that hasn't failed.
    pub fn held(&self, key: &str) -> Option<(Arc<D>, T)> {
        let songs = self.songs.lock().unwrap_or_else(|e| e.into_inner());
        let (download, kept) = songs.get(key)?;
        let download = download.upgrade()?;
        if matches!(download.ended(), Some(Err(_))) {
            return None;
        }
        self.keep(&download);
        Some((download, kept.clone()))
    }

    /// Song `key`, if it is being fetched or kept: call what it gives to wait
    /// for all of it to be here. Waiting doesn't keep the fetch going; `None`
    /// if it fails, comes short or is let go of.
    pub fn fetched(&self, key: &str) -> Option<impl FnOnce() -> Option<(Arc<D>, T)> + use<T, D>> {
        let songs = self.songs.lock().unwrap_or_else(|e| e.into_inner());
        let (download, kept) = songs.get(key)?.clone();
        Some(move || {
            loop {
                {
                    let download = download.upgrade()?;
                    match download.ended() {
                        Some(Ok(())) if download.is_whole() => {
                            return Some((download, kept));
                        }
                        Some(_) => return None,
                        None => {}
                    }
                }
                std::thread::sleep(FETCH_POLL);
            }
        })
    }

    /// A new file's path in the folder, for a fetch or a sign-in's cookies.
    pub fn scratch(&self) -> io::Result<PathBuf> {
        std::fs::create_dir_all(&self.dir)?;
        let n = self.count.fetch_add(1, Ordering::Relaxed);
        Ok(self.dir.join(format!("{n}")))
    }

    /// Keeps `download` as the newest of the last three songs opened.
    fn keep(&self, download: &Arc<D>) {
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        kept.retain(|d| !Arc::ptr_eq(d, download));
        kept.push_back(download.clone());
        if kept.len() > 3 {
            kept.pop_front();
        }
    }
}

/// What `yt-dlp -J --flat-playlist` printed: a song, or a playlist as an
/// album of the songs it lists. A song's id is its page's URL.
fn parse_info(json: &[u8]) -> Result<Item, String> {
    let info: Value = serde_json::from_slice(json).map_err(|e| format!("yt-dlp printed {e}"))?;
    let text = |v: &Value, key: &str| v[key].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let live = |v: &Value| {
        v["is_live"].as_bool() == Some(true)
            || matches!(v["live_status"].as_str(), Some("is_live" | "is_upcoming"))
    };
    let track = |v: &Value| -> Option<Track> {
        if live(v) {
            return None;
        }
        let id = text(v, "webpage_url").or_else(|| text(v, "url"))?;
        Some(Track {
            title: text(v, "track")
                .or_else(|| text(v, "title"))
                .or_else(|| text(v, "id"))
                .unwrap_or_else(|| id.clone()),
            artist: ["artist", "creator", "uploader", "channel"]
                .into_iter()
                .find_map(|key| text(v, key))
                .unwrap_or_default(),
            album: text(v, "album"),
            duration_ms: v["duration"].as_f64().map(|s| (s * 1000.0).round() as u64),
            art: text(v, "thumbnail"),
            id,
        })
    };
    match info["_type"].as_str() {
        Some("playlist") => Ok(Item::Album(Album {
            id: text(&info, "webpage_url").unwrap_or_default(),
            title: text(&info, "title").unwrap_or_default(),
            artist: text(&info, "uploader").unwrap_or_default(),
            tracks: info["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(track)
                .collect(),
            ..Default::default()
        })),
        _ if live(&info) => Err("live streams can't play".into()),
        _ => track(&info)
            .map(Item::Track)
            .ok_or_else(|| "yt-dlp found no page for it".into()),
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        let _ = self.child.lock().unwrap_or_else(|e| e.into_inner()).kill();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Reads a [`Download`] as a file, waiting for the bytes not there yet.
pub struct Reader {
    download: Arc<Download>,
    file: Option<File>,
    pos: u64,
}

impl Reader {
    /// Waits until the byte at `pos` is in the file. An error if the fetch
    /// failed before it, or stalled: never an early end of file, which
    /// would end the song as if it were whole.
    fn wait(&self, pos: u64) -> io::Result<()> {
        let (mut had, mut since) = (0, Instant::now());
        loop {
            let here = self.download.here();
            if here > pos {
                return Ok(());
            }
            match self.download.ended() {
                Some(Err(err)) => return Err(io::Error::other(err)),
                Some(Ok(())) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "yt-dlp fetched less than it said",
                    ));
                }
                None => {}
            }
            if here != had {
                (had, since) = (here, Instant::now());
            } else if since.elapsed() > STALL {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the song stopped coming",
                ));
            }
            std::thread::sleep(POLL);
        }
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.download.len || buf.is_empty() {
            return Ok(0);
        }
        self.wait(self.pos)?;
        let file = match &mut self.file {
            Some(file) => file,
            None => self.file.insert(File::open(&self.download.path)?),
        };
        file.seek(SeekFrom::Start(self.pos))?;
        let here = self.download.here().min(self.download.len);
        let n = buf.len().min((here - self.pos) as usize);
        let n = file.read(&mut buf[..n])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let len = self.download.len;
        let pos = match to {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::End(by) => len.checked_add_signed(by),
            SeekFrom::Current(by) => self.pos.checked_add_signed(by),
        };
        self.pos = pos.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

impl ByteSource for Reader {
    fn byte_len(&self) -> u64 {
        self.download.len
    }

    fn kbps(&self) -> Option<u32> {
        self.download.kbps
    }
}

/// A JS runtime on the system for yt-dlp: Deno, or a recent Node.
fn system_js() -> Option<String> {
    let deno = on_path("deno").map(|p| format!("deno:{}", p.display()));
    let node =
        on_path("node").filter(|p| output(p, "--version").is_some_and(|v| node_recent_enough(&v)));
    deno.or_else(|| node.map(|p| format!("node:{}", p.display())))
}

/// Motif's own copy, if it fetched one (with the Android companion app's
/// Python to run it there); not run yet.
fn own_copy() -> Option<YtDlp> {
    let add_on = crate::addon::add_on()?;
    let fetched = add_on.program()?;
    let own = Some(add_on.dir.clone());
    let quickjs = |p: PathBuf| format!("quickjs:{}", p.display());
    if cfg!(target_os = "android") {
        let companion = crate::addon::companion()?;
        let certs = companion.home.join("etc/tls/cert.pem");
        return Some(YtDlp {
            program: companion.python,
            script: Some(add_on.script().unwrap_or(fetched)),
            env: vec![
                ("LD_LIBRARY_PATH", companion.home.join("lib")),
                ("SSL_CERT_FILE", certs),
                ("PYTHONHOME", companion.home.clone()),
                ("HOME", companion.home),
                ("TMPDIR", companion.tmp),
            ],
            js: Some(quickjs(companion.quickjs)),
            version: String::new(),
            own,
            sign_in: None,
        });
    }
    Some(YtDlp {
        program: fetched,
        script: None,
        env: Vec::new(),
        js: add_on.quickjs().map(quickjs),
        version: String::new(),
        own,
        sign_in: None,
    })
}

/// `name` (with the platform's executable suffix) in a folder on `PATH`.
fn on_path(name: &str) -> Option<PathBuf> {
    let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(&name))
        .find(|p| p.is_file())
}

/// What `program arg` prints, trimmed, if it runs.
fn output(program: &Path, arg: &str) -> Option<String> {
    let out = Command::new(program)
        .arg(arg)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// Whether yt-dlp `version` (`2026.12.06`, a nightly `2026.12.06.232425`)
/// is at least [`OLDEST`].
fn recent_enough(version: &str) -> bool {
    let mut parts = version.split('.').map(|p| p.parse::<u32>().ok());
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Some(y)), Some(Some(m)), Some(Some(d))) => (y, m, d) >= OLDEST,
        _ => false,
    }
}

/// Whether Node `version` (`v24.24.0`) is at least [`OLDEST_NODE`].
fn node_recent_enough(version: &str) -> bool {
    let major = version.trim_start_matches('v').split('.').next();
    major.and_then(|m| m.parse::<u32>().ok()) >= Some(OLDEST_NODE)
}

/// What `command` printed, once it ends; killed if it takes over `limit`.
fn output_within(mut command: Command, limit: Duration) -> io::Result<std::process::Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            bytes
        })
    };
    let stdout = read(child.stdout.take().map(|p| Box::new(p) as _));
    let stderr = read(child.stderr.take().map(|p| Box::new(p) as _));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, "it took too long"));
        }
        std::thread::sleep(POLL);
    };
    let joined = |t: std::thread::JoinHandle<Vec<u8>>| t.join().unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout: joined(stdout),
        stderr: joined(stderr),
    })
}

/// yt-dlp's last `ERROR:` line, else its last line.
fn last_error(stderr: &str) -> String {
    let mut lines = stderr.lines().map(str::trim).filter(|l| !l.is_empty());
    let last = lines.clone().next_back();
    let error = lines.rfind(|l| l.starts_with("ERROR:"));
    match error.or(last) {
        Some(line) if line.contains("Sign in to confirm you") && line.contains("not a bot") => {
            BOT_CHECK.into()
        }
        Some(line) => line.trim_start_matches("ERROR:").trim().to_owned(),
        None => "yt-dlp failed".into(),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn only_a_recent_yt_dlp_will_do() {
        assert!(recent_enough("2026.12.06"));
        assert!(recent_enough("2025.11.12"));
        assert!(recent_enough("2026.01.02.232425"), "nightly");
        assert!(!recent_enough("2024.04.09"), "the distro's");
        assert!(!recent_enough("2025.10.22"));
        assert!(!recent_enough("garbage"));
        assert!(node_recent_enough("v24.24.0"));
        assert!(node_recent_enough("v22.0.0"));
        assert!(!node_recent_enough("v20.11.1"));
        assert!(!node_recent_enough(""));
    }

    #[test]
    fn a_links_song_is_found_by_its_page_with_who_made_it() {
        // Trimmed from what yt-dlp 2026.12.12 printed for these.
        let niconico = br#"{"_type": "video", "id": "sm9", "title": "Let's Go! Onmyoji", "uploader": "nakano", "duration": 320, "thumbnail": "https://example.org/sm9.jpg", "webpage_url": "https://www.nicovideo.jp/watch/sm9", "url": "https://example.org/stream.m3u8"}"#;
        assert_eq!(
            parse_info(niconico).unwrap(),
            Item::Track(Track {
                id: "https://www.nicovideo.jp/watch/sm9".into(),
                title: "Let's Go! Onmyoji".into(),
                artist: "nakano".into(),
                album: None,
                duration_ms: Some(320_000),
                art: Some("https://example.org/sm9.jpg".into()),
            })
        );
        let mixcloud = br#"{"_type": "video", "id": "a_mix", "title": "Cryptkeeper", "artist": "Porter Robinson, Enei", "uploader": "dholbach", "duration": 3723.4, "webpage_url": "https://www.mixcloud.com/dholbach/cryptkeeper/"}"#;
        let Item::Track(mix) = parse_info(mixcloud).unwrap() else {
            panic!("a song");
        };
        assert_eq!(
            mix.artist, "Porter Robinson, Enei",
            "the artist over the uploader"
        );
        assert_eq!(mix.duration_ms, Some(3_723_400));
        assert!(parse_info(b"{}").is_err(), "no page, nothing to play");
        let live = br#"{"_type": "video", "id": "l", "is_live": true, "webpage_url": "https://example.org/l"}"#;
        assert_eq!(parse_info(live), Err("live streams can't play".into()));
        assert!(parse_info(b"WARNING: x").is_err());
    }

    #[test]
    fn a_links_playlist_is_an_album_of_its_songs() {
        let uploads = br#"{"_type": "playlist", "id": "dholbach_uploads", "title": "dholbach (uploads)", "webpage_url": "https://www.mixcloud.com/dholbach/", "entries": [
            {"_type": "url", "id": "dholbach_one", "title": null, "url": "https://www.mixcloud.com/dholbach/one/"},
            {"_type": "url", "id": "dholbach_two", "title": "Two", "duration": 60, "url": "https://www.mixcloud.com/dholbach/two/"},
            {"_type": "url", "id": "no_page"},
            {"_type": "url", "id": "on_air", "live_status": "is_live", "url": "https://www.mixcloud.com/live/dholbach/"}]}"#;
        let Item::Album(album) = parse_info(uploads).unwrap() else {
            panic!("an album");
        };
        assert_eq!(album.title, "dholbach (uploads)");
        assert_eq!(album.id, "https://www.mixcloud.com/dholbach/");
        let songs: Vec<_> = album.tracks.iter().map(|t| (&*t.id, &*t.title)).collect();
        assert_eq!(
            songs,
            [
                ("https://www.mixcloud.com/dholbach/one/", "dholbach_one"),
                ("https://www.mixcloud.com/dholbach/two/", "Two"),
            ]
        );
    }

    // The stand-ins are shell scripts: on Windows yt-dlp is a program.
    #[cfg(unix)]
    /// A stand-in for yt-dlp that says `size`, then writes `abc`, waits,
    /// and writes `def` to where `-o` says.
    fn fake(name: &str, size: &str) -> YtDlp {
        let script = format!(
            "#!/bin/sh\nwhile [ \"$1\" != -o ]; do shift; done\necho '{size}'\nprintf abc > \"$2\"\nsleep 0.3\nprintf def >> \"$2\"\n"
        );
        script_ytdlp(name, &script)
    }

    #[cfg(unix)]
    /// A stand-in for yt-dlp that runs `script`.
    fn script_ytdlp(name: &str, script: &str) -> YtDlp {
        let program = scratch(name);
        // Written by a child: a file this process has open for writing
        // can't run while another test forks ("text file busy").
        let written = Command::new("sh")
            .args(["-c", "printf '%s' \"$1\" > \"$2\" && chmod +x \"$2\"", "sh"])
            .arg(script)
            .arg(&program)
            .status();
        assert!(written.unwrap().success());
        YtDlp {
            program,
            script: None,
            env: Vec::new(),
            js: None,
            version: String::new(),
            own: None,
            sign_in: None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_motifs_own_copy_keeps_players() {
        let dir = scratch("own-dir");
        let said = |dir| {
            let mut ytdlp = script_ytdlp("args", "#!/bin/sh\necho \"ERROR: $*\" >&2\nexit 1\n");
            (ytdlp.own, ytdlp.version) = (dir, "2026.12.12".into());
            ytdlp.look_up("x", &scratch("args-jar")).unwrap_err()
        };
        let own = said(Some(dir.clone()));
        let cache = format!("--cache-dir {}", dir.join("cache/2026.12.12").display());
        assert!(own.contains(&cache), "{own}");
        assert!(own.contains("--plugin-dirs default --plugin-dirs"), "{own}");
        let system = said(None);
        assert!(!system.contains("--cache-dir"), "{system}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_stream_of_no_known_size_is_fetched_whole_then_read() {
        let ytdlp = fake("unsized", "NA");
        let download = Arc::new(
            ytdlp
                .fetch("x", "bestaudio", &scratch("unsized-out"))
                .unwrap(),
        );
        assert_eq!(download.ended(), Some(Ok(())), "fetched to its end");
        let mut got = Vec::new();
        download.reader().read_to_end(&mut got).unwrap();
        assert_eq!(got, b"abcdef");
        assert_eq!(download.reader().byte_len(), 6);
    }

    #[cfg(unix)]
    #[test]
    fn the_bitrate_yt_dlp_picked_is_told() {
        let ytdlp = fake("abr", "6 159.6");
        let download = Arc::new(ytdlp.fetch("x", "bestaudio", &scratch("abr-out")).unwrap());
        assert_eq!(download.reader().kbps(), Some(160));
        assert_eq!(download.reader().byte_len(), 6);
        let ytdlp = fake("no-abr", "6 NA");
        let download = Arc::new(
            ytdlp
                .fetch("x", "bestaudio", &scratch("no-abr-out"))
                .unwrap(),
        );
        assert_eq!(download.reader().kbps(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_stream_of_known_size_is_read_as_it_comes() {
        let ytdlp = fake("sized", "6");
        let download = Arc::new(
            ytdlp
                .fetch("x", "bestaudio", &scratch("sized-out"))
                .unwrap(),
        );
        assert_eq!(download.ended(), None, "still fetching");
        let mut got = Vec::new();
        download.reader().read_to_end(&mut got).unwrap();
        assert_eq!(got, b"abcdef");
    }

    #[test]
    fn a_look_up_that_takes_too_long_is_stopped() {
        let mut quick = Command::new("echo");
        quick.arg("hi");
        let out = output_within(quick, Duration::from_secs(5)).unwrap();
        assert_eq!(out.stdout, b"hi\n");
        let mut slow = Command::new("sleep");
        slow.arg("30");
        let started = Instant::now();
        let err = output_within(slow, Duration::from_millis(100)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5), "not stopped");
    }

    #[test]
    fn yt_dlps_error_is_its_last_error_line() {
        let stderr = "WARNING: a warning\nERROR: [youtube] x: Video unavailable\n";
        assert_eq!(last_error(stderr), "[youtube] x: Video unavailable");
        assert_eq!(last_error("just this\n"), "just this");
        assert_eq!(last_error(""), "yt-dlp failed");
    }

    #[test]
    fn youtubes_bot_check_is_said_in_motifs_words() {
        // What yt-dlp 2026.12.12 printed on a flagged network (#404).
        let stderr = "ERROR: [youtube] dQw4w9WgXcQ: Sign in to confirm you\u{2019}re not a bot. Use --cookies-from-browser or --cookies for the authentication. See  https://github.com/yt-dlp/yt-dlp/wiki/FAQ  for how to manually pass cookies.\n";
        assert_eq!(last_error(stderr), BOT_CHECK);
        assert_eq!(
            last_error("ERROR: Sign in to confirm you're not a bot.\n"),
            BOT_CHECK
        );
    }

    const COOKIES: &str = "# Netscape HTTP Cookie File\n\
        .youtube.com\tTRUE\t/\tTRUE\t1800000000\tSAPISID\tabc\n\
        #HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t1800000000\tLOGIN_INFO\tdef\n\
        .google.com\tTRUE\t/\tTRUE\t1800000000\tSID\tghi\n\
        .notyoutube.com\tTRUE\t/\tFALSE\t1800000000\tx\ty\n\
        www.bank.example\tFALSE\t/\tTRUE\t0\tsession\tsecret\n";

    #[test]
    fn a_cookies_txt_keeps_only_youtubes_cookies() {
        let SignIn::Cookies(kept) = SignIn::parse(COOKIES).unwrap() else {
            panic!("a cookies.txt");
        };
        assert!(kept.starts_with("# Netscape HTTP Cookie File\n"), "{kept}");
        assert!(kept.contains("\tSAPISID\tabc") && kept.contains("#HttpOnly_.youtube.com"));
        for gone in ["google.com", "notyoutube", "bank", "secret"] {
            assert!(!kept.contains(gone), "{gone} kept: {kept}");
        }
        // Kept as it is read back: the same again.
        assert_eq!(SignIn::parse(&kept), Ok(SignIn::Cookies(kept.clone())));
        // No header (Android's WebView sign-in sends none): one is added.
        let bare = ".youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\tx\n";
        assert!(
            matches!(SignIn::parse(bare), Ok(SignIn::Cookies(c)) if c.starts_with("# Netscape"))
        );
        let none =
            SignIn::parse("# Netscape HTTP Cookie File\n.bank.example\tTRUE\t/\tTRUE\t0\ta\tb\n");
        assert!(none.unwrap_err().contains("no YouTube cookies"));
        let signed_out = SignIn::parse(".youtube.com\tTRUE\t/\tTRUE\t0\tPREF\tf6=1\n");
        assert!(
            signed_out
                .unwrap_err()
                .contains("aren't signed in to YouTube")
        );
        assert!(SignIn::parse("hunter2").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_browsers_sign_in_is_one_yt_dlp_reads() {
        if cfg!(target_os = "android") {
            return;
        }
        let firefox = SignIn::parse("browser:firefox").unwrap();
        assert_eq!(firefox, SignIn::Browser("firefox".into()));
        assert_eq!(SignIn::parse(&firefox.secret()), Ok(firefox.clone()));
        assert!(firefox.user().contains("Firefox"), "{}", firefox.user());
        assert!(SignIn::parse("browser:netscape").is_err());
        assert!(SignIn::parse("browser:firefox; rm -rf").is_err());
    }

    #[cfg(unix)]
    /// A stand-in for yt-dlp reading a browser's cookies: it writes `jar`
    /// to where `--cookies` says, or fails saying `error`, as yt-dlp does
    /// given no URL.
    fn reading(name: &str, jar: &str, error: &str) -> YtDlp {
        let script = format!(
            "#!/bin/sh\nfor a; do [ \"$prev\" = --cookies ] && c=\"$a\"; prev=\"$a\"; done\nhead -1 \"$c\" | grep -q '^# Netscape' || {{ echo 'ERROR: not a Netscape format cookies file' >&2; exit 1; }}\n[ -n '{error}' ] && {{ echo 'ERROR: {error}' >&2; exit 1; }}\nprintf '{jar}' > \"$c\"\necho 'error: You must provide at least one URL.' >&2\nexit 2\n"
        );
        script_ytdlp(name, &script)
    }

    #[cfg(unix)]
    #[test]
    fn a_browsers_sign_in_is_checked_when_set() {
        let header = "# Netscape HTTP Cookie File\\n";
        let signed_in = format!(
            "{header}.youtube.com\\tTRUE\\t/\\tTRUE\\t0\\tSAPISID\\tx\\n.bank.example\\tTRUE\\t/\\tTRUE\\t0\\tb\\ty\\n"
        );
        let jar = scratch("check-jar");
        reading("check-in", &signed_in, "")
            .check_browser("firefox", &jar)
            .unwrap();
        assert!(!jar.exists(), "the browser's cookies go at once");

        let signed_out = format!("{header}.youtube.com\\tTRUE\\t/\\tTRUE\\t0\\tPREF\\tx\\n");
        let err = reading("check-out", &signed_out, "")
            .check_browser("firefox", &jar)
            .unwrap_err();
        assert_eq!(err, "Firefox isn't signed in to YouTube");
        assert!(!jar.exists());

        // The wrong key (another app's "Chromium Safe Storage" in the keyring)
        // decrypts every cookie to nothing.
        let undecrypted = format!("{header}.youtube.com\\tTRUE\\t/\\tTRUE\\t0\\tSAPISID\\t\\n");
        let err = reading("check-key", &undecrypted, "")
            .check_browser("chromium", &jar)
            .unwrap_err();
        assert!(
            err.starts_with("couldn't decrypt Chromium's cookies"),
            "{err}"
        );

        let missing = "could not find chrome cookies database in \"/home/x/.config/google-chrome\"";
        let err = reading("check-none", "", missing)
            .check_browser("chrome", &jar)
            .unwrap_err();
        assert_eq!(err, format!("couldn't read Chrome's cookies: {missing}"));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn only_browsers_with_a_cookie_store_here_are_offered() {
        let home = scratch("home");
        let _ = std::fs::remove_dir_all(&home);
        assert!(browsers_in(&home).is_empty());
        for dir in [
            ".mozilla/firefox",
            ".config/chromium",
            ".config/BraveSoftware/Brave-Browser",
        ] {
            std::fs::create_dir_all(home.join(dir)).unwrap();
        }
        assert_eq!(browsers_in(&home), ["brave", "chromium", "firefox"]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    /// A stand-in for yt-dlp that writes its arguments, and the cookies
    /// file it was given as it was then, to where `-o` says.
    fn telling(name: &str) -> YtDlp {
        let script = "#!/bin/sh\nfor a; do [ \"$prev\" = --cookies ] && c=\"$a\"; [ \"$prev\" = -o ] && o=\"$a\"; prev=\"$a\"; done\necho NA\n{ echo \"$@\"; [ -n \"$c\" ] && { stat -c 'mode %a' \"$c\" 2>/dev/null || stat -f 'mode %Lp' \"$c\"; } && cat \"$c\"; } > \"$o\"\nexit 0\n";
        script_ytdlp(name, script)
    }

    #[cfg(unix)]
    #[test]
    fn yt_dlp_signs_in_only_as_told() {
        let out = scratch("no-sign-in-out");
        let download = telling("no-sign-in").fetch("x", "bestaudio", &out).unwrap();
        let said = std::fs::read_to_string(&out).unwrap();
        assert!(!said.contains("--cookies"), "{said}");
        drop(download);

        let firefox = telling("browser").signed_in(Some(SignIn::Browser("firefox".into())));
        let out = scratch("browser-out");
        let _download = firefox.fetch("x", "bestaudio", &out).unwrap();
        let said = std::fs::read_to_string(&out).unwrap();
        assert!(said.contains("--cookies-from-browser firefox"), "{said}");

        let SignIn::Cookies(cookies) = SignIn::parse(COOKIES).unwrap() else {
            panic!("a cookies.txt");
        };
        let file = telling("file").signed_in(Some(SignIn::Cookies(cookies)));
        let out = scratch("file-out");
        let _download = file.fetch("x", "bestaudio", &out).unwrap();
        let said = std::fs::read_to_string(&out).unwrap();
        assert!(
            said.contains("--cookies ") && said.contains("\tSAPISID\tabc"),
            "{said}"
        );
        assert!(
            said.contains("mode 600\n"),
            "only this user reads it: {said}"
        );
        let jar = said
            .split_whitespace()
            .skip_while(|a| *a != "--cookies")
            .nth(1)
            .unwrap()
            .to_owned();
        assert!(!Path::new(&jar).exists(), "the cookies go once yt-dlp ends");
    }

    /// A download of `len` bytes into `path` that something else writes:
    /// a sleeping child stands in for yt-dlp.
    fn growing(path: &Path, len: u64) -> Arc<Download> {
        File::create(path).unwrap();
        let child = Command::new("sleep").arg("60").spawn().unwrap();
        Arc::new(Download {
            path: path.to_owned(),
            len,
            kbps: None,
            child: Arc::new(Mutex::new(child)),
            done: Arc::default(),
        })
    }

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("motif-ytdlp-{name}-{}", std::process::id()))
    }

    #[test]
    fn a_read_ahead_of_the_fetch_waits_for_the_bytes_then_reads_them() {
        let path = scratch("grow");
        let download = growing(&path, 8);
        let mut reader = download.reader();
        reader.seek(SeekFrom::Start(4)).unwrap();
        let writer = {
            let path = path.clone();
            std::thread::spawn(move || {
                let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
                for byte in 0..8u8 {
                    std::thread::sleep(Duration::from_millis(10));
                    file.write_all(&[byte]).unwrap();
                }
            })
        };
        let mut got = Vec::new();
        reader.read_to_end(&mut got).unwrap();
        assert_eq!(got, [4, 5, 6, 7]);
        writer.join().unwrap();
        assert_eq!(reader.byte_len(), 8);
        drop(reader);
        drop(download);
        assert!(!path.exists(), "the file goes with the last reader");
    }

    #[test]
    fn a_song_of_no_known_size_that_grows_too_long_is_given_up() {
        let path = scratch("endless");
        let download = growing(&path, 0);
        std::fs::write(&path, [0; 9]).unwrap();
        let err = download.whole(8).unwrap_err();
        assert!(err.to_string().contains("too long"), "{err}");
        std::fs::write(&path, [0; 8]).unwrap();
        *download.done.lock().unwrap() = Some(Ok(()));
        download.whole(8).unwrap();
    }

    #[test]
    fn a_fetch_that_failed_short_is_an_error_not_an_end() {
        let path = scratch("short");
        let download = growing(&path, 8);
        std::fs::write(&path, [1, 2]).unwrap();
        *download.done.lock().unwrap() = Some(Err("HTTP Error 403".into()));
        let mut reader = download.reader();
        let mut got = Vec::new();
        let err = reader.read_to_end(&mut got).unwrap_err();
        assert_eq!(got, [1, 2]);
        assert!(err.to_string().contains("403"), "{err}");
    }

    /// Songs fetched into `name`, with "song" being fetched: 8 bytes long.
    fn fetching(name: &str) -> (Fetches<()>, Arc<Download>) {
        let fetches = Fetches::new(scratch(name));
        let (download, ()) = fetches
            .get("song", |file| {
                let download = Arc::into_inner(growing(file, 8)).unwrap();
                Ok((download, ()))
            })
            .unwrap();
        (fetches, download)
    }

    #[test]
    fn a_song_is_fetched_only_once_all_of_it_is_here() {
        let (fetches, download) = fetching("fetched");
        assert!(fetches.fetched("other").is_none(), "not being fetched");
        let wait = fetches.fetched("song").unwrap();
        let waiting = std::thread::spawn(wait);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!waiting.is_finished(), "still coming");
        std::fs::write(&download.path, [0; 8]).unwrap();
        *download.done.lock().unwrap() = Some(Ok(()));
        let (found, ()) = waiting.join().unwrap().unwrap();
        assert!(Arc::ptr_eq(&found, &download));
    }

    #[test]
    fn a_failed_or_short_fetch_is_never_fetched() {
        for (name, end) in [("failed", Err("HTTP Error 403".into())), ("less", Ok(()))] {
            let (fetches, download) = fetching(name);
            let wait = fetches.fetched("song").unwrap();
            std::fs::write(&download.path, [0; 2]).unwrap();
            *download.done.lock().unwrap() = Some(end);
            assert!(wait().is_none(), "{name}");
        }
    }

    #[test]
    fn waiting_for_a_song_doesnt_keep_its_fetch_going() {
        let (fetches, download) = fetching("let-go");
        let waiting = std::thread::spawn(fetches.fetched("song").unwrap());
        let path = download.path.clone();
        fetches.kept.lock().unwrap().clear();
        drop(download);
        assert!(waiting.join().unwrap().is_none());
        assert!(!path.exists(), "stopped, and its file deleted");
    }
}
