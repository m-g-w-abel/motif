//! The iroh endpoint ([`net`]) while this engine has linked engines: it keeps
//! a [`net::Alpn::Link`] connection to each one it can reach, where they swap
//! addresses for each other's address book and their names
//! ([`Pairing::met`]), and shows how
//! each is reached ([`Pairing::set_reach`]). While the LAN switch is on it
//! also browses `_motif._tcp` over mDNS, whose adverts carry the iroh port,
//! so engines whose addresses changed find each other again without relays.
//! It binds again when the relay settings change. Over each link's life it
//! syncs playlists, plays and marks ([`net::Alpn::Sync`], sync.rs) and
//! swaps catalogs ([`net::Alpn::Catalog`], catalog.rs) when they meet and
//! after each change here; unlinking drops that engine's catalog. It serves
//! this engine's tracks to them ([`net::Alpn::Files`], files.rs), and their
//! apps, and paired browsers, control it from away ([`net::Alpn::Remote`],
//! tunnel.rs). It also
//! runs while a jam session is open, for guests ([`net::Alpn::Jam`], jam.rs).
//! Connections for other purposes are refused until the features that use
//! them exist.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use library::Library;
use mdns_sd::{ResolvedService, ServiceDaemon, ServiceEvent};
use net::{Alpn, Connection, Net};
use protocol::{LibraryStatus, Reach};
use tokio::{sync::mpsc, task::JoinSet};

use crate::{Pairing, art, catalog, files, jam, sync, tunnel};

// shortcut: a fixed retry; back off if unreachable engines cost battery.
const RETRY: Duration = Duration::from_secs(60);
/// How long changes may gather before they are synced: a burst of edits
/// (a playlist being reordered) goes in one session.
const SETTLE: Duration = Duration::from_secs(1);
/// How long the endpoint stays up for an engine whose link was closed as
/// forgotten: one that missed the close notices within a keep-alive
/// timeout and calls again before this ends ([`RETRY`]).
const TOLD_GRACE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 150 });
/// How soon a failed sync or catalog session is tried again.
const AGAIN: Duration = Duration::from_secs(5);

/// Runs the endpoint on UDP `port` (another if taken), which LAN addresses
/// of this engine share with its HTTP server ([`Pairing::link`]), syncing
/// `library` if there is one. Never ends.
pub(crate) async fn run(
    pairing: Pairing,
    port: u16,
    library: Option<Library>,
    tunnels: Option<mpsc::Sender<(tunnel::Stream, String)>>,
) {
    if let Some(library) = &library {
        tokio::spawn(drop_unlinked_catalogs(pairing.clone(), library.clone()));
        tokio::spawn(publish_rates(pairing.store().transfers(), library.clone()));
    }
    let mut states = pairing.subscribe();
    loop {
        states.borrow_and_update();
        let Some(wanted) = pairing.wanted_relays() else {
            if states.changed().await.is_err() {
                return;
            }
            continue;
        };
        let gate = pairing.clone();
        let linked: net::Admit = Arc::new(move |key, alpn| {
            // The host this engine plays along with, dialled (listen.rs).
            if matches!(alpn, Alpn::Jam | Alpn::Files | Alpn::Art) && gate.along_with(key) {
                return true;
            }
            if alpn == Alpn::Jam {
                return gate.jam_admits(key);
            }
            // Jam guests playing along fetch the songs and covers (listen.rs).
            if matches!(alpn, Alpn::Files | Alpn::Art) && gate.jam_listening(key) {
                return true;
            }
            // A paired browser controlling this engine from away (#337).
            if alpn == Alpn::Remote && gate.away_admits(key) {
                return true;
            }
            let linked = gate.is_linked(key);
            if !linked {
                // Refused: an engine forgotten here learns it now.
                gate.told(key);
            }
            linked
        });
        let net = match Net::bind(pairing.secret(), port, &wanted, linked).await {
            Ok(net) => net,
            Err(err) => {
                tracing::warn!(%err, "iroh: can't start");
                tokio::time::sleep(RETRY).await;
                continue;
            }
        };
        tracing::info!(relays = ?wanted, "iroh: started");
        pairing.set_net(Some(&net));
        let changed = async {
            while states.changed().await.is_ok() {
                if pairing.wanted_relays().as_ref() != Some(&wanted) {
                    break;
                }
            }
        };
        tokio::select! {
            // The endpoint closed under us: start again.
            () = keep_links(&net, &pairing, library.as_ref(), tunnels.as_ref()) => {}
            () = changed => {}
            () = net.follow_addr(|| pairing.addr_changed()) => {}
        }
        if pairing.wanted_relays().is_none() {
            // A jam just ended: its guests hear so before the endpoint goes (`jam::LINGER`).
            tokio::time::sleep(crate::jam::LINGER).await;
        }
        net.close().await;
        pairing.set_net(None);
        for (key, _) in pairing.linked() {
            pairing.set_reach(&key, Reach::Unreachable);
        }
    }
}

/// Shows how fast songs move to and from linked engines, once a second
/// (#310): an atomic swap while idle, and no change sent.
async fn publish_rates(transfers: Arc<library::downloads::Transfers>, library: Library) {
    let mut ticks = tokio::time::interval(Duration::from_secs(1));
    let mut last = tokio::time::Instant::now();
    loop {
        let now = ticks.tick().await;
        library.publish_rates(&transfers, now - last);
        last = now;
    }
}

/// Drops the catalogs of engines no longer linked or synced with, whenever
/// that changes (and at start, for ones unlinked while it was off).
async fn drop_unlinked_catalogs(pairing: Pairing, library: Library) {
    let mut states = pairing.subscribe();
    let mut kept = None;
    loop {
        let mut linked: Vec<String> = pairing.syncing().into_iter().map(|(key, _)| key).collect();
        linked.sort();
        if kept.as_ref() != Some(&linked) {
            let (library, keep) = (library.clone(), linked.clone());
            match tokio::task::spawn_blocking(move || library.keep_catalogs(&keep)).await {
                Ok(Ok(())) => kept = Some(linked),
                Ok(Err(err)) => tracing::warn!(%err, "can't drop unlinked catalogs"),
                Err(err) => tracing::warn!(%err, "can't drop unlinked catalogs"),
            }
        }
        if states.changed().await.is_err() {
            return;
        }
    }
}

