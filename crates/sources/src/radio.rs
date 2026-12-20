//! Internet radio (#380): stations from the radio-browser.info directory,
//! played as endless streams. A station is a song of source `radio` whose id
//! is the directory's station id; the stream's own metadata (ICY) says what
//! plays, which the engine shows as the song's title.

use std::{
    io::{self, Read},
    sync::{Arc, OnceLock, Weak, mpsc},
    time::Duration,
};

use engine::{
    Opened,
    audio::decoder::{self, Live, Title},
};
use protocol::{SourceKind, Station};
use serde::Deserialize;

use crate::{Item, Source};

/// The directory's mirrors, tried in turn (it asks clients to pick any).
const HOSTS: [&str; 3] = [
    "de1.api.radio-browser.info",
    "de2.api.radio-browser.info",
    "fi1.api.radio-browser.info",
];

/// How many stations a search lists.
const LIMIT: usize = 50;

/// How often a dropped stream is joined again before it ends.
const REJOINS: u32 = 3;

/// Names what a station says it plays: `None` where it has nothing to add.
/// Without `ask`, only from what is known (at once, on the decoding thread);
/// with it, also from the network (off that thread).
type Resolve = Arc<dyn Fn(&str, bool) -> Option<Live> + Send + Sync>;

#[derive(Default)]
pub struct Radio {
    host: OnceLock<Weak<crate::Host>>,
}

impl Radio {
    /// Looks up what station `id` plays: its title the right way round, and
    /// the cover of the song, where MusicBrainz knows it and search online is on.
    fn resolver(&self, id: &str) -> Resolve {
        let (host, id) = (self.host.get().cloned(), id.to_owned());
        Arc::new(move |heard, ask| {
            let sources = crate::Sources(host.as_ref()?.upgrade()?);
            let on = || sources.online_search();
            let (first, second) = heard.split_once(" - ")?;
            let (first, second) = (first.trim(), second.trim());
            if first.is_empty() || second.is_empty() {
                return None;
            }
            let turned = |swapped| match swapped {
                true => format!("{second} - {first}"),
                false => heard.to_owned(),
            };
            // Learned from the first title MusicBrainz matches; used even when it can't answer.
            let known = sources.station_order(&id);
            if !ask {
                return known.map(|swapped| Live {
                    text: turned(swapped),
                    art: None,
                });
            }
            if !on() {
                return None;
            }
            let found = sources.recording_of(first, second, known, &on);
            if let Some(found) = &found {
                sources.learn_station_order(&id, found.swapped);
            }
            let swapped = found.as_ref().map(|f| f.swapped).or(known)?;
            Some(Live {
                text: turned(swapped),
                art: found.and_then(|f| f.art),
            })
        })
    }
}

impl Source for Radio {
    fn id(&self) -> &'static str {
        "radio"
    }

    fn name(&self) -> &'static str {
        "Internet radio"
    }

    /// Stations are browsed in their own view, not found among songs.
    fn search(&self, _: &str, _: Option<&str>) -> Result<Vec<Item>, String> {
        Ok(Vec::new())
    }

    fn kind(&self) -> SourceKind {
        SourceKind::OtherWeb
    }

    fn attach(&self, host: &crate::Sources) {
        let _ = self.host.set(Arc::downgrade(&host.0));
    }

    fn open(&self, id: &str, _: Option<&str>) -> io::Result<Opened> {
        let json = api(&format!("/json/url/{}", encode(id))).map_err(io::Error::other)?;
        let url = parse_click(&json).map_err(io::Error::other)?;
        let title = Title::default();
        let resolve = self.resolver(id);
        let first = join(&url, &title, &resolve)?;
        let kbps = first.kbps;
        let again = {
            let (url, title) = (url.clone(), title.clone());
            move || join(&url, &title, &resolve)
        };
        let stream = Rejoining::new(first, again, Duration::from_secs(2));
        let decoder = decoder::live(stream, title, kbps).map_err(io::Error::other)?;
        Ok(Opened::Decoded(decoder))
    }
}

/// Stations whose name has `search`, the most clicked first.
pub fn search(search: &str) -> Result<Vec<Station>, String> {
    let name = encode(search.trim());
    let json = api(&format!(
        "/json/stations/search?name={name}&limit={LIMIT}&hidebroken=true&order=clickcount&reverse=true"
    ))?;
    parse_stations(&json)
}

