//! Who may use this engine: its identity, the paired devices with their
//! scopes and token hashes, one-time pairing codes and approval, and the
//! clients connected now, and how linked engines are reached over iroh
//! (their address book, the relay settings). Kept in the data directory
//! (`identity.key`, `pairing.json`).

use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use axum::http::StatusCode;
use ed25519_dalek::{SigningKey, VerifyingKey};
use protocol::{
    Connection, JamJoin, JamJoined, JamState, LanState, LinkState, LinkedEngine, Listening,
    MpdState, NetState, PairRequest, Paired, PairedDevice, PairingAction, PairingCode,
    PairingCommand, PairingLogEntry, PairingState, PendingDevice, Preset, Qualities, Quality,
    QualityFor, Reach, Scope,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, oneshot, watch};

/// How long a pairing code works.
const CODE_TTL_MS: u64 = 5 * 60 * 1000;
/// How long a redeemed code waits for the host's approval.
const APPROVAL_WAIT: Duration = Duration::from_secs(5 * 60);
const LOG_CAP: usize = 100;
const NAME_CAP: usize = 64;
/// Direct addresses kept per linked engine; the newest first.
const ADDRESS_CAP: usize = 8;
/// No 0/O or 1/I to mistype; 8 of them make 40 bits, too many to guess in a
/// code's lifetime.
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// A client's identity: this machine, or a paired device by id.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Who {
    Local,
    Device(String),
    /// A jam guest ([`protocol::JamGuest::id`]).
    Guest(u32),
}

#[derive(Clone)]
pub struct Pairing(Arc<Shared>);

struct Shared {
    /// `pairing.json`, or `None` to keep everything in memory.
    file: Option<PathBuf>,
    engine_key: String,
    /// The identity key's secret half, for the iroh endpoint.
    secret: [u8; 32],
    inner: Mutex<Inner>,
    state: watch::Sender<PairingState>,
    /// Linked engines' tracks fetched here.
    store: crate::files::Store,
}

/// Where the engine may listen on the LAN (#354).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LanNetwork {
    /// Any network: a computer, whose owner chose with the LAN switch.
    Any,
    /// Only on this interface: a phone on a Wi-Fi its user trusts.
    Trusted { interface: String },
    /// Nowhere: a phone on mobile data or an untrusted Wi-Fi.
    Untrusted,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    /// The engine's name, once renamed; else [`Inner::default_name`].
    #[serde(default)]
    name: Option<String>,
    auto_approve: Option<Preset>,
    devices: Vec<Stored>,
    log: Vec<PairingLogEntry>,
    /// The LAN switch, [`LanState::allowed`].
    #[serde(default)]
    lan: bool,
    #[serde(default)]
    mpd: SavedMpd,
    /// The internet switch, [`NetState::internet`].
    #[serde(default = "yes")]
    internet: bool,
    #[serde(default)]
    own_relay: Option<String>,
    #[serde(default)]
    quality: Qualities,
    /// [`NetState::downloads_on_metered`].
    #[serde(default)]
    downloads_on_metered: bool,
    /// [`NetState::full_size_covers`].
    #[serde(default)]
    full_size_covers: bool,
    /// Keys of engines forgotten here that may not know yet, and when: the
    /// endpoint stays up to refuse them once, which tells them to forget
    /// this one, for [`TELL_FOR`] at most.
    #[serde(default)]
    to_tell: HashMap<String, u64>,
    /// App guests of jams, by key.
    #[serde(default)]
    jam_guests: Vec<protocol::KnownGuest>,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            name: None,
            auto_approve: None,
            devices: Vec::new(),
            log: Vec::new(),
            lan: false,
            mpd: SavedMpd::default(),
            internet: true,
            own_relay: None,
            quality: Qualities::default(),
            downloads_on_metered: false,
            full_size_covers: false,
            to_tell: HashMap::new(),
            jam_guests: Vec::new(),
        }
    }
}

fn yes() -> bool {
    true
}

#[derive(Default, Serialize, Deserialize)]
struct SavedMpd {
    enabled: bool,
    /// Plain text: MPD clients send it so anyway.
    password: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(flatten)]
    device: PairedDevice,
    /// `None` for an engine this one paired with ([`Pairing::link`]): it
    /// connects by its key, not a token.
    token_hash: Option<String>,
    /// A linked engine's address book entry: where it was last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    address: Option<net::PeerAddr>,
    /// This machine's token to control that device's engine: pairing is
    /// mutual. From this app ([`Pairing::keep`]) or that engine's
    /// ([`PairingCommand::SetEngineKey`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    /// Where this app reached that engine's server on the LAN (`ip:port`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    addresses: Vec<String>,
    /// A paired browser's iroh key, once it asked to control this engine
    /// from away ([`Pairing::away`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    away: Option<String>,
}

/// An engine this machine's app can control, as its switcher lists it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Controlled {
    /// Its engine key.
    pub id: String,
    pub name: String,
    /// Its server on the LAN (`ip:port`); none: only through the tunnel.
    pub addresses: Vec<String>,
    pub token: String,
}

struct Inner {
    saved: Saved,
    /// Its name until renamed: the computer's, or the phone's model.
    default_name: String,
    code: Option<PairingCode>,
    code_ttl_ms: u64,
    pending: Vec<(PendingDevice, oneshot::Sender<Option<Preset>>)>,
    connections: Vec<(Connection, Arc<Notify>)>,
    next_id: u32,
    /// Where the server listens on the LAN; `None` while it doesn't.
    lan: Option<Vec<SocketAddr>>,
    mpd_port: u16,
    mpd_listening: bool,
    /// How linked engines are reached now, by key; missing is unreachable.
    reach: HashMap<String, Reach>,
    /// Linked engines reached directly on the LAN now, by key.
    on_lan: HashSet<String>,
    iroh_port: Option<u16>,
    /// The iroh endpoint while it runs, for streams from linked engines.
    net: Option<net::Net>,
    /// [`NetState::metered`].
    metered: bool,
    /// Which network the LAN may open on ([`Pairing::set_lan_network`]); not saved.
    network: LanNetwork,
    /// Linked engines that said on meeting that they don't sync with this
    /// one ([`Pairing::syncs_with`]); till then they are taken to.
    sync_off_there: HashSet<String>,
    /// The jam session open now; it ends with the engine.
    jam: Option<crate::jam::Session>,
    /// The key of the jam host this engine's app is a guest of, through its endpoint.
    guesting: Option<String>,
    /// Its guests' connections that listen along (#333): connection id,
    /// key, and whether it came through the relay.
    listeners: Vec<(u32, Option<String>, bool)>,
    /// The songs told to listeners last (library ids), which they may fetch.
    told: VecDeque<i64>,
    /// Another engine's jam this one plays along with (listen.rs).
    listening: Option<crate::listen::Along>,
}

