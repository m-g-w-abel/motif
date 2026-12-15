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
        atomic::{AtomicU64, Ordering},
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
    /// Motif's own copy ([`crate::addon`]), which updates itself.
    pub(crate) own: bool,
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
                own: false,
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
    pub fn look_up(&self, url: &str) -> Result<Item, String> {
        let mut command = self.command();
        command.args(["--no-warnings", "-J", "--flat-playlist", "--", url]);
        let out = output_within(command, LOOK_UP).map_err(|e| format!("can't run yt-dlp: {e}"))?;
        if !out.status.success() {
            return Err(last_error(&String::from_utf8_lossy(&out.stderr)));
        }
        parse_info(&out.stdout)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.script).envs(self.env.iter().cloned());
        command.arg("--ignore-config");
        if let Some(js) = &self.js {
            command.args(["--js-runtimes", js]);
        }
        command
    }

    /// Starts fetching `url`'s audio, as `format` picks it, whole into `to`:
    /// the fetch, once yt-dlp has found the stream and said its size. A
    /// stream of no known size (most sites' HLS) is fetched to its end
    /// first.
    pub fn fetch(&self, url: &str, format: &str, to: &Path) -> io::Result<Download> {
        let fetched = self.start(url, format, to);
        if let Some(add_on) = crate::addon::add_on() {
            // Motif's own copy updates itself as it is used, and when it fails.
            match &fetched {
                Ok(_) if self.own => add_on.played(),
                Err(_) if self.own => add_on.failed(),
                _ => {}
            }
            // What Settings shows may have changed (a copy replaced or broken).
            add_on.tell();
        }
        fetched
    }

    fn start(&self, url: &str, format: &str, to: &Path) -> io::Result<Download> {
        let _ = std::fs::remove_file(to);
        let mut child = self
            .command()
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

impl Download {
    /// How the fetch ended, if it has.
    pub fn ended(&self) -> Option<Result<(), String>> {
        self.done.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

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

/// Songs being fetched by yt-dlp, by key, each with what its source keeps
/// of it (`T`), shared by every stream of each.
pub struct Fetches<T> {
    /// Where songs are fetched to.
    dir: PathBuf,
    songs: Mutex<HashMap<String, (Weak<Download>, T)>>,
    /// The songs opened last, kept a while with no stream open: the engine
    /// opens a song, drops it and opens it again to find its decoder, and
    /// going back a song or two should not fetch it again.
    kept: Mutex<VecDeque<Arc<Download>>>,
    /// One fetch starting per song at a time: a second open (a preload and
    /// a play, a retry) waits for it and shares it.
    starting: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Numbers each fetch's file.
    pub(crate) count: AtomicU64,
}

impl<T: Clone> Fetches<T> {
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
        start: impl FnOnce(&Path) -> io::Result<(Download, T)>,
    ) -> io::Result<(Arc<Download>, T)> {
        let gate = {
            let mut starting = self.starting.lock().unwrap_or_else(|e| e.into_inner());
            starting.retain(|_, gate| Arc::strong_count(gate) > 1);
            starting.entry(key.to_owned()).or_default().clone()
        };
        let _one = gate.lock().unwrap_or_else(|e| e.into_inner());
        {
            let songs = self.songs.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((download, kept)) = songs.get(key)
                && let Some(download) = download.upgrade()
                && !matches!(download.ended(), Some(Err(_)))
            {
                self.keep(&download);
                return Ok((download, kept.clone()));
            }
        }
        std::fs::create_dir_all(&self.dir)?;
        let n = self.count.fetch_add(1, Ordering::Relaxed);
        let (download, kept) = start(&self.dir.join(format!("{n}")))?;
        let download = Arc::new(download);
        let mut songs = self.songs.lock().unwrap_or_else(|e| e.into_inner());
        songs.retain(|_, (d, _)| d.strong_count() > 0);
        songs.insert(key.to_owned(), (Arc::downgrade(&download), kept.clone()));
        drop(songs);
        self.keep(&download);
        Ok((download, kept))
    }

    /// Keeps `download` as the newest of the last three songs opened.
    fn keep(&self, download: &Arc<Download>) {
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
    let quickjs = |p: PathBuf| format!("quickjs:{}", p.display());
    if cfg!(target_os = "android") {
        let companion = crate::addon::companion()?;
        let certs = companion.home.join("etc/tls/cert.pem");
        return Some(YtDlp {
            program: companion.python,
            script: Some(fetched),
            env: vec![
                ("LD_LIBRARY_PATH", companion.home.join("lib")),
                ("SSL_CERT_FILE", certs),
                ("PYTHONHOME", companion.home.clone()),
                ("HOME", companion.home),
                ("TMPDIR", companion.tmp),
            ],
            js: Some(quickjs(companion.quickjs)),
            version: String::new(),
            own: true,
        });
    }
    Some(YtDlp {
        program: fetched,
        script: None,
        env: Vec::new(),
        js: add_on.quickjs().map(quickjs),
        version: String::new(),
        own: true,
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

    /// A stand-in for yt-dlp that says `size`, then writes `abc`, waits,
    /// and writes `def` to where `-o` says.
    fn fake(name: &str, size: &str) -> YtDlp {
        let program = scratch(name);
        let script = format!(
            "#!/bin/sh\nwhile [ \"$1\" != -o ]; do shift; done\necho '{size}'\nprintf abc > \"$2\"\nsleep 0.3\nprintf def >> \"$2\"\n"
        );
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
            own: false,
        }
    }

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
}
