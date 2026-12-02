//! Jam sessions hosted here (#329): the host opens one
//! ([`protocol::PairingCommand::StartJam`]), which makes a ticket with a
//! random secret; guests join with it until the host ends it or the engine
//! quits. Guests come over iroh ([`net::Alpn::Jam`], let in for any key
//! while a session is open; every stream proves the secret first, then
//! carries HTTP as the tunnel does) or on the LAN, and `POST /jam` gives
//! them a session-scoped token for `/ws`. Guests may only read and add
//! (`guest_may` in lib.rs). App guests are remembered by device key, and
//! can be blocked by it.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use net::Connection;
use protocol::{JamGuest, JamJoin, JamJoined, JamSession, JamTicket, KnownGuest};
use tokio::sync::{Notify, mpsc};

use crate::{Pairing, tunnel};

/// Guests at once; the next is refused.
pub(crate) const GUESTS: usize = 32;
/// How long a guest that joined may take to connect before its place goes.
const JOIN_GRACE: Duration = Duration::from_secs(60);
/// How long a stream may take to prove the secret.
const PROOF_WAIT: Duration = Duration::from_secs(10);
/// The secret, hex, as every jam stream starts.
const PROOF_LEN: usize = 64;
/// The close code of a jam connection that is no longer in the jam.
const GONE: u32 = 4;

/// The session open now. Kept in memory only: it ends with the engine.
pub(crate) struct Session {
    secret: String,
    guests: Vec<Guest>,
    next_id: u32,
    /// Guests' iroh connections, closed when they leave.
    conns: Vec<Connection>,
}

struct Guest {
    id: u32,
    name: String,
    key: Option<String>,
    token: String,
    joined: Instant,
    /// Its WebSockets, each with what closes it.
    sockets: Vec<(u32, Arc<Notify>)>,
}

impl Session {
    pub(crate) fn new() -> Self {
        Self {
            secret: crate::pairing::random_hex(),
            guests: Vec::new(),
            next_id: 0,
            conns: Vec::new(),
        }
    }