/// A live link and which end dialled it.
struct Live {
    conn: Connection,
    dialler: String,
    /// Whether this engine said on it that it syncs ([`Pairing::syncs_here`]).
    announced: bool,
}

#[derive(Default)]
struct Links {
    live: HashMap<String, Live>,
    dialling: HashSet<String>,
    /// Sync, catalog, file and remote connections other engines opened, to
    /// close when one is forgotten (or, but remote, no longer synced with).
    accepted: Vec<(Alpn, Connection)>,
}

async fn keep_links(
    net: &Net,
    pairing: &Pairing,
    library: Option<&Library>,
    tunnels: Option<&mpsc::Sender<(tunnel::Stream, String)>>,
) {
    let links = Arc::new(Mutex::new(Links::default()));
    // Dropped with this future, which ends every connection's task.
    let mut tasks = JoinSet::new();
    let mut states = pairing.subscribe();
    let mut retry = tokio::time::interval(RETRY);
    let browse = browse_lan(pairing.clone(), net.key());
    tokio::pin!(browse);
    loop {
        tokio::select! {
            accepted = net.accept() => {
                let Some((alpn, conn)) = accepted else { return };
                let serves = matches!(alpn, Alpn::Sync | Alpn::Catalog | Alpn::Files | Alpn::Art);
                let key = net::key(&conn);
                let listens =
                    matches!(alpn, Alpn::Files | Alpn::Art) && pairing.jam_listening(&key);
                if serves && !listens && !pairing.syncs_here(&key) {
                    net::sync_off(&conn);
                    continue;
                }
                // Jam guests aren't linked: the session closes theirs.
                if !matches!(alpn, Alpn::Link | Alpn::Jam) {
                    let mut shared = lock(&links);
                    shared.accepted.retain(|(_, c)| c.close_reason().is_none());
                    shared.accepted.push((alpn, conn.clone()));
                }
                match (alpn, library) {
                    (Alpn::Link, _) => {
                        let dialler = net::key(&conn);
                        let library = library.cloned();
                        tasks.spawn(keep(net.clone(), pairing.clone(), links.clone(), library, conn, dialler));
                    }
                    (Alpn::Sync | Alpn::Catalog, Some(library)) => {
                        let (pairing, library) = (pairing.clone(), library.clone());
                        tasks.spawn(async move {
                            let done = match alpn {
                                Alpn::Catalog => catalog::session(&pairing, &library, &conn, false).await,
                                _ => sync::session(&library, &conn, false).await,
                            };
                            if let Err(err) = done {
                                tracing::debug!(key = %net::key(&conn), %err, ?alpn, "can't keep in step");
                            }
                        });
                    }
                    (Alpn::Files, Some(library)) => {
                        let gate = pairing.clone();
                        let may: files::May =
                            Arc::new(move |key, id| {
                                gate.syncs_here(key)
                                    || id.is_some_and(|id| gate.jam_may_fetch(key, id))
                            });
                        let store = pairing.store();
                        tasks.spawn(files::serve(library.clone(), conn, may, None, store));
                    }
                    (Alpn::Jam, _) => match tunnels {
                        Some(tunnels) => {
                            pairing.jam_dialled(&conn);
                            tasks.spawn(jam::accept(pairing.clone(), conn, tunnels.clone()));
                        }
                        None => conn.close(2u32.into(), b"not yet"),
                    },
                    (Alpn::Remote, _) => match tunnels {
                        Some(tunnels) => {
                            tasks.spawn(tunnel::accept(conn, tunnels.clone()));
                        }
                        None => conn.close(2u32.into(), b"not yet"),
                    },
                    (Alpn::Art, Some(library)) => {
                        let gate = pairing.clone();
                        let linked: net::Linked = Arc::new(move |key| gate.syncs_here(key));
                        let gate = pairing.clone();
                        let listens: net::Linked = Arc::new(move |key| gate.jam_listening(key));
                        tasks.spawn(art::serve(library.clone(), conn, linked, listens));
                    }
                    _ => conn.close(2u32.into(), b"not yet"),
                }
            }
            _ = retry.tick() => dial(net, pairing, library, &links, &mut tasks),
            Ok(()) = states.changed() => {
                forget_unlinked(pairing, &links, &mut tasks);
                dial(net, pairing, library, &links, &mut tasks);
            }
            Some(_) = tasks.join_next() => {}
            () = &mut browse => {}
        }
    }
}

/// Browses `_motif._tcp` while the LAN switch is on, for where linked
/// engines are ([`found_on_lan`]). Never ends.
// mDNS costs wakeups: a query now and then (backing off) and every answer
// on the LAN, but only on engines with links.
async fn browse_lan(pairing: Pairing, me: String) {
    let mut states = pairing.subscribe();
    loop {
        if states.wait_for(|s| s.lan.allowed).await.is_err() {
            return std::future::pending().await;
        }
        let browsing = ServiceDaemon::new().and_then(|d| Ok((d.browse("_motif._tcp.local.")?, d)));
        let (events, daemon) = match browsing {
            Ok(browsing) => browsing,
            Err(err) => {
                tracing::warn!(%err, "can't browse the LAN");
                tokio::time::sleep(RETRY).await;
                continue;
            }
        };
        let off = states.wait_for(|s| !s.lan.allowed);
        tokio::pin!(off);
        loop {
            tokio::select! {
                event = events.recv_async() => match event {
                    Ok(ServiceEvent::ServiceResolved(found)) => found_on_lan(&pairing, &me, &found),
                    Ok(_) => {}
                    Err(_) => break,
                },
                _ = &mut off => break,
            }
        }
        let _ = daemon.shutdown();
    }
}

