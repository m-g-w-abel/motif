//! yt-dlp, which plays YouTube (and later other sites, #382): found here,
//! and a song fetched whole by it into a file that is read as it grows.

use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use engine::ByteSource;
use protocol::SourceStatus;

/// The oldest yt-dlp that solves YouTube's JS challenges with an outside
/// JS runtime (EJS); older ones fail on most songs.
const OLDEST: (u32, u32, u32) = (2025, 11, 12);
/// The oldest Node yt-dlp runs its challenge solver with.
const OLDEST_NODE: u32 = 22;
/// How long a fetch may go without a new byte before a read waits no more.
const STALL: Duration = Duration::from_secs(30);
/// How often a read waiting for bytes looks again.
const POLL: Duration = Duration::from_millis(25);

/// A yt-dlp that can play YouTube here, and the JS runtime it runs.
#[derive(Debug, Clone, PartialEq)]
pub struct YtDlp {
    program: PathBuf,
    /// For `--js-runtimes`: `deno:/path` or `node:/path`.
    js: String,
}

/// What was found last, by the program's path and change time: finding it
/// runs it, too slow for every [`crate::Source::status`].
type Found = Option<(Option<(PathBuf, SystemTime)>, Result<YtDlp, SourceStatus>)>;
static FOUND: Mutex<Found> = Mutex::new(None);

impl YtDlp {
    /// The yt-dlp to run, or what is missing. A recent one on `PATH` for now.
    // shortcut: PATH only; #382 adds the managed copy (desktop) and the companion APK (Android) here.
    pub fn find() -> Result<YtDlp, SourceStatus> {
        let program = on_path("yt-dlp");
        let key = program
            .as_ref()
            .and_then(|p| Some((p.clone(), p.metadata().ok()?.modified().ok()?)));
        let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((was, found)) = &*found
            && *was == key
        {
            return found.clone();
        }
        let now = Self::check(program);
        *found = Some((key, now.clone()));
        now
    }

    fn check(program: Option<PathBuf>) -> Result<YtDlp, SourceStatus> {
        let needs = || SourceStatus::NeedsAddOn {
            add_on: "yt-dlp".into(),
        };
        let program = program.ok_or_else(needs)?;
        let version = output(&program, "--version").ok_or_else(needs)?;
        if !recent_enough(&version) {
            return Err(SourceStatus::Broken {
                reason: format!(
                    "yt-dlp {version} is too old; YouTube needs {}.{:02}.{:02} or newer",
                    OLDEST.0, OLDEST.1, OLDEST.2
                ),
            });
        }
        let deno = on_path("deno").map(|p| format!("deno:{}", p.display()));
        let node = on_path("node")
            .filter(|p| output(p, "--version").is_some_and(|v| node_recent_enough(&v)));
        let js = deno.or_else(|| node.map(|p| format!("node:{}", p.display())));
        Ok(YtDlp {
            program,
            js: js.ok_or(SourceStatus::NeedsJsRuntime)?,
        })
    }

    /// Starts fetching `url`'s audio whole into `to`: the fetch, once yt-dlp
    /// has found the stream and said its size.
    pub fn fetch(&self, url: &str, to: &Path) -> io::Result<Download> {
        let _ = std::fs::remove_file(to);
        let mut child = Command::new(&self.program)
            .args([
                "--ignore-config",
                "--no-playlist",
                "--no-part",
                "--no-mtime",
            ])
            .args(["--js-runtimes", &self.js])
            // Opus first (YouTube's best audio), then AAC.
            .args(["-f", "251/bestaudio[acodec=opus]/140/bestaudio"])
            .args(["--print", "before_dl:%(filesize|NA)s"])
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
                let _ = said.send(line.trim().parse::<u64>().ok());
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
            child,
            done,
        };
        match size.recv_timeout(Duration::from_secs(60)) {
            Ok(Some(len)) => {
                fetch.len = len;
                Ok(fetch)
            }
            // shortcut: a stream without an exact size fails (an approximate one would cut it short); YouTube's audio streams all have one.
            Ok(None) => {
                // It said nothing: it failed, and is ending.
                let waited = Instant::now();
                while fetch.ended().is_none() && waited.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(POLL);
                }
                Err(io::Error::other(
                    fetch
                        .ended()
                        .and_then(Result::err)
                        .unwrap_or_else(|| "yt-dlp found no audio stream of a known size".into()),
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