impl Pairing {
    /// Loads the engine's identity and paired devices from `dir`, making a
    /// new identity on first run.
    pub fn open(dir: &Path) -> std::io::Result<Self> {
        let key_file = dir.join("identity.key");
        let secret: [u8; 32] = match std::fs::read(&key_file) {
            Ok(bytes) => bytes.try_into().map_err(|_| {
                std::io::Error::other(format!("{} is not a key", key_file.display()))
            })?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let secret = random();
                replace(&key_file, &secret)?;
                secret
            }
            Err(err) => return Err(err),
        };
        let file = dir.join("pairing.json");
        let saved = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
                // Fails closed: nobody stays paired, the bad file is kept.
                tracing::warn!(%err, "can't read the paired devices, starting over");
                let _ = std::fs::rename(&file, file.with_extension("json.bad"));
                Saved::default()
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(err) => return Err(err),
        };
        Ok(Self::new(Some(file), secret, saved, dir.join("streams")))
    }

    /// A new identity and no paired devices, forgotten on quitting.
    pub fn in_memory() -> Self {
        let secret = random();
        let streams = std::env::temp_dir().join(format!("motif-streams-{}", hex(&secret[..8])));
        Self::new(None, secret, Saved::default(), streams)
    }

    fn new(file: Option<PathBuf>, secret: [u8; 32], mut saved: Saved, streams: PathBuf) -> Self {
        // Full pairings from before Sync existed are Full still.
        for stored in &mut saved.devices {
            let scopes = &mut stored.device.scopes;
            if scopes.contains(&Scope::Pairing) && !scopes.contains(&Scope::Sync) {
                scopes.push(Scope::Sync);
            }
        }
        let engine_key = hex(SigningKey::from_bytes(&secret).verifying_key().as_bytes());
        let pairing = Self(Arc::new(Shared {
            file,
            engine_key: engine_key.clone(),
            secret,
            inner: Mutex::new(Inner {
                saved,
                default_name: default_name(hostname(), &engine_key),
                code: None,
                code_ttl_ms: CODE_TTL_MS,
                pending: Vec::new(),
                connections: Vec::new(),
                next_id: 1,
                lan: None,
                mpd_port: 6600,
                mpd_listening: false,
                reach: HashMap::new(),
                on_lan: HashSet::new(),
                iroh_port: None,
                net: None,
                metered: false,
                // A phone stays off the LAN until its shell finds a trusted Wi-Fi.
                network: if cfg!(target_os = "android") {
                    LanNetwork::Untrusted
                } else {
                    LanNetwork::Any
                },
                sync_off_there: HashSet::new(),
                jam: None,
                guesting: None,
                listeners: Vec::new(),
                told: VecDeque::new(),
                listening: None,
            }),
            state: watch::Sender::new(PairingState::default()),
            store: crate::files::Store::new(streams),
        }));
        pairing.publish(&pairing.lock());
        pairing
    }

    /// The engine's public key (ed25519, hex).
    pub fn engine_key(&self) -> &str {
        &self.0.engine_key
    }

    /// What it's called on the LAN, to its clients and to linked engines.
    pub fn engine_name(&self) -> String {
        self.lock().name()
    }

    /// Names the engine `name` until it is renamed, where the platform
    /// knows better than its hostname (Android: the phone's model).
    pub fn name_by_default(&self, name: &str) {
        let mut inner = self.lock();
        inner.default_name = default_name(Some(name.to_owned()), &self.0.engine_key);
        self.publish(&inner);
    }

    pub(crate) fn secret(&self) -> [u8; 32] {
        self.0.secret
    }

    /// The linked engines' keys and where they were last.
    pub(crate) fn linked(&self) -> Vec<(String, net::PeerAddr)> {
        self.lock()
            .saved
            .devices
            .iter()
            .filter_map(|d| {
                Some((
                    linked_key(d)?.to_owned(),
                    d.address.clone().unwrap_or_default(),
                ))
            })
            .collect()
    }

    /// The name of the linked engine with `key`.
    pub(crate) fn linked_name(&self, key: &str) -> Option<String> {
        let inner = self.lock();
        let linked = inner
            .saved
            .devices
            .iter()
            .find(|d| linked_key(d) == Some(key));
        linked.map(|d| d.device.name.clone())
    }

    /// Whether this engine syncs with the linked engine with `key`: it has
    /// [`Scope::Sync`] (Full) here. Serving it library, files and art needs it.
    pub(crate) fn syncs_here(&self, key: &str) -> bool {
        self.lock()
            .saved
            .devices
            .iter()
            .any(|d| linked_key(d) == Some(key) && d.device.scopes.contains(&Scope::Sync))
    }

    /// Whether the two engines sync: both ways or not at all, so it is Full
    /// on both sides ([`Pairing::syncs_here`], and what it said on meeting).
    pub(crate) fn syncs_with(&self, key: &str) -> bool {
        self.syncs_here(key) && !self.lock().sync_off_there.contains(key)
    }

    /// The linked engines this one syncs with ([`Pairing::syncs_with`]),
    /// and where they were last: those asked for library, files and art.
    pub(crate) fn syncing(&self) -> Vec<(String, net::PeerAddr)> {
        let linked = self.linked();
        linked
            .into_iter()
            .filter(|(key, _)| self.syncs_with(key))
            .collect()
    }

    /// Records whether the linked engine with `key` syncs with this one, as
    /// it said on meeting or by refusing.
    pub(crate) fn set_sync_there(&self, key: &str, on: bool) {
        let mut inner = self.lock();
        let changed = match on {
            true => inner.sync_off_there.remove(key),
            false => inner.sync_off_there.insert(key.to_owned()),
        };
        if changed {
            self.publish(&inner);
        }
    }

    pub(crate) fn is_linked(&self, key: &str) -> bool {
        self.lock()
            .saved
            .devices
            .iter()
            .any(|d| linked_key(d) == Some(key))
    }

    /// Forgets the engine with `key`, which this app stopped controlling:
    /// every entry with its key goes, with its connections, and it is told
    /// when it next calls. Safe to repeat.
    pub fn unlink(&self, key: &str) {
        if let Some(key) = parse_key(key) {
            self.forget(&key, true);
        }
    }

    /// Forgets the engine with `key`, which said it forgot this one.
    pub(crate) fn unlinked_by(&self, key: &str) {
        self.forget(key, false);
    }

    fn forget(&self, key: &str, tell: bool) {
        let mut inner = self.lock();
        let inner = &mut *inner;
        let now = engine::wall_clock_ms();
        let gone = remove(inner, |d| d.public_key.as_deref() == Some(key));
        if gone.is_empty() {
            return;
        }
        if tell {
            to_tell(inner, key.to_owned(), now);
        }
        for stored in gone {
            log(inner, now, PairingAction::Revoked, stored.device.name);
        }
        self.save(inner);
        self.publish(inner);
    }

    /// The engine with `key`, forgotten here, was told so.
    pub(crate) fn told(&self, key: &str) {
        let mut inner = self.lock();
        if inner.saved.to_tell.remove(key).is_some() {
            self.save(&inner);
            self.publish(&inner);
        }
    }

    /// The relays the endpoint should use, or `None` when it has nobody to
    /// talk to: no links, no browser let in from away, no forgotten engine
    /// to tell and no jam.
    pub(crate) fn wanted_relays(&self) -> Option<net::Relays> {
        let inner = self.lock();
        let saved = &inner.saved;
        let now = engine::wall_clock_ms();
        let needed = saved
            .devices
            .iter()
            .any(|d| linked_key(d).is_some() || d.away.is_some())
            || saved
                .to_tell
                .values()
                .any(|&at| now.saturating_sub(at) < TELL_FOR_MS)
            || inner.jam.is_some()
            || inner.guesting.is_some()
            || inner.listening.is_some();
        needed.then(|| match (saved.internet, &saved.own_relay) {
            (false, _) => net::Relays::Off,
            (true, Some(url)) => net::Relays::Own(url.clone()),
            (true, None) => net::Relays::Public,
        })
    }

    /// Records where the linked engine with `key` said it is, on meeting
    /// it, and what it is called now (engines from before names say nothing).
    pub(crate) fn met(&self, key: &str, address: net::PeerAddr, name: Option<&str>) {
        let mut inner = self.lock();
        let Some(stored) = inner
            .saved
            .devices
            .iter_mut()
            .find(|d| linked_key(d) == Some(key))
        else {
            return;
        };
        stored.device.last_seen_ms = Some(engine::wall_clock_ms());
        stored.address = Some(address);
        if let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) {
            stored.device.name = clean_name(name);
        }
        self.save(&inner);
        self.publish(&inner);
    }

    /// Puts `lan` first in the address book entry of the linked engine with
    /// `key`, found on the LAN (mDNS).
    pub(crate) fn seen_on_lan(&self, key: &str, lan: Vec<SocketAddr>) {
        let mut inner = self.lock();
        let Some(stored) = inner
            .saved
            .devices
            .iter_mut()
            .find(|d| linked_key(d) == Some(key))
        else {
            return;
        };
        if lan_first(stored.address.get_or_insert_default(), lan) {
            self.save(&inner);
            self.publish(&inner);
        }
    }

    /// The iroh endpoint's UDP port while it runs, for the LAN advert.
    pub(crate) fn iroh_port(&self) -> Option<u16> {
        self.lock().iroh_port
    }

    /// The iroh endpoint now running, if any.
    pub(crate) fn net(&self) -> Option<net::Net> {
        self.lock().net.clone()
    }

    pub(crate) fn set_net(&self, net: Option<&net::Net>) {
        let port = net.and_then(net::Net::port);
        let mut inner = self.lock();
        inner.net = net.cloned();
        if inner.iroh_port != port {
            inner.iroh_port = port;
            self.publish(&inner);
        }
    }

    /// Where the endpoint can be reached changed: a jam's ticket shows it.
    pub(crate) fn addr_changed(&self) {
        let inner = self.lock();
        if inner.jam.is_some() {
            self.publish(&inner);
        }
    }

    /// Joins the open jam as `name`, with the session secret; `key` is the
    /// device key of a guest that came over iroh, which proved it.
    pub(crate) fn jam_join(
        &self,
        join: &JamJoin,
        key: Option<&str>,
    ) -> Result<JamJoined, &'static str> {
        let mut inner = self.lock();
        let inner = &mut *inner;
        let session = inner.jam.as_mut().ok_or("no jam is on")?;
        let joined = session.join(&mut inner.saved.jam_guests, join, key)?;
        if key.is_some() {
            self.save(inner);
        }
        self.publish(inner);
        Ok(joined)
    }

    /// The jam guest holding `token`.
    pub(crate) fn jam_guest(&self, token: &str) -> Option<u32> {
        self.lock().jam.as_ref()?.guest(token)
    }

    /// Whether the key may open a jam connection: a session is open and the
    /// key isn't blocked, or it is the host this engine's app is a guest
    /// of (the gate checks connections this engine dials too).
    pub(crate) fn jam_admits(&self, key: &str) -> bool {
        let inner = self.lock();
        let hosting = inner.jam.is_some() && !crate::jam::blocked(&inner.saved.jam_guests, key);
        hosting || inner.guesting.as_deref() == Some(key)
    }

    /// Whether `proof` is the open session's secret.
    pub(crate) fn jam_proves(&self, proof: &[u8]) -> bool {
        let inner = self.lock();
        inner.jam.as_ref().is_some_and(|s| s.proves(proof))
    }

    /// Lets a guest's connection listen along, if there is room: past
    /// [`crate::listen::RELAY_LISTENERS`] through the public relay, the
    /// host's upload there can't carry more.
    pub(crate) fn jam_listen(
        &self,
        connection: u32,
        key: Option<&str>,
        relayed: bool,
    ) -> Result<(), String> {
        let mut inner = self.lock();
        inner.listeners.retain(|(c, ..)| *c != connection);
        let on_relay = inner.listeners.iter().filter(|(.., r)| *r).count();
        if relayed && inner.saved.own_relay.is_none() && on_relay >= crate::listen::RELAY_LISTENERS
        {
            return Err(format!(
                "{on_relay} guests already play along through the public relay, which can't \
                 carry more: the host can set an own relay in Settings, or join on the same \
                 network"
            ));
        }
        inner
            .listeners
            .push((connection, key.map(str::to_owned), relayed));
        self.publish(&inner);
        Ok(())
    }

    /// Whether the jam guest with `key` comes through the relay now.
    pub(crate) fn jam_relayed(&self, key: &str) -> bool {
        self.lock().jam.as_ref().is_some_and(|s| s.relayed(key))
    }

    pub(crate) fn jam_unlisten(&self, connection: u32) {
        let mut inner = self.lock();
        let before = inner.listeners.len();
        inner.listeners.retain(|(c, ..)| *c != connection);
        if inner.listeners.len() != before {
            self.publish(&inner);
        }
    }

    /// Whether the engine with `key` listens along here: it may fetch the
    /// songs, though not linked.
    pub(crate) fn jam_listening(&self, key: &str) -> bool {
        let inner = self.lock();
        inner.jam.is_some()
            && inner
                .listeners
                .iter()
                .any(|(_, k, _)| k.as_deref() == Some(key))
    }

    /// Listeners are told this song plays: they may fetch it, and the one
    /// before (still finishing), but no others.
    pub(crate) fn jam_told(&self, file: i64) {
        let mut inner = self.lock();
        if inner.told.back() != Some(&file) {
            inner.told.push_back(file);
            if inner.told.len() > 2 {
                inner.told.pop_front();
            }
        }
    }

    /// Whether the engine with `key`, listening along, may fetch song `file`.
    pub(crate) fn jam_may_fetch(&self, key: &str, file: i64) -> bool {
        self.jam_listening(key) && self.jam_plays(file)
    }

    /// Whether listeners were told song `file` plays (or just played) in the jam.
    pub(crate) fn jam_plays(&self, file: i64) -> bool {
        let inner = self.lock();
        inner.jam.is_some() && inner.told.contains(&file)
    }

    /// The jam this engine plays along with, as asked.
    pub(crate) fn along(&self) -> Option<crate::listen::Along> {
        self.lock().listening.clone()
    }

    /// Whether this engine plays along with the jam of the engine with `key`.
    pub(crate) fn along_with(&self, key: &str) -> bool {
        let inner = self.lock();
        inner
            .listening
            .as_ref()
            .is_some_and(|a| a.ticket.engine_key == key)
    }

    /// How playing along goes now, or why it doesn't.
    pub(crate) fn set_along(&self, status: protocol::ListenStatus) {
        let mut inner = self.lock();
        let Some(along) = &mut inner.listening else {
            return;
        };
        if along.status != status {
            along.status = status;
            self.publish(&inner);
        }
    }

    /// Plays along with a jam, or stops ([`PairingCommand::ListenAlong`],
    /// [`PairingCommand::StopListening`]), at the word of this device's
    /// own app, which is a guest there. Refuses any other command.
    pub fn listen_along(&self, command: PairingCommand) -> Result<Option<Listening>, String> {
        if !matches!(
            command,
            PairingCommand::ListenAlong { .. } | PairingCommand::StopListening
        ) {
            return Err("not a listen-along command".into());
        }
        self.command(command)?;
        Ok(self.listening())
    }

    /// This device was paused (or played again) while playing along: says
    /// so at once, rather than at the host's next word. How it goes now.
    pub fn paused_here(&self, paused: bool) -> Option<Listening> {
        let sync = match paused {
            true => protocol::ListenSync::PausedHere,
            false => protocol::ListenSync::Buffering,
        };
        self.set_along(protocol::ListenStatus::Along { sync });
        self.listening()
    }

    /// How playing along goes, if this engine does.
    pub fn listening(&self) -> Option<Listening> {
        self.lock()
            .listening
            .as_ref()
            .map(crate::listen::Along::state)
    }

    /// Keeps the host's details of the song played along to.
    pub(crate) fn set_along_details(&self, details: Option<protocol::LibraryTrack>) {
        if let Some(along) = &mut self.lock().listening {
            along.details = details;
        }
    }

    /// The host played along with, if it shows cover `art`: its owner.
    pub(crate) fn along_art_owner(&self, art: &str) -> Option<String> {
        let along = self.along()?;
        let shows = along.details?.art.as_deref() == Some(art);
        shows.then_some(along.ticket.engine_key)
    }

    /// Where to dial the engine with `key`: a linked one, or the host this
    /// engine plays along with.
    pub(crate) fn address(&self, key: &str) -> Option<net::PeerAddr> {
        let linked = self.syncing().into_iter().find(|(k, _)| k == key);
        linked.map(|(_, addr)| addr).or_else(|| {
            let along = self.along()?;
            (along.ticket.engine_key == key).then(|| along.address())
        })
    }

    /// Keeps a guest's iroh connection, to close when it leaves or the
    /// session ends (at once, if none is open).
    pub(crate) fn jam_dialled(&self, conn: &net::Connection) {
        match &mut self.lock().jam {
            Some(session) => session.dialled(conn),
            None => crate::jam::ended(conn),
        }
    }

    /// Lists a guest's new connection, like [`Pairing::connected`];
    /// `None`: it is no longer in the jam.
    pub(crate) fn jam_connected(&self, guest: u32) -> Option<(u32, Arc<Notify>)> {
        let mut inner = self.lock();
        let socket = inner.next_id();
        let close = inner.jam.as_mut()?.connected(guest, socket)?;
        Some((socket, close))
    }

    /// A guest's connection closed; with its last one it leaves the jam.
    pub(crate) fn jam_disconnected(&self, guest: u32, socket: u32) {
        let mut inner = self.lock();
        if let Some(session) = &mut inner.jam
            && session.disconnected(guest, socket)
        {
            self.publish(&inner);
        }
    }

    /// What `guest` sees of its jam: the host's name, the guests', the
    /// rules and the linked engines.
    pub(crate) fn jam_view(
        &self,
        guest: u32,
    ) -> Option<(String, Vec<String>, protocol::JamRules, Vec<LinkedEngine>)> {
        let inner = self.lock();
        let (guests, rules) = inner.jam.as_ref()?.names(guest)?;
        Some((inner.name(), guests, rules, inner.linked_engines()))
    }

    /// The linked engines, by key and name, and whether they can be reached now.
    pub(crate) fn linked_engines(&self) -> Vec<LinkedEngine> {
        self.lock().linked_engines()
    }

    /// Where a song held only on the engines `keys` is (“Desk or Laptop”)
    /// while none of them can be reached; `None` if one can, or none hold it.
    pub(crate) fn cant_reach(&self, keys: &[String]) -> Option<String> {
        if keys.is_empty() {
            return None;
        }
        let linked = self.linked_engines();
        let holders: Vec<_> = keys
            .iter()
            .map(|k| linked.iter().find(|l| &l.key == k))
            .collect();
        if holders.iter().flatten().any(|l| l.reachable) {
            return None;
        }
        let names: Vec<_> = holders.iter().flatten().map(|l| l.name.as_str()).collect();
        Some(if names.is_empty() {
            "another device".into()
        } else {
            names.join(" or ")
        })
    }

    pub(crate) fn set_guesting(&self, guesting: Option<&str>) {
        let mut inner = self.lock();
        let guesting = guesting.map(str::to_owned);
        if inner.guesting != guesting {
            inner.guesting = guesting;
            self.publish(&inner);
        }
    }

    /// Whether a jam session is open.
    pub(crate) fn jam_on(&self) -> bool {
        self.lock().jam.is_some()
    }

    /// What guests may do now; nothing extra without a jam.
    pub(crate) fn jam_options(&self) -> protocol::JamOptions {
        self.lock()
            .jam
            .as_ref()
            .map(|s| s.rules.options)
            .unwrap_or_default()
    }

    /// Runs `f` on the open jam and tells everyone watching of the result.
    pub(crate) fn with_jam<R>(
        &self,
        f: impl FnOnce(&mut crate::jam::Session) -> R,
    ) -> Result<R, &'static str> {
        let mut inner = self.lock();
        let result = f(inner.jam.as_mut().ok_or("no jam is on")?);
        self.publish(&inner);
        Ok(result)
    }

    /// How the linked engine with `key` is reached now.
    pub(crate) fn reach(&self, key: &str) -> Reach {
        let reach = self.lock().reach.get(key).copied();
        reach.unwrap_or(Reach::Unreachable)
    }

    /// Whether the linked engine with `key` is reached on the LAN now.
    pub(crate) fn on_lan(&self, key: &str) -> bool {
        let inner = self.lock();
        inner.on_lan.contains(key) && inner.reach.get(key) == Some(&Reach::Direct)
    }

    /// Says whether the linked engine with `key` is reached on the LAN.
    pub(crate) fn set_on_lan(&self, key: &str, on_lan: bool) {
        let mut inner = self.lock();
        match on_lan {
            true => inner.on_lan.insert(key.to_owned()),
            false => inner.on_lan.remove(key),
        };
    }

    /// Whether this device's network is metered ([`NetState::metered`]).
    pub(crate) fn metered(&self) -> bool {
        self.lock().metered
    }

    /// Says how the linked engine with `key` is reached now.
    pub(crate) fn set_reach(&self, key: &str, reach: Reach) {
        let mut inner = self.lock();
        if inner.reach.get(key).copied().unwrap_or(Reach::Unreachable) != reach {
            inner.reach.insert(key.to_owned(), reach);
            self.publish(&inner);
        }
    }

    /// Says whether this device's network is metered ([`NetState::metered`]).
    pub fn set_metered(&self, metered: bool) {
        let mut inner = self.lock();
        if inner.metered != metered {
            inner.metered = metered;
            self.publish(&inner);
        }
    }

    /// Says which network the LAN may open on (a phone's trusted Wi-Fi,
    /// #354): access control, like the LAN switch, but set by the shell for
    /// the network it is on now, so not saved. Safe to repeat.
    pub fn set_lan_network(&self, network: LanNetwork) {
        let mut inner = self.lock();
        if inner.network != network {
            inner.network = network;
            // The LAN listener follows the state (lan.rs).
            self.publish(&inner);
        }
    }

    pub(crate) fn lan_network(&self) -> LanNetwork {
        self.lock().network.clone()
    }

    pub(crate) fn store(&self) -> crate::files::Store {
        self.0.store.clone()
    }

    /// What to ask linked engines for downloaded copies.
    pub(crate) fn download_quality(&self) -> Quality {
        self.lock().saved.quality.download
    }

    /// Whether downloads keep covers at their original size.
    pub(crate) fn full_size_covers(&self) -> bool {
        self.lock().saved.full_size_covers
    }

    /// What to ask linked engines off the LAN for, on this network now.
    pub(crate) fn stream_quality(&self) -> Quality {
        let inner = self.lock();
        match inner.metered {
            true => inner.saved.quality.metered,
            false => inner.saved.quality.stream,
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<PairingState> {
        self.0.state.subscribe()
    }

    /// Makes a one-time code, replacing any earlier one, and opens the LAN.
    pub fn start(&self) -> PairingCode {
        let mut inner = self.lock();
        let code = new_code(&mut inner);
        self.save(&inner);
        self.publish(&inner);
        code
    }

    /// Sets the LAN switch ([`LanState::allowed`]).
    pub fn allow_lan(&self, allowed: bool) {
        self.command(PairingCommand::SetLan { allowed })
            .expect("SetLan can't fail");
    }

    /// Whether the server should listen on the LAN, and when to ask again
    /// (the live code's expiry) if nothing else changes.
    pub(crate) fn lan_wanted(&self) -> (bool, Option<u64>) {
        let inner = self.lock();
        let expires = inner
            .code
            .as_ref()
            .map(|c| c.expires_at_ms)
            .filter(|&at| at > engine::wall_clock_ms());
        let wanted = inner.network != LanNetwork::Untrusted
            && (inner.saved.lan
                && (expires.is_some()
                    || !inner.pending.is_empty()
                    || !inner.saved.devices.is_empty())
                // A jam opens it for the session, whatever the switch says.
                || inner.jam.is_some());
        (wanted, expires)
    }

    /// Turns the MPD server on or off ([`MpdState::enabled`]).
    pub fn enable_mpd(&self, enabled: bool) {
        self.command(PairingCommand::SetMpd { enabled })
            .expect("SetMpd can't fail");
    }

    /// The MPD server's port (6600 unless set); not saved.
    pub fn set_mpd_port(&self, port: u16) {
        let mut inner = self.lock();
        inner.mpd_port = port;
        self.publish(&inner);
    }

    /// Where the MPD server should listen and its password; `None` while
    /// it is off.
    pub(crate) fn mpd_wanted(&self) -> Option<(SocketAddr, Option<String>)> {
        let inner = self.lock();
        let mpd = &inner.saved.mpd;
        // shortcut: on a trusted Wi-Fi MPD still listens on every interface (mobile data too); bind the Wi-Fi's address if phones run MPD.
        let ip: std::net::IpAddr = if inner.saved.lan && inner.network != LanNetwork::Untrusted {
            std::net::Ipv4Addr::UNSPECIFIED.into()
        } else {
            std::net::Ipv4Addr::LOCALHOST.into()
        };
        mpd.enabled
            .then(|| (SocketAddr::new(ip, inner.mpd_port), mpd.password.clone()))
    }

    pub(crate) fn set_mpd_listening(&self, listening: bool) {
        let mut inner = self.lock();
        if inner.mpd_listening != listening {
            inner.mpd_listening = listening;
            self.publish(&inner);
        }
    }

    pub(crate) fn lan_open(&self) -> bool {
        self.lock().lan.is_some()
    }

    /// Says where the server listens on the LAN now (`None`: it doesn't),
    /// and closes the connections from other machines when it stops.
    pub(crate) fn set_lan(&self, addresses: Option<Vec<SocketAddr>>) {
        let mut inner = self.lock();
        if addresses.is_none() {
            for (connection, close) in &inner.connections {
                let remote = connection
                    .address
                    .parse::<SocketAddr>()
                    .is_ok_and(|a| !a.ip().to_canonical().is_loopback());
                if remote {
                    close.notify_one();
                }
            }
        }
        inner.lan = addresses;
        self.publish(&inner);
    }

    /// The paired device holding `token`.
    pub(crate) fn authenticate(&self, token: &str) -> Option<String> {
        let hash = hash(token);
        let inner = self.lock();
        let stored = inner
            .saved
            .devices
            .iter()
            .find(|d| d.token_hash.as_ref() == Some(&hash))?;
        Some(stored.device.id.clone())
    }

    /// The key that paired `device` tunnels from: its app's engine's, or a
    /// browser's let in from away.
    pub(crate) fn key_of(&self, device: &str) -> Option<String> {
        let inner = self.lock();
        let stored = inner.saved.devices.iter().find(|d| d.device.id == device)?;
        stored.device.public_key.clone().or(stored.away.clone())
    }

    /// Lets paired browser `device` control this engine from away (#337):
    /// the iroh secret it dials with, derived here (a page on the LAN has
    /// no ed25519 to make its own), and the endpoint runs for it from now
    /// on. Apps tunnel through their own engine instead. Safe to repeat.
    pub(crate) fn away(&self, device: &str) -> Result<[u8; 32], &'static str> {
        let mut inner = self.lock();
        let stored = inner
            .saved
            .devices
            .iter_mut()
            .find(|d| d.device.id == device)
            .ok_or("not paired")?;
        if stored.device.public_key.is_some() {
            return Err("apps reach their engines through their own");
        }
        let seed = format!("away:{device}:{}", stored.device.paired_at_ms);
        let secret = *blake3::keyed_hash(&self.0.secret, seed.as_bytes()).as_bytes();
        let key = net::public_key(&secret);
        if stored.away.as_ref() != Some(&key) {
            stored.away = Some(key);
            self.save(&inner);
            self.publish(&inner);
        }
        Ok(secret)
    }

    /// Whether `key` is a paired browser's let in from away.
    pub(crate) fn away_admits(&self, key: &str) -> bool {
        let inner = self.lock();
        inner
            .saved
            .devices
            .iter()
            .any(|d| d.away.as_deref() == Some(key))
    }

    /// Whether `who` may do what needs `scope`, now: a revoked device may
    /// do nothing.
    pub(crate) fn allows(&self, who: &Who, scope: Scope) -> bool {
        self.scopes(who).contains(&scope)
    }

    /// What `who` may do now: everything for this machine, nothing for a
    /// revoked device.
    pub(crate) fn scopes(&self, who: &Who) -> Vec<Scope> {
        match who {
            Who::Local => Preset::Full.scopes(),
            // Only reads and adds (`guest_may` in lib.rs), checked apart.
            Who::Guest(_) => Vec::new(),
            Who::Device(id) => self
                .lock()
                .saved
                .devices
                .iter()
                .find(|d| &d.device.id == id)
                .map(|d| d.device.scopes.clone())
                .unwrap_or_default(),
        }
    }

    /// Lists a new connection; the returned `Notify` fires when it should
    /// close. Call [`Pairing::disconnected`] when it does.
    pub(crate) fn connected(&self, who: &Who, address: String) -> (u32, Arc<Notify>) {
        let mut inner = self.lock();
        let id = inner.next_id();
        let now = engine::wall_clock_ms();
        let device = match who {
            Who::Local => None,
            Who::Device(device) => Some(device.clone()),
            Who::Guest(_) => None,
        };
        let close = Arc::new(Notify::new());
        // Last seen is saved on disconnecting only: connected devices show as
        // connected, and every save waits for the disk under this lock.
        inner.connections.push((
            Connection {
                id,
                device,
                address,
                connected_at_ms: now,
            },
            close.clone(),
        ));
        self.publish(&inner);
        (id, close)
    }

    pub(crate) fn disconnected(&self, id: u32) {
        let mut inner = self.lock();
        let Some(at) = inner.connections.iter().position(|(c, _)| c.id == id) else {
            return;
        };
        let (connection, _) = inner.connections.remove(at);
        if let Some(device) = connection.device {
            self.seen(&mut inner, &device, engine::wall_clock_ms());
        }
        self.publish(&inner);
    }

    /// Redeems a code for a token, waiting for the host's approval unless
    /// devices are let in automatically.
    pub(crate) async fn redeem(
        &self,
        request: PairRequest,
        peer: SocketAddr,
    ) -> Result<Paired, (StatusCode, &'static str)> {
        let public_key = match request.public_key {
            Some(key) => Some(parse_key(&key).ok_or((StatusCode::BAD_REQUEST, "bad public key"))?),
            None => None,
        };
        let name = clean_name(&request.name);
        let (id, approval) = {
            let mut inner = self.lock();
            let now = engine::wall_clock_ms();
            match &inner.code {
                // Only a match uses the code up, so wrong guesses can't
                // knock out the real one.
                Some(code) if code.code == request.code.trim().to_uppercase() => {
                    let fresh = code.expires_at_ms > now;
                    inner.code = None;
                    self.publish(&inner);
                    if !fresh {
                        return Err((StatusCode::FORBIDDEN, "this code has expired"));
                    }
                }
                _ => return Err((StatusCode::FORBIDDEN, "unknown code")),
            }
            if let Some(preset) = inner.saved.auto_approve {
                return Ok(self.add(&mut inner, name, public_key, preset, PairingAction::Paired));
            }
            let id = inner.next_id();
            let (tx, rx) = oneshot::channel();
            inner.pending.push((
                PendingDevice {
                    id,
                    name: name.clone(),
                    public_key: public_key.clone(),
                    address: peer.to_string(),
                    requested_at_ms: now,
                },
                tx,
            ));
            self.publish(&inner);
            (id, rx)
        };
        // Withdraws the request if this future is dropped (the device gave up).
        let _withdraw = Withdraw(self, id);
        match tokio::time::timeout(APPROVAL_WAIT, approval).await {
            Ok(Ok(Some(preset))) => {
                let mut inner = self.lock();
                Ok(self.add(
                    &mut inner,
                    name,
                    public_key,
                    preset,
                    PairingAction::Approved,
                ))
            }
            Ok(_) => Err((StatusCode::FORBIDDEN, "the host said no")),
            Err(_) => Err((StatusCode::REQUEST_TIMEOUT, "nobody approved this device")),
        }
    }

    /// Links the engine with `key`, which this machine paired with and may
    /// sync with: a device that also paired here gains [`Scope::Sync`],
    /// else it is listed with only that and no token. `addresses` are where
    /// this machine reached it on the LAN (`ip:port`), which its iroh
    /// endpoint shares; they go first in its address book. Safe to repeat.
    pub fn link(&self, name: &str, key: &str, addresses: &[String]) -> Result<(), String> {
        let key = parse_key(key).ok_or("bad engine key")?;
        let mut inner = self.lock();
        let inner = &mut *inner;
        inner.saved.to_tell.remove(&key);
        let now = engine::wall_clock_ms();
        let known = inner
            .saved
            .devices
            .iter_mut()
            .find(|d| d.device.public_key.as_ref() == Some(&key));
        let lan: Vec<SocketAddr> = addresses.iter().filter_map(|a| a.parse().ok()).collect();
        let name = match known {
            Some(stored) if stored.device.scopes.contains(&Scope::Sync) => {
                if lan_first(stored.address.get_or_insert_default(), lan) {
                    self.save(inner);
                    self.publish(inner);
                }
                return Ok(());
            }
            Some(stored) => {
                stored.device.scopes.push(Scope::Sync);
                stored.address = Some(net::PeerAddr {
                    direct: lan,
                    relay: None,
                });
                stored.device.name.clone()
            }
            None => {
                let name = clean_name(name);
                inner.saved.devices.push(Stored {
                    device: PairedDevice {
                        id: hex(&random::<8>()),
                        name: name.clone(),
                        public_key: Some(key),
                        scopes: vec![Scope::Sync],
                        paired_at_ms: now,
                        last_seen_ms: None,
                    },
                    token_hash: None,
                    address: Some(net::PeerAddr {
                        direct: lan,
                        relay: None,
                    }),
                    token: None,
                    addresses: Vec::new(),
                    away: None,
                });
                name
            }
        };
        log(inner, now, PairingAction::Linked, name);
        self.save(inner);
        self.publish(inner);
        Ok(())
    }

    /// Keeps `token`, this app's for controlling the engine with `key`
    /// (`name`, at `addresses` on the LAN), and links it ([`Pairing::link`]).
    /// Pairing hands it over, and so does the app once for pairings from
    /// before engines kept them. Safe to repeat.
    pub fn keep(
        &self,
        name: &str,
        key: &str,
        addresses: &[String],
        token: &str,
    ) -> Result<(), String> {
        self.link(name, key, addresses)?;
        let key = parse_key(key).ok_or("bad engine key")?;
        let mut inner = self.lock();
        let stored = inner
            .saved
            .devices
            .iter_mut()
            .find(|d| linked_key(d) == Some(&key))
            .ok_or("not linked")?;
        if stored.token.as_deref() == Some(token) && stored.addresses == addresses {
            return Ok(());
        }
        stored.token = Some(token.to_owned());
        stored.addresses = addresses.to_vec();
        self.save(&inner);
        self.publish(&inner);
        Ok(())
    }

    /// The token the linked engine with `key` gets to control this one,
    /// with [`Preset::Full`], sent to it with
    /// [`PairingCommand::SetEngineKey`]: the same every time, so a lost
    /// answer is simply sent again. `None` where it has its own (its app
    /// paired here) or isn't linked.
    pub fn grant(&self, key: &str) -> Option<String> {
        let mut inner = self.lock();
        let stored = inner
            .saved
            .devices
            .iter_mut()
            .find(|d| linked_key(d) == Some(key))?;
        // Pairing again makes a new entry, so a new token.
        let seed = format!("grant:{key}:{}", stored.device.paired_at_ms);
        let token = hex(blake3::keyed_hash(&self.0.secret, seed.as_bytes()).as_bytes());
        match &stored.token_hash {
            Some(had) if *had == hash(&token) => return Some(token),
            Some(_) => return None,
            None => {}
        }
        stored.token_hash = Some(hash(&token));
        stored.device.scopes = Preset::Full.scopes();
        self.save(&inner);
        self.publish(&inner);
        Some(token)
    }

    /// The engines this machine's app can control: those it holds a token for.
    pub fn controlled(&self) -> Vec<Controlled> {
        let inner = self.lock();
        let devices = inner.saved.devices.iter();
        devices
            .filter_map(|d| {
                Some(Controlled {
                    id: d.device.public_key.clone()?,
                    name: d.device.name.clone(),
                    addresses: d.addresses.clone(),
                    token: d.token.clone()?,
                })
            })
            .collect()
    }

    /// Carries out a [`PairingCommand`] from `who`.
    pub(crate) fn command_as(&self, who: &Who, command: PairingCommand) -> Result<(), String> {
        let PairingCommand::SetEngineKey { key, token } = command else {
            return self.command(command);
        };
        let Who::Device(id) = who else {
            return Err("only a paired device has an engine key to send".into());
        };
        if !self.allows(who, Scope::Sync) {
            return Err("linking engines needs the Full preset".into());
        }
        let key = parse_key(&key).ok_or("bad engine key")?;
        let mut inner = self.lock();
        let inner = &mut *inner;
        let stored = find(inner, id)?;
        let same_key = stored.device.public_key.as_ref() == Some(&key);
        if same_key && (token.is_none() || stored.token == token) {
            return Ok(());
        }
        if !same_key {
            // A token for another engine is no use for this one.
            stored.token = None;
        }
        if token.is_some() {
            stored.token = token;
        }
        if !same_key {
            stored.device.public_key = Some(key.clone());
            let name = stored.device.name.clone();
            inner.saved.to_tell.remove(&key);
            log(inner, engine::wall_clock_ms(), PairingAction::Linked, name);
        }
        self.save(inner);
        self.publish(inner);
        Ok(())
    }

    /// Carries out a client's [`PairingCommand`].
    pub(crate) fn command(&self, command: PairingCommand) -> Result<(), String> {
        let mut inner = self.lock();
        let inner = &mut *inner;
        let now = engine::wall_clock_ms();
        match command {
            PairingCommand::Start => {
                new_code(inner);
            }
            PairingCommand::Cancel => inner.code = None,
            PairingCommand::Approve { request, preset } => {
                let (_, tx) = take_pending(inner, request)?;
                // The waiting request adds the device and logs it.
                tx.send(Some(preset))
                    .map_err(|_| "that device stopped waiting")?;
            }
            PairingCommand::Deny { request } => {
                let (pending, tx) = take_pending(inner, request)?;
                let _ = tx.send(None);
                log(inner, now, PairingAction::Denied, pending.name);
            }
            PairingCommand::SetAutoApprove { preset } => inner.saved.auto_approve = preset,
            PairingCommand::Rename { device, name } => {
                let stored = find(inner, &device)?;
                stored.device.name = clean_name(&name);
                let name = stored.device.name.clone();
                log(inner, now, PairingAction::Renamed, name);
            }
            PairingCommand::SetPreset { device, preset } => {
                let stored = find(inner, &device)?;
                stored.device.scopes = preset.scopes();
                let name = stored.device.name.clone();
                log(inner, now, PairingAction::PresetChanged, name);
            }
            PairingCommand::Revoke { device } => {
                let stored = find(inner, &device)?;
                let (name, key) = (stored.device.name.clone(), stored.device.public_key.clone());
                // Its engine goes too, under whichever entry (it may have paired twice).
                let gone = remove(inner, |d| {
                    d.id == device || key.is_some() && d.public_key == key
                });
                if gone.iter().any(|d| linked_key(d).is_some())
                    && let Some(key) = key
                {
                    to_tell(inner, key, now);
                }
                log(inner, now, PairingAction::Revoked, name);
            }
            PairingCommand::SetLan { allowed } => inner.saved.lan = allowed,
            PairingCommand::SetMpd { enabled } => inner.saved.mpd.enabled = enabled,
            PairingCommand::SetMpdPassword { password } => {
                inner.saved.mpd.password = Some(password).filter(|p| !p.is_empty());
            }
            PairingCommand::SetInternet { allowed } => inner.saved.internet = allowed,
            PairingCommand::SetQuality { of, quality } => {
                let qualities = &mut inner.saved.quality;
                *match of {
                    QualityFor::Stream => &mut qualities.stream,
                    QualityFor::Metered => &mut qualities.metered,
                    QualityFor::Download => &mut qualities.download,
                } = quality;
            }
            PairingCommand::SetDownloadsOnMetered { allowed } => {
                inner.saved.downloads_on_metered = allowed;
            }
            PairingCommand::SetFullSizeCovers { allowed } => {
                inner.saved.full_size_covers = allowed;
            }
            PairingCommand::SetRelay { url } => {
                let url = url.map(|u| u.trim().to_owned()).filter(|u| !u.is_empty());
                if let Some(url) = &url {
                    net::check_relay(url)?;
                }
                inner.saved.own_relay = url;
            }
            PairingCommand::SetName { name } => {
                if name.trim().is_empty() {
                    return Err("a name is needed".into());
                }
                inner.saved.name = Some(clean_name(&name));
            }
            PairingCommand::SetEngineKey { .. } => {
                return Err("only a paired device has an engine key to send".into());
            }
            PairingCommand::StartJam => {
                inner.jam.get_or_insert_with(crate::jam::Session::new);
            }
            PairingCommand::EndJam => {
                if let Some(session) = inner.jam.take() {
                    session.end();
                }
            }
            PairingCommand::KickGuest { guest } => {
                inner.jam.as_mut().ok_or("no jam is on")?.kick(guest)?;
            }
            PairingCommand::BlockGuest { guest } => {
                let session = inner.jam.as_mut().ok_or("no jam is on")?;
                if let Some(key) = session.kick(guest)? {
                    crate::jam::block(&mut inner.saved.jam_guests, &key, true);
                }
            }
            PairingCommand::UnblockGuest { key } => {
                crate::jam::block(&mut inner.saved.jam_guests, &key, false);
            }
            PairingCommand::ListenAlong {
                ticket,
                name,
                offset_ms,
                token,
            } => match &mut inner.listening {
                Some(along) if along.ticket == ticket => {
                    along.offset_ms = offset_ms;
                    along.token = token.or(along.token.take());
                }
                _ => {
                    let along = crate::listen::Along::new(ticket, name, offset_ms, token);
                    inner.listening = Some(along);
                }
            },
            PairingCommand::StopListening => inner.listening = None,
            PairingCommand::Disconnect { connection } => {
                let (_, close) = inner
                    .connections
                    .iter()
                    .find(|(c, _)| c.id == connection)
                    .ok_or("no such connection")?;
                close.notify_one();
            }
        }
        self.save(inner);
        self.publish(inner);
        Ok(())
    }

    fn add(
        &self,
        inner: &mut Inner,
        name: String,
        public_key: Option<String>,
        preset: Preset,
        action: PairingAction,
    ) -> Paired {
        let token = hex(&random::<32>());
        let now = engine::wall_clock_ms();
        let device = PairedDevice {
            id: hex(&random::<8>()),
            name: name.clone(),
            public_key,
            scopes: preset.scopes(),
            paired_at_ms: now,
            last_seen_ms: None,
        };
        let id = device.id.clone();
        if let Some(key) = &device.public_key {
            inner.saved.to_tell.remove(key);
        }
        inner.saved.devices.push(Stored {
            device,
            token_hash: Some(hash(&token)),
            address: None,
            token: None,
            addresses: Vec::new(),
            away: None,
        });
        log(inner, now, action, name);
        self.save(inner);
        self.publish(inner);
        Paired {
            device: id,
            token,
            engine_key: self.0.engine_key.clone(),
            engine_name: inner.name(),
        }
    }

    fn seen(&self, inner: &mut Inner, device: &str, now: u64) {
        if let Ok(stored) = find(inner, device) {
            stored.device.last_seen_ms = Some(now);
            self.save(inner);
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, inner: &Inner) {
        let Some(file) = &self.0.file else { return };
        let saved = serde_json::to_vec_pretty(&inner.saved).map_err(std::io::Error::other);
        if let Err(err) = saved.and_then(|json| replace(file, &json)) {
            tracing::warn!(%err, "can't save the paired devices");
        }
    }

    fn publish(&self, inner: &Inner) {
        let addresses = inner.lan.as_deref().unwrap_or_default();
        self.0.state.send_replace(PairingState {
            engine_key: self.0.engine_key.clone(),
            name: inner.name(),
            code: inner.code.clone(),
            auto_approve: inner.saved.auto_approve,
            pending: inner.pending.iter().map(|(p, _)| p.clone()).collect(),
            devices: inner
                .saved
                .devices
                .iter()
                .map(|d| d.device.clone())
                .collect(),
            connected: inner.connections.iter().map(|(c, _)| c.clone()).collect(),
            log: inner.saved.log.clone(),
            lan: LanState {
                allowed: inner.saved.lan,
                open: inner.lan.is_some(),
                addresses: addresses.iter().map(|a| a.to_string()).collect(),
                pair_urls: match &inner.code {
                    Some(code) => addresses
                        .iter()
                        .map(|a| pair_url(*a, &code.code, &self.0.engine_key))
                        .collect(),
                    None => Vec::new(),
                },
            },
            mpd: MpdState {
                enabled: inner.saved.mpd.enabled,
                password_set: inner.saved.mpd.password.is_some(),
                port: inner.mpd_port,
                listening: inner.mpd_listening,
            },
            net: NetState {
                internet: inner.saved.internet,
                own_relay: inner.saved.own_relay.clone(),
                quality: inner.saved.quality,
                metered: inner.metered,
                downloads_on_metered: inner.saved.downloads_on_metered,
                full_size_covers: inner.saved.full_size_covers,
                links: inner
                    .saved
                    .devices
                    .iter()
                    .filter_map(|d| {
                        let reach = inner.reach.get(linked_key(d)?);
                        Some(LinkState {
                            device: d.device.id.clone(),
                            reach: reach.copied().unwrap_or(Reach::Unreachable),
                        })
                    })
                    .collect(),
            },
            linked: inner.linked_engines(),
            jam: JamState {
                session: inner.jam.as_ref().map(|session| {
                    let net = inner.net.as_ref().map(net::Net::addr);
                    session.state(&self.0.engine_key, net, addresses, &inner.listeners)
                }),
                known: inner.saved.jam_guests.clone(),
                listening: inner.listening.as_ref().map(crate::listen::Along::state),
            },
        });
    }
}
/// Puts `lan` first in `address`, keeping the rest; says if it changed.
fn lan_first(address: &mut net::PeerAddr, lan: Vec<SocketAddr>) -> bool {
    let mut direct = lan;
    let rest: Vec<_> = address
        .direct
        .iter()
        .filter(|a| !direct.contains(a))
        .collect();
    direct.extend(rest);
    direct.truncate(ADDRESS_CAP);
    let changed = direct != address.direct;
    address.direct = direct;
    changed
}

fn to_tell(inner: &mut Inner, key: String, now: u64) {
    inner.saved.to_tell.insert(key, now);
}

/// How long an engine forgotten here is waited for, to tell it: one wiped
/// or gone for good never calls, and the endpoint costs battery.
const TELL_FOR_MS: u64 = 30 * 24 * 3600 * 1000;

/// Removes the devices `which` picks and closes their connections.
fn remove(inner: &mut Inner, which: impl Fn(&PairedDevice) -> bool) -> Vec<Stored> {
    let (gone, kept) = std::mem::take(&mut inner.saved.devices)
        .into_iter()
        .partition::<Vec<_>, _>(|d| which(&d.device));
    inner.saved.devices = kept;
    for (connection, close) in &inner.connections {
        if gone
            .iter()
            .any(|d| connection.device.as_ref() == Some(&d.device.id))
        {
            close.notify_one();
        }
    }
    gone
}

/// The key of a linked engine: one with [`Scope::Sync`], or one this
/// machine holds a token for (pairing is mutual, so lowering what it may
/// do here doesn't unlink it; only removing it does).
fn linked_key(stored: &Stored) -> Option<&str> {
    let device = &stored.device;
    device
        .public_key
        .as_deref()
        .filter(|_| device.scopes.contains(&Scope::Sync) || stored.token.is_some())
}

/// What a pairing QR code holds: a phone's camera opens it in a browser, and
/// Motif apps read the code and engine key from it.
pub fn pair_url(address: SocketAddr, code: &str, engine_key: &str) -> String {
    format!("http://{address}/pair?code={code}&id={engine_key}")
}

/// Also opens the LAN: that is what a code is for.
fn new_code(inner: &mut Inner) -> PairingCode {
    let code = PairingCode {
        code: random::<8>()
            .iter()
            .map(|b| CODE_ALPHABET[*b as usize % CODE_ALPHABET.len()] as char)
            .collect(),
        expires_at_ms: engine::wall_clock_ms() + inner.code_ttl_ms,
    };
    inner.code = Some(code.clone());
    inner.saved.lan = true;
    code
}

impl Inner {
    fn linked_engines(&self) -> Vec<LinkedEngine> {
        let reach = |key: &str| self.reach.get(key).copied().unwrap_or(Reach::Unreachable);
        self.saved
            .devices
            .iter()
            .filter_map(|d| {
                let key = linked_key(d)?;
                Some(LinkedEngine {
                    key: key.to_owned(),
                    name: d.device.name.clone(),
                    reachable: reach(key) != Reach::Unreachable,
                })
            })
            .collect()
    }

    fn name(&self) -> String {
        self.saved
            .name
            .clone()
            .unwrap_or_else(|| self.default_name.clone())
    }

    fn next_id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id
    }
}