/// Puts where a linked engine advertises itself on the LAN (its addresses
/// with the iroh port) first in its address book entry.
fn found_on_lan(pairing: &Pairing, me: &str, found: &ResolvedService) {
    let key = found.get_property_val_str("id");
    let port = found
        .get_property_val_str("iroh")
        .and_then(|p| p.parse().ok());
    let (Some(key), Some(port)) = (key, port) else {
        return;
    };
    if key == me {
        return;
    }
    let mut lan: Vec<std::net::SocketAddr> = found
        .get_addresses()
        .iter()
        .map(|ip| (ip.to_ip_addr(), port).into())
        .collect();
    lan.sort();
    pairing.seen_on_lan(key, lan);
}

/// Dials every linked engine without a link or a dial under way.
fn dial(
    net: &Net,
    pairing: &Pairing,
    library: Option<&Library>,
    links: &Arc<Mutex<Links>>,
    tasks: &mut JoinSet<()>,
) {
    for (key, addr) in pairing.linked() {
        let mut shared = lock(links);
        if addr == net::PeerAddr::default()
            || shared.live.contains_key(&key)
            || !shared.dialling.insert(key.clone())
        {
            continue;
        }
        drop(shared);
        let (net, pairing, links) = (net.clone(), pairing.clone(), links.clone());
        let library = library.cloned();
        tasks.spawn(async move {
            let dialled = net.connect(&key, &addr, Alpn::Link).await;
            lock(&links).dialling.remove(&key);
            match dialled {
                Ok(conn) => keep(net.clone(), pairing, links, library, conn, net.key()).await,
                Err(err) if err.refused => unlinked_by(&pairing, &key),
                Err(err) => tracing::debug!(%key, %err, "iroh: can't reach"),
            }
        });
    }
}

/// Closes links to engines no longer linked.
/// Closes every connection with engines no longer linked: their link (they
/// can tell, and forget this one too) and whatever they opened.
fn forget_unlinked(pairing: &Pairing, links: &Arc<Mutex<Links>>, tasks: &mut JoinSet<()>) {
    let mut shared = lock(links);
    shared.live.retain(|key, live| {
        let linked = pairing.is_linked(key);
        if !linked {
            net::unlinked(&live.conn);
            // Told, unless the close got lost: then it calls again within
            // the grace and is refused.
            let (pairing, key) = (pairing.clone(), key.clone());
            tasks.spawn(async move {
                tokio::time::sleep(TOLD_GRACE).await;
                pairing.told(&key);
            });
        }
        // Met again to say this engine syncs now, or no longer: the other
        // one learns it from the hello.
        let again = linked && live.announced != pairing.syncs_here(key);
        if again {
            live.conn.close(0u32.into(), b"again");
        }
        linked && !again
    });
    shared.accepted.retain(|(alpn, conn)| {
        let key = net::key(conn);
        if *alpn == Alpn::Remote && pairing.away_admits(&key) {
            // A browser from away, still paired.
        } else if matches!(alpn, Alpn::Files | Alpn::Art) && pairing.jam_listening(&key) {
            // A jam guest playing along: `files::serve` checks each song.
        } else if !pairing.is_linked(&key) {
            net::unlinked(conn);
        } else if *alpn != Alpn::Remote && !pairing.syncs_here(&key) {
            net::sync_off(conn);
        }
        conn.close_reason().is_none()
    });
}

/// Swaps addresses on a new link, then shows its reach and keeps `library`
/// in sync until it closes. Of two links between the same engines (both
/// dialled at once), both ends keep the one the smaller key dialled.
async fn keep(
    net: Net,
    pairing: Pairing,
    links: Arc<Mutex<Links>>,
    library: Option<Library>,
    conn: Connection,
    dialler: String,
) {
    let key = net::key(&conn);
    let announced = {
        let mut shared = lock(&links);
        let preferred = net.key().min(key.clone());
        if let Some(old) = shared.live.get(&key) {
            if old.dialler != dialler && dialler != preferred {
                conn.close(0u32.into(), b"duplicate");
                return;
            }
            old.conn.close(0u32.into(), b"duplicate");
        }
        let live = Live {
            conn: conn.clone(),
            dialler,
            announced: pairing.syncs_here(&key),
        };
        let sync = live.announced;
        shared.live.insert(key.clone(), live);
        sync
    };
    let mine = Hello {
        addr: net.addr(),
        name: Some(pairing.engine_name()),
        sync: announced,
    };
    match net::hello(&conn, &mine).await {
        Ok(Hello { addr, name, sync }) => {
            if let Some(_live) = live(&links, &key, &conn) {
                pairing.set_sync_there(&key, sync);
                pairing.met(&key, addr, name.as_deref());
            }
        }
        Err(err) => tracing::debug!(%key, %err, "iroh: no hello"),
    }
    // Both ways or not at all; either end saying otherwise meets again.
    let library = library.filter(|_| pairing.syncs_with(&key));
    tokio::select! {
        () = net::follow_reach(&conn, |reach| show_reach(&pairing, &links, &key, &conn, reach)) => {}
        () = keep_in_step(&net, &pairing, library.as_ref(), &key, Alpn::Sync) => {}
        () = keep_in_step(&net, &pairing, library.as_ref(), &key, Alpn::Catalog) => {}
    }
    if let Some(mut shared) = live(&links, &key, &conn) {
        shared.live.remove(&key);
        pairing.set_reach(&key, Reach::Unreachable);
    }
    if net::refused(&conn) {
        unlinked_by(&pairing, &key);
    }
}

