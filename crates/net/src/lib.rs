//! The iroh transport between linked engines: an endpoint on the engine's
//! identity key that lets in only the keys it is told are linked, one ALPN
//! per purpose ([`Alpn`]), and no lookup service: a peer is dialled at the
//! addresses it gave last time they met ([`PeerAddr`], swapped by [`hello`]).

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use iroh::endpoint::{ConnectError, ConnectionError};
pub use iroh::endpoint::{Connection, ReadExactError, RecvStream, SendStream};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey, TransportAddr,
    endpoint::{AfterHandshakeOutcome, BindOpts, EndpointHooks, LocalTransportAddr, presets},
};
use protocol::{Reach, Route};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

/// What a connection is for; each has its own ALPN, so later features plug
/// in without a protocol of their own to tell them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Alpn {
    /// Kept open between linked engines: swaps addresses, shows reach.
    Link,
    Remote,
    Sync,
    Catalog,
    Files,
    Art,
    /// A jam guest's: any key, while a session is open.
    Jam,
}

impl Alpn {
    pub const ALL: [Alpn; 7] = [
        Alpn::Link,
        Alpn::Remote,
        Alpn::Sync,
        Alpn::Catalog,
        Alpn::Files,
        Alpn::Art,
        Alpn::Jam,
    ];

    pub fn bytes(self) -> &'static [u8] {
        match self {
            Alpn::Link => b"motif/link/1",
            Alpn::Remote => b"motif/remote/1",
            Alpn::Sync => b"motif/sync/1",
            Alpn::Catalog => b"motif/catalog/1",
            Alpn::Files => b"motif/files/1",
            Alpn::Art => b"motif/art/1",
            Alpn::Jam => b"motif/jam/1",
        }
    }

    fn of(bytes: &[u8]) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.bytes() == bytes)
    }
}

/// Where a peer said it can be reached: the address book's entry.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PeerAddr {
    pub direct: Vec<SocketAddr>,
    /// Its home relay.
    pub relay: Option<String>,
}

/// Which relays the endpoint uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Relays {
    Public,
    Own(String),
    /// No internet: LAN addresses only, directly.
    Off,
}

/// Whether `url` can be a relay.
pub fn check_relay(url: &str) -> Result<(), String> {
    url.parse::<RelayUrl>()
        .map(|_| ())
        .map_err(|_| format!("{url} is not a relay URL"))
}

/// Says whether a key (hex) is linked.
pub type Linked = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Says whether a key (hex) may connect for an [`Alpn`]; asked at every
/// handshake.
pub type Admit = Arc<dyn Fn(&str, Alpn) -> bool + Send + Sync>;

#[derive(Clone)]
pub struct Net {
    endpoint: Endpoint,
    internet: bool,
    /// Connections whose handshake is done, from [`handshakes`].
    accepted: Arc<tokio::sync::Mutex<mpsc::Receiver<(Alpn, Connection)>>>,
    /// What [`Net::reuse`] dialled, by key and ALPN.
    kept: Arc<Mutex<HashMap<(String, Alpn), Connection>>>,
}

/// How long an incoming handshake may take.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// Incoming handshakes at once.
const HANDSHAKES: usize = 16;

impl Net {
    /// Binds UDP `port` (another if it is taken; 0 picks one) on every
    /// interface, with the engine's identity key.
    pub async fn bind(
        secret: [u8; 32],
        port: u16,
        relays: &Relays,
        linked: Admit,
    ) -> Result<Self, String> {
        let endpoint = match endpoint(secret, port, relays, linked.clone()).await {
            Err(err) if port != 0 => {
                tracing::info!(port, %err, "iroh: port taken, using another");
                endpoint(secret, 0, relays, linked).await
            }
            bound => bound,
        }?;
        let (tx, rx) = mpsc::channel(8);
        tokio::spawn(handshakes(endpoint.clone(), tx));
        Ok(Self {
            endpoint,
            internet: *relays != Relays::Off,
            accepted: Arc::new(tokio::sync::Mutex::new(rx)),
            kept: Arc::default(),
        })
    }

