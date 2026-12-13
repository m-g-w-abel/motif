use std::io::{self, Cursor, Read, Seek, SeekFrom};

use engine::{ByteSource, Opened};
use protocol::SourceKind;

use crate::{SignedIn, Source};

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
}

impl Tone {
    pub fn new(id: &'static str, signs_in: bool) -> Self {
        Self {
            id,
            signs_in,
            kind: SourceKind::OtherWeb,
            fails: false,
        }
    }

    /// The same, but every song fails to open, as a site refusing it would.
    pub fn failing(self) -> Self {
        Self {
            fails: true,
            ..self
        }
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

    fn sign_in(&self, credential: &str) -> Result<SignedIn, String> {
        match credential {
            "wrong" => Err("wrong password".into()),
            _ => Ok(SignedIn {
                user: "tester".into(),
                secret: credential.into(),
            }),
        }
    }

    fn open(&self, id: &str, secret: Option<&str>) -> io::Result<Opened> {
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

fn wav(hertz: f32) -> Vec<u8> {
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
