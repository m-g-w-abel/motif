//! A song's file on a site where each request takes a second or so (the
//! Internet Archive), read with range requests. A decoder opening a song reads
//! its start, its end and its start again, and twice, as each decoder tried
//! opens it; one seeking in a FLAC halves its way there. So what was read is
//! kept a while and shared by every reader of the file, and a jump fetches a
//! little before it too: the next ones land there.

use std::{
    collections::{HashMap, VecDeque},
    io::{self, Read, Seek, SeekFrom},
    sync::{Arc, Mutex},
};

use engine::ByteSource;
use reqwest::{
    blocking::Response,
    header::{CONTENT_RANGE, RANGE},
};

use crate::online::client;

const BLOCK: u64 = 64 << 10;
/// Blocks kept: 4 MiB.
const KEPT: usize = 64;
/// Blocks fetched before one jumped to, and from it on.
const BEFORE: u64 = 4;
const FROM: u64 = 2;
/// Blocks read through to get further on, rather than asked for anew.
const THROUGH: u64 = 4;

/// The file, shared by its [`Reader`]s.
pub(crate) struct Ranged {
    /// Where it was redirected to: asked there from then on.
    url: String,
    len: u64,
    held: Mutex<Held>,
}

struct Held {
    blocks: HashMap<u64, Arc<Vec<u8>>>,
    /// The blocks kept, oldest first.
    order: VecDeque<u64>,
    /// The answer being read as the song plays, and its next block.
    playing: Option<(Response, u64)>,
}

impl Ranged {
    pub(crate) fn open(url: &str) -> io::Result<Self> {
        let (response, len) = request(url, 0, None)?;
        Ok(Self {
            url: response.url().to_string(),
            len,
            held: Mutex::new(Held {
                blocks: HashMap::new(),
                order: VecDeque::new(),
                playing: Some((response, 0)),
            }),
        })
    }

    pub(crate) fn reader(self: &Arc<Self>) -> Reader {
        Reader {
            file: self.clone(),
            at: 0,
        }
    }

    /// Block `at`: kept, else fetched.
    fn block(&self, at: u64) -> io::Result<Arc<Vec<u8>>> {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(block) = held.blocks.get(&at) {
            return Ok(block.clone());
        }
        if let Some((mut response, next)) = held.playing.take() {
            if !(next..=next + THROUGH).contains(&at) {
                // Jumped away: to look (its end) and come back, or for good.
                held.playing = Some((response, next));
            } else if let Ok(block) = held.read(&mut response, next..at + 1, self.len) {
                held.playing = Some((response, at + 1));
                return Ok(block);
            }
            // Else the site hung up, as it does on a song paused a minute or two.
        }
        if at == 0 || held.blocks.contains_key(&(at - 1)) {
            let (mut response, _) = request(&self.url, at * BLOCK, None)?;
            let block = held.read(&mut response, at..at + 1, self.len)?;
            held.playing = Some((response, at + 1));
            return Ok(block);
        }
        let to = (at + FROM).min(self.len.div_ceil(BLOCK));
        let from = at.saturating_sub(BEFORE);
        let (mut response, _) = request(&self.url, from * BLOCK, Some(to * BLOCK - 1))?;
        held.read(&mut response, from..to, self.len)?;
        Ok(held.blocks[&at].clone())
    }
}

impl Held {
    /// Reads and keeps `blocks` from `response`, which is at the first; the last of them.
    fn read(
        &mut self,
        response: &mut Response,
        blocks: std::ops::Range<u64>,
        len: u64,
    ) -> io::Result<Arc<Vec<u8>>> {
        let mut last = Arc::default();
        for at in blocks {
            let mut bytes = vec![0; BLOCK.min(len - at * BLOCK) as usize];
            response.read_exact(&mut bytes)?;
            last = Arc::new(bytes);
            if self.blocks.insert(at, last.clone()).is_none() {
                self.order.push_back(at);
            }
            if self.order.len() > KEPT
                && let Some(oldest) = self.order.pop_front()
            {
                self.blocks.remove(&oldest);
            }
        }
        Ok(last)
    }
}

