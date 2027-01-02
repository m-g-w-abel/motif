//! Fetching a song's file from its source's site, to download it. A source only
//! says which file ([`Source::song_file`](crate::Source::song_file)); a [`Fetch`] gets
//! it, going on from what it has after a lost connection.

use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use protocol::SourceStatus;
use reqwest::{
    StatusCode,
    header::{CONTENT_RANGE, ETAG, IF_RANGE, RANGE},
};

use crate::{Sources, online::client};

/// A song's file on its site, and what the site says of the song beside what
/// the library knows of it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SongFile {
    pub url: String,
    /// The format's, lower case: "flac".
    pub extension: String,
    pub track_no: Option<u32>,
    /// "1977-05-08", or as much as is known.
    pub date: Option<String>,
}

/// Why a file isn't here.
#[derive(Debug, Clone, PartialEq)]
pub enum NotSaved {
    /// It may come when tried again: no connection, a site out of order, a full disk.
    Later(String),
    /// The source won't send it: it no longer has it.
    Never(String),
    /// Told to stop.
    Stopped,
}

impl Sources {
    /// The sources whose songs can be downloaded now: those turned on that send files.
    pub fn downloadable(&self) -> Vec<String> {
        let state = self.0.state.borrow();
        let on = state.sources.iter().filter(|s| s.enabled && s.downloads);
        on.map(|s| s.id.clone()).collect()
    }

    /// The file to download of song `id` of `source`. Blocks on the network.
    pub fn file(&self, source: &str, id: &str) -> Result<SongFile, NotSaved> {
        self.call(source, |s, secret| s.song_file(id, secret))
            .map_err(|why| match self.find(source).map(|s| s.status()) {
                Some(SourceStatus::Broken { .. }) => NotSaved::Later(why),
                _ => NotSaved::Never(why),
            })
    }
}

/// A song's file on its way to a file of its own, deleted with this unless
/// it was moved away.
#[derive(Debug)]
pub struct Fetch {
    pub file: SongFile,
    to: PathBuf,
    got: u64,
    /// The whole file's length and version, once the site said.
    total: Option<u64>,
    etag: Option<String>,
}

impl Drop for Fetch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.to);
    }
}