/// `text` as a URL query value.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A client for the directory: its answers are small.
fn api(path: &str) -> Result<Vec<u8>, String> {
    let mut last = String::new();
    for host in HOSTS {
        let got = crate::online::client()?
            .get(format!("https://{host}{path}"))
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.bytes());
        match got {
            Ok(bytes) => return Ok(bytes.to_vec()),
            Err(err) => last = err.to_string(),
        }
    }
    Err(format!("the station directory didn't answer: {last}"))
}

#[derive(Deserialize)]
struct Listed {
    stationuuid: String,
    name: String,
    #[serde(default)]
    url_resolved: String,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    country: String,
    #[serde(default)]
    codec: String,
    #[serde(default)]
    bitrate: u32,
    #[serde(default)]
    favicon: String,
    #[serde(default)]
    hls: u8,
    #[serde(default = "ok")]
    lastcheckok: u8,
}

fn ok() -> u8 {
    1
}

/// The stations in a directory answer that can play: not a playlist of
/// segments (HLS), not one it found down, none without a stream.
pub fn parse_stations(json: &[u8]) -> Result<Vec<Station>, String> {
    let listed: Vec<Listed> = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    Ok(listed
        .into_iter()
        .filter(|s| s.hls == 0 && s.lastcheckok == 1 && !s.url_resolved.is_empty())
        .map(|s| Station {
            id: s.stationuuid,
            name: s.name.trim().to_owned(),
            country: s.country,
            tags: s.tags,
            codec: s.codec,
            kbps: s.bitrate,
            // The picture's URL, until the host makes it an art key.
            art: Some(s.favicon).filter(|u| u.starts_with("http")),
        })
        .collect())
}

/// The stream address in the directory's answer to a station's click, which
/// also counts the listen for it.
pub fn parse_click(json: &[u8]) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Click {
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        message: String,
        #[serde(default)]
        url: String,
    }
    let click: Click = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    match (click.ok, click.url.is_empty()) {
        (true, false) => Ok(click.url),
        _ => Err(format!("no such station: {}", click.message)),
    }
}

/// What the stream's metadata block says plays: `Some` with the text of its
/// `StreamTitle` (empty when the station clears it), `None` if it has none.
pub fn parse_icy(block: &[u8]) -> Option<String> {
    // Latin-1 where it isn't UTF-8, as stations send either.
    let text = String::from_utf8(block.to_vec())
        .unwrap_or_else(|_| block.iter().map(|&b| b as char).collect());
    let text = text.trim_end_matches('\0');
    let rest = &text[text.find("StreamTitle='")? + "StreamTitle='".len()..];
    // A title may hold a quote; it ends at the first one before a `;`.
    let end = rest
        .find("';")
        .or_else(|| rest.strip_suffix('\'').map(str::len));
    Some(rest[..end.unwrap_or(rest.len())].trim().to_owned())
}

/// A station's stream, joined.
struct Joined {
    body: Box<dyn Read + Send + Sync>,
    kbps: Option<u32>,
}

/// Joins the stream at `url` asking for its metadata; what it says goes to `title`.
fn join(url: &str, title: &Title, resolve: &Resolve) -> io::Result<Joined> {
    let response = stream_client()?
        .get(url)
        .header("Icy-MetaData", "1")
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(io::Error::other)?;
    let head = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let kind = head("content-type").unwrap_or_default().to_lowercase();
    if kind.contains("mpegurl") || kind.contains("scpls") || kind.starts_with("text/") {
        return Err(io::Error::other("the station gave a playlist, not audio"));
    }
    let every = head("icy-metaint")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    let kbps = head("icy-br").and_then(|v| v.split(',').next()?.trim().parse().ok());
    Ok(Joined {
        body: Box::new(Icy::new(
            Pumped::new(response),
            every,
            title.clone(),
            Some(resolve.clone()),
        )),
        kbps,
    })
}

/// Unlike the directory's client, no limit on the whole request: a stream
/// never ends (a silent one is cut off by [`Pumped`]).
fn stream_client() -> io::Result<&'static reqwest::blocking::Client> {
    use std::sync::OnceLock;
    static CLIENT: OnceLock<Result<reqwest::blocking::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let builder = reqwest::blocking::Client::builder()
                .user_agent(concat!("Motif/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(10))
                .timeout(None);
            match library::tls_roots() {
                Some(roots) => builder.tls_certs_only(roots),
                None => builder,
            }
            .build()
            .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|e| io::Error::other(e.clone()))
}