/// The links while `conn` is still the one kept with `key`: once replaced
/// or closed, what it says of that engine is out of date.
fn live<'a>(
    links: &'a Mutex<Links>,
    key: &str,
    conn: &Connection,
) -> Option<std::sync::MutexGuard<'a, Links>> {
    let links = lock(links);
    let kept = links.live.get(key)?.conn.stable_id() == conn.stable_id();
    kept.then_some(links)
}

/// Shows how the engine with `key` is reached over `conn`, unless another
/// link took its place: a closed one reaches nobody.
fn show_reach(pairing: &Pairing, links: &Mutex<Links>, key: &str, conn: &Connection, reach: Reach) {
    let Some(_live) = live(links, key, conn) else {
        return;
    };
    pairing.set_reach(key, reach);
    // shortcut: read when the reach changes, so a direct link moving between LAN and internet is seen at its next change.
    pairing.set_on_lan(key, net::route(conn) == protocol::Route::Lan);
}

/// What linked engines tell each other on meeting.
#[derive(serde::Serialize, serde::Deserialize)]
struct Hello {
    #[serde(flatten)]
    addr: net::PeerAddr,
    /// Missing from engines before names.
    #[serde(default)]
    name: Option<String>,
    /// Whether the sender syncs with this engine ([`Pairing::syncs_here`]);
    /// engines from before always did.
    #[serde(default = "yes")]
    sync: bool,
}

fn yes() -> bool {
    true
}

/// The engine with `key` said it isn't linked with this one (it forgot this
/// one): forgets it here too, which drops its catalog and connections.
fn unlinked_by(pairing: &Pairing, key: &str) {
    tracing::info!(%key, "iroh: a linked engine forgot this one; forgetting it");
    pairing.unlinked_by(key);
}

/// Runs a [`Alpn::Sync`] or [`Alpn::Catalog`] session with the linked
/// engine `key` now and after every change here to what it carries
/// (the engine at the other end does the same). Never ends.
async fn keep_in_step(
    net: &Net,
    pairing: &Pairing,
    library: Option<&Library>,
    key: &str,
    alpn: Alpn,
) {
    let Some(library) = library else {
        return std::future::pending().await;
    };
    let synced = |s: &LibraryStatus| match alpn {
        // Hashes come after the scan that found their songs: sent once all are here.
        Alpn::Catalog => (s.revision, s.loudness, u64::from(s.hashing == 0), 0),
        _ => (s.playlists, s.plays, s.ratings, s.sources),
    };
    let mut changes = library.subscribe();
    loop {
        let before = synced(&changes.borrow_and_update());
        let addr = pairing.linked().into_iter().find(|(k, _)| k == key);
        let mut failed = false;
        if let Some((_, addr)) = addr {
            let synced = match net.connect(key, &addr, alpn).await {
                Ok(conn) => {
                    let done = match alpn {
                        Alpn::Catalog => catalog::session(pairing, library, &conn, true).await,
                        _ => sync::session(library, &conn, true).await,
                    };
                    if net::is_sync_off(&conn) {
                        // It changed its mind before the link said so.
                        pairing.set_sync_there(key, false);
                        return std::future::pending().await;
                    }
                    done
                }
                Err(err) if err.refused => {
                    unlinked_by(pairing, key);
                    return std::future::pending().await;
                }
                Err(err) => Err(err.into()),
            };
            if let Err(err) = synced {
                tracing::debug!(%key, %err, ?alpn, "can't keep in step");
                failed = true;
            }
        }
        // A failed session (a lost connection) is tried again soon.
        let retry = async {
            match failed {
                true => tokio::time::sleep(AGAIN).await,
                false => std::future::pending().await,
            }
        };
        let closed = async { changes.wait_for(|s| synced(s) != before).await.is_err() };
        tokio::select! {
            closed = closed => if closed {
                return std::future::pending().await;
            },
            () = retry => {}
        }
        tokio::time::sleep(SETTLE).await;
    }
}

