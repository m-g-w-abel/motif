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
    collections::{BTreeSet, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};

use net::Connection;
use protocol::{
    Command, JamAdded, JamCommand, JamGuest, JamJoin, JamJoined, JamOptions, JamRules, JamSession,
    JamTicket, KnownGuest, PendingAdd, QueueItem, SkipVotes, TrackRef,
};
use tokio::sync::{Notify, mpsc};

use crate::{AppState, Pairing, Who, tunnel};

/// Guests at once; the next is refused.
pub(crate) const GUESTS: usize = 32;
/// How long a guest that joined may take to connect before its place goes.
const JOIN_GRACE: Duration = Duration::from_secs(60);
/// How long a stream may take to prove the secret.
const PROOF_WAIT: Duration = Duration::from_secs(10);
/// The secret, hex, as every jam stream starts.
const PROOF_LEN: usize = 32;
/// The close code of a jam connection that is no longer in the jam.
const GONE: u32 = 4;

/// Tracks in one add.
const ADD_TRACKS: usize = 100;
/// Adds one guest may have waiting for approval.
const PENDING_PER_GUEST: usize = 20;
/// Client ids remembered, to make retries no-ops.
const SEEN: usize = 256;

/// Who adds to and votes in a jam: the host, or a guest by id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Member {
    Host,
    Guest(u32),
}

/// The jam's rules over the host's real queue, as a pure state machine:
/// the queue and who may vote come in as arguments, what to do with the
/// engine goes out. The engine knows none of it. Entries nobody here
/// claimed (queued before the session, or by the host's own commands) are
/// the host's.
#[derive(Default)]
pub(crate) struct Rules {
    pub(crate) options: JamOptions,
    /// Upcoming entries guests added; the host's are the rest.
    added: HashMap<u64, (u32, String)>,
    pending: Vec<Pending>,
    next_pending: u32,
    /// `(member, client id)` of adds handled, oldest first.
    seen: Vec<(Member, u64)>,
    /// Who voted to skip which entry.
    votes: Option<(u64, BTreeSet<Member>)>,
}

struct Pending {
    id: u32,
    guest: u32,
    name: String,
    tracks: Vec<TrackRef>,
}

/// What to do with an add.
#[derive(Debug, PartialEq)]
pub(crate) enum Submit {
    /// Handled already.
    Repeat,
    /// Waits for the host.
    Held,
    /// Queue these now.
    Place(Vec<TrackRef>),
}

impl Rules {
    fn owner(&self, item: u64) -> Member {
        self.added
            .get(&item)
            .map_or(Member::Host, |(guest, _)| Member::Guest(*guest))
    }

    /// Forgets entries that left the queue.
    pub(crate) fn sync(&mut self, queue: &[u64]) {
        self.added.retain(|id, _| queue.contains(id));
    }

