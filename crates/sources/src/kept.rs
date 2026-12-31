//! A media server's song fetched whole into a file as it plays (#381), so its
//! loudness is measured from the same bytes: the parts a reader waits for
//! come first (a seek is a new range request, as in [`Remote`]), then the
//! gaps. What the file can't give is read from the server as it plays.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::Duration,
};

use engine::ByteSource;

use crate::{
    servers::{Part, Remote, RemoteFile},
    ytdlp::Fetch,
};

/// The largest song kept in a file: with three kept, this bounds the disk used.
const MAX: u64 = 200 << 20;
/// How far ahead of the bytes coming a wanted one may be without asking the
/// server for it anew: they come sooner than its answer.
const NEAR: u64 = 64 << 10;
/// How long a read waits with nothing new coming before it asks the server itself.
const STALL: Duration = Duration::from_secs(15);
/// Times in a row the server is asked again without giving anything new.
const TRIES: u32 = 3;

/// A song on its way into a file. Stops the fetch and deletes the file once
/// dropped (when nothing reads it).
pub(crate) struct Kept(Arc<Shared>);

struct Shared {
    remote: RemoteFile,
    path: PathBuf,
    len: u64,
    state: Mutex<State>,
    /// Told when bytes arrive and when the fetch ends.
    arrived: Condvar,
}

#[derive(Default)]
struct State {
    here: Parts,
    /// Where the last read to wait was.
    wanted: u64,
    ended: Option<Result<(), String>>,
    let_go: bool,
}

/// The parts of a file that are here: in order, none touching another.
#[derive(Debug, Default)]
struct Parts(Vec<Range<u64>>);

impl Parts {
    fn add(&mut self, part: Range<u64>) {
        self.0.push(part);
        self.0.sort_by_key(|p| p.start);
        self.0.dedup_by(|next, part| {
            let touching = next.start <= part.end;
            if touching {
                part.end = part.end.max(next.end);
            }
            touching
        });
    }

    /// The first byte from `at` on that isn't here.
    fn missing(&self, at: u64) -> u64 {
        let holds = self.0.iter().find(|p| p.contains(&at));
        holds.map_or(at, |p| p.end)
    }

    /// The first part missing within `range`.
    fn gap(&self, range: Range<u64>) -> Option<Range<u64>> {
        let start = self.missing(range.start);
        let next = self.0.iter().map(|p| p.start).find(|s| *s > start);
        let end = next.map_or(range.end, |next| next.min(range.end));
        (start < end).then_some(start..end)
    }
}

impl Kept {
    /// Starts fetching `remote` into `path`, once the server has answered. An
    /// error if it is too large to keep or the file can't be made.
    pub(crate) fn start(remote: RemoteFile, path: &Path) -> io::Result<Self> {
        let first = remote.from(0)?;
        if first.len > MAX {
            return Err(io::Error::other("too large to keep"));
        }
        let kept = Self(Arc::new(Shared {
            remote,
            path: path.to_owned(),
            len: first.len,
            state: Mutex::default(),
            arrived: Condvar::new(),
        }));
        let file = File::create(path)?;
        let shared = kept.0.clone();
        std::thread::Builder::new()
            .name("server-song".into())
            .spawn(move || shared.run(file, first))?;
        Ok(kept)
    }

    /// A reader of the song from its start.
    pub(crate) fn reader(self: &Arc<Self>) -> Reader {
        Reader {
            kept: self.clone(),
            file: None,
            remote: None,
            pos: 0,
        }
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.0.lock().let_go = true;
        let _ = std::fs::remove_file(&self.0.path);
    }
}

impl Fetch for Kept {
    fn ended(&self) -> Option<Result<(), String>> {
        self.0.lock().ended.clone()
    }