fn lock(links: &Mutex<Links>) -> std::sync::MutexGuard<'_, Links> {
    links.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::PairingState;

    async fn wait_for(pairing: &Pairing, done: impl Fn(&PairingState) -> bool) {
        let mut states = pairing.subscribe();
        tokio::time::timeout(Duration::from_secs(10), states.wait_for(done))
            .await
            .expect("timed out")
            .unwrap();
    }

    /// The UDP port `pairing`'s endpoint bound, once it has. Picking a free
    /// port up front races other tests binding port 0.
    async fn bound(pairing: &Pairing) -> u16 {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(port) = pairing.iroh_port() {
                    return port;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("never bound")
    }

    fn advert(key: &str, ip: &str, iroh: Option<&str>) -> ResolvedService {
        let txt: Vec<(&str, &str)> = [("id", key)]
            .into_iter()
            .chain(iroh.map(|p| ("iroh", p)))
            .collect();
        mdns_sd::ServiceInfo::new(
            "_motif._tcp.local.",
            "Motif x",
            "x.local.",
            ip,
            7700,
            &txt[..],
        )
        .unwrap()
        .as_resolved_service()
    }

    #[test]
    fn a_linked_engine_found_on_the_lan_goes_first_in_the_address_book() {
        let (pairing, other) = (Pairing::in_memory(), Pairing::in_memory());
        let key = other.engine_key();
        pairing
            .link("Other", key, &["10.0.0.2:41000".into()])
            .unwrap();
        let me = pairing.engine_key();
        found_on_lan(&pairing, me, &advert(key, "192.168.1.7", Some("7700")));
        // Older engines don't say where iroh is; strangers aren't recorded.
        found_on_lan(&pairing, me, &advert(key, "192.168.1.8", None));
        found_on_lan(
            &pairing,
            me,
            &advert(
                Pairing::in_memory().engine_key(),
                "192.168.1.9",
                Some("7700"),
            ),
        );
        let direct: Vec<_> = ["192.168.1.7:7700", "10.0.0.2:41000"]
            .map(|a| a.parse().unwrap())
            .into();
        assert_eq!(pairing.linked()[0].1.direct, direct);
    }

    fn library(name: &str) -> (Library, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("motif-links-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (Library::open(&dir).unwrap(), dir)
    }

    /// A tenth of a second of silence, 16-bit mono at 8 kHz.
    fn wav() -> Vec<u8> {
        let data = vec![0u8; 1600];
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        for field in [
            16u32.to_le_bytes(),
            [1, 0, 1, 0],
            8000u32.to_le_bytes(),
            16000u32.to_le_bytes(),
        ] {
            wav.extend_from_slice(&field);
        }
        wav.extend_from_slice(&[2, 0, 16, 0]);
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        wav
    }

    fn playlists(library: &Library) -> Vec<String> {
        let protocol::QueryResult::Playlists { playlists } =
            library.query(protocol::LibraryQuery::Playlists).unwrap()
        else {
            panic!()
        };
        playlists.into_iter().map(|p| p.name).collect()
    }

    async fn until(what: &str, library: &Library, done: impl Fn(&Library) -> bool) {
        let mut changes = library.subscribe();
        tokio::time::timeout(Duration::from_secs(20), async {
            while !done(library) {
                changes.changed().await.unwrap();
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out: {what}"));
    }

    /// Both dialled at once and one closed as the duplicate: reaching
    /// nobody, it must not say so of the engine the other link reaches.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_replaced_link_no_longer_says_how_its_engine_is_reached() {
        let (a, b) = (Pairing::in_memory(), Pairing::in_memory());
        for p in [&a, &b] {
            p.command(protocol::PairingCommand::SetInternet { allowed: false })
                .unwrap();
        }
        a.link("B", b.engine_key(), &[]).unwrap();
        b.link("A", a.engine_key(), &[]).unwrap();
        let bind = async |p: &Pairing| {
            let relays = p.wanted_relays().unwrap();
            Net::bind(p.secret(), 0, &relays, Arc::new(|_, _| true))
                .await
                .unwrap()
        };
        let (net_a, net_b) = (bind(&a).await, bind(&b).await);
        let key = b.engine_key();
        let dial = async || {
            let at = net_b.addr();
            let dialled = net_a.connect(key, &at, Alpn::Link);
            tokio::time::timeout(Duration::from_secs(10), dialled)
                .await
                .expect("timed out")
                .unwrap()
        };
        let (old, new) = (dial().await, dial().await);
        let links = Mutex::new(Links::default());
        let kept = Live {
            conn: new.clone(),
            dialler: net_a.key(),
            announced: true,
        };
        lock(&links).live.insert(key.to_owned(), kept);
        show_reach(&a, &links, key, &new, Reach::Direct);
        old.close(0u32.into(), b"duplicate");
        show_reach(&a, &links, key, &old, Reach::Unreachable);
        assert_eq!(a.reach(key), Reach::Direct);
        show_reach(&a, &links, key, &new, Reach::Relayed);
        assert_eq!(a.reach(key), Reach::Relayed);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn linked_engines_sync_and_share_catalogs_when_they_meet_and_on_change() {
        let (a, b) = (Pairing::in_memory(), Pairing::in_memory());
        for p in [&a, &b] {
            p.command(protocol::PairingCommand::SetInternet { allowed: false })
                .unwrap();
        }
        let ((library_a, dir_a), (library_b, dir_b)) = (library("a"), library("b"));
        library_a.set_device(a.engine_key()).unwrap();
        library_b.set_device(b.engine_key()).unwrap();
        // Made before they meet.
        library_a
            .query(protocol::LibraryQuery::CreatePlaylist {
                id: "p".into(),
                name: "Before".into(),
                paths: vec![],
            })
            .unwrap();
        b.link("A", a.engine_key(), &[]).unwrap();
        tokio::spawn(run(b.clone(), 0, Some(library_b.clone()), None));
        let b_port = bound(&b).await;
        a.link("B", b.engine_key(), &[format!("127.0.0.1:{b_port}")])
            .unwrap();
        tokio::spawn(run(a.clone(), 0, Some(library_a.clone()), None));
        until("made before", &library_b, |l| playlists(l) == ["Before"]).await;
        // A change on the end that was dialled goes the other way.
        library_b
            .query(protocol::LibraryQuery::RenamePlaylist {
                id: "p".into(),
                name: "After".into(),
            })
            .unwrap();
        until("renamed", &library_a, |l| playlists(l) == ["After"]).await;
        // A's files show on B, as A's.
        let music = dir_a.join("music");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::write(music.join("tone.wav"), wav()).unwrap();
        let path = music.to_string_lossy().into_owned();
        library_a
            .query(protocol::LibraryQuery::AddRoot { path })
            .unwrap();
        let on_b = |l: &Library| {
            let protocol::QueryResult::Tracks { tracks, .. } = l
                .query(protocol::LibraryQuery::Tracks {
                    search: None,
                    sort: vec![],
                    filter: Default::default(),
                    offset: 0,
                    limit: 10,
                })
                .unwrap()
            else {
                panic!()
            };
            tracks.into_iter().map(|t| t.devices).collect::<Vec<_>>()
        };
        until("catalog", &library_b, |l| {
            on_b(l) == [vec![a.engine_key().to_string()]]
        })
        .await;
        // A forgets B: B drops A too, and A's tracks with it.
        let device = a.subscribe().borrow().devices[0].id.clone();
        a.command(protocol::PairingCommand::Revoke { device })
            .unwrap();
        wait_for(&b, |s| s.devices.is_empty()).await;
        until("catalog dropped", &library_b, |l| on_b(l).is_empty()).await;
        for dir in [dir_a, dir_b] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_linked_engines_cover_and_waveform_are_fetched_once_and_kept() {
        let (a, b) = (Pairing::in_memory(), Pairing::in_memory());
        for p in [&a, &b] {
            p.command(protocol::PairingCommand::SetInternet { allowed: false })
                .unwrap();
        }
        let ((library_a, dir_a), (library_b, dir_b)) = (library("art-a"), library("art-b"));
        library_a.set_device(a.engine_key()).unwrap();
        library_b.set_device(b.engine_key()).unwrap();
        // A folder with a non-ASCII name (#266) holding a track and its cover.
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../library/tests/fixtures/Artist B/Second Album");
        let music = dir_a.join("music/フリクリ OST 2");
        std::fs::create_dir_all(&music).unwrap();
        for file in ["01 Beginning.mp3", "cover.png"] {
            std::fs::copy(fixtures.join(file), music.join(file)).unwrap();
        }
        library_a
            .query(protocol::LibraryQuery::AddRoot {
                path: dir_a.join("music").to_string_lossy().into_owned(),
            })
            .unwrap();
        b.link("A", a.engine_key(), &[]).unwrap();
        tokio::spawn(run(b.clone(), 0, Some(library_b.clone()), None));
        let b_port = bound(&b).await;
        a.link("B", b.engine_key(), &[format!("127.0.0.1:{b_port}")])
            .unwrap();
        tokio::spawn(run(a.clone(), 0, Some(library_a.clone()), None));
        let shown = |l: &Library| {
            let protocol::QueryResult::Tracks { tracks, .. } = l
                .query(protocol::LibraryQuery::Tracks {
                    search: None,
                    sort: vec![],
                    filter: Default::default(),
                    offset: 0,
                    limit: 10,
                })
                .unwrap()
            else {
                panic!()
            };
            tracks.into_iter().next()
        };
        until("catalog", &library_b, |l| {
            shown(l).is_some_and(|t| t.art.is_some())
        })
        .await;
        let track = shown(&library_b).unwrap();
        let key = track.art.unwrap();
        assert!(library_b.art_image(&key, None).is_err(), "not fetched yet");

        let remote = art::Remote::new();
        remote.cover(&b, &library_b, &key).await.unwrap();
        assert_eq!(library_b.art_image(&key, None).unwrap().1, "image/png");
        assert!(library_b.art_image(&key, Some(32)).is_ok());
        // Kept: asked for again with the owner gone, it is not needed.
        let device = a.subscribe().borrow().devices[0].id.clone();
        a.command(protocol::PairingCommand::Revoke { device })
            .unwrap();
        wait_for(&b, |s| s.devices.is_empty()).await;
        assert!(library_b.art_image(&key, None).is_ok());
        // Not a key, nor a linked engine's: refused without asking anyone.
        assert!(remote.cover(&b, &library_b, "../x").await.is_ok());
        assert!(library_b.art_image("../x", None).is_err());
        for dir in [dir_a, dir_b] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Covers of an engine that can't be reached fail at once, without each
    /// request dialling it for [`art`]'s whole timeout (#266).
    async fn covers_of_an_unreachable_engine(name: &str, reach: Option<Reach>, within: Duration) {
        let (a, b) = (Pairing::in_memory(), Pairing::in_memory());
        b.command(protocol::PairingCommand::SetInternet { allowed: false })
            .unwrap();
        // Its own folder: the two tests using this run at once.
        let (library_b, dir_b) = library(name);
        library_b.set_device(b.engine_key()).unwrap();
        // Linked, but whatever holds its address never answers.
        let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        b.link(
            "A",
            a.engine_key(),
            &[silent.local_addr().unwrap().to_string()],
        )
        .unwrap();
        tokio::spawn(run(b.clone(), 0, Some(library_b.clone()), None));
        bound(&b).await;
        if let Some(reach) = reach {
            b.set_reach(a.engine_key(), reach);
        }
        let keys: Vec<String> = (0..20).map(|i| format!("{i:032x}")).collect();
        let changes = keys
            .iter()
            .enumerate()
            .map(|(i, key)| library::catalog::Change {
                version: i as u64 + 1,
                id: i as i64,
                track: Some(library::catalog::CatalogTrack {
                    art: Some(key.clone()),
                    ..Default::default()
                }),
            })
            .collect();
        library_b
            .merge_catalog(
                a.engine_key(),
                library::catalog::Page {
                    epoch: "e".into(),
                    from: 0,
                    changes,
                },
            )
            .unwrap();
        let remote = Arc::new(art::Remote::new());
        let asked = keys.into_iter().map(|key| {
            let (remote, b, library) = (remote.clone(), b.clone(), library_b.clone());
            tokio::spawn(async move { remote.cover(&b, &library, &key).await })
        });
        let answers = tokio::time::timeout(within, futures_util::future::join_all(asked))
            .await
            .expect("requests for an unreachable engine's covers waited on dialling it");
        assert!(answers.into_iter().all(|a| a.unwrap().is_err()));
        drop(silent);
        let _ = std::fs::remove_dir_all(dir_b);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn covers_of_an_engine_known_to_be_unreachable_are_not_dialled() {
        covers_of_an_unreachable_engine("art-off", None, Duration::from_secs(2)).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn covers_of_an_engine_that_fails_to_answer_share_one_failed_dial() {
        // Reached a moment ago, as far as anyone knows: one dial finds out.
        covers_of_an_unreachable_engine("art-silent", Some(Reach::Direct), Duration::from_secs(9))
            .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_linked_engines_waveform_comes_from_its_owner() {
        let (a, b) = (Pairing::in_memory(), Pairing::in_memory());
        for p in [&a, &b] {
            p.command(protocol::PairingCommand::SetInternet { allowed: false })
                .unwrap();
        }
        let ((library_a, dir_a), (library_b, dir_b)) = (library("wave-a"), library("wave-b"));
        library_a.set_device(a.engine_key()).unwrap();
        library_b.set_device(b.engine_key()).unwrap();
        let music = dir_a.join("music");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::write(music.join("tone.wav"), wav()).unwrap();
        library_a
            .query(protocol::LibraryQuery::AddRoot {
                path: music.to_string_lossy().into_owned(),
            })
            .unwrap();
        b.link("A", a.engine_key(), &[]).unwrap();
        tokio::spawn(run(b.clone(), 0, Some(library_b.clone()), None));
        let b_port = bound(&b).await;
        a.link("B", b.engine_key(), &[format!("127.0.0.1:{b_port}")])
            .unwrap();
        tokio::spawn(run(a.clone(), 0, Some(library_a.clone()), None));
        let first = |l: &Library| {
            let protocol::QueryResult::Tracks { tracks, .. } = l
                .query(protocol::LibraryQuery::Tracks {
                    search: None,
                    sort: vec![],
                    filter: Default::default(),
                    offset: 0,
                    limit: 10,
                })
                .unwrap()
            else {
                panic!()
            };
            tracks.into_iter().next()
        };
        until("catalog", &library_b, |l| first(l).is_some()).await;
        let path = first(&library_b).unwrap().track.id;
        let remote = art::Remote::new();
        let levels = remote
            .waveform(&b, &library_b, &path)
            .await
            .unwrap()
            .unwrap();
        assert!(!levels.is_empty());
        assert!(
            remote
                .waveform(&b, &library_b, "/local.flac")
                .await
                .is_none()
        );
        for dir in [dir_a, dir_b] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test]
    async fn linked_engines_meet_and_learn_each_others_address() {
        let (a, b) = (Pairing::in_memory(), Pairing::in_memory());
        for p in [&a, &b] {
            p.command(protocol::PairingCommand::SetInternet { allowed: false })
                .unwrap();
        }
        b.command(protocol::PairingCommand::SetName {
            name: "Desk".into(),
        })
        .unwrap();
        // A met B on the LAN; B knows nothing of A yet.
        b.link("A", a.engine_key(), &[]).unwrap();
        tokio::spawn(run(b.clone(), 0, None, None));
        let b_port = bound(&b).await;
        a.link("B", b.engine_key(), &[format!("127.0.0.1:{b_port}")])
            .unwrap();
        tokio::spawn(run(a.clone(), 0, None, None));
        let direct = |s: &PairingState| s.net.links.iter().all(|l| l.reach == Reach::Direct);
        wait_for(&a, direct).await;
        wait_for(&b, direct).await;
        let (_, told) = &b.linked()[0];
        assert!(!told.direct.is_empty(), "B learned where A is");
        // And each other's names, which they were linked under.
        wait_for(&a, |s| s.devices[0].name == "Desk").await;
        let a_name = a.engine_name();
        wait_for(&b, |s| s.devices[0].name == a_name).await;

        // Unlinking closes the link, and the other end forgets it too.
        let device = b.subscribe().borrow().devices[0].id.clone();
        b.command(protocol::PairingCommand::Revoke { device })
            .unwrap();
        wait_for(&a, |s| s.devices.is_empty() && s.net.links.is_empty()).await;
        // B stays reachable a while, for an A that missed the close.
        assert!(b.iroh_port().is_some(), "stopped before A could hear");
        until_port_gone(&b).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn forgetting_an_engine_ends_its_sessions_too() {
        let (a, b) = (Pairing::in_memory(), Pairing::in_memory());
        b.command(protocol::PairingCommand::SetInternet { allowed: false })
            .unwrap();
        let (library_b, dir_b) = library("sessions");
        b.link("A", a.engine_key(), &[]).unwrap();
        tokio::spawn(run(b.clone(), 0, Some(library_b), None));
        let b_port = bound(&b).await;
        // A's side by hand: a sync session B accepts and waits on.
        let net_a = Net::bind(a.secret(), 0, &net::Relays::Off, Arc::new(|_, _| true))
            .await
            .unwrap();
        let at_b = net::PeerAddr {
            direct: vec![([127, 0, 0, 1], b_port).into()],
            relay: None,
        };
        let conn = net_a
            .connect(b.engine_key(), &at_b, Alpn::Sync)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        b.unlink(a.engine_key());
        tokio::time::timeout(Duration::from_secs(5), conn.closed())
            .await
            .expect("the session outlived forgetting A");
        assert!(net::refused(&conn));
        let _ = std::fs::remove_dir_all(dir_b);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_guest_playing_along_keeps_its_song_connection_when_another_joins() {
        let (host, guest) = (Pairing::in_memory(), Pairing::in_memory());
        host.command(protocol::PairingCommand::SetInternet { allowed: false })
            .unwrap();
        host.command(protocol::PairingCommand::StartJam).unwrap();
        host.jam_listen(1, Some(guest.engine_key()), false).unwrap();
        let (library, dir) = library("listeners");
        tokio::spawn(run(host.clone(), 0, Some(library), None));
        let port = bound(&host).await;
        let net = Net::bind(guest.secret(), 0, &net::Relays::Off, Arc::new(|_, _| true))
            .await
            .unwrap();
        let at_host = net::PeerAddr {
            direct: vec![([127, 0, 0, 1], port).into()],
            relay: None,
        };
        let conn = net
            .connect(host.engine_key(), &at_host, Alpn::Files)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        host.jam_listen(2, Some("second guest"), false).unwrap();
        let closed = tokio::time::timeout(Duration::from_secs(1), conn.closed()).await;
        assert!(
            closed.is_err(),
            "a second guest closed the first's: {closed:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_engine_forgotten_while_away_forgets_on_its_next_dial() {
        let (a, b) = (Pairing::in_memory(), Pairing::in_memory());
        for p in [&a, &b] {
            p.command(protocol::PairingCommand::SetInternet { allowed: false })
                .unwrap();
        }
        // B forgot A while A was off.
        b.link("A", a.engine_key(), &[]).unwrap();
        let device = b.subscribe().borrow().devices[0].id.clone();
        b.command(protocol::PairingCommand::Revoke { device })
            .unwrap();
        tokio::spawn(run(b.clone(), 0, None, None));
        let b_port = bound(&b).await;
        a.link("B", b.engine_key(), &[format!("127.0.0.1:{b_port}")])
            .unwrap();
        tokio::spawn(run(a.clone(), 0, None, None));
        wait_for(&a, |s| s.devices.is_empty()).await;
        // Told: B's endpoint, with nobody left, stops.
        until_port_gone(&b).await;
    }

    async fn until_port_gone(pairing: &Pairing) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while pairing.iroh_port().is_some() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the endpoint stayed up");
    }

    /// The engines' own tracks seen in `library`, by engine.
    fn holders(library: &Library) -> Vec<Vec<String>> {
        let protocol::QueryResult::Tracks { tracks, .. } = library
            .query(protocol::LibraryQuery::Tracks {
                search: None,
                sort: vec![],
                filter: Default::default(),
                offset: 0,
                limit: 10,
            })
            .unwrap()
        else {
            panic!()
        };
        tracks.into_iter().map(|t| t.devices).collect()
    }

    fn create(library: &Library, id: &str) {
        library
            .query(protocol::LibraryQuery::CreatePlaylist {
                id: id.into(),
                name: id.into(),
                paths: vec![],
            })
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_song_hashed_after_its_catalog_was_sent_is_sent_again() {
        let (a, b) = (Pairing::in_memory(), Pairing::in_memory());
        for p in [&a, &b] {
            p.command(protocol::PairingCommand::SetInternet { allowed: false })
                .unwrap();
        }
        let ((library_a, dir_a), (library_b, dir_b)) = (library("late-a"), library("late-b"));
        library_a.set_device(a.engine_key()).unwrap();
        library_b.set_device(b.engine_key()).unwrap();
        b.link("A", a.engine_key(), &[]).unwrap();
        tokio::spawn(run(b.clone(), 0, Some(library_b.clone()), None));
        let at_b = format!("127.0.0.1:{}", bound(&b).await);
        a.link("B", b.engine_key(), &[at_b]).unwrap();
        tokio::spawn(run(a.clone(), 0, Some(library_a.clone()), None));

        library_a.hold_background(true);
        let music = dir_a.join("music");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::write(music.join("tone.wav"), wav()).unwrap();
        let path = music.to_string_lossy().into_owned();
        library_a
            .query(protocol::LibraryQuery::AddRoot { path })
            .unwrap();
        let hashed = |l: &Library| {
            let tracks = crate::files::tests::tracks(l);
            tracks.first().map(|t| t.keys.audio_hash.is_some())
        };
        until("catalog", &library_b, |l| hashed(l) == Some(false)).await;
        // B syncs once more for having changed itself, which would carry the hash.
        tokio::time::sleep(4 * SETTLE).await;
        library_a.hold_background(false);
        until("its hash", &library_b, |l| hashed(l) == Some(true)).await;
        for dir in [dir_a, dir_b] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Sync goes both ways or not at all: lowering either side below Full
    /// stops it both ways but keeps the link (control, the tunnel) and the
    /// pairing; raising it back resumes it without pairing again.
    #[tokio::test(flavor = "multi_thread")]
    async fn below_full_either_way_stops_sync_both_ways_and_full_resumes_it() {
        let (a, b) = (Pairing::in_memory(), Pairing::in_memory());
        for p in [&a, &b] {
            p.command(protocol::PairingCommand::SetInternet { allowed: false })
                .unwrap();
        }
        let ((library_a, dir_a), (library_b, dir_b)) = (library("lower-a"), library("lower-b"));
        library_a.set_device(a.engine_key()).unwrap();
        library_b.set_device(b.engine_key()).unwrap();
        // Paired both ways: each holds a token for the other.
        b.keep("A", a.engine_key(), &[], "token for a").unwrap();
        tokio::spawn(run(b.clone(), 0, Some(library_b.clone()), None));
        let b_port = bound(&b).await;
        let at_b = [format!("127.0.0.1:{b_port}")];
        a.keep("B", b.engine_key(), &at_b, "token for b").unwrap();
        tokio::spawn(run(a.clone(), 0, Some(library_a.clone()), None));
        let music = dir_a.join("music");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::write(music.join("tone.wav"), wav()).unwrap();
        let path = music.to_string_lossy().into_owned();
        library_a
            .query(protocol::LibraryQuery::AddRoot { path })
            .unwrap();
        create(&library_a, "one");
        let a_holds = vec![vec![a.engine_key().to_string()]];
        until("catalog", &library_b, |l| holders(l) == a_holds).await;
        until("synced", &library_b, |l| playlists(l) == ["one"]).await;

        // A lowers B: B drops A's catalog, and neither syncs to the other.
        let b_on_a = a.subscribe().borrow().devices[0].id.clone();
        let set = |preset| {
            a.command(protocol::PairingCommand::SetPreset {
                device: b_on_a.clone(),
                preset,
            })
            .unwrap()
        };
        set(protocol::Preset::ControlPlayback);
        until("catalog dropped", &library_b, |l| holders(l).is_empty()).await;
        create(&library_a, "two");
        create(&library_b, "three");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(playlists(&library_b), ["one", "three"], "nothing from A");
        assert_eq!(playlists(&library_a), ["one", "two"], "nothing from B");
        // Still linked and paired: the link carries control and the tunnel.
        assert!(a.is_linked(b.engine_key()) && b.is_linked(a.engine_key()));
        wait_for(&b, |s| {
            s.net.links.iter().any(|l| l.reach != Reach::Unreachable)
        })
        .await;
        assert_eq!((a.controlled().len(), b.controlled().len()), (1, 1));

        // Full again: everything catches up.
        set(protocol::Preset::Full);
        until("catalog back", &library_b, |l| holders(l) == a_holds).await;
        until("caught up", &library_b, |l| playlists(l).len() == 3).await;
        until("caught up", &library_a, |l| playlists(l).len() == 3).await;
        for dir in [dir_a, dir_b] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