struct Withdraw<'a>(&'a Pairing, u32);

impl Drop for Withdraw<'_> {
    fn drop(&mut self) {
        let mut inner = self.0.lock();
        if take_pending(&mut inner, self.1).is_ok() {
            self.0.publish(&inner);
        }
    }
}

fn take_pending(
    inner: &mut Inner,
    id: u32,
) -> Result<(PendingDevice, oneshot::Sender<Option<Preset>>), &'static str> {
    let at = inner
        .pending
        .iter()
        .position(|(p, _)| p.id == id)
        .ok_or("no such request")?;
    Ok(inner.pending.remove(at))
}

fn find<'a>(inner: &'a mut Inner, device: &str) -> Result<&'a mut Stored, &'static str> {
    inner
        .saved
        .devices
        .iter_mut()
        .find(|d| d.device.id == device)
        .ok_or("no such device")
}

fn log(inner: &mut Inner, at_ms: u64, action: PairingAction, device: String) {
    let log = &mut inner.saved.log;
    log.push(PairingLogEntry {
        at_ms,
        action,
        device,
    });
    if log.len() > LOG_CAP {
        log.drain(..log.len() - LOG_CAP);
    }
}

/// `hostname`, if it names this machine, else one from `engine_key`.
fn default_name(hostname: Option<String>, engine_key: &str) -> String {
    match hostname.as_deref().map(str::trim) {
        // Android's, and machines nobody named.
        Some("" | "localhost") | None => format!("Motif {}", &engine_key[..8]),
        Some(name) => clean_name(name),
    }
}