    /// This engine's key (hex): its iroh endpoint id.
    pub fn key(&self) -> String {
        self.endpoint.id().to_string()
    }

    /// The device's network may have changed (Android says so only to
    /// Java code): finds its addresses and paths again.
    pub async fn network_change(&self) {
        self.endpoint.network_change().await;
    }

    /// The UDP port it listens on (IPv4).
    pub fn port(&self) -> Option<u16> {
        let sockets = self.endpoint.bound_sockets();
        sockets.iter().find(|a| a.is_ipv4()).map(|a| a.port())
    }

    /// Where this engine can be reached now, for peers' address books.
    pub fn addr(&self) -> PeerAddr {
        let addr = self.endpoint.addr();
        PeerAddr {
            direct: addr.ip_addrs().copied().collect(),
            relay: addr.relay_urls().next().map(|u| u.to_string()),
        }
    }

    /// Calls `f` whenever where this engine can be reached
    /// ([`Net::addr`]) changes, until the endpoint closes.
    pub async fn follow_addr(&self, mut f: impl FnMut()) {
        use iroh::Watcher;
        let mut watcher = self.endpoint.watch_addr();
        while watcher.updated().await.is_ok() {
            f();
        }
    }

    /// Dials the linked engine with `key` at `addr`.
    pub async fn connect(
        &self,
        key: &str,
        addr: &PeerAddr,
        alpn: Alpn,
    ) -> Result<Connection, Failed> {
        let id: EndpointId = key.parse().map_err(|_| Failed {
            refused: false,
            why: "bad engine key".into(),
        })?;
        let mut home = self.endpoint.addr().relay_urls().next().cloned();
        if home.is_none() && self.internet && addr.relay.is_some() {
            // Just started: dialled through the relay before this endpoint is home there, iroh would
            // connect to it again under another name, and the relay drops the first (#334). A jam
            // link carries no direct addresses, so an app guest's first dial always goes this way.
            let _ = tokio::time::timeout(HOME_WAIT, self.endpoint.online()).await;
            home = self.endpoint.addr().relay_urls().next().cloned();
        }
        let addr = EndpointAddr::from_parts(id, dialled(addr, self.internet, home));
        self.endpoint
            .connect(addr, alpn.bytes())
            .await
            .map_err(|err| Failed {
                refused: matches!(&err, ConnectError::Connection { source, .. } if not_linked(source)),
                why: err.to_string(),
            })
    }

    /// [`Net::connect`], but to the connection dialled so before while it
    /// lives: song after song comes on one (#334), not a new handshake
    /// (through the relay, a slow one) each time. Says whether it is new.
    pub async fn reuse(
        &self,
        key: &str,
        addr: &PeerAddr,
        alpn: Alpn,
    ) -> Result<(Connection, bool), Failed> {
        let kept = |kept: &Mutex<HashMap<_, Connection>>| {
            let kept = kept.lock().unwrap_or_else(|e| e.into_inner());
            let conn = kept.get(&(key.to_owned(), alpn))?;
            conn.close_reason().is_none().then(|| conn.clone())
        };
        if let Some(conn) = kept(&self.kept) {
            return Ok((conn, false));
        }
        let conn = self.connect(key, addr, alpn).await?;
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        kept.retain(|_, c| c.close_reason().is_none());
        kept.insert((key.to_owned(), alpn), conn.clone());
        Ok((conn, true))
    }

    /// The next connection from a linked engine; `None` once closed. Safe
    /// to race in a `select!`: handshakes run on their own.
    pub async fn accept(&self) -> Option<(Alpn, Connection)> {
        self.accepted.lock().await.recv().await
    }

    pub async fn close(&self) {
        self.endpoint.close().await;
    }
}