    pub(crate) fn submit(
        &mut self,
        member: Member,
        name: &str,
        client_id: u64,
        tracks: Vec<TrackRef>,
    ) -> Result<Submit, &'static str> {
        if self.seen.contains(&(member, client_id)) {
            return Ok(Submit::Repeat);
        }
        if tracks.is_empty() || tracks.len() > ADD_TRACKS {
            return Err("an add takes 1 to 100 tracks");
        }
        let held = match member {
            Member::Guest(guest) if self.options.approve_adds => Some(guest),
            _ => None,
        };
        if let Some(guest) = held
            && self.pending.iter().filter(|p| p.guest == guest).count() >= PENDING_PER_GUEST
        {
            return Err("too many adds are waiting for the host");
        }
        if self.seen.len() >= SEEN {
            self.seen.remove(0);
        }
        self.seen.push((member, client_id));
        let Some(guest) = held else {
            return Ok(Submit::Place(tracks));
        };
        self.next_pending += 1;
        self.pending.push(Pending {
            id: self.next_pending,
            guest,
            name: name.to_owned(),
            tracks,
        });
        Ok(Submit::Held)
    }

    /// Where `n` successive entries of `member` land in `queue`, each as an
    /// index into the queue with the earlier ones in. An entry goes before
    /// the first one of a later round, a round being the n-th entry of each
    /// member (the host is one): everyone's first, then everyone's second.
    pub(crate) fn plan(&self, member: Member, queue: &[u64], n: usize) -> Vec<usize> {
        let mut order: Vec<Member> = queue.iter().map(|id| self.owner(*id)).collect();
        (0..n)
            .map(|_| {
                let round = order.iter().filter(|m| **m == member).count();
                let mut seen: HashMap<Member, usize> = HashMap::new();
                let at = order
                    .iter()
                    .position(|m| {
                        let n = seen.entry(*m).or_default();
                        *n += 1;
                        *n - 1 > round
                    })
                    .unwrap_or(order.len());
                order.insert(at, member);
                at
            })
            .collect()
    }

    /// Records that `guest` added these entries.
    pub(crate) fn claim(&mut self, member: Member, name: &str, items: &[u64]) {
        if let Member::Guest(guest) = member {
            for item in items {
                self.added.insert(*item, (guest, name.to_owned()));
            }
        }
    }

    pub(crate) fn approve(&mut self, pending: u32) -> Option<(Member, String, Vec<TrackRef>)> {
        let at = self.pending.iter().position(|p| p.id == pending)?;
        let p = self.pending.remove(at);
        Some((Member::Guest(p.guest), p.name, p.tracks))
    }

    /// Drops a waiting add; a guest may drop only its own.
    pub(crate) fn deny(&mut self, by: Member, pending: u32) -> Result<(), &'static str> {
        let Some(at) = self.pending.iter().position(|p| p.id == pending) else {
            return Ok(());
        };
        if by != Member::Host && by != Member::Guest(self.pending[at].guest) {
            return Err("that add isn't yours");
        }
        self.pending.remove(at);
        Ok(())
    }

    /// Whether `member` may remove this entry itself: its own, not the
    /// host's or another guest's.
    pub(crate) fn owns(&self, member: Member, item: u64) -> bool {
        member != Member::Host && self.owner(item) == member
    }

    /// A guest left: what waits for approval goes, what is queued stays.
    pub(crate) fn left(&mut self, guest: u32) {
        self.pending.retain(|p| p.guest != guest);
    }

    /// Votes that skip an entry with `voters` able to vote.
    pub(crate) fn needed(&self, voters: usize) -> u32 {
        let voters = voters.max(1) as u32;
        match self.options.skip_votes {
            Some(n) => n.clamp(1, voters),
            None => voters.div_ceil(2),
        }
    }

    /// Counts `member`'s vote to skip `item`, once.
    pub(crate) fn vote(&mut self, member: Member, item: u64) {
        match &mut self.votes {
            Some((at, who)) if *at == item => {
                who.insert(member);
            }
            votes => *votes = Some((item, BTreeSet::from([member]))),
        }
    }

    /// Votes for `item` from those who can still vote.
    fn votes_for(&self, item: u64, voters: &[Member]) -> u32 {
        match &self.votes {
            Some((at, who)) if *at == item => {
                who.iter().filter(|m| voters.contains(m)).count() as u32
            }
            _ => 0,
        }
    }

    /// Whether the votes skip `item` now (asked again as guests come and
    /// go); they are spent if so, so the skip happens once.
    pub(crate) fn take_skip(&mut self, item: u64, voters: &[Member]) -> bool {
        let votes = self.votes_for(item, voters);
        let due = self.options.vote_skip && votes > 0 && votes >= self.needed(voters.len());
        if due {
            self.votes = None;
        }
        due
    }

    fn view(&self, voters: &[Member], only: Option<u32>) -> JamRules {
        let mut added: Vec<_> = self
            .added
            .iter()
            .map(|(item, (guest, name))| JamAdded {
                item: *item,
                guest: *guest,
                name: name.clone(),
            })
            .collect();
        added.sort_by_key(|a| a.item);
        JamRules {
            options: self.options,
            added,
            pending: self
                .pending
                .iter()
                .filter(|p| only.is_none_or(|g| g == p.guest))
                .map(|p| PendingAdd {
                    id: p.id,
                    guest: p.guest,
                    name: p.name.clone(),
                    tracks: p.tracks.clone(),
                })
                .collect(),
            skip: self
                .votes
                .as_ref()
                .filter(|_| self.options.vote_skip)
                .map(|(item, _)| SkipVotes {
                    item: *item,
                    votes: self.votes_for(*item, voters),
                    needed: self.needed(voters.len()),
                }),
        }
    }
}