    fn is_whole(&self) -> bool {
        self.0.lock().here.missing(0) >= self.0.len
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn run(&self, mut file: File, first: Part) {
        let ended = self.fill(&mut file, first);
        if let Err(err) = &ended {
            tracing::debug!(%err, "a server's song isn't kept; it is read as it plays");
        }
        self.lock().ended = Some(ended);
        self.arrived.notify_all();
    }

    /// Fetches what is missing until nothing is, or the song is let go of.
    fn fill(&self, file: &mut File, first: Part) -> Result<(), String> {
        let mut coming = Some(first);
        let mut block = vec![0; 64 << 10];
        let mut failed = 0;
        while let Some(at) = self.next() {
            if failed > TRIES {
                return Err("the server stopped sending it".into());
            }
            let here = |p: &Part| p.at <= at && (!p.ranges || at - p.at <= NEAR);
            let mut part = match coming.take().filter(here) {
                Some(part) => part,
                None => {
                    // Not before each block: without ranges, what is here comes again first.
                    std::thread::sleep(Duration::from_millis(500) * failed);
                    match self.remote.from(at) {
                        Ok(part) if part.len == self.len => part,
                        Ok(_) => return Err("the song changed on the server".into()),
                        Err(err) => {
                            tracing::debug!(%err, "a server's song: asking again");
                            failed += 1;
                            continue;
                        }
                    }
                }
            };
            // A connection that drops ends the body early or fails the read.
            let Some(n) = part.body.read(&mut block).ok().filter(|n| *n > 0) else {
                failed += 1;
                continue;
            };
            match self.save(file, part.at, &block[..n]) {
                Ok(true) => failed = 0,
                Ok(false) => {}
                Err(err) => {
                    // Most likely a full disk: it gets its room back now.
                    self.lock().here = Parts::default();
                    let _ = file.set_len(0);
                    return Err(err.to_string());
                }
            }
            part.at += n as u64;
            coming = Some(part);
        }
        Ok(())
    }

    /// The next byte to fetch: from where a read waits on, then the gaps before it.
    fn next(&self) -> Option<u64> {
        let state = self.lock();
        if state.let_go {
            return None;
        }
        let all = 0..self.len;
        let gap = (state.here.gap(state.wanted..self.len)).or_else(|| state.here.gap(all))?;
        Some(gap.start)
    }

    /// Writes what isn't here yet of `bytes`, which start at `at`: each byte
    /// is written once. Whether there was any.
    fn save(&self, file: &mut File, at: u64, bytes: &[u8]) -> io::Result<bool> {
        let end = (at + bytes.len() as u64).min(self.len);
        let mut new = false;
        loop {
            let gap = self.lock().here.gap(at..end);
            let Some(gap) = gap else { return Ok(new) };
            file.seek(SeekFrom::Start(gap.start))?;
            file.write_all(&bytes[(gap.start - at) as usize..(gap.end - at) as usize])?;
            self.lock().here.add(gap);
            self.arrived.notify_all();
            new = true;
        }
    }

    /// Waits for the byte at `pos`: how many are here from it on, or `None`
    /// if it isn't coming.
    fn wait(&self, pos: u64) -> Option<u64> {
        let mut state = self.lock();
        state.wanted = pos;
        loop {
            let here = state.here.missing(pos) - pos;
            if here > 0 {
                return Some(here);
            }
            if state.ended.is_some() {
                return None;
            }
            let (next, waited) =
                (self.arrived.wait_timeout(state, STALL)).unwrap_or_else(|e| e.into_inner());
            if waited.timed_out() {
                return None;
            }
            state = next;
        }
    }
}

/// Reads a [`Kept`] song, from its server where the file doesn't have it.
pub(crate) struct Reader {
    kept: Arc<Kept>,
    file: Option<File>,
    remote: Option<Remote>,
    pos: u64,
}

impl Reader {
    fn read_file(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let shared = &self.kept.0;
        let Some(here) = shared.wait(self.pos) else {
            return Ok(0);
        };
        let file = match &mut self.file {
            Some(file) => file,
            None => self.file.insert(File::open(&shared.path)?),
        };
        file.seek(SeekFrom::Start(self.pos))?;
        let n = here.min(buf.len() as u64) as usize;
        file.read(&mut buf[..n])
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.byte_len() || buf.is_empty() {
            return Ok(0);
        }
        let n = match self.read_file(buf) {
            Ok(n) if n > 0 => n,
            _ => {
                let shared = &self.kept.0;
                let remote = (self.remote)
                    .get_or_insert_with(|| Remote::new(shared.remote.clone(), shared.len));
                remote.seek(SeekFrom::Start(self.pos))?;
                remote.read(buf)?
            }
        };
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::End(by) => self.byte_len().checked_add_signed(by),
            SeekFrom::Current(by) => self.pos.checked_add_signed(by),
        };
        self.pos = pos.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

impl ByteSource for Reader {
    fn byte_len(&self) -> u64 {
        self.kept.0.len
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        time::Instant,
    };

