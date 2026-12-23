//! A catalog exchange with a linked engine ([`net::Alpn::Catalog`], #241):
//! both ends say what they hold of the other's catalog ([`Seen`]), then send
//! the changes to their own after that a page at a time, and apply what
//! they hear (`library/src/catalog.rs`). Frames and the ending are sync's.

use library::{
    Library,
    catalog::{Page, Seen},
};
use net::Connection;

use crate::{
    Pairing,
    sync::{blocking, done, read, write},
};

/// Changes per page: a few hundred KB of JSON.
const PAGE: u32 = 1000;

/// Runs an exchange on `conn`, which this end dialled or accepted.
pub(crate) async fn session(
    pairing: &Pairing,
    library: &Library,
    conn: &Connection,
    dialled: bool,
) -> Result<(), String> {
    let peer = net::key(conn);
    let (mut send, mut recv) = if dialled {
        conn.open_bi().await
    } else {
        conn.accept_bi().await
    }
    .map_err(|e| e.to_string())?;
    let of = peer.clone();
    let mine = blocking(library, move |l| l.catalog_seen(&of)).await?;
    write(&mut send, &mine).await?;
    let mut theirs: Seen = read(&mut recv).await?;
    let give = async {
        loop {
            let seen = theirs.clone();
            let page = blocking(library, move |l| l.catalog_page(&seen, PAGE)).await?;
            write(&mut send, &page).await?;
            let Some(last) = page.changes.last() else {
                return Ok::<_, String>(());
            };
            theirs = Seen {
                epoch: Some(page.epoch.clone()),
                version: last.version,
            };
        }
    };
    let take = async {
        loop {
            let page: Page = read(&mut recv).await?;
            let end = page.changes.is_empty();
            // The last, empty page too: from a new library, it clears the old.
            let (pairing, of) = (pairing.clone(), peer.clone());
            blocking(library, move |l| merge(&pairing, l, &of, page)).await?;
            if end {
                return Ok(());
            }
        }
    };
    tokio::try_join!(give, take)?;
    done(conn, send, recv, dialled).await
}

/// Applies `page` of the catalog of the engine with key `of`. Syncing with it
/// may have stopped, and its catalog been dropped, while the page was on its
/// way: then it goes again.
fn merge(pairing: &Pairing, library: &Library, of: &str, page: Page) -> library::Result<()> {
    library.merge_catalog(of, page)?;
    if !pairing.syncs_with(of) {
        let syncing: Vec<String> = pairing.syncing().into_iter().map(|(key, _)| key).collect();
        library.keep_catalogs(&syncing)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_still_arriving_when_syncing_stops_leaves_nothing() {
        let dir = std::env::temp_dir().join(format!("motif-late-page-{}", std::process::id()));
        let library = Library::open(&dir).unwrap();
        let (pairing, other) = (Pairing::in_memory(), Pairing::in_memory());
        let key = other.engine_key();
        pairing.link("A", key, &[]).unwrap();
        let page = || Page {
            epoch: "e".into(),
            from: 0,
            changes: vec![],
        };
        let held = || library.catalog_seen(key).unwrap().epoch;
        merge(&pairing, &library, key, page()).unwrap();
        assert_eq!(held().as_deref(), Some("e"));
        // Told to stop, and dropped, while the next page was on its way.
        pairing.set_sync_there(key, false);
        library.keep_catalogs(&[]).unwrap();
        merge(&pairing, &library, key, page()).unwrap();
        assert_eq!(held(), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