/// Why a dial failed.
#[derive(Debug)]
pub struct Failed {
    /// The engine dialled isn't linked with this one ([`refused`]).
    pub refused: bool,
    why: String,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl From<Failed> for String {
    fn from(failed: Failed) -> String {
        failed.why
    }
}

/// Closes `conn` as the engine at the other end is no longer linked: it
/// can tell ([`refused`]) and drop its side of the link.
pub fn unlinked(conn: &Connection) {
    conn.close(NOT_LINKED.into(), b"not linked");
}

/// Whether the engine at the other end closed `conn` because it isn't
/// linked with this one (refused at the handshake, or unlinked since).
/// Only the peer's key can send that close (it comes in the encrypted
/// space; one in the handshake's shows as a transport error), so dropping
/// the link on it is safe.
pub fn refused(conn: &Connection) -> bool {
    conn.close_reason().is_some_and(|e| not_linked(&e))
}

fn not_linked(err: &ConnectionError) -> bool {
    matches!(err, ConnectionError::ApplicationClosed(c)
        if c.error_code == NOT_LINKED.into() && &c.reason[..] == b"not linked")
}

/// The close code of [`unlinked`] and the gate's refusal.
const NOT_LINKED: u32 = 1;
/// The close code of [`sync_off`].
const SYNC_OFF: u32 = 3;

/// Closes `conn`, a sync, catalog, files or art connection, as this engine
/// doesn't sync with the one at the other end (it isn't Full here). Still
/// linked: it can tell ([`is_sync_off`]) and stops asking.
pub fn sync_off(conn: &Connection) {
    conn.close(SYNC_OFF.into(), b"sync off");
}

/// Whether the engine at the other end closed `conn` with [`sync_off`].
pub fn is_sync_off(conn: &Connection) -> bool {
    conn.close_reason().is_some_and(|e| {
        matches!(e, ConnectionError::ApplicationClosed(c)
            if c.error_code == SYNC_OFF.into() && &c.reason[..] == b"sync off")
    })
}

/// The key (hex) of the endpoint with `secret`.
pub fn public_key(secret: &[u8; 32]) -> String {
    SecretKey::from_bytes(secret).public().to_string()
}

/// The key (hex) of the engine at the other end.
pub fn key(conn: &Connection) -> String {
    conn.remote_id().to_string()
}

/// How `conn` reaches its peer now: over the selected path, else a direct
/// one, else the relay. iroh selects one path per peer, so a connection that
/// came in over another may have none selected for seconds, or ever.
pub fn reach(conn: &Connection) -> Reach {
    let paths = conn.paths();
    match paths
        .iter()
        .max_by_key(|p| (p.is_selected(), !p.is_relay()))
    {
        Some(path) if path.is_relay() => Reach::Relayed,
        Some(_) => Reach::Direct,
        None => Reach::Unreachable,
    }
}

/// Whether `conn` reaches its peer on the LAN: it has a direct path to a
/// private address, or a global IPv6 one in our own network ([`same_lan`]).
/// Not only the selected one: just after the handshake (which ran over it)
/// none may be selected yet.
pub fn lan(conn: &Connection) -> bool {
    conn.paths().iter().any(|p| {
        let local = match p.local_addr() {
            LocalTransportAddr::Ip(ip) => *ip,
            _ => None,
        };
        matches!(p.remote_addr(), TransportAddr::Ip(a) if same_lan(a.ip(), local))
    })
}

/// Waits up to `within` for `conn` to run direct rather than through the
/// relay: a connection's handshake often goes through the relay while the
/// direct path is still being tried, a moment before it takes over.
pub async fn direct_within(conn: &Connection, within: Duration) {
    let mut events = conn.path_events();
    let direct = async {
        while reach(conn) == Reach::Relayed {
            if n0_future::StreamExt::next(&mut events).await.is_none() {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(within, direct).await;
}

/// Whether `remote` is on the LAN, seen from our `local` address on the
/// path to it: a private address, or a global IPv6 one in the same /64
/// (a home network's IPv6 addresses are global, all in one /64).
fn same_lan(remote: IpAddr, local: Option<IpAddr>) -> bool {
    let prefix = |ip: IpAddr| match ip.to_canonical() {
        IpAddr::V6(ip) => Some(ip.segments()[..4].to_vec()),
        IpAddr::V4(_) => None,
    };
    on_lan(remote)
        || local.is_some_and(|local| prefix(remote).is_some() && prefix(remote) == prefix(local))
}

/// How `conn` runs now: on the LAN if it can, as [`lan`] says.
pub fn route(conn: &Connection) -> Route {
    match reach(conn) {
        Reach::Relayed => Route::Relayed,
        _ if lan(conn) => Route::Lan,
        _ => Route::Internet,
    }
}

/// Calls `f` with `conn`'s route, and again when it changes but at most
/// once per `every`, until it closes.
pub async fn follow_route(conn: &Connection, every: std::time::Duration, mut f: impl FnMut(Route)) {
    let mut events = conn.path_events();
    let mut last = None;
    loop {
        let now = route(conn);
        if last != Some(now) {
            f(now);
            last = Some(now);
        }
        tokio::select! {
            event = n0_future::StreamExt::next(&mut events) => if event.is_none() { break },
            _ = conn.closed() => break,
        }
        tokio::select! {
            _ = tokio::time::sleep(every) => {}
            _ = conn.closed() => break,
        }
    }
}

/// Calls `f` with `conn`'s reach whenever it changes, until it closes.
pub async fn follow_reach(conn: &Connection, mut f: impl FnMut(Reach)) {
    let mut events = conn.path_events();
    let mut last = None;
    loop {
        let now = reach(conn);
        if last != Some(now) {
            f(now);
            last = Some(now);
        }
        tokio::select! {
            event = n0_future::StreamExt::next(&mut events) => if event.is_none() { break },
            _ = conn.closed() => break,
        }
    }
}

/// Tells the peer on a [`Alpn::Link`] connection where we are (a
/// [`PeerAddr`], perhaps with more), and hears where it is.
pub async fn hello<T>(conn: &Connection, mine: &T) -> Result<T, String>
where
    T: Serialize + serde::de::DeserializeOwned,
{
    let tell = async {
        let mut send = conn.open_uni().await.map_err(|e| e.to_string())?;
        let json = serde_json::to_vec(mine).map_err(|e| e.to_string())?;
        send.write_all(&json).await.map_err(|e| e.to_string())?;
        send.finish().map_err(|e| e.to_string())
    };
    let hear = async {
        let mut recv = conn.accept_uni().await.map_err(|e| e.to_string())?;
        let json = recv
            .read_to_end(HELLO_CAP)
            .await
            .map_err(|e| e.to_string())?;
        serde_json::from_slice(&json).map_err(|e| e.to_string())
    };
    let (told, heard) = tokio::join!(tell, hear);
    told?;
    heard
}

/// Accepts every incoming connection on `endpoint` and hands it to `tx`
/// once its handshake is done, each handshake on its own task (a slow one
/// holds up no other), until the endpoint closes.
async fn handshakes(endpoint: Endpoint, tx: mpsc::Sender<(Alpn, Connection)>) {
    // Anyone can call through a public relay: more at once are refused.
    let slots = Arc::new(tokio::sync::Semaphore::new(HANDSHAKES));
    while let Some(incoming) = endpoint.accept().await {
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let tx = tx.clone();
        tokio::spawn(async move {
            let _slot = slot;
            match tokio::time::timeout(HANDSHAKE, incoming).await {
                Ok(Ok(conn)) => match Alpn::of(conn.alpn()) {
                    Some(alpn) => {
                        let _ = tx.send((alpn, conn)).await;
                    }
                    None => conn.close(0u32.into(), b"unknown ALPN"),
                },
                // Refused keys end here too, closed by the gate.
                Ok(Err(err)) => tracing::debug!(%err, "iroh: incoming failed"),
                Err(_) => tracing::debug!("iroh: handshake timed out"),
            }
        });
    }
}

/// A hello is a few addresses and a URL.
const HELLO_CAP: usize = 4096;

async fn endpoint(
    secret: [u8; 32],
    port: u16,
    relays: &Relays,
    linked: Admit,
) -> Result<Endpoint, String> {
    let any4 = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port);
    let any6 = SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), port);
    let builder = Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::from_bytes(&secret))
        .alpns(Alpn::ALL.map(|a| a.bytes().to_vec()).into())
        .hooks(Gate(linked))
        .clear_ip_transports()
        .bind_addr(any4)
        .and_then(|b| b.bind_addr_with_opts(any6, BindOpts::default().set_is_required(false)))
        .map_err(|e| e.to_string())?;
    let builder = match relays {
        Relays::Public => builder.relay_mode(RelayMode::Default),
        Relays::Own(url) => {
            let url: RelayUrl = url
                .parse()
                .map_err(|_| format!("{url} is not a relay URL"))?;
            builder.relay_mode(RelayMode::custom([url]))
        }
        Relays::Off => builder
            .relay_mode(RelayMode::Disabled)
            .clear_relay_transports(),
    };
    builder.bind().await.map_err(|e| e.to_string())
}

