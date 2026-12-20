//! Keeps media servers' songs in the library (#381): every server's list at
//! start and every hour, a server's as soon as it is added, and none once
//! it is removed or media servers are turned off.

use std::time::Duration;

use library::Library;
use tokio::time::Instant;

/// How often every server's list is fetched again.
const EVERY: Duration = Duration::from_secs(60 * 60);

pub(crate) async fn run(sources: sources::Sources, library: Library) {
    let mut state = sources.subscribe();
    let (mut held, mut due) = (Vec::new(), Instant::now());
    loop {
        let ids = sources.server_ids();
        let all = Instant::now() >= due;
        if all {
            due = Instant::now() + EVERY;
        }
        let fetch: Vec<String> = (ids.iter())
            .filter(|id| all || !held.contains(*id))
            .cloned()
            .collect();
        // Removed servers are no longer held; fetched ones are once stored.
        held.retain(|id| ids.contains(id));
        let (sources, library) = (sources.clone(), library.clone());
        let refreshed = tokio::task::spawn_blocking(move || {
            let mut stored = Vec::new();
            if let Err(err) = library.keep_servers(&ids) {
                tracing::warn!(%err, "can't drop removed media servers' songs");
            }
            for id in fetch {
                // A server that can't be reached keeps the songs it had, and is asked again next time.
                let kept = (sources.server_songs(&id)).and_then(|songs| {
                    library
                        .set_server_songs(&id, &songs)
                        .map_err(|e| e.to_string())
                });
                match kept {
                    Ok(()) => stored.push(id),
                    Err(err) => {
                        tracing::info!(server = id, %err, "can't refresh a media server's songs")
                    }
                }
            }
            stored
        });
        held.extend(refreshed.await.unwrap_or_default());
        held.sort();
        held.dedup();
        tokio::select! {
            changed = state.changed() => if changed.is_err() { return },
            () = tokio::time::sleep_until(due) => {}
        }
    }
}