/// The computer's name, with no dependency for it.
fn hostname() -> Option<String> {
    if cfg!(windows) {
        std::env::var("COMPUTERNAME").ok()
    } else if cfg!(target_os = "macos") {
        // The name shown in Sharing settings, not the `.local` one.
        let out = std::process::Command::new("scutil")
            .args(["--get", "ComputerName"])
            .output()
            .ok()?;
        String::from_utf8(out.stdout).ok()
    } else {
        std::fs::read_to_string("/proc/sys/kernel/hostname").ok()
    }
}

pub(crate) fn clean_name(name: &str) -> String {
    let name: String = name.trim().chars().take(NAME_CAP).collect();
    if name.is_empty() {
        "Unnamed device".into()
    } else {
        name
    }
}

fn parse_key(key: &str) -> Option<String> {
    let bytes: Vec<u8> = (0..key.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(key.get(i..i + 2)?, 16).ok())
        .collect::<Option<_>>()?;
    let key = VerifyingKey::from_bytes(&bytes.try_into().ok()?).ok()?;
    Some(hex(key.as_bytes()))
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the OS has a random source");
    bytes
}

/// A new secret or token.
pub(crate) fn random_hex() -> String {
    hex(&random::<32>())
}

/// A jam's secret: 16 random bytes are plenty, and keep links short (#336).
pub(crate) fn jam_secret() -> String {
    hex(&random::<16>())
}