/// `url` from byte `from` to `to` or its end, and the whole file's length.
fn request(url: &str, from: u64, to: Option<u64>) -> io::Result<(Response, u64)> {
    let to = to.map(|to| to.to_string()).unwrap_or_default();
    let asked = client().map_err(io::Error::other)?.get(url);
    let asked = asked.header(RANGE, format!("bytes={from}-{to}"));
    let response = asked.send().map_err(io::Error::other)?;
    if !response.status().is_success() {
        let refused = format!("the site answered {}", response.status());
        return Err(io::Error::other(refused));
    }
    let total = (response.headers().get(CONTENT_RANGE))
        .and_then(|v| v.to_str().ok()?.rsplit('/').next()?.parse().ok());
    match total {
        Some(total) => Ok((response, total)),
        None => Err(io::Error::other("the site can't send parts of the song")),
    }
}

/// Reads a [`Ranged`] file from its start.
pub(crate) struct Reader {
    file: Arc<Ranged>,
    at: u64,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at >= self.file.len {
            return Ok(0);
        }
        let block = self.file.block(self.at / BLOCK)?;
        let read = (&block[(self.at % BLOCK) as usize..]).read(buf)?;
        self.at += read as u64;
        Ok(read)
    }
}

impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let to = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.file.len.checked_add_signed(n),
            SeekFrom::Current(n) => self.at.checked_add_signed(n),
        };
        self.at = to.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

impl ByteSource for Reader {
    fn byte_len(&self) -> u64 {
        self.file.len
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };

    use super::*;

    const LEN: usize = 40 * BLOCK as usize + 100;

    fn byte(at: usize) -> u8 {
        (at / 7 % 251) as u8
    }

    /// Serves [`LEN`] bytes, hanging up `after` that many of an answer; the
    /// ranges asked for.
    fn site(after: usize) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/song", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let log = log.clone();
                std::thread::spawn(move || {
                    let head = BufReader::new(stream.try_clone().unwrap()).lines();
                    let head = head.map_while(Result::ok).take_while(|l| !l.is_empty());
                    let range = head.filter_map(|l| {
                        Some(l.to_lowercase().strip_prefix("range: bytes=")?.to_owned())
                    });
                    let range = range.last().unwrap();
                    log.lock().unwrap().push(range.clone());
                    let (from, to) = range.split_once('-').unwrap();
                    let from: usize = from.parse().unwrap();
                    let to = to.parse().map_or(LEN, |to: usize| to + 1);
                    let head = format!(
                        "HTTP/1.1 206 X\r\nContent-Length: {}\r\nContent-Range: bytes {from}-{}/{LEN}\r\nConnection: close\r\n\r\n",
                        to - from,
                        to - 1
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let bytes: Vec<u8> = (from..to.min(from.saturating_add(after)))
                        .map(byte)
                        .collect();
                    let _ = stream.write_all(&bytes);
                });
            }
        });
        (url, asked)
    }

    fn read(reader: &mut Reader, at: usize, bytes: usize) {
        reader.seek(SeekFrom::Start(at as u64)).unwrap();
        let mut got = vec![0; bytes];
        reader.read_exact(&mut got).unwrap();
        assert!(
            got.iter().enumerate().all(|(i, b)| *b == byte(at + i)),
            "at {at}"
        );
    }

    #[test]
    fn opening_a_song_twice_with_a_look_at_its_end_takes_two_requests() {
        let (url, asked) = site(usize::MAX);
        let file = Arc::new(Ranged::open(&url).unwrap());
        for _ in 0..2 {
            let mut reader = file.reader();
            assert_eq!(reader.byte_len(), LEN as u64);
            read(&mut reader, 0, 27);
            read(&mut reader, LEN - 160, 160);
            assert_eq!(reader.read(&mut [0; 8]).unwrap(), 0, "its end");
            read(&mut reader, 0, 3 * BLOCK as usize);
        }
        assert_eq!(asked.lock().unwrap().len(), 2);
    }

    #[test]
    fn halving_the_way_to_a_place_asks_once_for_the_last_steps() {
        let (url, asked) = site(usize::MAX);
        let mut reader = Arc::new(Ranged::open(&url).unwrap()).reader();
        let at = 30 * BLOCK as usize;
        for back in [0, 100_000, 150_000, 175_000, 187_000] {
            read(&mut reader, at - back, 1000);
        }
        assert_eq!(asked.lock().unwrap().len(), 2);
        // Played on from there: one more, to the end.
        read(&mut reader, at, LEN - at);
        assert_eq!(asked.lock().unwrap().len(), 3);
    }

    #[test]
    fn a_song_whose_site_hangs_up_goes_on_where_it_was() {
        let (url, asked) = site(10 * BLOCK as usize + 5);
        let mut reader = Arc::new(Ranged::open(&url).unwrap()).reader();
        read(&mut reader, 0, LEN);
        assert_eq!(asked.lock().unwrap().len(), 5);
    }
}