/// How long a stream may say nothing before it counts as dropped.
const SILENCE: Duration = Duration::from_secs(20);

/// `R` read on a thread of its own, so that a connection gone silent (which
/// a blocking read never gives up on) times out instead of stopping the
/// decode. The thread ends with the stream, or at its next read after this
/// is dropped.
struct Pumped {
    // A `Mutex` only to be `Sync`, as the engine's byte sources must be.
    chunks: std::sync::Mutex<mpsc::Receiver<io::Result<Vec<u8>>>>,
    chunk: Vec<u8>,
    at: usize,
    silence: Duration,
}

impl Pumped {
    fn new(from: impl Read + Send + 'static) -> Self {
        Self::within(from, SILENCE)
    }

    fn within(mut from: impl Read + Send + 'static, silence: Duration) -> Self {
        // Bounded: a paused stream stops reading rather than piling up.
        let (send, chunks) = mpsc::sync_channel(8);
        std::thread::spawn(move || {
            loop {
                let mut chunk = vec![0; 8192];
                let read = from.read(&mut chunk).map(|n| {
                    chunk.truncate(n);
                    chunk
                });
                let end = !matches!(&read, Ok(c) if !c.is_empty());
                if send.send(read).is_err() || end {
                    break;
                }
            }
        });
        Self {
            chunks: chunks.into(),
            chunk: Vec::new(),
            at: 0,
            silence,
        }
    }
}

impl Read for Pumped {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at == self.chunk.len() {
            self.chunk = match self
                .chunks
                .get_mut()
                .unwrap_or_else(|e| e.into_inner())
                .recv_timeout(self.silence)
            {
                Ok(chunk) => chunk?,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(0),
            };
            self.at = 0;
        }
        let n = buf.len().min(self.chunk.len() - self.at);
        buf[..n].copy_from_slice(&self.chunk[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// A stream with its metadata blocks taken out: every `every` bytes of audio
/// come a length byte (in 16s) and that many bytes of text, which says what
/// plays. `every` is 0 where the station sends none.
struct Icy<R> {
    inner: R,
    every: usize,
    left: usize,
    title: Title,
    /// The last title heard: a station may say it again with each block.
    heard: Option<String>,
    resolve: Option<Resolve>,
}

impl<R: Read> Icy<R> {
    fn new(inner: R, every: usize, title: Title, resolve: Option<Resolve>) -> Self {
        Self {
            inner,
            every,
            left: every,
            title,
            heard: None,
            resolve,
        }
    }

    /// A new title: shown as it was heard, then as `resolve` names it (on a
    /// thread: it asks the network, once for each title).
    fn heard(&mut self, text: String) {
        if self.heard.as_ref() == Some(&text) {
            return;
        }
        self.heard = Some(text.clone());
        let resolve = self.resolve.clone().filter(|_| !text.is_empty());
        let live = (resolve.as_ref())
            .and_then(|r| r(&text, false))
            .or_else(|| {
                Some(Live {
                    text: text.clone(),
                    art: None,
                })
            })
            .filter(|l| !l.text.is_empty());
        let shown = live.clone();
        match self.title.lock() {
            Ok(mut title) => *title = live,
            Err(_) => return,
        }
        let Some(resolve) = resolve else { return };
        let title = self.title.clone();
        std::thread::spawn(move || {
            let Some(found) = resolve(&text, true) else {
                return;
            };
            // Unless another title has come meanwhile.
            if let Ok(mut now) = title.lock()
                && *now == shown
            {
                *now = Some(found);
            }
        });
    }
}

impl<R: Read> Read for Icy<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.every == 0 {
            return self.inner.read(buf);
        }
        if self.left == 0 {
            let mut len = [0];
            match self.inner.read_exact(&mut len) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(0),
                Err(e) => return Err(e),
            }
            let mut block = vec![0; len[0] as usize * 16];
            self.inner.read_exact(&mut block)?;
            if let Some(text) = parse_icy(&block) {
                self.heard(text);
            }
            self.left = self.every;
        }
        let room = buf.len().min(self.left);
        let n = self.inner.read(&mut buf[..room])?;
        self.left -= n;
        Ok(n)
    }
}