/// The session open now. Kept in memory only: it ends with the engine.
pub(crate) struct Session {
    pub(crate) rules: Rules,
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
            rules: Rules::default(),
            secret: crate::pairing::jam_secret(),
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
        // Its own place again while still in: rejoining with its token (a
        // retry), or the same device (its page and its engine playing
        // along are one guest, #334), whose connections stay.
        let mine = |g: &Guest| {
            join.token.as_ref() == Some(&g.token) || (key.is_some() && g.key.as_deref() == key)
        };
        let name = crate::pairing::clean_name(&join.name);
        if let Some(guest) = self.guests.iter_mut().find(|g| mine(g)) {
            if guest.key.is_none() {
                guest.key = key.map(str::to_owned);
            }
            remember(known, key, &name);
            guest.name = name;
            return Ok(JamJoined {
                token: guest.token.clone(),
                guest: guest.id,
            });
        }
        let now = Instant::now();
        self.guests
            .retain(|g| !g.sockets.is_empty() || now - g.joined < JOIN_GRACE);
        if self.guests.len() >= GUESTS {
            return Err("the jam is full (32 guests)");
        }
        remember(known, key, &name);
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
        self.rules.left(gone.id);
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

    /// Whether the guest with `key` reaches this engine through the relay.
    pub(crate) fn relayed(&self, key: &str) -> bool {
        self.conns
            .iter()
            .any(|c| net::key(c) == key && net::reach(c) == protocol::Reach::Relayed)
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
            let gone = self.guests.remove(at);
            self.rules.left(gone.id);
        }
        left
    }

    /// The guests' names and the rules, for one of them; `None` if it isn't
    /// in the jam.
    pub(crate) fn names(&self, guest: u32) -> Option<(Vec<String>, JamRules)> {
        self.guests.iter().find(|g| g.id == guest)?;
        let names = self.guests.iter().map(|g| g.name.clone()).collect();
        Some((names, self.rules.view(&self.voters(), Some(guest))))
    }

    /// Who can vote: the host and every guest.
    pub(crate) fn voters(&self) -> Vec<Member> {
        let guests = self.guests.iter().map(|g| Member::Guest(g.id));
        std::iter::once(Member::Host).chain(guests).collect()
    }

    /// The member's name; `None` if it is a guest that left.
    pub(crate) fn name_of(&self, member: Member, host: &str) -> Option<String> {
        match member {
            Member::Host => Some(host.to_owned()),
            Member::Guest(id) => Some(self.guests.iter().find(|g| g.id == id)?.name.clone()),
        }
    }

    /// The host's view, with a ticket for where the engine is now: its key,
    /// its iroh addresses `net` (while the endpoint runs) and `lan`.
    pub(crate) fn state(
        &self,
        engine_key: &str,
        net: Option<net::PeerAddr>,
        lan: &[std::net::SocketAddr],
        listeners: &[(u32, Option<String>, bool)],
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
                    listening: g
                        .sockets
                        .iter()
                        .any(|(s, _)| listeners.iter().any(|(c, ..)| c == s)),
                })
                .collect(),
            rules: self.rules.view(&self.voters(), None),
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

/// Remembers the app guest with `key` under `name`.
fn remember(known: &mut Vec<KnownGuest>, key: Option<&str>, name: &str) {
    let Some(key) = key else { return };
    match known.iter_mut().find(|k| k.key == key) {
        Some(k) => name.clone_into(&mut k.name),
        None => known.push(KnownGuest {
            key: key.to_owned(),
            name: name.to_owned(),
            blocked: false,
        }),
    }
}

/// Blocks or unblocks a known guest's key.
pub(crate) fn block(known: &mut [KnownGuest], key: &str, blocked: bool) {
    if let Some(guest) = known.iter_mut().find(|k| k.key == key) {
        guest.blocked = blocked;
    }
}

