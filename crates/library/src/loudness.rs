//! ReplayGain for files without gain tags (#84): EBU R128 integrated
//! loudness and sample peak, measured in the background when a track starts
//! playing (never as a library scan; it plays at the untagged level until
//! then, #224) and cached by audio hash. Album gain is made from its
//! tracks' measurements once all of them are known.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, MutexGuard, PoisonError, atomic::Ordering},
    time::{Duration, Instant},
};

use ebur128::{EbuR128, Mode};
use engine::audio::decoder;
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Shared, hash};

/// ReplayGain 2.0's reference loudness, in LUFS.
pub const REFERENCE: f64 = -18.0;

/// Integrated loudness in LUFS (`None` if silent) and sample peak of the
/// file at `path`.
pub fn measure(path: &Path) -> Result<(Option<f64>, f64), String> {
    let mut meter: Option<EbuR128> = None;
    hash::decode(path, |samples, rate, channels| {
        if meter.is_none() {
            meter = EbuR128::new(channels as u32, rate, Mode::I | Mode::SAMPLE_PEAK).ok();
        }
        if let Some(meter) = &mut meter {
            let _ = meter.add_frames_f32(samples);
        }
    })?;
    let meter = meter.ok_or("no audio")?;
    let lufs = meter.loudness_global().map_err(|e| e.to_string())?;
    let peak = (0..meter.channels())
        .filter_map(|c| meter.sample_peak(c).ok())
        .fold(0.0, f64::max);
    Ok((lufs.is_finite().then_some(lufs), peak))
}

/// Measures `paths` that need it in the background: new requests go first,
/// in their order, ahead of earlier ones still waiting.
pub(crate) fn request(shared: &Arc<Shared>, mut paths: Vec<PathBuf>) {
    {
        let unmeasurable = shared.unmeasurable.lock().unwrap();
        paths.retain(|p| !unmeasurable.contains(p));
    }
    if paths.is_empty() {
        return;
    }
    let mut queue = shared.measuring.lock().unwrap();
    let (waiting, running) = &mut *queue;
    waiting.retain(|p| !paths.contains(p));
    for path in paths.into_iter().rev() {
        waiting.push_front(path);
    }
    if !*running {
        *running = true;
        let shared = shared.clone();
        std::thread::Builder::new()
            .name("loudness".into())
            .spawn(move || work(&shared))
            .ok();
    }
}

/// Measures queued files one at a time, then stops.
fn work(shared: &Arc<Shared>) {
    loop {
        let next = {
            let mut queue = shared.measuring.lock().unwrap();
            let next = queue.0.pop_front();
            queue.1 = next.is_some();
            next
        };
        let Some(path) = next else { return };
        measure_one(shared, &path);
    }
}

