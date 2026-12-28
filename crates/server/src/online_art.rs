//! Pictures search online showed, fetched once however many ask, and kept
//! like a linked engine's covers so the art route sizes and serves them. The
//! Cover Art Archive takes 2 to 8 seconds for one, so a request for one
//! mostly doesn't wait for it: a browser has about six connections to an
//! engine, and six slow covers held up the library's own (11 s measured).

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use library::Library;
use sources::NoPicture;
use tokio::sync::{Semaphore, watch};

/// Pictures fetched at once: what a browser asking for them itself would.
const FETCHES: usize = 6;
/// Requests that wait for their picture; the others are told to come back.
const WAITING: usize = 2;

/// What became of a picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Got {
    /// The library has it now.
    Stored,
    /// There is none.
    Missing,
    /// Not here yet, or not to be had just now: ask again.
    Later,
}

pub(crate) struct OnlineArt {
    /// The pictures being fetched, by key, and what became of each.
    fetching: Mutex<HashMap<String, watch::Receiver<Option<Got>>>>,
    fetches: Semaphore,
    waiting: Semaphore,
}

impl OnlineArt {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            fetching: Mutex::default(),
            fetches: Semaphore::new(FETCHES),
            waiting: Semaphore::new(WAITING),
        })
    }

    /// Starts `fetch` (which blocks) for picture `key`, unless one is under way.
    pub(crate) fn start(
        self: &Arc<Self>,
        key: &str,
        fetch: impl FnOnce() -> Got + Send + 'static,
    ) -> watch::Receiver<Option<Got>> {
        let mut fetching = self.fetching.lock().unwrap();
        if let Some(under_way) = fetching.get(key) {
            return under_way.clone();
        }
        let (done, got) = watch::channel(None);
        fetching.insert(key.to_owned(), got.clone());
        let (this, key) = (self.clone(), key.to_owned());
        tokio::spawn(async move {
            let turn = this.fetches.acquire().await;
            let got = tokio::task::spawn_blocking(fetch).await;
            drop(turn);
            this.fetching.lock().unwrap().remove(&key);
            done.send_replace(Some(got.unwrap_or(Got::Later)));
        });
        got
    }

    /// As [`OnlineArt::start`], waiting for the picture if few others do.
    pub(crate) async fn get(
        self: &Arc<Self>,
        key: &str,
        fetch: impl FnOnce() -> Got + Send + 'static,
    ) -> Got {
        let mut got = self.start(key, fetch);
        let Ok(_waits) = self.waiting.try_acquire() else {
            return Got::Later;
        };
        let got = got.wait_for(Option::is_some).await;
        got.ok().and_then(|got| *got).unwrap_or(Got::Later)
    }
}

/// Fetches picture `key` into `library`, unless a request just before did.
/// Blocks on the network.
pub(crate) fn fetch(sources: &sources::Sources, library: &Library, key: &str) -> Got {
    if library.art(key, None).is_ok() {
        return Got::Stored;
    }
    let why = match sources.fetch_picture(key) {
        None | Some(Err(NoPicture::Missing)) => return Got::Missing,
        Some(Err(NoPicture::Failed(why))) => why,
        Some(Ok(bytes)) => match library.save_remote_art(key, &bytes) {
            Ok(()) => return Got::Stored,
            Err(err) => err.to_string(),
        },
    };
    tracing::debug!(why, "can't fetch a picture found online");
    Got::Later
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        time::Duration,
    };

    use super::*;

    /// A fetch that ends as told through the sender, and how many began.
    fn held(begun: &Arc<AtomicUsize>) -> (mpsc::Sender<Got>, impl FnOnce() -> Got + use<>) {
        let (end, ends) = mpsc::channel();
        let begun = begun.clone();
        let fetch = move || {
            begun.fetch_add(1, Ordering::SeqCst);
            ends.recv().unwrap()
        };
        (end, fetch)
    }

    #[tokio::test]
    async fn two_requests_for_a_picture_make_one_download() {
        let art = OnlineArt::new();
        let begun = Arc::new(AtomicUsize::new(0));
        let (end, first) = held(&begun);
        let (_unused, second) = held(&begun);
        let both = async { tokio::join!(art.get("a", first), art.get("a", second)) };
        let ending = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            end.send(Got::Stored).unwrap();
        };
        let (got, ()) = tokio::join!(both, ending);
        assert_eq!(got, (Got::Stored, Got::Stored));
        assert_eq!(begun.load(Ordering::SeqCst), 1);
        // Done with: asked for again (it failed, say), it is fetched again.
        assert_eq!(art.get("a", || Got::Missing).await, Got::Missing);
    }

    #[tokio::test]
    async fn a_slow_service_keeps_few_requests_waiting_and_fetches_the_rest_meanwhile() {
        let art = OnlineArt::new();
        let begun = Arc::new(AtomicUsize::new(0));
        let mut ends = Vec::new();
        let mut waits = Vec::new();
        for at in 0..FETCHES + 2 {
            let (end, fetch) = held(&begun);
            ends.push(end);
            let art = art.clone();
            waits.push(tokio::spawn(async move {
                art.get(&at.to_string(), fetch).await
            }));
        }
        // Those past the first two are answered though nothing has come.
        for wait in waits.drain(WAITING..) {
            let got = tokio::time::timeout(Duration::from_secs(5), wait).await;
            assert_eq!(got.unwrap().unwrap(), Got::Later);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(begun.load(Ordering::SeqCst), FETCHES);
        for end in ends {
            end.send(Got::Stored).unwrap();
        }
        for wait in waits {
            assert_eq!(wait.await.unwrap(), Got::Stored);
        }
    }
}