/// Applies a jam command from the host or a guest: the rules decide, the
/// engine gets plain queue commands.
pub(crate) async fn run(state: &AppState, who: &Who, command: JamCommand) -> Result<(), String> {
    let member = match who {
        Who::Guest(guest) => Member::Guest(*guest),
        _ => Member::Host,
    };
    let pairing = &state.pairing;
    let host = pairing.engine_name();
    let name = pairing
        .with_jam(|s| s.name_of(member, &host))?
        .ok_or("not in the jam")?;
    let host_only = |what: &str| match member {
        Member::Host => Ok(()),
        Member::Guest(_) => Err(format!("only the host {what}")),
    };
    match command {
        JamCommand::Add { client_id, tracks } => {
            unreachable_song(state, &tracks)?;
            let add = pairing.with_jam(|s| s.rules.submit(member, &name, client_id, tracks))??;
            if let Submit::Place(tracks) = add {
                place(state, member, &name, tracks).await?;
            }
        }
        JamCommand::Withdraw { pending } => {
            pairing.with_jam(|s| s.rules.deny(member, pending))??;
        }
        JamCommand::RemoveOwn { item_id } => {
            if !pairing.with_jam(|s| s.rules.owns(member, item_id))? {
                return Err("only the host removes other people's songs".into());
            }
            // Gone already: a retry.
            let _ = state.live.send(Command::RemoveItem { item_id }).await;
        }
        JamCommand::VoteSkip { item_id } => {
            // Not playing any more: it was skipped, maybe by this very vote.
            if state.engine.state().current.map(|c| c.id) != Some(item_id) {
                return Ok(());
            }
            let due = pairing.with_jam(|s| {
                if !s.rules.options.vote_skip {
                    return Err("voting to skip is off");
                }
                s.rules.vote(member, item_id);
                let voters = s.voters();
                Ok(s.rules.take_skip(item_id, &voters))
            })??;
            if due {
                skip(state).await?;
            }
        }
        JamCommand::SetOptions { options } => {
            host_only("changes the rules")?;
            pairing.with_jam(|s| s.rules.options = options)?;
            settle(state).await;
        }
        JamCommand::Approve { pending } => {
            host_only("approves adds")?;
            // Taken once: a retry finds nothing.
            if let Some((member, name, tracks)) = pairing.with_jam(|s| s.rules.approve(pending))? {
                place(state, member, &name, tracks).await?;
            }
        }
        JamCommand::Deny { pending } => {
            host_only("denies adds")?;
            pairing.with_jam(|s| s.rules.deny(Member::Host, pending))??;
        }
    }
    Ok(())
}

/// Refuses songs held only on linked engines that can't be reached now,
/// saying where they are (#351): the host couldn't play them.
fn unreachable_song(state: &AppState, tracks: &[TrackRef]) -> Result<(), String> {
    for track in tracks {
        let Some((key, _)) = track
            .id
            .strip_prefix("remote:")
            .and_then(|r| r.split_once(':'))
        else {
            continue;
        };
        let copies = state
            .library
            .as_ref()
            .map(|l| l.copies(track))
            .unwrap_or_default();
        let mut keys: Vec<_> = copies.into_iter().map(|(key, _)| key).collect();
        if keys.is_empty() {
            keys.push(key.to_owned());
        }
        if let Some(away) = state.pairing.cant_reach(&keys) {
            let title = track.title.as_deref().unwrap_or("This song");
            return Err(format!(
                "“{title}” is on {away}, which can’t be reached now"
            ));
        }
    }
    Ok(())
}

async fn skip(state: &AppState) -> Result<(), String> {
    state
        .live
        .send(Command::Next)
        .await
        .map_err(|e| e.to_string())
}

/// Skips the playing song if the votes now do: guests leaving or the
/// threshold changing can make them enough.
pub(crate) async fn settle(state: &AppState) {
    let Some(item) = state.engine.state().current.map(|c| c.id) else {
        return;
    };
    let due = state.pairing.with_jam(|s| {
        let voters = s.voters();
        s.rules.take_skip(item, &voters)
    });
    if due == Ok(true) {
        let _ = skip(state).await;
    }
}

