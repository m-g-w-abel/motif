use std::io::{self, Cursor, Read, Seek, SeekFrom};

use engine::{ByteSource, Opened};
use protocol::{SourceKind, SourceStatus};

use crate::{Album, Item, SignedIn, Source, Track};

const RATE: u32 = 44_100;
const SECONDS: u32 = 2;

/// A test source, for tests and dev builds: song `id` is a sine at that many
/// hertz, two seconds of 16-bit mono WAV. Where it signs in, any password
/// but `wrong` works.
#[derive(Debug, Clone)]
pub struct Tone {
    id: &'static str,
    signs_in: bool,
    kind: SourceKind,
    fails: bool,
    needs_add_on: bool,
    links: bool,
    itself: bool,
    /// How long opening the first song takes, as fetching it whole with
    /// yt-dlp does (opened again, it is there).
    slow: std::time::Duration,
    opened: std::sync::Arc<std::sync::Once>,
}

impl Tone {
    pub fn new(id: &'static str, signs_in: bool) -> Self {
        Self {
            id,
            signs_in,
            kind: SourceKind::OtherWeb,
            fails: false,
            needs_add_on: false,
            links: false,
            itself: false,
            slow: std::time::Duration::ZERO,
            opened: std::sync::Arc::new(std::sync::Once::new()),
        }
    }

    /// The same, but every song fails to open, as a site refusing it would.
    pub fn failing(self) -> Self {
        Self {
            fails: true,
            ..self
        }
    }

    /// The same, but lacking the add-on it plays with, as one with no
    /// yt-dlp here.
    pub fn needing_add_on(self) -> Self {
        Self {
            needs_add_on: true,
            ..self
        }
    }

    /// The same, but looking up links too: `https://tone.test/440` is its
    /// song `440`.
    pub fn taking_links(self) -> Self {
        Self {
            links: true,
            ..self
        }
    }

    /// The same, but its songs play only as themselves ([`Source::stands_in`]).
    pub fn only_itself(self) -> Self {
        Self {
            itself: true,
            ..self
        }
    }

    /// The same, but the first song opened taking `slow` to.
    pub fn slow(self, slow: std::time::Duration) -> Self {
        Self { slow, ..self }
    }

    /// The same, ranked as a source of `kind`: for testing the ranking.
    pub fn ranked_as(self, kind: SourceKind) -> Self {
        Self { kind, ..self }
    }
}

impl Source for Tone {
    fn id(&self) -> &'static str {
        self.id
    }

    fn name(&self) -> &'static str {
        "Test tone"
    }

    fn needs_sign_in(&self) -> bool {
        self.signs_in
    }

    fn kind(&self) -> SourceKind {
        self.kind
    }

    fn stands_in(&self) -> bool {
        !self.itself
    }

    fn status(&self) -> SourceStatus {
        match self.needs_add_on {
            true => SourceStatus::NeedsAddOn {
                add_on: "yt-dlp".into(),
            },
            false => SourceStatus::Working,
        }
    }

    fn takes_links(&self) -> bool {
        self.links
    }

    fn sign_in(&self, credential: &str) -> Result<SignedIn, String> {
        match credential {
            "wrong" => Err("wrong password".into()),
            _ => Ok(SignedIn {
                user: "tester".into(),
                secret: credential.into(),
            }),
        }
    }

    /// Its songs (220, 440 and 880 Hz) and their album whose title or
    /// artist has every word of `query`.
    fn search(&self, query: &str, _: Option<&str>) -> Result<Vec<Item>, String> {
        let query = match query.strip_prefix("https://tone.test/") {
            Some(hertz) if self.links => hertz,
            _ => query,
        };
        let words: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
        let has = |text: String| words.iter().all(|w| text.to_lowercase().contains(w));
        let album = tones();
        let mut found: Vec<_> = (album.tracks.iter())
            .filter(|t| has(format!("{} {}", t.title, t.artist)))
            .cloned()
            .map(Item::Track)
            .collect();
        if has(format!("{} {}", album.title, album.artist)) {
            found.push(Item::Album(Album {
                tracks: Vec::new(),
                ..album
            }));
        }
        Ok(found)
    }

    fn album(&self, id: &str, _: Option<&str>) -> Result<Album, String> {
        Some(tones())
            .filter(|a| a.id == id)
            .ok_or_else(|| "no such album".into())
    }

    fn open(&self, id: &str, secret: Option<&str>) -> io::Result<Opened> {
        self.opened.call_once(|| std::thread::sleep(self.slow));
        if self.fails {
            return Err(io::Error::other("the site refused the stream"));
        }
        if self.signs_in && secret.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "not signed in",
            ));
        }
        let hertz: f32 = id
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "no such tone"))?;
        Ok(Opened::Bytes(Box::new(Wav(Cursor::new(wav(hertz))))))
    }
}

/// The album of all its songs.
fn tones() -> Album {
    let (title, artist) = ("Test tones", "Motif test tones");
    Album {
        id: "tones".into(),
        title: title.into(),
        artist: artist.into(),
        tracks: [220, 440, 880]
            .into_iter()
            .map(|hertz| Track {
                id: hertz.to_string(),
                title: format!("Tone {hertz} Hz"),
                artist: artist.into(),
                album: Some(title.into()),
                duration_ms: Some(u64::from(SECONDS) * 1000),
                art: None,
            })
            .collect(),
        ..Default::default()
    }
}

pub(crate) fn wav(hertz: f32) -> Vec<u8> {
    let samples = RATE * SECONDS;
    let mut out = Vec::with_capacity(44 + 2 * samples as usize);
    for part in [
        &b"RIFF"[..],
        &(36 + 2 * samples).to_le_bytes(),
        b"WAVEfmt ",
        &16u32.to_le_bytes(),
        &1u16.to_le_bytes(), // PCM
        &1u16.to_le_bytes(), // mono
        &RATE.to_le_bytes(),
        &(2 * RATE).to_le_bytes(),
        &2u16.to_le_bytes(),
        &16u16.to_le_bytes(),
        b"data",
        &(2 * samples).to_le_bytes(),
    ] {
        out.extend_from_slice(part);
    }
    for n in 0..samples {
        let at = n as f32 / RATE as f32;
        let sample = (at * hertz * std::f32::consts::TAU).sin() * 0.25 * f32::from(i16::MAX);
        out.extend_from_slice(&(sample as i16).to_le_bytes());
    }
    out
}

struct Wav(Cursor<Vec<u8>>);

impl Read for Wav {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Seek for Wav {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.0.seek(to)
    }
}

impl ByteSource for Wav {
    fn byte_len(&self) -> u64 {
        self.0.get_ref().len() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_songs_are_found_by_every_word() {
        let tone = Tone::new("t", false);
        let found = |q| tone.search(q, None).unwrap();
        let songs = |q| {
            found(q)
                .iter()
                .filter(|i| matches!(i, Item::Track(_)))
                .count()
        };
        assert_eq!(songs("tone"), 3);
        let Item::Track(only) = &found("TONE 440")[0] else {
            panic!("songs");
        };
        assert!(tone.open(&only.id, None).is_ok(), "and play");
        assert!(found("tone 441").is_empty());
    }

    #[test]
    fn its_album_holds_every_song() {
        let tone = Tone::new("t", false);
        let found = tone.search("test tones", None).unwrap();
        let Some(Item::Album(album)) = found.last() else {
            panic!("an album");
        };
        assert_eq!(tone.album(&album.id, None).unwrap().tracks.len(), 3);
        assert!(tone.album("other", None).is_err());
    }
}