impl Fetch {
    /// Nothing is fetched yet, and what is at `to` is overwritten.
    pub fn new(file: SongFile, to: PathBuf) -> Self {
        Self {
            file,
            to,
            got: 0,
            total: None,
            etag: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.to
    }

    /// Fetches the rest of the file, telling `go_on` how much is here in
    /// percent and how many bytes just came; it says whether to go on. Blocks. After [`NotSaved::Later`]
    /// or [`NotSaved::Stopped`], a repeat goes on from what is here.
    pub fn run(&mut self, go_on: impl Fn(u8, usize) -> bool) -> Result<(), NotSaved> {
        let later = |why: &str| NotSaved::Later(why.to_owned());
        let lost = || later("the connection was lost");
        let mut asked = client().map_err(NotSaved::Later)?.get(&self.file.url);
        if self.got > 0 {
            asked = asked.header(RANGE, format!("bytes={}-", self.got));
            if let Some(etag) = &self.etag {
                asked = asked.header(IF_RANGE, etag);
            }
        }
        let mut answer = (asked.send()).map_err(|_| later("the site can't be reached"))?;
        match answer.status() {
            StatusCode::PARTIAL_CONTENT => {
                let range = answer.headers().get(CONTENT_RANGE);
                let range = range.and_then(|v| v.to_str().ok()).unwrap_or_default();
                let total = range.rsplit('/').next().and_then(|t| t.parse().ok());
                let follows = range.starts_with(&format!("bytes {}-", self.got));
                if !follows || total != self.total {
                    self.got = 0;
                    return Err(later("the file changed on its site"));
                }
            }
            StatusCode::RANGE_NOT_SATISFIABLE => {
                self.got = 0;
                return Err(later("the file changed on its site"));
            }
            status if status.is_success() => {
                self.got = 0;
                self.total = answer.content_length();
                let etag = answer.headers().get(ETAG).and_then(|v| v.to_str().ok());
                // If-Range takes no weak ones.
                self.etag = etag.filter(|e| !e.starts_with("W/")).map(Into::into);
            }
            StatusCode::NOT_FOUND
            | StatusCode::GONE
            | StatusCode::FORBIDDEN
            | StatusCode::UNAUTHORIZED => {
                return Err(NotSaved::Never(format!(
                    "its file can't be had from the site any more ({})",
                    answer.status().as_u16()
                )));
            }
            status => return Err(later(&format!("the site answered {status}"))),
        }
        let folder = self.to.parent().unwrap_or(&self.to).display().to_string();
        let unwritten = |err: io::Error| {
            NotSaved::Later(match err.kind() {
                io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
                    "the disk is full".into()
                }
                _ => format!("can't write in {folder}: {err}"),
            })
        };
        let open = || -> io::Result<File> {
            let mut to = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&self.to)?;
            to.set_len(self.got)?;
            to.seek(SeekFrom::Start(self.got))?;
            Ok(to)
        };
        let mut to = open().map_err(unwritten)?;
        let mut bytes = vec![0; 64 << 10];
        loop {
            let read = match answer.read(&mut bytes) {
                Ok(0) => break,
                Ok(read) => read,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(lost()),
            };
            to.write_all(&bytes[..read]).map_err(unwritten)?;
            self.got += read as u64;
            let percent = (self.got * 100).checked_div(self.total.unwrap_or(0));
            if !go_on(percent.unwrap_or(0).min(100) as u8, read) {
                return Err(NotSaved::Stopped);
            }
        }
        if self.total.is_some_and(|total| total != self.got) {
            return Err(lost());
        }
        to.sync_all().map_err(unwritten)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::{
            Arc, Mutex,
            atomic::{AtomicU32, Ordering},
        },
    };

    /// A site with the file `body`, answering each request in turn with one of
    /// `answers`: the version it says the file is, and how many bytes it sends
    /// before it hangs up. The headers it got, by request.
    fn site(
        body: &[u8],
        answers: &'static [(u16, &'static str, usize)],
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/song.flac", listener.local_addr().unwrap());
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let (body, seen) = (body.to_vec(), asked.clone());
        std::thread::spawn(move || {
            for (stream, (status, etag, sends)) in listener.incoming().flatten().zip(answers) {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let headers: Vec<String> = (lines.by_ref().map_while(Result::ok))
                    .take_while(|l| !l.is_empty())
                    .map(|l| l.to_ascii_lowercase())
                    .collect();
                let header = |name: &str| {
                    let line = headers.iter().find_map(|h| h.strip_prefix(name));
                    line.map(str::to_owned)
                };
                let from: usize = header("range: bytes=")
                    .filter(|_| header("if-range: ").is_none_or(|v| v == *etag))
                    .and_then(|r| r.trim_end_matches('-').parse().ok())
                    .unwrap_or(0);
                seen.lock().unwrap().push(headers.join("\n"));
                let mut head = format!("HTTP/1.1 {status} x\r\nETag: {etag}\r\n");
                if from > 0 {
                    head = format!(
                        "HTTP/1.1 206 x\r\nETag: {etag}\r\nContent-Range: bytes {from}-{}/{}\r\n",
                        body.len() - 1,
                        body.len()
                    );
                }
                head += &format!(
                    "Connection: close\r\nContent-Length: {}\r\n\r\n",
                    body.len() - from
                );
                let mut stream = stream;
                stream.write_all(head.as_bytes()).unwrap();
                let end = body.len().min(from.saturating_add(*sends));
                let _ = stream.write_all(&body[from..end]);
            }
        });
        (url, asked)
    }

    fn fetch(url: &str) -> Fetch {
        static MADE: AtomicU32 = AtomicU32::new(0);
        let n = MADE.fetch_add(1, Ordering::Relaxed);
        let to = std::env::temp_dir().join(format!("motif-fetch-{}-{n}.part", std::process::id()));
        let file = SongFile {
            url: url.into(),
            ..Default::default()
        };
        Fetch::new(file, to)
    }

    fn body() -> Vec<u8> {
        (0..300_000u32).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn a_file_comes_whole_and_says_how_far_it_is() {
        let (url, _) = site(&body(), &[(200, "\"a\"", usize::MAX)]);
        let mut fetch = fetch(&url);
        let told = Mutex::new(Vec::new());
        fetch
            .run(|percent, _| {
                told.lock().unwrap().push(percent);
                true
            })
            .unwrap();
        assert_eq!(std::fs::read(fetch.path()).unwrap(), body());
        let told = told.into_inner().unwrap();
        assert!(told.is_sorted() && told[0] < 100, "{told:?}");
        assert_eq!(told.last(), Some(&100));
        let to = fetch.path().to_owned();
        drop(fetch);
        assert!(!to.exists(), "nothing half done is left behind");
    }

    #[test]
    fn a_lost_connection_is_gone_on_from_not_begun_again() {
        let (url, asked) = site(
            &body(),
            &[(200, "\"a\"", 100_000), (200, "\"a\"", usize::MAX)],
        );
        let mut fetch = fetch(&url);
        assert!(matches!(fetch.run(|_, _| true), Err(NotSaved::Later(_))));
        fetch.run(|_, _| true).unwrap();
        assert_eq!(std::fs::read(fetch.path()).unwrap(), body());
        let asked = asked.lock().unwrap();
        assert!(asked[1].contains("range: bytes=100000-"), "{}", asked[1]);
    }

    #[test]
    fn a_file_changed_since_begins_again_rather_than_mix_the_two() {
        let (url, _) = site(
            &body(),
            &[(200, "\"a\"", 100_000), (200, "\"b\"", usize::MAX)],
        );
        let mut fetch = fetch(&url);
        assert!(fetch.run(|_, _| true).is_err());
        // What came of the old one mustn't stay in the new.
        std::fs::write(fetch.path(), vec![9; 100_000]).unwrap();
        fetch.run(|_, _| true).unwrap();
        assert_eq!(std::fs::read(fetch.path()).unwrap(), body());
    }

    #[test]
    fn a_file_that_is_gone_wont_come_and_a_site_out_of_order_may() {
        let (url, _) = site(b"no", &[(404, "\"a\"", 2), (503, "\"a\"", 2)]);
        let mut fetch = fetch(&url);
        assert!(matches!(fetch.run(|_, _| true), Err(NotSaved::Never(_))));
        assert!(matches!(fetch.run(|_, _| true), Err(NotSaved::Later(_))));
        let mut nowhere = self::fetch("http://127.0.0.1:9/song.flac");
        assert!(matches!(nowhere.run(|_, _| true), Err(NotSaved::Later(_))));
    }

    #[test]
    fn it_stops_when_told_and_goes_on_later() {
        let (url, _) = site(
            &body(),
            &[(200, "\"a\"", usize::MAX), (200, "\"a\"", usize::MAX)],
        );
        let mut fetch = fetch(&url);
        assert_eq!(fetch.run(|_, _| false), Err(NotSaved::Stopped));
        assert!(std::fs::metadata(fetch.path()).unwrap().len() < 300_000);
        fetch.run(|_, _| true).unwrap();
        assert_eq!(std::fs::read(fetch.path()).unwrap(), body());
    }

    #[test]
    fn a_folder_that_cant_be_written_says_which() {
        let (url, _) = site(&body(), &[(200, "\"a\"", usize::MAX)]);
        let mut fetch = fetch(&url);
        fetch.to = "/nowhere/at/all/song.part".into();
        let Err(NotSaved::Later(why)) = fetch.run(|_, _| true) else {
            panic!("it can't be written");
        };
        assert!(why.contains("/nowhere/at/all"), "{why}");
    }
}