/// Queues `tracks` for `member` at its round-robin places.
async fn place(
    state: &AppState,
    member: Member,
    name: &str,
    tracks: Vec<TrackRef>,
) -> Result<(), String> {
    // One add at a time: which new entries are whose is told by comparing
    // the queue before and after.
    let _turn = state.jam_turn.lock().await;
    let mut queue = state.engine.subscribe_queue();
    let ids = |queue: &[QueueItem]| queue.iter().map(|i| i.id).collect::<Vec<_>>();
    let before = ids(&queue.borrow_and_update());
    state.pairing.with_jam(|s| s.rules.sync(&before))?;
    state
        .live
        .send(Command::Enqueue { tracks })
        .await
        .map_err(|e| e.to_string())?;
    // shortcut: waits up to 1 s for the engine to publish the queue; an add the engine plays at once (nothing was playing) changes nothing it publishes, and a host add in this gap counts as the guest's. Have the engine return the new ids if that matters.
    let _ = tokio::time::timeout(Duration::from_secs(1), queue.changed()).await;
    let fresh: Vec<u64> = ids(&queue.borrow())
        .into_iter()
        .filter(|id| !before.contains(id))
        .collect();
    let places = state.pairing.with_jam(|s| {
        s.rules.claim(member, name, &fresh);
        s.rules.plan(member, &before, fresh.len())
    })?;
    for (item_id, at) in fresh.into_iter().zip(places) {
        // Out of range if the queue moved on meanwhile: it stays where it is.
        let to = at as u32;
        let _ = state.live.send(Command::MoveItem { item_id, to }).await;
    }
    Ok(())
}

/// How long a guest's iroh connection outlives its leaving the jam: its
/// WebSocket's close (kicked, ended) goes out on it first. Closed at once,
/// the guest saw only a dropped connection and redialled for ever (#352).
pub(crate) const LINGER: std::time::Duration = std::time::Duration::from_secs(2);

/// Closes a jam connection that is no longer in the jam, after [`LINGER`].
pub(crate) fn ended(conn: &Connection) {
    let close = |conn: &Connection| conn.close(GONE.into(), b"not in the jam");
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) => {
            let conn = conn.clone();
            runtime.spawn(async move {
                tokio::time::sleep(LINGER).await;
                close(&conn);
            });
        }
        // Only the unit tests change sessions outside the runtime.
        Err(_) => close(conn),
    }
}