    pub(crate) fn join(
        &mut self,
        known: &mut Vec<KnownGuest>,
        join: &JamJoin,
        key: Option<&str>,
    ) -> Result<JamJoined, &'static str> {
        if !self.proves(join.secret.as_bytes()) {
            return Err("wrong secret: ask for a new ticket");
        }
        if key.is_some_and(|k| blocked(known, k)) {
            return Err("the host blocked this device");
        }
        // The same app joining again (a retry) takes its own place, on
        // the connection it came on.
        if let Some(at) = self
            .guests
            .iter()
            .position(|g| g.key.as_deref() == key && key.is_some())
        {
            close_sockets(&self.guests.remove(at));
        }
        let now = Instant::now();
        self.guests
            .retain(|g| !g.sockets.is_empty() || now - g.joined < JOIN_GRACE);
        if self.guests.len() >= GUESTS {
            return Err("the jam is full (32 guests)");
        }
        let name = crate::pairing::clean_name(&join.name);
        if let Some(key) = key {
            match known.iter_mut().find(|k| k.key == key) {
                Some(k) => k.name.clone_from(&name),
                None => known.push(KnownGuest {
                    key: key.to_owned(),
                    name: name.clone(),
                    blocked: false,
                }),
            }
        }
        self.next_id += 1;
        let token = crate::pairing::random_hex();
        self.guests.push(Guest {
            id: self.next_id,
            name,
            key: key.map(str::to_owned),
            token: token.clone(),
            joined: now,
            sockets: Vec::new(),
        });
        Ok(JamJoined {
            token,
            guest: self.next_id,
        })
    }

    /// Whether `proof` is this session's secret.
    pub(crate) fn proves(&self, proof: &[u8]) -> bool {
        // Hashed: comparing hashes leaks nothing of the secret's prefix.
        blake3::hash(proof) == blake3::hash(self.secret.as_bytes())
    }

    pub(crate) fn guest(&self, token: &str) -> Option<u32> {
        let hash = blake3::hash(token.as_bytes());
        let guest = self
            .guests
            .iter()
            .find(|g| blake3::hash(g.token.as_bytes()) == hash)?;
        Some(guest.id)
    }

    /// Drops a guest now, closing its connections; its key, if it has one.
    pub(crate) fn kick(&mut self, guest: u32) -> Result<Option<String>, &'static str> {
        let at = self.guests.iter().position(|g| g.id == guest);
        let gone = self.guests.remove(at.ok_or("no such guest")?);
        close_sockets(&gone);
        if let Some(key) = &gone.key {
            for conn in self.conns.iter().filter(|c| &net::key(c) == key) {
                ended(conn);
            }
        }
        Ok(gone.key)
    }

    /// Ends the session: every guest goes.
    pub(crate) fn end(mut self) {
        for guest in self.guests.iter().map(|g| g.id).collect::<Vec<_>>() {
            let _ = self.kick(guest);
        }
        for conn in &self.conns {
            ended(conn);
        }
    }

    pub(crate) fn dialled(&mut self, conn: &Connection) {
        self.conns.retain(|c| c.close_reason().is_none());
        self.conns.push(conn.clone());
    }

    pub(crate) fn connected(&mut self, guest: u32, socket: u32) -> Option<Arc<Notify>> {
        let guest = self.guests.iter_mut().find(|g| g.id == guest)?;
        let close = Arc::new(Notify::new());
        guest.sockets.push((socket, close.clone()));
        Some(close)
    }

    /// Whether the guest left with this, its last connection.
    pub(crate) fn disconnected(&mut self, guest: u32, socket: u32) -> bool {
        let Some(at) = self.guests.iter().position(|g| g.id == guest) else {
            return false;
        };
        self.guests[at].sockets.retain(|(s, _)| *s != socket);
        let left = self.guests[at].sockets.is_empty();
        if left {
            self.guests.remove(at);
        }
        left
    }

    /// The guests' names, for one of them; `None` if it isn't in the jam.
    pub(crate) fn names(&self, guest: u32) -> Option<Vec<String>> {
        self.guests.iter().find(|g| g.id == guest)?;
        Some(self.guests.iter().map(|g| g.name.clone()).collect())
    }

    /// The host's view, with a ticket for where the engine is now: its key,
    /// its iroh addresses `net` (while the endpoint runs) and `lan`.
    pub(crate) fn state(
        &self,
        engine_key: &str,
        net: Option<net::PeerAddr>,
        lan: &[std::net::SocketAddr],
    ) -> JamSession {
        let net = net.unwrap_or_default();
        JamSession {
            ticket: JamTicket {
                engine_key: engine_key.to_owned(),
                secret: self.secret.clone(),
                direct: net.direct.iter().map(ToString::to_string).collect(),
                relay: net.relay.as_deref().map(reachable_relay),
                lan: lan.iter().map(ToString::to_string).collect(),
            },
            guests: self
                .guests
                .iter()
                .map(|g| JamGuest {
                    id: g.id,
                    name: g.name.clone(),
                    key: g.key.clone(),
                })
                .collect(),
        }
    }
}

fn close_sockets(guest: &Guest) {
    for (_, close) in &guest.sockets {
        close.notify_one();
    }
}

pub(crate) fn blocked(known: &[KnownGuest], key: &str) -> bool {
    known.iter().any(|k| k.key == key && k.blocked)
}

/// Blocks or unblocks a known guest's key.
pub(crate) fn block(known: &mut [KnownGuest], key: &str, blocked: bool) {
    if let Some(guest) = known.iter_mut().find(|k| k.key == key) {
        guest.blocked = blocked;
    }
}

/// Closes a jam connection that is no longer in the jam.
pub(crate) fn ended(conn: &Connection) {
    conn.close(GONE.into(), b"not in the jam");
}

/// `url` without the trailing dot of its host name, which iroh's default
/// relays have and WebKit can't reach (#328).
fn reachable_relay(url: &str) -> String {
    match url.strip_suffix("./") {
        Some(rest) => format!("{rest}/"),
        None => url.trim_end_matches('.').to_owned(),
    }
}