/// Measures and caches the library file at `path` unless it has gain tags,
/// can't be decoded or is already measured.
fn measure_one(shared: &Shared, path: &Path) {
    let run = || -> rusqlite::Result<()> {
        // A connection of its own: the scanner may hold the write lock for seconds.
        let conn = Connection::open(&shared.db_path)?;
        conn.busy_timeout(Duration::from_secs(30))?;
        let Some(text) = path.to_str() else {
            return Ok(());
        };
        let row: Option<(Option<f64>, Option<String>)> = conn
            .query_row(
                "SELECT rg_track_gain, audio_hash FROM tracks WHERE path = ?1",
                [text],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((None, known)) = row else {
            return Ok(());
        };
        if known.as_deref() == Some("") {
            return Ok(());
        }
        let hash = known.clone().or_else(|| hash::flac_hash(path));
        if let Some(hash) = &hash
            && conn
                .query_row("SELECT 1 FROM loudness WHERE hash = ?1", [hash], |_| Ok(()))
                .optional()?
                .is_some()
        {
            return Ok(());
        }
        let measured = {
            let _one = one_at_a_time(shared);
            measure(path)
        };
        let (lufs, peak) = match measured {
            Ok(measured) => measured,
            Err(err) => {
                tracing::debug!(%err, ?path, "can't measure loudness");
                // shortcut: remembered until restart, so a file fixed meanwhile is measured after one.
                shared.unmeasurable.lock().unwrap().insert(path.to_owned());
                return Ok(());
            }
        };
        // Not hashed yet: hash it now (the scanner will find the same hash).
        let Ok(hash) = hash.map_or_else(|| hash::audio_hash(path), Ok) else {
            return Ok(());
        };
        conn.execute(
            "INSERT OR REPLACE INTO loudness (hash, lufs, peak) VALUES (?1, ?2, ?3)",
            params![hash, lufs, peak],
        )?;
        if known.is_none() {
            // The scanner would hash it later; the measurement is found by hash now.
            conn.execute(
                "UPDATE tracks SET audio_hash = ?1 WHERE path = ?2 AND audio_hash IS NULL",
                params![hash, text],
            )?;
        }
        // Linked engines get it with the catalog.
        shared.update(|s| s.loudness += 1);
        shared.measured.store(true, Ordering::Relaxed);
        Ok(())
    };
    if let Err(err) = run() {
        tracing::warn!(%err, "can't cache loudness");
    }
}

/// Measures what plays of a streamed song (#372): each decode from its
/// start is metered on a thread of its own, and kept as `key` in `loudness`
/// only if it ran to the end (the engine says when it was skipped, stopped
/// or seeked). Nothing more once one is kept, or while the song is measured
/// from its fetched file ([`measure_fetched`]).
pub(crate) fn observer(shared: &Arc<Shared>, key: &str) -> engine::Observer {
    let (shared, key) = (shared.clone(), key.to_owned());
    Arc::new(move || {
        if shared.streams.lock().unwrap().contains(&key) {
            return None;
        }
        let (send, blocks) = std::sync::mpsc::channel();
        let (shared, key) = (shared.clone(), key.clone());
        std::thread::Builder::new()
            .name("loudness".into())
            .spawn(move || {
                meter(&shared, &key, blocks);
            })
            .ok()?;
        // On the decode thread: a copy into an unbounded channel, never a wait.
        Some(Box::new(move |seen: engine::Observed| {
            let block = match seen {
                engine::Observed::Samples {
                    rate,
                    channels,
                    samples,
                } => Block::Samples(rate, channels, samples.to_vec()),
                engine::Observed::End { whole } => Block::End(whole),
            };
            let _ = send.send(block);
        }) as engine::Watch)
    })
}

enum Block {
    Samples(u32, usize, Vec<f32>),
    End(bool),
}

/// Measures a streamed song from its fetched file, on a thread that waits
/// for the fetch (`fetched`) and then its turn. If that gives nothing, the
/// song is left to its [`observer`] the next time it is opened.
pub(crate) fn measure_fetched(
    shared: &Arc<Shared>,
    key: &str,
    fetched: impl FnOnce() -> Option<engine::Opener> + Send + 'static,
) {
    if !shared.streams.lock().unwrap().insert(key.to_owned()) {
        return;
    }
    let (thread_shared, thread_key) = (shared.clone(), key.to_owned());
    let started = std::thread::Builder::new()
        .name("loudness".into())
        .spawn(move || {
            let (shared, key) = (thread_shared, thread_key);
            let kept = fetched().is_some_and(|open| {
                let _one = one_at_a_time(&shared);
                let started = Instant::now();
                let kept = decoded(open).is_some_and(|blocks| meter(&shared, &key, blocks));
                tracing::debug!(key, kept, took = ?started.elapsed(), "measured a fetched song");
                kept
            });
            if !kept {
                shared.streams.lock().unwrap().remove(&key);
            }
        });
    if started.is_err() {
        shared.streams.lock().unwrap().remove(key);
    }
}

fn one_at_a_time(shared: &Shared) -> MutexGuard<'_, ()> {
    // It guards nothing a panicking decoder could leave broken.
    (shared.decoding.lock()).unwrap_or_else(PoisonError::into_inner)
}