    use super::*;
    use crate::ytdlp::Fetches;

    /// What the server does before sending the next 16 KB of a request.
    enum Next {
        Send,
        Hold,
        Drop,
    }

    /// A server of one file, and where each request for it started from.
    struct Served {
        file: RemoteFile,
        asked: Arc<Mutex<Vec<u64>>>,
    }

    impl Served {
        /// Serves `song`, `next` told each request's number and where it is.
        fn new(
            song: Vec<u8>,
            ranges: bool,
            next: impl Fn(usize, u64) -> Next + Send + Sync + 'static,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let asked = Arc::new(Mutex::new(Vec::new()));
            let (log, song, next) = (asked.clone(), Arc::new(song), Arc::new(next));
            std::thread::spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    let (log, song, next) = (log.clone(), song.clone(), next.clone());
                    std::thread::spawn(move || {
                        let mut from = 0;
                        for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                            let line = line.unwrap().to_ascii_lowercase();
                            if let Some(range) = line.strip_prefix("range: bytes=") {
                                from = range.trim_end_matches('-').parse().unwrap();
                            }
                            if line.is_empty() {
                                break;
                            }
                        }
                        let number = {
                            let mut log = log.lock().unwrap();
                            log.push(from as u64);
                            log.len()
                        };
                        let len = song.len();
                        let status = match ranges {
                            true => {
                                format!("206 X\r\nContent-Range: bytes {from}-{}/{len}", len - 1)
                            }
                            false => {
                                from = 0;
                                "200 X".into()
                            }
                        };
                        let head = format!(
                            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            len - from
                        );
                        stream.write_all(head.as_bytes()).unwrap();
                        for (i, part) in song[from..].chunks(16 << 10).enumerate() {
                            loop {
                                match next(number, (from + i * (16 << 10)) as u64) {
                                    Next::Send => break,
                                    Next::Hold => std::thread::sleep(Duration::from_millis(5)),
                                    Next::Drop => return,
                                }
                            }
                            if stream.write_all(part).is_err() {
                                return;
                            }
                        }
                    });
                }
            });
            let file = RemoteFile { url, auth: None };
            Self { file, asked }
        }

        fn asked(&self) -> Vec<u64> {
            self.asked.lock().unwrap().clone()
        }

        /// The song kept in a folder for test `name`.
        fn keep(&self, name: &str) -> (Fetches<(), Kept>, Arc<Kept>) {
            let dir = format!("motif-kept-{name}-{}", std::process::id());
            let fetches = Fetches::new(std::env::temp_dir().join(dir));
            let start = |path: &Path| Ok((Kept::start(self.file.clone(), path)?, ()));
            let (kept, ()) = fetches.get("song", start).unwrap();
            (fetches, kept)
        }
    }

    /// 1 MB, no two parts of it alike.
    fn song() -> Vec<u8> {
        (0..1u32 << 18).flat_map(u32::to_le_bytes).collect()
    }

    fn read(reader: &mut Reader, len: usize) -> Vec<u8> {
        let mut got = vec![0; len];
        reader.read_exact(&mut got).unwrap();
        got
    }

    fn whole(reader: &mut Reader) -> Vec<u8> {
        let mut got = Vec::new();
        reader.seek(SeekFrom::Start(0)).unwrap();
        reader.read_to_end(&mut got).unwrap();
        got
    }

    #[test]
    fn a_song_plays_as_it_comes_and_is_whole_after_one_download() {
        let go = Arc::new(Mutex::new(false));
        let gate = go.clone();
        let served = Served::new(song(), true, move |_, at| {
            match at < 200 << 10 || *gate.lock().unwrap() {
                true => Next::Send,
                false => Next::Hold,
            }
        });
        let (fetches, kept) = served.keep("one");
        let mut reader = kept.reader();
        assert_eq!(read(&mut reader, 100_000), song()[..100_000]);
        assert!(kept.ended().is_none(), "plays before all of it is here");
        *go.lock().unwrap() = true;
        let (found, ()) = fetches.fetched("song").unwrap()().expect("whole");
        assert_eq!(whole(&mut found.reader()), song());
        assert_eq!(whole(&mut reader), song());
        assert_eq!(served.asked(), [0], "one download");
        let path = kept.0.path.clone();
        drop((fetches, found, reader));
        assert!(path.exists());
        drop(kept);
        assert!(!path.exists(), "the file goes with the last reader");
    }

    #[test]
    fn a_seek_past_what_has_come_is_asked_for_at_once_and_the_gap_after() {
        // The first answer stops at 200 KB for good.
        let served = Served::new(song(), true, |number, at| {
            match number > 1 || at < 200 << 10 {
                true => Next::Send,
                // Slowly: only a new request is quick.
                false => {
                    std::thread::sleep(Duration::from_millis(400));
                    Next::Send
                }
            }
        });
        let (fetches, kept) = served.keep("seek");
        let mut reader = kept.reader();
        read(&mut reader, 1000);
        let started = Instant::now();
        reader.seek(SeekFrom::Start(800_000)).unwrap();
        assert_eq!(read(&mut reader, 1000), song()[800_000..801_000]);
        assert!(started.elapsed() < Duration::from_secs(5), "didn't wait");
        assert!(fetches.fetched("song").unwrap()().is_some());
        assert_eq!(whole(&mut reader), song());
        let asked = served.asked();
        assert_eq!((asked.len(), asked[1]), (3, 800_000), "{asked:?}");
        // What had come before the seek isn't asked for again.
        assert!((1000..800_000).contains(&asked[2]), "{asked:?}");
    }

    #[test]
    fn a_dropped_connection_goes_on_where_it_was() {
        let served = Served::new(song(), true, |number, at| {
            match number == 1 && at >= 320 << 10 {
                true => Next::Drop,
                false => Next::Send,
            }
        });
        let (fetches, kept) = served.keep("dropped");
        assert_eq!(whole(&mut kept.reader()), song());
        assert!(fetches.fetched("song").unwrap()().is_some());
        assert_eq!(served.asked(), [0, 320 << 10]);
    }

    #[test]
    fn a_server_that_ignores_ranges_is_downloaded_once_and_seeks() {
        let served = Served::new(song(), false, |_, _| Next::Send);
        let (_fetches, kept) = served.keep("no-ranges");
        let mut reader = kept.reader();
        reader.seek(SeekFrom::End(-4)).unwrap();
        assert_eq!(read(&mut reader, 4), song()[song().len() - 4..]);
        assert_eq!(whole(&mut reader), song());
        assert_eq!(served.asked(), [0]);
    }

    #[test]
    fn a_server_that_ignores_ranges_and_always_drops_is_given_up() {
        let served = Served::new(song(), false, |_, at| match at >= 320 << 10 {
            true => Next::Drop,
            false => Next::Send,
        });
        let (fetches, kept) = served.keep("always-drops");
        let started = Instant::now();
        assert!(fetches.fetched("song").unwrap()().is_none());
        assert!(started.elapsed() < Duration::from_secs(10), "soon");
        assert!(
            fetches.held("song").is_none(),
            "played from the server next"
        );
        let mut reader = kept.reader();
        assert_eq!(read(&mut reader, 300 << 10), song()[..300 << 10]);
        assert!(reader.read_to_end(&mut Vec::new()).is_err(), "no early end");
    }

    /// Every write to `/dev/full` fails as on a full disk.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_still_plays() {
        let served = Served::new(song(), true, |_, _| Next::Send);
        let path = std::env::temp_dir().join(format!("motif-kept-full-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        std::os::unix::fs::symlink("/dev/full", &path).unwrap();
        let kept = Arc::new(Kept::start(served.file.clone(), &path).unwrap());
        assert_eq!(whole(&mut kept.reader()), song());
        assert!(matches!(kept.ended(), Some(Err(_))));
        assert!(!kept.is_whole());
        drop(kept);
        assert!(path.symlink_metadata().is_err());
    }

    #[test]
    fn a_song_too_large_to_keep_isnt() {
        // Only the length is looked at, so none of it need exist.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut asked = [0; 1024];
            let _ = stream.read(&mut asked);
            let head = format!("HTTP/1.1 200 X\r\nContent-Length: {}\r\n\r\n", MAX + 1);
            stream.write_all(head.as_bytes()).unwrap();
        });
        let path = std::env::temp_dir().join(format!("motif-kept-large-{}", std::process::id()));
        assert!(Kept::start(RemoteFile { url, auth: None }, &path).is_err());
        assert!(!path.exists());
    }
}