/// `url` without the trailing dot of its host name, which iroh's default
/// relays have and WebKit can't reach (#328).
pub(crate) fn reachable_relay(url: &str) -> String {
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
    use crate::LanNetwork;
    use Member::{Guest as G, Host as H};
    use protocol::{JamState, PairingCommand};

    /// A queue the rules arrange, as the engine would hold it.
    #[derive(Default)]
    struct Sim {
        rules: Rules,
        queue: Vec<u64>,
        next: u64,
        client: u64,
    }

    impl Sim {
        fn tracks(n: usize) -> Vec<TrackRef> {
            vec![TrackRef::default(); n]
        }

        /// What the server does with a guest's add, once placed.
        fn place(&mut self, member: Member, n: usize) {
            self.rules.sync(&self.queue);
            let fresh: Vec<u64> = (0..n as u64).map(|i| self.next + i).collect();
            self.next += n as u64;
            self.rules.claim(member, "x", &fresh);
            for (id, at) in fresh.iter().zip(self.rules.plan(member, &self.queue, n)) {
                self.queue.insert(at, *id);
            }
        }

        fn add(&mut self, member: Member, n: usize) -> Submit {
            self.client += 1;
            let sub = self.rules.submit(member, "x", self.client, Self::tracks(n));
            let sub = sub.unwrap();
            if sub != Submit::Held {
                self.place(member, n);
            }
            sub
        }

        /// The host's own queue commands: nobody claims these.
        fn host_queues(&mut self, n: usize) {
            for _ in 0..n {
                self.queue.push(self.next);
                self.next += 1;
            }
        }

        fn owners(&self) -> Vec<Member> {
            self.queue.iter().map(|i| self.rules.owner(*i)).collect()
        }
    }

    #[test]
    fn adds_go_round_robin_by_guest_with_the_host_as_one() {
        let mut jam = Sim::default();
        jam.host_queues(3); // before the session: the host's
        jam.add(G(1), 1);
        // After the host's first entry, before its second.
        assert_eq!(jam.owners(), [H, G(1), H, H]);
        jam.add(G(2), 1);
        jam.add(G(3), 1);
        assert_eq!(jam.owners(), [H, G(1), G(2), G(3), H, H]);
        // A second song from Ann waits for the next round; Bob's too.
        jam.add(G(1), 2);
        assert_eq!(jam.owners(), [H, G(1), G(2), G(3), H, G(1), H, G(1)]);
        jam.add(G(2), 1);
        assert_eq!(jam.owners(), [H, G(1), G(2), G(3), H, G(1), G(2), H, G(1)]);
        // The host adding outside the jam goes last, and counts as the host's.
        jam.host_queues(1);
        assert_eq!(jam.owners().last(), Some(&H));
        // The host adding through the jam takes its place in the rounds.
        jam.add(H, 1);
        assert_eq!(jam.owners().iter().filter(|m| **m == H).count(), 5);
        // Songs play off the front; a late guest still gets a place in the
        // first round that is left.
        jam.queue.drain(..4);
        assert_eq!(jam.owners(), [H, G(1), G(2), H, G(1), H, H]);
        jam.add(G(4), 1);
        assert_eq!(jam.owners()[..4], [H, G(1), G(2), G(4)]);
    }

    #[test]
    fn a_guest_leaving_keeps_its_songs_but_not_its_waiting_adds() {
        let mut jam = Sim::default();
        jam.rules.options.approve_adds = true;
        jam.add(G(1), 1);
        jam.rules.options.approve_adds = false;
        jam.add(G(1), 2);
        jam.add(G(2), 1);
        jam.rules.options.approve_adds = true;
        assert_eq!(jam.add(G(1), 1), Submit::Held);
        let before = jam.queue.clone();
        jam.rules.left(1);
        assert_eq!(jam.queue, before);
        assert_eq!(
            jam.rules.owner(jam.queue[0]),
            G(1),
            "its entries are still its"
        );
        assert!(jam.rules.view(&[H], None).pending.is_empty());
        assert!(jam.rules.approve(1).is_none(), "nothing left to approve");
        // Its entries still count in the rounds: Bob goes after them.
        jam.rules.options.approve_adds = false;
        let owners = jam.owners();
        jam.add(G(2), 1);
        assert_eq!(jam.owners().len(), owners.len() + 1);
    }

    #[test]
    fn adds_wait_for_approval_only_while_that_option_is_on() {
        let mut rules = Rules::default();
        let add = |rules: &mut Rules, member, client| {
            rules.submit(member, "Ann", client, Sim::tracks(2)).unwrap()
        };
        assert!(matches!(add(&mut rules, G(1), 1), Submit::Place(t) if t.len() == 2));
        rules.options.approve_adds = true;
        assert_eq!(add(&mut rules, G(1), 2), Submit::Held);
        assert!(
            matches!(add(&mut rules, H, 3), Submit::Place(_)),
            "the host needs no approval"
        );
        let pending = rules.view(&[H, G(1)], None).pending;
        assert_eq!((pending.len(), pending[0].guest), (1, 1));
        // Another guest's view of its own adds only.
        assert!(rules.view(&[H, G(1)], Some(2)).pending.is_empty());
        let (member, _, tracks) = rules.approve(pending[0].id).unwrap();
        assert_eq!((member, tracks.len()), (G(1), 2));
        // Turning it off lets adds straight through again.
        assert_eq!(add(&mut rules, G(1), 4), Submit::Held);
        rules.options.approve_adds = false;
        assert!(matches!(add(&mut rules, G(1), 5), Submit::Place(_)));
        // Denying and withdrawing: the owner's or the host's only.
        assert_eq!(rules.view(&[H], None).pending.len(), 1);
        let id = rules.view(&[H], None).pending[0].id;
        assert!(rules.deny(G(2), id).is_err());
        rules.deny(G(1), id).unwrap();
        assert!(rules.view(&[H], None).pending.is_empty());
    }

    #[test]
    fn repeated_commands_change_nothing() {
        let mut rules = Rules::default();
        let again = |rules: &mut Rules, client| rules.submit(G(1), "Ann", client, Sim::tracks(1));
        assert!(matches!(again(&mut rules, 7), Ok(Submit::Place(_))));
        assert_eq!(again(&mut rules, 7), Ok(Submit::Repeat));
        // The same client id from another guest is another add.
        assert!(matches!(
            rules.submit(G(2), "Bob", 7, Sim::tracks(1)),
            Ok(Submit::Place(_))
        ));
        rules.options.approve_adds = true;
        assert_eq!(again(&mut rules, 8), Ok(Submit::Held));
        assert_eq!(again(&mut rules, 8), Ok(Submit::Repeat));
        assert_eq!(rules.view(&[H], None).pending.len(), 1, "held once");
        let id = rules.view(&[H], None).pending[0].id;
        assert!(rules.approve(id).is_some());
        assert!(rules.approve(id).is_none());
        rules.deny(H, id).unwrap();
        // A vote counts once per voter and entry.
        rules.options.vote_skip = true;
        let voters = [H, G(1), G(2), G(3)];
        rules.vote(G(1), 5);
        rules.vote(G(1), 5);
        assert_eq!(rules.view(&voters, None).skip.unwrap().votes, 1);
        assert!(!rules.take_skip(5, &voters));
        // Bad adds are refused.
        assert!(rules.submit(G(1), "Ann", 9, vec![]).is_err());
        assert!(rules.submit(G(1), "Ann", 9, Sim::tracks(101)).is_err());
    }

    #[test]
    fn votes_skip_at_half_of_those_here_and_follow_guests_coming_and_going() {
        let mut rules = Rules::default();
        // Off by default: votes skip nothing.
        rules.vote(G(1), 5);
        assert!(!rules.take_skip(5, &[H, G(1)]));
        rules.options.vote_skip = true;
        // Host and 3 guests: 4 can vote, half is 2.
        let four = [H, G(1), G(2), G(3)];
        assert_eq!(rules.needed(4), 2);
        assert!(!rules.take_skip(5, &four), "one vote of two");
        rules.vote(G(2), 5);
        // A guest leaves; 3 can vote, half rounds up to 2: still two.
        assert_eq!(rules.needed(3), 2);
        // A voter leaving takes its vote: one vote left.
        assert!(!rules.take_skip(5, &[H, G(1), G(3)]));
        // Two guests, the host: 3 voters, needs 2; both here, due now.
        assert!(rules.take_skip(5, &[H, G(1), G(2)]));
        assert!(!rules.take_skip(5, &[H, G(1), G(2)]), "spent: skips once");
        // Votes are for one entry: the next song starts at none.
        rules.vote(G(1), 6);
        assert!(!rules.take_skip(7, &[H, G(1)]));
        // Alone with the host, one guest's vote is half of two.
        assert!(rules.take_skip(6, &[H, G(1)]));
        // A fixed threshold, never above those who can vote or below one.
        rules.options.skip_votes = Some(3);
        assert_eq!(rules.needed(10), 3);
        assert_eq!(rules.needed(2), 2);
        rules.options.skip_votes = Some(0);
        assert_eq!(rules.needed(10), 1);
        // The host's vote counts.
        rules.options.skip_votes = None;
        rules.vote(H, 8);
        assert!(rules.take_skip(8, &[H, G(1)]));
    }

    #[test]
    fn guests_remove_their_own_songs_only() {
        let mut jam = Sim::default();
        jam.host_queues(1);
        jam.add(G(1), 1);
        let (host_song, ann_song) = (jam.queue[0], jam.queue[1]);
        assert!(jam.rules.owns(G(1), ann_song));
        assert!(!jam.rules.owns(G(2), ann_song));
        assert!(!jam.rules.owns(G(1), host_song));
        assert!(
            !jam.rules.owns(H, host_song),
            "the host has the queue commands"
        );
    }

    #[test]
    fn a_session_counts_the_host_and_every_guest_as_voters() {
        let mut session = Session::new();
        let mut known = Vec::new();
        let join = |s: &mut Session, k: &mut Vec<KnownGuest>, name: &str| {
            let join = JamJoin {
                secret: s.secret.clone(),
                name: name.into(),
                token: None,
            };
            s.join(k, &join, None).unwrap().guest
        };
        let (a, b) = (
            join(&mut session, &mut known, "Ann"),
            join(&mut session, &mut known, "Bob"),
        );
        assert_eq!(session.voters(), [H, G(a), G(b)]);
        session.rules.options.approve_adds = true;
        session
            .rules
            .submit(G(a), "Ann", 1, Sim::tracks(1))
            .unwrap();
        session.kick(a).unwrap();
        assert_eq!(session.voters(), [H, G(b)]);
        assert!(
            session
                .rules
                .view(&session.voters(), None)
                .pending
                .is_empty()
        );
        assert_eq!(session.name_of(G(a), "Host"), None);
        assert_eq!(session.name_of(G(b), "Host").as_deref(), Some("Bob"));
    }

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
            token: None,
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
        assert_eq!(ticket.secret.len(), 32, "16 bytes as hex: links stay short");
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
                key: None,
                listening: false,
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

    /// A guest rejoining with its token (its connection dropped as it
    /// changed networks) takes its own place again while it is still in,
    /// so retries leave no extra guests and its songs stay its own.
    #[test]
    fn a_guest_rejoining_with_its_token_keeps_its_place() {
        let pairing = started();
        let secret = secret(&pairing);
        let first = join(&pairing, &secret, "Ann", None).unwrap();
        let again = |token: &str| {
            let join = JamJoin {
                secret: secret.clone(),
                name: "Ann".into(),
                token: Some(token.into()),
            };
            pairing.jam_join(&join, None)
        };
        assert_eq!(again(&first.token).unwrap(), first);
        assert_eq!(again(&first.token).unwrap(), first, "a retry");
        assert_eq!(jam(&pairing).session.unwrap().guests.len(), 1);
        // A token no longer in the jam joins anew.
        let other = again("gone").unwrap();
        assert_ne!(other.guest, first.guest);
        assert_eq!(jam(&pairing).session.unwrap().guests.len(), 2);
        // Still only with the secret.
        let join = JamJoin {
            secret: "guess".into(),
            name: "Ann".into(),
            token: Some(first.token.clone()),
        };
        assert!(pairing.jam_join(&join, None).is_err());
    }

    /// An app's page and its engine playing along share the device key
    /// (#334): they are one guest, and neither drops the other's
    /// connections. A page that joined on the LAN (no key) and the engine
    /// joining with its token are one too, found by the key from then on.
    #[test]
    fn one_device_key_is_one_guest() {
        let pairing = started();
        let secret = secret(&pairing);
        let page = join(&pairing, &secret, "Ann", Some("annkey")).unwrap();
        let (_, page_socket) = pairing.jam_connected(page.guest).unwrap();
        let engine = join(&pairing, &secret, "Ann", Some("annkey")).unwrap();
        assert_eq!(engine, page);
        let notified = page_socket.notified();
        tokio::pin!(notified);
        assert!(!notified.enable(), "the page's connection was dropped");

        let lan = join(&pairing, &secret, "Bob", None).unwrap();
        let with_token = JamJoin {
            secret: secret.clone(),
            name: "Bob".into(),
            token: Some(lan.token.clone()),
        };
        assert_eq!(
            pairing.jam_join(&with_token, Some("bobkey")),
            Ok(lan.clone())
        );
        assert_eq!(join(&pairing, &secret, "Bob", Some("bobkey")), Ok(lan));
        assert_eq!(jam(&pairing).session.unwrap().guests.len(), 2);
    }

    /// The notify fired: a permit is waiting.
    fn tokio_test_closed(close: &Notify) {
        let notified = close.notified();
        tokio::pin!(notified);
        assert!(notified.enable(), "the connection wasn't told to close");
    }

    /// A phone opens the LAN for a jam only on a trusted Wi-Fi (#354), told by its shell; leaving it closes it.
    #[test]
    fn a_jam_opens_the_lan_only_on_a_trusted_network() {
        let pairing = Pairing::in_memory();
        pairing.set_lan_network(LanNetwork::Untrusted);
        pairing.command(PairingCommand::StartJam).unwrap();
        assert!(!pairing.lan_wanted().0, "an untrusted network");
        pairing.set_lan_network(LanNetwork::Trusted {
            interface: "wlan0".into(),
        });
        assert!(pairing.lan_wanted().0, "a trusted one");
        let mut states = pairing.subscribe();
        states.mark_unchanged();
        pairing.set_lan_network(LanNetwork::Untrusted);
        assert!(!pairing.lan_wanted().0, "left it");
        assert!(states.has_changed().unwrap(), "the listener hears of it");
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
        assert_eq!(again, first, "the retry took its place, renamed");
        let guests = jam(&pairing).session.unwrap().guests;
        assert_eq!((guests.len(), guests[0].name.as_str()), (1, "Ann"));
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