/// What the engine would play of the stream `open` opens.
fn decoded(open: engine::Opener) -> Option<impl Iterator<Item = Block>> {
    let source = engine::Source::Stream {
        name: "fetched".into(),
        open,
        streamed: tokio::sync::watch::channel(None).1,
        observe: None,
    };
    let mut decoder = decoder::open(&source, &decoder::all()).ok()?;
    let mut end = None;
    Some(std::iter::from_fn(move || {
        if let Some(whole) = end {
            return Some(Block::End(whole));
        }
        let mut samples = Vec::new();
        end = match decoder.decode(&mut samples) {
            Ok(true) => None,
            Ok(false) => Some(true),
            Err(_) => Some(false),
        };
        let (rate, channels) = (decoder.sample_rate(), decoder.channels());
        Some(Block::Samples(rate, channels, samples))
    }))
}

/// Meters `blocks` of one decode; keeps the result if it ends whole, and
/// says whether it did.
fn meter(shared: &Shared, key: &str, blocks: impl IntoIterator<Item = Block>) -> bool {
    let mut meter: Option<(EbuR128, u32, usize)> = None;
    for block in blocks {
        match block {
            Block::Samples(rate, channels, samples) => {
                let meter = match &mut meter {
                    Some(meter) => meter,
                    None => {
                        match EbuR128::new(channels as u32, rate, Mode::I | Mode::SAMPLE_PEAK) {
                            Ok(new) => meter.insert((new, rate, channels)),
                            Err(_) => return false,
                        }
                    }
                };
                if (meter.1, meter.2) != (rate, channels) {
                    return false;
                }
                let _ = meter.0.add_frames_f32(&samples);
            }
            Block::End(false) => return false,
            Block::End(true) => break,
        }
    }
    let Some((meter, ..)) = meter else {
        return false;
    };
    let Ok(lufs) = meter.loudness_global() else {
        return false;
    };
    let peak = (0..meter.channels())
        .filter_map(|c| meter.sample_peak(c).ok())
        .fold(0.0, f64::max);
    let kept = Connection::open(&shared.db_path).and_then(|conn| {
        conn.busy_timeout(Duration::from_secs(30))?;
        conn.execute(
            "INSERT OR REPLACE INTO loudness (hash, lufs, peak) VALUES (?1, ?2, ?3)",
            params![key, lufs.is_finite().then_some(lufs), peak],
        )
    });
    match kept {
        Ok(_) => {
            shared.streams.lock().unwrap().insert(key.to_owned());
            shared.measured.store(true, Ordering::Relaxed);
            true
        }
        Err(err) => {
            tracing::warn!(%err, "can't cache loudness");
            false
        }
    }
}

/// Album gain and peak from its tracks' (loudness in LUFS, `None` if
/// silent; peak; duration in ms). The album's loudness is the
/// duration-weighted energy mean of its tracks'.
// shortcut: RG 2.0 gates the album's blocks together; this mean of track loudness can differ by a fraction of a dB on albums with quiet tracks. Upgrade by caching each track's gating histogram if that matters.
pub fn album(tracks: &[(Option<f64>, f64, f64)]) -> Option<(f64, f64)> {
    let (mut energy, mut length, mut peak) = (0.0, 0.0, 0f64);
    for &(lufs, track_peak, ms) in tracks {
        energy += ms * lufs.map_or(0.0, |l| 10f64.powf(l / 10.0));
        length += ms;
        peak = peak.max(track_peak);
    }
    (energy > 0.0).then(|| (REFERENCE - 10.0 * (energy / length).log10(), peak))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn album_loudness_is_the_energy_mean_of_its_tracks() {
        // Two equal-length tracks at -18 and -28 LUFS.
        let (gain, peak) =
            album(&[(Some(-18.0), 0.9, 1000.0), (Some(-28.0), 0.5, 1000.0)]).unwrap();
        // 10·log10((1 + 0.1) / 2) = -2.6 dB below the reference.
        assert!((gain - 2.596).abs() < 0.001, "{gain}");
        assert_eq!(peak, 0.9);
        assert_eq!(album(&[(None, 0.0, 1000.0)]), None, "silence has no gain");
    }

    #[test]
    fn measures_loudness() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/Artist B/Second Album/02 Ending.ogg");
        let (lufs, peak) = measure(&path).unwrap();
        assert!(peak > 0.0 && peak <= 1.0, "{peak}");
        assert!(lufs.is_none_or(|l| l < 0.0), "{lufs:?}");
    }
}