/// A stream joined again where it drops, up to [`REJOINS`] times in a row
/// (a station restarting, a phone changing network), waiting `pause` times
/// the try before each.
struct Rejoining<F> {
    current: Box<dyn Read + Send + Sync>,
    again: F,
    pause: Duration,
    tries: u32,
}

impl<F: FnMut() -> io::Result<Joined>> Rejoining<F> {
    fn new(first: Joined, again: F, pause: Duration) -> Self {
        Self {
            current: first.body,
            again,
            pause,
            tries: 0,
        }
    }
}

impl<F: FnMut() -> io::Result<Joined> + Send + Sync> Read for Rejoining<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.current.read(buf) {
                Ok(n) if n > 0 => {
                    self.tries = 0;
                    return Ok(n);
                }
                _ if self.tries >= REJOINS => return Ok(0),
                _ => {
                    self.tries += 1;
                    std::thread::sleep(self.pause * self.tries);
                    match (self.again)() {
                        Ok(joined) => self.current = joined.body,
                        Err(err) => tracing::debug!(%err, "radio: can't join the stream again"),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Cursor, sync::Mutex};

    #[test]
    fn stations_that_cannot_play_are_left_out() {
        let json = include_bytes!("testdata/radio-search.json");
        let stations = parse_stations(json).unwrap();
        let names: Vec<_> = stations.iter().map(|s| s.name.as_str()).collect();
        // Not the HLS one, the one found down, or the one without a stream.
        assert_eq!(names, ["NTS Radio 1", "NTS Radio 2"]);
        assert_eq!(
            stations[0],
            Station {
                id: "961e6cac-0601-11e8-ae97-52543be04c81".into(),
                name: "NTS Radio 1".into(),
                country: "The United Kingdom Of Great Britain And Northern Ireland".into(),
                tags: "community radio,dj sets,eclectic,freeform".into(),
                codec: "MP3".into(),
                kbps: 256,
                art: Some("https://www.nts.live/favicon.png".into()),
            }
        );
        assert!(parse_stations(b"<html>").is_err());
    }

    #[test]
    fn a_click_answer_gives_the_stream_or_why_not() {
        let url = parse_click(include_bytes!("testdata/radio-click.json"));
        assert_eq!(url.unwrap(), "http://stream-relay-geo.ntslive.net/stream");
        let gone = br#"{"ok":false,"message":"station not found"}"#;
        assert!(parse_click(gone).unwrap_err().contains("station not found"));
    }

    #[test]
    fn metadata_text_gives_the_title() {
        let title = |text: &str| parse_icy(text.as_bytes());
        assert_eq!(
            title("StreamTitle='Artist - Song';StreamUrl='';"),
            Some("Artist - Song".into())
        );
        // A quote inside, and the padding of the block.
        assert_eq!(
            title("StreamTitle='Guns N' Roses - Don't';\0\0\0"),
            Some("Guns N' Roses - Don't".into())
        );
        // No closing semicolon.
        assert_eq!(title("StreamTitle='Alone'"), Some("Alone".into()));
        assert_eq!(title("StreamTitle='';"), Some(String::new()));
        assert_eq!(title("StreamUrl='http://x';"), None);
        // Latin-1.
        assert_eq!(parse_icy(b"StreamTitle='Caf\xe9';"), Some("Café".into()));
    }

    /// `audio` cut into `every` bytes, each followed by a metadata block.
    fn muxed(audio: &[u8], every: usize, blocks: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for (chunk, text) in audio.chunks(every).zip(blocks) {
            out.extend_from_slice(chunk);
            let padded = text.len().div_ceil(16) * 16;
            out.push((padded / 16) as u8);
            out.extend_from_slice(text.as_bytes());
            out.resize(out.len() + padded - text.len(), 0);
        }
        out
    }

    #[test]
    fn metadata_is_taken_out_of_the_audio_and_changes_the_title() {
        let audio: Vec<u8> = (0..=255).cycle().take(1600).collect();
        let wire = muxed(
            &audio,
            400,
            &[
                "StreamTitle='One';",
                "",
                "StreamTitle='';",
                "StreamTitle='Two';",
            ],
        );
        let title = Title::default();
        let mut icy = Icy::new(Cursor::new(wire), 400, title.clone(), None);
        let mut heard = Vec::new();
        let mut buf = [0; 150];
        let mut titles = Vec::new();
        loop {
            let n = icy.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            heard.extend_from_slice(&buf[..n]);
            let now = title.lock().unwrap().clone();
            if titles.last() != Some(&now) {
                titles.push(now);
            }
        }
        assert_eq!(heard, audio);
        // An empty block leaves the title be; one with an empty title clears it.
        let said = |t: &str| {
            Some(Live {
                text: t.into(),
                art: None,
            })
        };
        assert_eq!(titles, [None, said("One"), None]);
        // The last block comes with no audio after it.
        assert_eq!(*title.lock().unwrap(), said("Two"));
    }

    fn said(text: &str) -> Option<Live> {
        Some(Live {
            text: text.into(),
            art: None,
        })
    }

    /// Waits for what a title thread does.
    fn settled(title: &Title, want: Option<Live>) {
        for _ in 0..200 {
            if *title.lock().unwrap() == want {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*title.lock().unwrap(), want);
    }

    #[test]
    fn a_title_is_shown_as_heard_then_as_named_and_looked_up_once() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let resolve: Resolve = {
            let asked = asked.clone();
            Arc::new(move |heard, ask| match ask {
                // What is known without asking: shown at once.
                false => (heard == "One").then(|| Live {
                    text: "turned One".into(),
                    art: None,
                }),
                true => {
                    asked.lock().unwrap().push(heard.to_owned());
                    (heard != "Jingle").then(|| Live {
                        text: format!("named {heard}"),
                        art: Some("cover".into()),
                    })
                }
            })
        };
        let wire = muxed(
            &[0; 1600],
            400,
            &[
                "StreamTitle='One';",
                "StreamTitle='One';",
                "StreamTitle='Jingle';",
                "StreamTitle='';",
            ],
        );
        let title = Title::default();
        let mut icy = Icy::new(Cursor::new(wire), 400, title.clone(), Some(resolve));
        let mut buf = [0; 400];
        let _ = icy.read_exact(&mut buf);
        let _ = icy.read_exact(&mut buf);
        // A paused player reads no further, so this must be there at once.
        let now = title.lock().unwrap().clone().unwrap().text;
        assert!(now == "turned One" || now == "named One", "{now}");
        settled(
            &title,
            Some(Live {
                text: "named One".into(),
                art: Some("cover".into()),
            }),
        );
        // Said again: not asked again, nor shown again as heard.
        let _ = icy.read_exact(&mut buf);
        settled(
            &title,
            Some(Live {
                text: "named One".into(),
                art: Some("cover".into()),
            }),
        );
        let _ = icy.read_exact(&mut buf);
        settled(&title, said("Jingle"));
        let _ = icy.read_exact(&mut buf);
        settled(&title, None);
        // The thread for "Jingle" may still be asking.
        while asked.lock().unwrap().len() < 2 {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*asked.lock().unwrap(), ["One", "Jingle"]);
    }

    /// MusicBrainz knowing "Bad Apple!!" by "Team Shanghai Alice" only.
    fn known(asked: Arc<Mutex<Vec<String>>>) -> crate::online::MusicBrainz {
        let fetch = move |url: &str| {
            asked.lock().unwrap().push(url.to_owned());
            let hit = url.contains("artist%3A%22Team");
            Ok(match hit {
                true => r#"{"recordings":[{"id":"r","title":"Bad Apple!!",
                    "artist-credit":[{"name":"Team Shanghai Alice","artist":{"id":"a","name":"Team Shanghai Alice"}}],
                    "releases":[{"id":"rel","title":"x"}]}]}"#
                    .to_owned(),
                false => "{}".to_owned(),
            })
        };
        let mut mb = crate::online::MusicBrainz::new(Box::new(fetch), Duration::ZERO);
        mb.covers = Box::new(|_| true);
        mb
    }

    #[test]
    fn a_station_sending_title_first_is_found_so_and_asked_the_same_way_after() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let radio = Arc::new(Radio::default());
        let sources = crate::Sources::build(None, vec![radio.clone()], known(asked.clone()), None);
        let (a, b) = (radio.resolver("a"), radio.resolver("b"));
        let (a, b) = (|t: &str| a(t, true), |t: &str| b(t, true));
        // Off in Settings: nothing is asked.
        assert_eq!(a("Bad Apple!! - Team Shanghai Alice"), None);
        assert!(asked.lock().unwrap().is_empty());
        sources.set_online_search(true);
        let named = a("Bad Apple!! - Team Shanghai Alice").unwrap();
        // Turned round, and with its release's cover.
        assert_eq!(named.text, "Team Shanghai Alice - Bad Apple!!");
        let key = named.art.unwrap();
        assert_eq!(
            sources.online_art(&key).as_deref(),
            Some("https://coverartarchive.org/release/rel/front-1200")
        );
        let before = asked.lock().unwrap().len();
        assert_eq!(before, 2, "each way round once");
        // Learned for the station: one request, the swapped way, for any song.
        a("Bad Apple!! - Team Shanghai Alice").unwrap();
        // A song MusicBrainz doesn't know is still turned the station's way.
        assert_eq!(
            a("Nothing - Nobody").map(|l| (l.text, l.art)),
            Some(("Nobody - Nothing".into(), None))
        );
        assert_eq!(
            asked.lock().unwrap().len(),
            before + 1,
            "the cached one, and one new"
        );
        // Another station isn't taken to send it that way.
        let normal = b("Team Shanghai Alice - Bad Apple!!").unwrap();
        assert_eq!(normal.text, "Team Shanghai Alice - Bad Apple!!");
        // Not "Artist - Title" at all: nothing to look up.
        assert_eq!(b("Morning news"), None);
    }

    #[test]
    fn a_stations_order_is_kept_for_the_next_start() {
        let dir = std::env::temp_dir().join(format!("motif-radio-order-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(dir.join(crate::FILE));
        let start = |asked: &Arc<Mutex<Vec<String>>>| {
            let radio = Arc::new(Radio::default());
            let store = Some((
                dir.join(crate::FILE),
                crate::Secrets::in_service(&dir, "motif-test"),
            ));
            let sources =
                crate::Sources::build(store, vec![radio.clone()], known(asked.clone()), None);
            sources.set_online_search(true);
            (radio, sources)
        };
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (radio, _kept) = start(&asked);
        radio.resolver("a")("Bad Apple!! - Team Shanghai Alice", true).unwrap();
        drop((radio, _kept));
        // Started again: asked the swapped way only, and turned round even unknown.
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (radio, _kept) = start(&asked);
        // Known without asking, as soon as it is heard.
        let now = radio.resolver("a")("Nothing - Nobody", false).unwrap();
        assert_eq!(now.text, "Nobody - Nothing");
        assert!(asked.lock().unwrap().is_empty());
        let named = radio.resolver("a")("Nothing - Nobody", true).unwrap();
        assert_eq!(named.text, "Nobody - Nothing");
        assert_eq!(asked.lock().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_station_without_metadata_is_read_as_it_is() {
        let mut icy = Icy::new(Cursor::new(b"audio".to_vec()), 0, Title::default(), None);
        let mut out = String::new();
        icy.read_to_string(&mut out).unwrap();
        assert_eq!(out, "audio");
    }

    #[test]
    fn a_dropped_stream_is_joined_again_a_few_times_then_ends() {
        let joined = |bytes: &'static [u8]| Joined {
            body: Box::new(Cursor::new(bytes)),
            kbps: None,
        };
        let mut later = vec![
            Ok(joined(b"cd")),
            Err(io::Error::other("down")),
            Ok(joined(b"ef")),
        ]
        .into_iter();
        let mut stream = Rejoining::new(
            joined(b"ab"),
            move || {
                later
                    .next()
                    .unwrap_or_else(|| Err(io::Error::other("down")))
            },
            Duration::ZERO,
        );
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        assert_eq!(out, "abcdef");
    }

    #[test]
    fn a_silent_connection_times_out_and_one_that_ends_ends() {
        struct Silent(mpsc::Receiver<()>);
        impl Read for Silent {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                let _ = self.0.recv();
                Ok(0)
            }
        }
        let (hold, silent) = mpsc::channel();
        let mut pumped = Pumped::within(Silent(silent), Duration::from_millis(50));
        let err = pumped.read(&mut [0; 4]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        drop(hold);
        let mut pumped = Pumped::within(Cursor::new(vec![7; 20_000]), Duration::from_secs(5));
        let mut all = Vec::new();
        pumped.read_to_end(&mut all).unwrap();
        assert_eq!(all, vec![7; 20_000]);
    }

    #[test]
    fn names_are_encoded_for_a_query() {
        assert_eq!(encode("jazz & blues é"), "jazz%20%26%20blues%20%C3%A9");
    }
}