/// Refuses every key not admitted for its ALPN, right after the
/// handshake: before any stream, either way.
struct Gate(Admit);

impl std::fmt::Debug for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Gate")
    }
}

impl EndpointHooks for Gate {
    async fn after_handshake<'a>(&'a self, conn: &'a Connection) -> AfterHandshakeOutcome {
        if Alpn::of(conn.alpn()).is_some_and(|alpn| (self.0)(&key(conn), alpn)) {
            return AfterHandshakeOutcome::Accept;
        }
        tracing::info!(key = %key(conn), "iroh: refused a key that isn't let in");
        AfterHandshakeOutcome::Reject {
            error_code: NOT_LINKED.into(),
            reason: b"not linked".to_vec(),
        }
    }
}

/// How long a dial through the relay waits for this endpoint's own home relay.
const HOME_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// The addresses to try: all of them, or with no internet the LAN ones.
fn dialled(
    addr: &PeerAddr,
    internet: bool,
    home: Option<RelayUrl>,
) -> impl Iterator<Item = TransportAddr> {
    let direct = addr.direct.iter().copied();
    let relay = addr.relay.as_deref().and_then(|u| u.parse().ok());
    let relay = relay.map(|relay| as_home(relay, home));
    direct
        .filter(move |a| internet || on_lan(a.ip()))
        .map(TransportAddr::Ip)
        .chain(relay.filter(|_| internet).map(TransportAddr::Relay))
}