/// Serves every stream the guest at the other end of `conn` opens once it
/// proves the session secret, as the tunnel serves linked engines' apps;
/// the first wrong proof closes the connection.
pub(crate) async fn accept(
    pairing: Pairing,
    conn: Connection,
    streams: mpsc::Sender<(tunnel::Stream, String)>,
) {
    let key = net::key(&conn);
    while let Ok((send, mut recv)) = conn.accept_bi().await {
        let (pairing, conn, streams, key) =
            (pairing.clone(), conn.clone(), streams.clone(), key.clone());
        // A slow proof holds up no other stream.
        tokio::spawn(async move {
            let mut proof = [0; PROOF_LEN];
            let read = tokio::time::timeout(PROOF_WAIT, recv.read_exact(&mut proof)).await;
            if matches!(read, Ok(Ok(()))) && pairing.jam_proves(&proof) {
                let _ = streams.send((tokio::io::join(recv, send), key)).await;
            } else {
                conn.close(GONE.into(), b"wrong secret");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{JamState, PairingCommand};

    fn jam(pairing: &Pairing) -> JamState {
        pairing.subscribe().borrow().jam.clone()
    }

    fn secret(pairing: &Pairing) -> String {
        jam(pairing).session.unwrap().ticket.secret
    }

    fn join(
        pairing: &Pairing,
        secret: &str,
        name: &str,
        key: Option<&str>,
    ) -> Result<JamJoined, &'static str> {
        let join = JamJoin {
            secret: secret.into(),
            name: name.into(),
        };
        pairing.jam_join(&join, key)
    }

    fn started() -> Pairing {
        let pairing = Pairing::in_memory();
        pairing.command(PairingCommand::StartJam).unwrap();
        pairing
    }

    #[test]
    fn a_guest_joins_with_the_secret_only_while_the_session_is_open() {
        let pairing = Pairing::in_memory();
        assert!(join(&pairing, "", "Ann", None).is_err(), "no session");
        assert!(!pairing.jam_admits("k"));
        pairing.command(PairingCommand::StartJam).unwrap();
        let state = pairing.subscribe().borrow().clone();
        assert!(pairing.lan_wanted().0, "a jam opens the LAN");
        let ticket = state.jam.session.unwrap().ticket;
        assert_eq!(ticket.engine_key, pairing.engine_key());
        assert_eq!(ticket.secret.len(), PROOF_LEN);
        assert!(pairing.jam_admits("k") && pairing.jam_proves(ticket.secret.as_bytes()));
        // Starting again keeps the same session.
        pairing.command(PairingCommand::StartJam).unwrap();
        assert_eq!(secret(&pairing), ticket.secret);

        assert!(join(&pairing, "guess", "Ann", None).is_err());
        let joined = join(&pairing, &ticket.secret, "  Ann ", None).unwrap();
        assert_eq!(pairing.jam_guest(&joined.token), Some(joined.guest));
        assert_eq!(pairing.jam_guest("guess"), None);
        let guests = jam(&pairing).session.unwrap().guests;
        assert_eq!(
            guests,
            [JamGuest {
                id: joined.guest,
                name: "Ann".into(),
                key: None
            }]
        );
        assert_eq!(pairing.jam_view(joined.guest).unwrap().1, ["Ann"]);

        // Ending kills the ticket and every token; a new one is new.
        let (_, close) = pairing.jam_connected(joined.guest).unwrap();
        pairing.command(PairingCommand::EndJam).unwrap();
        tokio_test_closed(&close);
        assert_eq!(jam(&pairing).session, None);
        assert_eq!(pairing.jam_guest(&joined.token), None);
        assert!(join(&pairing, &ticket.secret, "Ann", None).is_err());
        assert!(!pairing.jam_admits("k") && !pairing.jam_proves(ticket.secret.as_bytes()));
        pairing.command(PairingCommand::StartJam).unwrap();
        assert_ne!(secret(&pairing), ticket.secret);
        assert!(join(&pairing, &ticket.secret, "Ann", None).is_err());
    }

    /// The notify fired: a permit is waiting.
    fn tokio_test_closed(close: &Notify) {
        let notified = close.notified();
        tokio::pin!(notified);
        assert!(notified.enable(), "the connection wasn't told to close");
    }

    /// The LAN is open for the session only: the saved switch stays.
    #[test]
    fn a_jam_opens_the_lan_while_it_lasts() {
        let dir = std::env::temp_dir().join(format!("motif-jam-lan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pairing = Pairing::open(&dir).unwrap();
        assert!(!pairing.lan_wanted().0);
        pairing.command(PairingCommand::StartJam).unwrap();
        assert!(pairing.lan_wanted().0);
        assert!(
            !pairing.subscribe().borrow().lan.allowed,
            "the switch is untouched"
        );
        assert!(
            !Pairing::open(&dir)
                .unwrap()
                .subscribe()
                .borrow()
                .lan
                .allowed
        );
        pairing.command(PairingCommand::EndJam).unwrap();
        assert!(!pairing.lan_wanted().0, "ending closes it again");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_33rd_guest_is_refused_with_a_reason() {
        let pairing = started();
        let secret = secret(&pairing);
        for n in 0..GUESTS {
            join(&pairing, &secret, &format!("Guest {n}"), None).unwrap();
        }
        let refused = join(&pairing, &secret, "One more", None).unwrap_err();
        assert!(refused.contains("full"), "{refused}");
    }

    #[test]
    fn a_guest_leaves_with_its_last_connection() {
        let pairing = started();
        let secret = secret(&pairing);
        let joined = join(&pairing, &secret, "Ann", None).unwrap();
        let (a, _) = pairing.jam_connected(joined.guest).unwrap();
        let (b, _) = pairing.jam_connected(joined.guest).unwrap();
        pairing.jam_disconnected(joined.guest, a);
        assert!(pairing.jam_guest(&joined.token).is_some());
        pairing.jam_disconnected(joined.guest, b);
        assert_eq!(pairing.jam_guest(&joined.token), None);
        assert!(jam(&pairing).session.unwrap().guests.is_empty());
        assert!(pairing.jam_connected(joined.guest).is_none());
    }

    #[test]
    fn kicked_guests_go_now_and_blocked_keys_stay_out() {
        let pairing = started();
        let secret = secret(&pairing);
        let ann = join(&pairing, &secret, "Ann", None).unwrap();
        let (_, close) = pairing.jam_connected(ann.guest).unwrap();
        pairing
            .command(PairingCommand::KickGuest { guest: ann.guest })
            .unwrap();
        tokio_test_closed(&close);
        assert_eq!(pairing.jam_guest(&ann.token), None);
        assert!(
            pairing
                .command(PairingCommand::KickGuest { guest: ann.guest })
                .is_err()
        );
        // Kicked, not blocked: may join again.
        join(&pairing, &secret, "Ann", None).unwrap();

        let bob = join(&pairing, &secret, "Bob", Some("bobkey")).unwrap();
        pairing
            .command(PairingCommand::BlockGuest { guest: bob.guest })
            .unwrap();
        assert_eq!(pairing.jam_guest(&bob.token), None);
        assert!(!pairing.jam_admits("bobkey"));
        let refused = join(&pairing, &secret, "Bob", Some("bobkey")).unwrap_err();
        assert!(refused.contains("blocked"), "{refused}");
        // In the next session too, till unblocked.
        pairing.command(PairingCommand::EndJam).unwrap();
        pairing.command(PairingCommand::StartJam).unwrap();
        let secret = super::tests::secret(&pairing);
        assert!(join(&pairing, &secret, "Bob", Some("bobkey")).is_err());
        let known = jam(&pairing).known;
        assert_eq!(
            known,
            [KnownGuest {
                key: "bobkey".into(),
                name: "Bob".into(),
                blocked: true
            }]
        );
        pairing
            .command(PairingCommand::UnblockGuest {
                key: "bobkey".into(),
            })
            .unwrap();
        join(&pairing, &secret, "Bob", Some("bobkey")).unwrap();
    }

    #[test]
    fn app_guests_are_remembered_by_key_and_take_their_own_place_again() {
        let dir = std::env::temp_dir().join(format!("motif-jam-known-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pairing = Pairing::open(&dir).unwrap();
        pairing.command(PairingCommand::StartJam).unwrap();
        let secret = secret(&pairing);
        let first = join(&pairing, &secret, "Ann's phone", Some("annkey")).unwrap();
        let again = join(&pairing, &secret, "Ann", Some("annkey")).unwrap();
        assert_eq!(
            pairing.jam_guest(&first.token),
            None,
            "the retry replaced it"
        );
        assert!(pairing.jam_guest(&again.token).is_some());
        assert_eq!(jam(&pairing).session.unwrap().guests.len(), 1);
        drop(pairing);
        let known = jam(&Pairing::open(&dir).unwrap()).known;
        assert_eq!(
            known,
            [KnownGuest {
                key: "annkey".into(),
                name: "Ann".into(),
                blocked: false
            }]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_ticket_has_no_trailing_dot_on_the_relay() {
        assert_eq!(
            reachable_relay("https://euc1-1.relay.n0.iroh.link./"),
            "https://euc1-1.relay.n0.iroh.link/"
        );
        assert_eq!(
            reachable_relay("https://relay.example.com"),
            "https://relay.example.com"
        );
    }
}