fn hash(token: &str) -> String {
    blake3::hash(token.as_bytes()).to_hex().to_string()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Replaces `file` whole, so a crash leaves the old or the new contents.
/// Only this user may read it.
// Same as integrations' settings file; server doesn't depend on that crate.
fn replace(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let partial = file.with_extension("partial");
    // `mode` only applies to new files.
    let _ = std::fs::remove_file(&partial);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut out = options.open(&partial)?;
    out.write_all(bytes)?;
    out.sync_all()?;
    std::fs::rename(partial, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(code: &str) -> PairRequest {
        PairRequest {
            code: code.into(),
            name: "Phone".into(),
            public_key: None,
        }
    }

    fn peer() -> SocketAddr {
        "192.168.1.20:5000".parse().unwrap()
    }

    #[tokio::test]
    async fn a_code_works_once_and_expires() {
        let pairing = Pairing::in_memory();
        pairing
            .command(PairingCommand::SetAutoApprove {
                preset: Some(Preset::ViewOnly),
            })
            .unwrap();
        let code = pairing.start().code;
        assert!(pairing.redeem(request("WRONG"), peer()).await.is_err());
        let paired = pairing
            .redeem(request(&code.to_lowercase()), peer())
            .await
            .unwrap();
        assert_eq!(pairing.authenticate(&paired.token), Some(paired.device));
        assert_eq!(paired.engine_key, pairing.engine_key());
        assert_eq!(paired.engine_name, pairing.engine_name());
        assert!(pairing.redeem(request(&code), peer()).await.is_err());

        pairing.lock().code_ttl_ms = 0;
        let code = pairing.start().code;
        let refused = pairing.redeem(request(&code), peer()).await;
        assert_eq!(refused.unwrap_err().1, "this code has expired");
        assert_eq!(pairing.authenticate("not a token"), None);
    }

    #[tokio::test]
    async fn approval_required_codes_wait_until_approved() {
        let pairing = Pairing::in_memory();
        let mut state = pairing.subscribe();
        let code = pairing.start().code;
        let waiting = tokio::spawn({
            let pairing = pairing.clone();
            async move { pairing.redeem(request(&code), peer()).await }
        });
        let pending = state
            .wait_for(|s| !s.pending.is_empty())
            .await
            .unwrap()
            .pending[0]
            .id;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished(), "waits for the host");
        pairing
            .command(PairingCommand::Approve {
                request: pending,
                preset: Preset::ControlPlayback,
            })
            .unwrap();
        let paired = waiting.await.unwrap().unwrap();
        let who = Who::Device(paired.device);
        assert!(pairing.allows(&who, Scope::Playback));
        assert!(!pairing.allows(&who, Scope::Pairing));
        let state = pairing.subscribe().borrow().clone();
        assert!(state.pending.is_empty());
        assert_eq!(state.log.last().unwrap().action, PairingAction::Approved);

        // Denied, and a request that gives up is withdrawn.
        let code = pairing.start().code;
        let waiting = tokio::spawn({
            let pairing = pairing.clone();
            async move { pairing.redeem(request(&code), peer()).await }
        });
        let mut state = pairing.subscribe();
        let id = state
            .wait_for(|s| !s.pending.is_empty())
            .await
            .unwrap()
            .pending[0]
            .id;
        pairing
            .command(PairingCommand::Deny { request: id })
            .unwrap();
        assert_eq!(waiting.await.unwrap().unwrap_err().0, StatusCode::FORBIDDEN);
        let code = pairing.start().code;
        let waiting = tokio::spawn({
            let pairing = pairing.clone();
            async move { pairing.redeem(request(&code), peer()).await }
        });
        state.wait_for(|s| !s.pending.is_empty()).await.unwrap();
        waiting.abort();
        state.wait_for(|s| s.pending.is_empty()).await.unwrap();
    }

    #[test]
    fn identity_and_devices_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("motif-pairing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pairing = Pairing::open(&dir).unwrap();
        let paired = {
            let mut inner = pairing.lock();
            pairing.add(
                &mut inner,
                "Tablet".into(),
                None,
                Preset::Full,
                PairingAction::Paired,
            )
        };
        let again = Pairing::open(&dir).unwrap();
        assert_eq!(again.engine_key(), pairing.engine_key());
        assert_eq!(again.authenticate(&paired.token), Some(paired.device));
        let saved = std::fs::read_to_string(dir.join("pairing.json")).unwrap();
        assert!(!saved.contains(&paired.token), "only the hash is kept");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// On a phone the trusted Wi-Fi gates every LAN opening, not only jams (#354).
    #[test]
    fn an_untrusted_network_keeps_the_lan_shut_whatever_the_switch_says() {
        let pairing = Pairing::in_memory();
        pairing.set_lan_network(LanNetwork::Untrusted);
        pairing.allow_lan(true);
        pairing.start();
        assert!(
            !pairing.lan_wanted().0,
            "a pairing code on an untrusted network"
        );
        pairing.set_lan_network(LanNetwork::Trusted {
            interface: "wlan0".into(),
        });
        assert!(pairing.lan_wanted().0);
        pairing.set_lan_network(LanNetwork::Any);
        assert!(pairing.lan_wanted().0, "a computer: any network");
    }

    #[test]
    fn mpd_stays_on_loopback_off_a_trusted_network() {
        let pairing = Pairing::in_memory();
        pairing.allow_lan(true);
        pairing.enable_mpd(true);
        pairing.set_lan_network(LanNetwork::Untrusted);
        let ip = |p: &Pairing| p.mpd_wanted().unwrap().0.ip();
        assert!(ip(&pairing).is_loopback());
        pairing.set_lan_network(LanNetwork::Trusted {
            interface: "wlan0".into(),
        });
        assert!(ip(&pairing).is_unspecified());
    }

    #[test]
    fn the_lan_switch_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("motif-lan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let allowed = |p: &Pairing| p.subscribe().borrow().lan.allowed;
        assert!(
            !allowed(&Pairing::open(&dir).unwrap()),
            "loopback only at first"
        );
        Pairing::open(&dir).unwrap().start();
        let pairing = Pairing::open(&dir).unwrap();
        assert!(allowed(&pairing), "starting a pairing opens it");
        // The code is gone after a restart, and nobody is paired.
        assert_eq!(pairing.lan_wanted(), (false, None));
        pairing.allow_lan(false);
        assert!(!allowed(&Pairing::open(&dir).unwrap()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn key(seed: u8) -> String {
        hex(SigningKey::from_bytes(&[seed; 32])
            .verifying_key()
            .as_bytes())
    }

    fn device(pairing: &Pairing, id: &str) -> PairedDevice {
        let state = pairing.subscribe().borrow().clone();
        state.devices.into_iter().find(|d| d.id == id).unwrap()
    }

    #[tokio::test]
    async fn pairing_with_an_engine_key_links_with_full_only() {
        assert!(Preset::Full.scopes().contains(&Scope::Sync));
        assert!(!Preset::ControlPlayback.scopes().contains(&Scope::Sync));
        assert!(!Preset::ViewOnly.scopes().contains(&Scope::Sync));
        let pairing = Pairing::in_memory();
        for (preset, linked) in [(Preset::Full, true), (Preset::ViewOnly, false)] {
            pairing
                .command(PairingCommand::SetAutoApprove {
                    preset: Some(preset),
                })
                .unwrap();
            let request = PairRequest {
                public_key: Some(key(1).to_uppercase()),
                ..request(&pairing.start().code)
            };
            let paired = pairing.redeem(request, peer()).await.unwrap();
            assert_eq!(device(&pairing, &paired.device).public_key, Some(key(1)));
            assert_eq!(
                pairing.allows(&Who::Device(paired.device), Scope::Sync),
                linked
            );
        }
    }

    #[tokio::test]
    async fn removing_a_device_forgets_its_engine_whichever_entry_it_was() {
        let pairing = Pairing::in_memory();
        pairing
            .command(PairingCommand::SetAutoApprove {
                preset: Some(Preset::Full),
            })
            .unwrap();
        let mut paired = Vec::new();
        for _ in 0..2 {
            let request = PairRequest {
                public_key: Some(key(1)),
                ..request(&pairing.start().code)
            };
            paired.push(pairing.redeem(request, peer()).await.unwrap());
        }
        pairing
            .command(PairingCommand::Revoke {
                device: paired[0].device.clone(),
            })
            .unwrap();
        assert!(!pairing.is_linked(&key(1)));
        assert!(pairing.subscribe().borrow().devices.is_empty());
        assert_eq!(pairing.authenticate(&paired[1].token), None);

        // This app forgetting the engine it controlled unlinks its own.
        pairing.link("Desk", &key(2), &[]).unwrap();
        pairing.unlink(&key(2));
        assert!(!pairing.is_linked(&key(2)));
        assert!(pairing.subscribe().borrow().devices.is_empty());
    }

    #[tokio::test]
    async fn an_engine_forgotten_here_is_told_for_a_while_unless_it_pairs_again() {
        let pairing = Pairing::in_memory();
        pairing
            .command(PairingCommand::SetAutoApprove {
                preset: Some(Preset::ViewOnly),
            })
            .unwrap();
        // Paired twice: first without sync, then linked.
        let first = PairRequest {
            public_key: Some(key(1)),
            ..request(&pairing.start().code)
        };
        let first = pairing.redeem(first, peer()).await.unwrap();
        pairing.link("Phone", &key(1), &[]).unwrap();
        assert_eq!(pairing.subscribe().borrow().devices.len(), 1, "merged");
        pairing.link("Desk", &key(2), &[]).unwrap();
        // Removing the entry forgets the linked engine, which is to be told.
        pairing
            .command(PairingCommand::Revoke {
                device: first.device,
            })
            .unwrap();
        pairing.unlink(&key(2));
        assert!(pairing.wanted_relays().is_some(), "to tell");
        // Pairing again with its key: nothing to tell.
        pairing
            .command(PairingCommand::SetAutoApprove {
                preset: Some(Preset::Full),
            })
            .unwrap();
        let again = PairRequest {
            public_key: Some(key(1)),
            ..request(&pairing.start().code)
        };
        pairing.redeem(again, peer()).await.unwrap();
        pairing.lock().saved.devices.clear();
        assert_eq!(pairing.lock().saved.to_tell.len(), 1);
        // Not for ever: a wiped phone never calls.
        pairing
            .lock()
            .saved
            .to_tell
            .values_mut()
            .for_each(|at| *at = 0);
        assert!(pairing.wanted_relays().is_none(), "told for ever");
    }

    #[test]
    fn old_full_pairings_gain_sync_and_send_their_key_once() {
        let dir = std::env::temp_dir().join(format!("motif-upgrade-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Saved before Sync and links.
        let old = format!(
            r#"{{"auto_approve":null,"log":[],"devices":[
                {{"id":"full","name":"Laptop","public_key":null,"scopes":["playback","queue","library","settings","pairing"],"paired_at_ms":1,"last_seen_ms":null,"token_hash":"{}"}},
                {{"id":"view","name":"Tablet","public_key":null,"scopes":[],"paired_at_ms":1,"last_seen_ms":null,"token_hash":"{}"}}]}}"#,
            hash("full token"),
            hash("view token")
        );
        std::fs::write(dir.join("pairing.json"), old).unwrap();
        let pairing = Pairing::open(&dir).unwrap();
        let full = Who::Device(pairing.authenticate("full token").unwrap());
        assert!(pairing.allows(&full, Scope::Sync));
        let view = Who::Device(pairing.authenticate("view token").unwrap());
        assert!(!pairing.allows(&view, Scope::Sync));

        let set = |who: &Who, key: &str| {
            pairing.command_as(
                who,
                PairingCommand::SetEngineKey {
                    key: key.into(),
                    token: None,
                },
            )
        };
        set(&full, &key(2)).unwrap();
        let logged = pairing.subscribe().borrow().log.len();
        set(&full, &key(2)).unwrap();
        assert_eq!(
            pairing.subscribe().borrow().log.len(),
            logged,
            "a repeat changes nothing"
        );
        assert_eq!(
            pairing.subscribe().borrow().log.last().unwrap().action,
            PairingAction::Linked
        );
        assert!(set(&view, &key(3)).is_err(), "needs Sync");
        assert!(
            set(&Who::Local, &key(3)).is_err(),
            "this machine has no other engine"
        );
        assert!(set(&full, "abcd").is_err());
        let again = Pairing::open(&dir).unwrap();
        assert_eq!(device(&again, "full").public_key, Some(key(2)));
        assert_eq!(device(&again, "view").public_key, None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn the_engine_paired_with_is_linked_here_without_a_token() {
        let dir = std::env::temp_dir().join(format!("motif-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pairing = Pairing::open(&dir).unwrap();
        pairing.link("Desktop", &key(4), &[]).unwrap();
        pairing.link("Desktop again", &key(4), &[]).unwrap();
        let state = pairing.subscribe().borrow().clone();
        assert_eq!(state.devices.len(), 1, "a repeat adds no second link");
        let linked = &state.devices[0];
        assert_eq!(
            (linked.name.as_str(), linked.public_key.clone()),
            ("Desktop", Some(key(4)))
        );
        assert_eq!(
            linked.scopes,
            vec![Scope::Sync],
            "it gets our data but no control"
        );
        assert!(pairing.link("Bad", "abcd", &[]).is_err());

        // An engine that also paired here keeps its access and gains Sync.
        pairing
            .command(PairingCommand::SetAutoApprove {
                preset: Some(Preset::ControlPlayback),
            })
            .unwrap();
        let request = PairRequest {
            public_key: Some(key(5)),
            ..request(&pairing.start().code)
        };
        let paired = pairing.redeem(request, peer()).await.unwrap();
        pairing.link("Other", &key(5), &[]).unwrap();
        let both = device(&pairing, &paired.device);
        assert_eq!(
            both.scopes,
            vec![Scope::Playback, Scope::Queue, Scope::Sync]
        );
        assert_eq!(pairing.subscribe().borrow().devices.len(), 2);

        let again = Pairing::open(&dir).unwrap();
        assert_eq!(again.subscribe().borrow().devices.len(), 2);
        assert_eq!(again.authenticate(&paired.token), Some(paired.device));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_address_book_survives_a_restart_and_follows_meetings() {
        let dir = std::env::temp_dir().join(format!("motif-book-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let addr = |direct: &[&str], relay: Option<&str>| net::PeerAddr {
            direct: direct.iter().map(|a| a.parse().unwrap()).collect(),
            relay: relay.map(str::to_owned),
        };
        let book = |p: &Pairing| p.linked();
        let pairing = Pairing::open(&dir).unwrap();
        pairing
            .link(
                "Desktop",
                &key(4),
                &["192.168.1.5:7700".into(), "junk".into()],
            )
            .unwrap();
        assert_eq!(
            book(&pairing),
            [(key(4), addr(&["192.168.1.5:7700"], None))]
        );
        assert!(pairing.is_linked(&key(4)) && !pairing.is_linked(&key(5)));

        // Meeting over iroh: what it says replaces what we had.
        let told = addr(&["10.0.0.2:41000"], Some("https://relay.example.com./"));
        pairing.met(&key(4), told.clone(), None);
        pairing.met(&key(5), told.clone(), None);
        let again = Pairing::open(&dir).unwrap();
        assert_eq!(book(&again), [(key(4), told)]);

        // Meeting on the LAN: that address goes first, the rest stays.
        again
            .link("Desktop", &key(4), &["192.168.1.9:7700".into()])
            .unwrap();
        let after = addr(
            &["192.168.1.9:7700", "10.0.0.2:41000"],
            Some("https://relay.example.com./"),
        );
        assert_eq!(book(&Pairing::open(&dir).unwrap()), [(key(4), after)]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_engine_is_named_after_its_computer_until_renamed() {
        let key = "1a2b3c4d5e6f";
        assert_eq!(default_name(Some("desk\n".into()), key), "desk");
        assert_eq!(
            default_name(Some("localhost".into()), key),
            "Motif 1a2b3c4d"
        );
        assert_eq!(default_name(Some(" ".into()), key), "Motif 1a2b3c4d");
        assert_eq!(default_name(None, key), "Motif 1a2b3c4d");

        let dir = std::env::temp_dir().join(format!("motif-name-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let named = |p: &Pairing| (p.engine_name(), p.subscribe().borrow().name.clone());
        let pairing = Pairing::open(&dir).unwrap();
        pairing.name_by_default("Pixel 8");
        assert_eq!(named(&pairing), ("Pixel 8".into(), "Pixel 8".into()));
        for _ in 0..2 {
            pairing
                .command(PairingCommand::SetName {
                    name: " Kitchen ".into(),
                })
                .unwrap();
        }
        let again = Pairing::open(&dir).unwrap();
        again.name_by_default("Pixel 8");
        assert_eq!(named(&again), ("Kitchen".into(), "Kitchen".into()));
        let blank = PairingCommand::SetName { name: " ".into() };
        assert!(again.command(blank).is_err());
        assert_eq!(again.engine_name(), "Kitchen");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_linked_engine_takes_the_name_it_gives_on_meeting() {
        let pairing = Pairing::in_memory();
        pairing.link("192.168.1.5:7700", &key(4), &[]).unwrap();
        let name = |p: &Pairing| p.subscribe().borrow().devices[0].name.clone();
        pairing.met(&key(4), net::PeerAddr::default(), Some("Desk"));
        assert_eq!(name(&pairing), "Desk");
        // From an engine before names: kept.
        pairing.met(&key(4), net::PeerAddr::default(), None);
        assert_eq!(name(&pairing), "Desk");
    }

    #[test]
    fn linked_engines_show_how_they_are_reached() {
        let pairing = Pairing::in_memory();
        pairing.link("Desktop", &key(4), &[]).unwrap();
        let links = |p: &Pairing| p.subscribe().borrow().net.links.clone();
        let id = links(&pairing)[0].device.clone();
        assert_eq!(links(&pairing)[0].reach, Reach::Unreachable);
        pairing.set_reach(&key(4), Reach::Relayed);
        assert_eq!(
            links(&pairing),
            [LinkState {
                device: id,
                reach: Reach::Relayed
            }]
        );
        let paired = {
            let mut inner = pairing.lock();
            pairing.add(
                &mut inner,
                "Tablet".into(),
                None,
                Preset::Full,
                PairingAction::Paired,
            )
        };
        assert!(
            links(&pairing).iter().all(|l| l.device != paired.device),
            "a device without an engine isn't linked"
        );
    }

    #[test]
    fn songs_only_on_unreachable_engines_say_where_they_are() {
        let pairing = Pairing::in_memory();
        pairing.link("192.168.1.5:7700", &key(4), &[]).unwrap();
        pairing.met(&key(4), net::PeerAddr::default(), Some("Desk"));
        pairing.link("192.168.1.6:7700", &key(5), &[]).unwrap();
        pairing.met(&key(5), net::PeerAddr::default(), Some("Laptop"));
        let both = [key(4), key(5)];
        assert_eq!(pairing.cant_reach(&both).as_deref(), Some("Desk or Laptop"));
        assert_eq!(
            pairing.cant_reach(&[key(9)]).as_deref(),
            Some("another device")
        );
        assert_eq!(pairing.cant_reach(&[]), None, "nothing elsewhere");
        pairing.set_reach(&key(5), Reach::Relayed);
        assert_eq!(pairing.cant_reach(&both), None);
        assert_eq!(pairing.cant_reach(&[key(4)]).as_deref(), Some("Desk"));
        // Clients see the same, and guests in their jam view.
        let linked = pairing.subscribe().borrow().linked.clone();
        let seen: Vec<_> = linked
            .iter()
            .map(|l| (l.name.as_str(), l.reachable))
            .collect();
        assert_eq!(seen, [("Desk", false), ("Laptop", true)]);
    }

    #[test]
    fn the_relay_settings_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("motif-relay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // With a link: an endpoint with nobody to talk to isn't wanted.
        let relays_of = |p: &Pairing| {
            p.link("Other", &key(3), &[]).unwrap();
            p.wanted_relays().unwrap()
        };
        let pairing = Pairing::open(&dir).unwrap();
        assert_eq!(relays_of(&pairing), net::Relays::Public);
        let set = |url: &str| {
            pairing.command(PairingCommand::SetRelay {
                url: Some(url.into()),
            })
        };
        assert!(set("not a url").is_err());
        set(" https://relay.example.com ").unwrap();
        let own = net::Relays::Own("https://relay.example.com".into());
        assert_eq!(relays_of(&Pairing::open(&dir).unwrap()), own);
        pairing
            .command(PairingCommand::SetInternet { allowed: false })
            .unwrap();
        let again = Pairing::open(&dir).unwrap();
        assert_eq!(relays_of(&again), net::Relays::Off);
        again
            .command(PairingCommand::SetInternet { allowed: true })
            .unwrap();
        assert_eq!(relays_of(&again), own, "the own relay is kept while off");
        again
            .command(PairingCommand::SetRelay {
                url: Some(String::new()),
            })
            .unwrap();
        assert_eq!(
            relays_of(&Pairing::open(&dir).unwrap()),
            net::Relays::Public
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn full_size_covers_are_off_until_set_and_kept() {
        let dir = std::env::temp_dir().join(format!("motif-fullcovers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pairing = Pairing::open(&dir).unwrap();
        assert!(!pairing.subscribe().borrow().net.full_size_covers);
        let on = PairingCommand::SetFullSizeCovers { allowed: true };
        pairing.command(on.clone()).unwrap();
        // Repeating it changes nothing.
        pairing.command(on).unwrap();
        assert!(pairing.subscribe().borrow().net.full_size_covers);
        assert!(pairing.full_size_covers());
        let again = Pairing::open(&dir).unwrap();
        assert!(again.subscribe().borrow().net.full_size_covers);
        again
            .command(PairingCommand::SetFullSizeCovers { allowed: false })
            .unwrap();
        assert!(!again.full_size_covers());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stream_quality_is_kept_and_follows_a_metered_network() {
        let dir = std::env::temp_dir().join(format!("motif-quality-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pairing = Pairing::open(&dir).unwrap();
        assert_eq!(pairing.stream_quality(), Quality::Opus256);
        pairing
            .command(PairingCommand::SetQuality {
                of: QualityFor::Metered,
                quality: Quality::Opus96,
            })
            .unwrap();
        pairing.set_metered(true);
        assert_eq!(pairing.stream_quality(), Quality::Opus96);
        assert!(pairing.subscribe().borrow().net.metered);
        pairing.set_metered(false);
        assert_eq!(pairing.stream_quality(), Quality::Opus256);
        let again = Pairing::open(&dir).unwrap();
        assert_eq!(
            again.subscribe().borrow().net.quality.metered,
            Quality::Opus96
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn public_keys_must_be_ed25519() {
        let key = hex(SigningKey::from_bytes(&[7; 32]).verifying_key().as_bytes());
        assert_eq!(parse_key(&key.to_uppercase()), Some(key));
        assert_eq!(parse_key("abcd"), None);
        assert_eq!(parse_key("zz"), None);
    }

    /// The phone's app pairs with the desk's engine; afterwards each engine
    /// holds the token to control the other, in `pairing.json`.
    #[tokio::test]
    async fn pairing_is_mutual_and_kept_by_the_engines() {
        let dir = std::env::temp_dir().join(format!("motif-mutual-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let phone = Pairing::open(&dir).unwrap();
        let desk = Pairing::in_memory();
        desk.command(PairingCommand::SetAutoApprove {
            preset: Some(Preset::Full),
        })
        .unwrap();
        let request = PairRequest {
            public_key: Some(phone.engine_key().into()),
            ..request(&desk.start().code)
        };
        let paired = desk.redeem(request, peer()).await.unwrap();
        let lan = ["192.168.1.5:7700".to_owned()];

        // The phone's app hands the token to its engine; a repeat (a retried
        // migration) changes nothing.
        for _ in 0..2 {
            phone
                .keep("Desk", desk.engine_key(), &lan, &paired.token)
                .unwrap();
        }
        let to_desk = Controlled {
            id: desk.engine_key().into(),
            name: "Desk".into(),
            addresses: lan.to_vec(),
            token: paired.token.clone(),
        };
        assert_eq!(phone.controlled(), std::slice::from_ref(&to_desk));
        assert!(phone.is_linked(desk.engine_key()));

        // The token the desk gets to control the phone's engine, the same
        // every time it is asked for.
        let grant = phone.grant(desk.engine_key()).unwrap();
        assert_eq!(phone.grant(desk.engine_key()), Some(grant.clone()));
        let desk_here = Who::Device(phone.authenticate(&grant).unwrap());
        assert_eq!(phone.scopes(&desk_here), Preset::Full.scopes());
        assert_eq!(phone.subscribe().borrow().devices.len(), 1);

        let phone_there = Who::Device(paired.device);
        let send = |token: &str| {
            desk.command_as(
                &phone_there,
                PairingCommand::SetEngineKey {
                    key: phone.engine_key().into(),
                    token: Some(token.into()),
                },
            )
        };
        send(&grant).unwrap();
        let logged = desk.subscribe().borrow().log.len();
        send(&grant).unwrap();
        assert_eq!(
            desk.subscribe().borrow().log.len(),
            logged,
            "a repeat changes nothing"
        );
        let to_phone = Controlled {
            id: phone.engine_key().into(),
            name: "Phone".into(),
            addresses: Vec::new(),
            token: grant.clone(),
        };
        assert_eq!(desk.controlled(), [to_phone]);

        // Kept across restarts, and nothing is in the state clients get.
        let again = Pairing::open(&dir).unwrap();
        assert_eq!(again.controlled(), [to_desk]);
        assert_eq!(again.authenticate(&grant), Some(desk_here_id(&again)));
        let state = serde_json::to_string(&*again.subscribe().borrow()).unwrap();
        assert!(!state.contains(&paired.token) && !state.contains(&grant));

        // Removing the desk ends both directions here.
        again.unlink(desk.engine_key());
        assert!(again.controlled().is_empty());
        assert_eq!(again.authenticate(&grant), None);
        // Pairing again gives a new token.
        again.keep("Desk", desk.engine_key(), &lan, "new").unwrap();
        again.lock().saved.devices[0].device.paired_at_ms += 1;
        assert_ne!(again.grant(desk.engine_key()), Some(grant));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn desk_here_id(pairing: &Pairing) -> String {
        pairing.subscribe().borrow().devices[0].id.clone()
    }

    /// Access levels are per direction: lowering what the desk may do on
    /// the phone keeps the link (a refused dial would make the desk forget
    /// the phone) and both tokens. Only Remove ends the relationship.
    #[tokio::test]
    async fn lowering_one_direction_keeps_the_pairing() {
        let phone = Pairing::in_memory();
        let desk = Pairing::in_memory();
        desk.command(PairingCommand::SetAutoApprove {
            preset: Some(Preset::Full),
        })
        .unwrap();
        let request = PairRequest {
            public_key: Some(phone.engine_key().into()),
            ..request(&desk.start().code)
        };
        let paired = desk.redeem(request, peer()).await.unwrap();
        phone
            .keep("Desk", desk.engine_key(), &[], &paired.token)
            .unwrap();
        let grant = phone.grant(desk.engine_key()).unwrap();
        desk.command_as(
            &Who::Device(paired.device.clone()),
            PairingCommand::SetEngineKey {
                key: phone.engine_key().into(),
                token: Some(grant.clone()),
            },
        )
        .unwrap();

        let desk_here = desk_here_id(&phone);
        let lower = |preset| {
            phone.command(PairingCommand::SetPreset {
                device: desk_here.clone(),
                preset,
            })
        };
        lower(Preset::ControlPlayback).unwrap();
        let desk_on_phone = Who::Device(phone.authenticate(&grant).unwrap());
        assert!(phone.allows(&desk_on_phone, Scope::Playback));
        assert!(!phone.allows(&desk_on_phone, Scope::Pairing), "lowered");
        // The phone still answers the desk's dials, so neither forgets.
        assert!(phone.is_linked(desk.engine_key()));
        assert!(desk.is_linked(phone.engine_key()));
        assert_eq!(phone.controlled().len(), 1);
        assert_eq!(desk.controlled().len(), 1);
        let phone_on_desk = Who::Device(desk.authenticate(&paired.token).unwrap());
        assert_eq!(desk.scopes(&phone_on_desk), Preset::Full.scopes());
        assert!(desk.lan_wanted().0, "the desk still has a device");

        lower(Preset::Full).unwrap();
        assert!(phone.is_linked(desk.engine_key()));
        assert!(phone.allows(&desk_on_phone, Scope::Sync));
    }

    /// An engine whose app paired here the old way already has its own
    /// token: it keeps its access, and gets no second token.
    #[tokio::test]
    async fn an_engine_that_paired_here_gets_no_grant() {
        let pairing = Pairing::in_memory();
        pairing
            .command(PairingCommand::SetAutoApprove {
                preset: Some(Preset::ControlPlayback),
            })
            .unwrap();
        let request = PairRequest {
            public_key: Some(key(5)),
            ..request(&pairing.start().code)
        };
        let paired = pairing.redeem(request, peer()).await.unwrap();
        pairing.keep("Desk", &key(5), &[], "its token").unwrap();
        assert_eq!(pairing.grant(&key(5)), None);
        let who = Who::Device(pairing.authenticate(&paired.token).unwrap());
        assert!(!pairing.allows(&who, Scope::Pairing), "its access stays");
        assert_eq!(pairing.controlled()[0].token, "its token");
        assert_eq!(pairing.grant(&key(6)), None, "not linked");
        assert!(pairing.keep("Bad", "abcd", &[], "t").is_err());
    }

    /// A paired browser asks to be let in from away (#337): its iroh key is
    /// derived here, the same each time, admitted at the handshake only as
    /// a remote, never as a linked engine, and dropped with the pairing.
    #[tokio::test]
    async fn a_browser_away_from_home_is_let_in_by_its_key_until_revoked() {
        let pairing = Pairing::in_memory();
        pairing
            .command(PairingCommand::SetAutoApprove {
                preset: Some(Preset::Full),
            })
            .unwrap();
        let browser = pairing
            .redeem(request(&pairing.start().code), peer())
            .await
            .unwrap();
        assert!(pairing.wanted_relays().is_none(), "nobody to talk to yet");

        let secret = pairing.away(&browser.device).unwrap();
        assert_eq!(
            pairing.away(&browser.device).unwrap(),
            secret,
            "safe to repeat"
        );
        let key = net::public_key(&secret);
        assert!(pairing.away_admits(&key));
        assert!(!pairing.is_linked(&key), "not a linked engine: no sync");
        assert_eq!(pairing.key_of(&browser.device), Some(key.clone()));
        assert!(
            pairing.wanted_relays().is_some(),
            "the endpoint runs for it"
        );
        assert!(!pairing.away_admits(&net::public_key(&[7; 32])));

        let app = pairing
            .redeem(
                PairRequest {
                    public_key: Some(net::public_key(&[9; 32])),
                    ..request(&pairing.start().code)
                },
                peer(),
            )
            .await
            .unwrap();
        assert!(pairing.away(&app.device).is_err(), "apps tunnel as engines");

        pairing
            .command(PairingCommand::Revoke {
                device: browser.device,
            })
            .unwrap();
        assert!(!pairing.away_admits(&key));
    }
}