/// `relay`, or this endpoint's `home` relay if that is the same one, named
/// with the trailing dot jam tickets drop for WebKit. iroh tells relays apart
/// by URL: a second connection to its own relay, under the same endpoint id,
/// makes the relay drop the first ("another endpoint connected with the same
/// endpoint id", #334).
fn as_home(relay: RelayUrl, home: Option<RelayUrl>) -> RelayUrl {
    let place = |u: &RelayUrl| {
        let host = u.host_str().map(|h| h.trim_end_matches('.').to_owned());
        (u.scheme().to_owned(), host, u.port_or_known_default())
    };
    match home {
        Some(home) if place(&home) == place(&relay) => home,
        _ => relay,
    }
}

fn on_lan(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local() || ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local() || ip.is_loopback(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An engine with key `secret` that is linked with the one with `peer`.
    async fn net(secret: u8, peer: Option<u8>) -> Net {
        let peer = peer.map(key_of);
        let linked: Admit = Arc::new(move |key, _| peer.as_deref() == Some(key));
        Net::bind([secret; 32], 0, &Relays::Off, linked)
            .await
            .unwrap()
    }

    fn key_of(secret: u8) -> String {
        SecretKey::from_bytes(&[secret; 32]).public().to_string()
    }

    /// Only loopback: tests don't depend on the machine's interfaces.
    fn loopback(net: &Net) -> PeerAddr {
        let port = net.addr().direct[0].port();
        PeerAddr {
            direct: vec![SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)],
            relay: None,
        }
    }

    #[tokio::test]
    async fn linked_engines_connect_by_key_and_swap_addresses() {
        let (a, b) = (net(1, Some(2)).await, net(2, Some(1)).await);
        assert_eq!(a.key(), key_of(1));
        let (at_a, at_b, b_key) = (loopback(&a), loopback(&b), b.key());
        let (dialled, accepted) = tokio::join!(a.connect(&b_key, &at_b, Alpn::Link), b.accept());
        let (dialled, (alpn, accepted)) = (dialled.unwrap(), accepted.unwrap());
        assert_eq!(
            (alpn, key(&accepted), key(&dialled)),
            (Alpn::Link, a.key(), b.key())
        );
        let (heard_by_a, heard_by_b) =
            tokio::join!(hello(&dialled, &at_a), hello(&accepted, &at_b));
        assert_eq!(heard_by_a.unwrap(), at_b);
        assert_eq!(heard_by_b.unwrap(), at_a);
        assert_eq!(reach(&dialled), Reach::Direct);
        assert!(lan(&dialled));
    }

    /// Both dial at once, over different addresses: iroh selects one path per
    /// peer, not per connection, so one of the two has none selected.
    #[tokio::test]
    async fn an_open_connection_is_reached_even_with_no_path_selected() {
        let (a, b) = (net(1, Some(2)).await, net(2, Some(1)).await);
        let (a_key, b_key) = (a.key(), b.key());
        let v6 = a.endpoint.bound_sockets();
        let v6 = v6.iter().find(|s| s.is_ipv6()).expect("no IPv6 here");
        let at_a = PeerAddr {
            direct: vec![SocketAddr::new(Ipv6Addr::LOCALHOST.into(), v6.port())],
            relay: None,
        };
        let at_b = loopback(&b);
        let (from_a, at_b, from_b, at_a) = tokio::join!(
            a.connect(&b_key, &at_b, Alpn::Link),
            b.accept(),
            b.connect(&a_key, &at_a, Alpn::Link),
            a.accept(),
        );
        let ends = [
            from_a.unwrap(),
            at_b.unwrap().1,
            from_b.unwrap(),
            at_a.unwrap().1,
        ];
        assert_eq!(ends.each_ref().map(reach), [Reach::Direct; 4]);
    }

    #[test]
    fn a_relay_named_without_the_dot_is_the_home_one() {
        let url = |u: &str| u.parse::<RelayUrl>().unwrap();
        let home = url("https://euc1-1.relay.n0.iroh.link./");
        let undotted = url("https://euc1-1.relay.n0.iroh.link/");
        assert_eq!(as_home(undotted.clone(), Some(home.clone())), home);
        let other = url("https://use1-1.relay.n0.iroh.link/");
        assert_eq!(as_home(other.clone(), Some(home.clone())), other);
        assert_eq!(as_home(undotted.clone(), None), undotted);
    }

    #[tokio::test]
    async fn reuse_dials_once_while_the_connection_lives() {
        let (a, b) = (net(1, Some(2)).await, net(2, Some(1)).await);
        let (at_b, b_key) = (loopback(&b), b.key());
        let accepting = tokio::spawn(async move {
            let mut accepted = Vec::new();
            while let Some((_, conn)) = b.accept().await {
                accepted.push(conn);
            }
        });
        let (first, new) = a.reuse(&b_key, &at_b, Alpn::Files).await.unwrap();
        let (again, again_new) = a.reuse(&b_key, &at_b, Alpn::Files).await.unwrap();
        assert!(new && !again_new);
        assert_eq!(first.stable_id(), again.stable_id());
        // Another purpose gets its own; a closed one is dialled anew.
        let (other, _) = a.reuse(&b_key, &at_b, Alpn::Art).await.unwrap();
        assert_ne!(other.stable_id(), first.stable_id());
        first.close(0u32.into(), b"done");
        let (new, _) = a.reuse(&b_key, &at_b, Alpn::Files).await.unwrap();
        assert_ne!(new.stable_id(), first.stable_id());
        assert!(new.close_reason().is_none());
        accepting.abort();
    }

    /// A select loop races accepting with other events: an event firing
    /// mid-handshake must not drop the connection being accepted.
    #[tokio::test]
    async fn a_handshake_survives_accepting_being_raced() {
        let (a, b) = (net(1, Some(2)).await, net(2, Some(1)).await);
        let (at_b, b_key) = (loopback(&b), b.key());
        let dialled = a.connect(&b_key, &at_b, Alpn::Files);
        let accepting = async {
            loop {
                tokio::select! {
                    accepted = b.accept() => return accepted,
                    () = tokio::time::sleep(Duration::from_micros(200)) => {}
                }
            }
        };
        let (dialled, accepted) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(dialled, accepting)
        })
        .await
        .expect("timed out");
        let conn = dialled.expect("the handshake was dropped");
        assert_eq!(accepted.unwrap().0, Alpn::Files);
        assert!(conn.close_reason().is_none());
    }

    #[tokio::test]
    async fn an_unlinked_key_is_refused() {
        let (a, b) = (net(1, Some(2)).await, net(2, None).await);
        let (at_b, b_key) = (loopback(&b), b.key());
        let refused = tokio::time::timeout(Duration::from_secs(5), async {
            match a.connect(&b_key, &at_b, Alpn::Sync).await {
                Err(_) => true,
                // Refused just after the handshake: no stream gets through.
                Ok(conn) => conn.accept_uni().await.is_err(),
            }
        });
        let accepted = tokio::time::timeout(Duration::from_millis(500), b.accept());
        let (refused, accepted) = tokio::join!(refused, accepted);
        assert!(refused.unwrap());
        assert!(accepted.is_err(), "b let an unlinked engine in");
    }

    /// An engine that is refused, or unlinked while connected, can tell it
    /// from any other loss, and so drop its side of the link.
    #[tokio::test]
    async fn an_engine_can_tell_it_was_refused_or_unlinked() {
        let (a, b) = (net(1, Some(2)).await, net(2, None).await);
        let (at_b, b_key) = (loopback(&b), b.key());
        let seen = tokio::time::timeout(Duration::from_secs(5), async {
            match a.connect(&b_key, &at_b, Alpn::Link).await {
                Err(err) => err.refused,
                Ok(conn) => {
                    conn.closed().await;
                    refused(&conn)
                }
            }
        });
        assert!(seen.await.unwrap(), "refusal not seen");

        let (a, b) = (net(1, Some(2)).await, net(2, Some(1)).await);
        let (at_b, b_key) = (loopback(&b), b.key());
        let (dialled, accepted) = tokio::join!(a.connect(&b_key, &at_b, Alpn::Link), b.accept());
        let (dialled, (_, accepted)) = (dialled.unwrap(), accepted.unwrap());
        unlinked(&accepted);
        dialled.closed().await;
        assert!(refused(&dialled));
        // Any other close isn't.
        let (dialled, accepted) = tokio::join!(a.connect(&b_key, &at_b, Alpn::Link), b.accept());
        let (dialled, (_, accepted)) = (dialled.unwrap(), accepted.unwrap());
        accepted.close(0u32.into(), b"duplicate");
        dialled.closed().await;
        assert!(!refused(&dialled));
    }

    #[test]
    fn a_global_ipv6_address_in_our_own_network_is_on_the_lan() {
        let ip = |a: &str| a.parse::<IpAddr>().unwrap();
        let ours = Some(ip("2a02:8108:1:2:aaaa::1"));
        assert!(same_lan(ip("2a02:8108:1:2:bbbb::7"), ours));
        assert!(!same_lan(ip("2a02:8108:1:3:bbbb::7"), ours), "another /64");
        assert!(!same_lan(ip("2a02:8108:1:2:bbbb::7"), None));
        assert!(!same_lan(ip("8.8.8.8"), Some(ip("8.8.8.9"))));
        assert!(same_lan(ip("192.168.1.5"), None));
    }

    #[test]
    fn without_internet_only_lan_addresses_are_dialled() {
        let addr = PeerAddr {
            direct: [
                "192.168.1.5:7700",
                "8.8.8.8:7700",
                "[fe80::1]:7700",
                "127.0.0.1:1",
            ]
            .map(|a| a.parse().unwrap())
            .into(),
            relay: Some("https://relay.example.com".into()),
        };
        let lan: Vec<_> = dialled(&addr, false, None).collect();
        assert_eq!(lan.len(), 3);
        assert!(lan.iter().all(|a| matches!(a, TransportAddr::Ip(_))));
        assert_eq!(dialled(&addr, true, None).count(), 5);
    }

    #[test]
    fn relay_urls_are_checked() {
        assert!(check_relay("https://relay.example.com").is_ok());
        assert!(check_relay("not a url").is_err());
    }
}
