//! Opening the engine to the LAN while [`Pairing::lan_wanted`] says so: the
//! listener moves from the configured address (loopback) to every interface
//! on the same port, which still serves loopback (Linux won't bind both), and
//! `_motif._tcp` is advertised over mDNS, with the iroh port while there is
//! one (linked engines browse for it, see `links.rs`).

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use mdns_sd::{ServiceDaemon, ServiceInfo};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::watch,
};

use crate::Pairing;

pub(crate) struct LanListener {
    /// `None` only while no bind worked; retried every second.
    listener: Option<TcpListener>,
    bound: SocketAddr,
    /// The configured address, used while the LAN is closed.
    local: SocketAddr,
    pairing: Pairing,
    states: watch::Receiver<protocol::PairingState>,
    advert: Option<Advert>,
    /// Taken from an old listener's backlog as it closed; handed out first.
    drained: Vec<(TcpStream, SocketAddr)>,
    /// The only local addresses connections may come in on besides loopback;
    /// `None`: any.
    only: Option<Vec<IpAddr>>,
    /// The clients of all connections the OS handed over, so a test can tell
    /// one dropped here from one the OS closed unaccepted.
    #[cfg(test)]
    pub(crate) accepted: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<SocketAddr>>>,
}

impl LanListener {
    /// Binds `addr` (port 0 picks one, kept for the LAN) and opens the LAN
    /// at once if pairing wants it.
    pub(crate) async fn bind(addr: SocketAddr, pairing: Pairing) -> std::io::Result<Self> {
        let listener = TcpListener::bind(addr).await?;
        let local = listener.local_addr()?;
        let mut me = Self {
            listener: Some(listener),
            bound: local,
            local,
            states: pairing.subscribe(),
            pairing,
            advert: None,
            drained: Vec::new(),
            only: None,
            #[cfg(test)]
            accepted: Default::default(),
        };
        me.update().await;
        Ok(me)
    }

    pub(crate) fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// Moves the listener and the advert to where pairing wants them; says
    /// how long to wait before asking again if nothing changes.
    async fn update(&mut self) -> Option<Duration> {
        let (wanted, expires) = self.pairing.lan_wanted();
        let target = if wanted {
            let any: IpAddr = match self.local {
                SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
                SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
            };
            SocketAddr::new(any, self.local.port())
        } else {
            self.local
        };
        if target != self.bound || self.listener.is_none() {
            // Frees the port first: the new socket can't share it (SO_REUSEPORT
            // could, but only on Linux, and lets a second engine share the port).
            // Closing resets what waits in the backlog, so that is accepted first.
            // A handshake under way then, or a connection in the microseconds
            // until the bind, still fails and is retried (#141): at connect, or
            // reset or closed (Linux may send a FIN) before any response.
            if let Some(old) = self.listener.take() {
                self.drain(old);
            }
            match TcpListener::bind(target).await {
                Ok(listener) => {
                    tracing::info!(%target, "listening");
                    (self.listener, self.bound) = (Some(listener), target);
                }
                Err(err) => {
                    tracing::warn!(%target, %err, "can't listen");
                    if let Ok(listener) = TcpListener::bind(self.bound).await {
                        self.listener = Some(listener);
                    }
                }
            }
        }
        let open = self.listener.is_some() && self.bound.ip().is_unspecified();
        let only = match self.pairing.lan_network() {
            crate::LanNetwork::Trusted { interface } => Some(interface),
            _ => None,
        };
        let addresses = open.then(|| lan_addresses(self.local.port(), only.as_deref()));
        // On a trusted Wi-Fi, connections that came in another way (mobile data) are refused.
        self.only = only.map(|_| addresses.iter().flatten().map(SocketAddr::ip).collect());
        let iroh = self.pairing.iroh_port();
        let name = self.pairing.engine_name();
        let changed = |a: &Advert| a.iroh != iroh || a.shown != name;
        if open != self.advert.is_some() || self.advert.as_ref().is_some_and(changed) {
            // Withdrawn first: the new one has the same name.
            self.advert = None;
            self.advert = open
                .then(|| Advert::start("_motif._tcp", &self.pairing, self.local.port(), iroh))
                .flatten();
        }
        let stale = {
            let shown = &self.states.borrow().lan;
            shown.open != open || shown.addresses != addresses_text(addresses.as_deref())
        };
        if stale {
            self.pairing.set_lan(addresses);
        }
        let now = engine::wall_clock_ms();
        match self.listener {
            None => Some(Duration::from_secs(1)),
            Some(_) => expires.map(|at| Duration::from_millis(at.saturating_sub(now) + 1)),
        }
    }
}

impl LanListener {
    /// Accepts everything waiting on `listener`, without waiting, and closes it.
    fn drain(&mut self, listener: TcpListener) {
        // std's accept asks the OS directly; tokio's only once its reactor has seen
        // the socket readable.
        let Ok(listener) = listener.into_std() else {
            return;
        };
        while let Ok((stream, peer)) = listener.accept() {
            #[cfg(test)]
            self.accepted.lock().unwrap().insert(peer);
            // Accepted sockets are blocking on Linux, whatever the listener is.
            if stream.set_nonblocking(true).is_ok()
                && let Ok(stream) = TcpStream::from_std(stream)
            {
                self.drained.push((stream, peer));
            }
        }
    }

    fn admits(&self, stream: &TcpStream) -> bool {
        let Some(only) = &self.only else { return true };
        stream.local_addr().is_ok_and(|local| {
            let ip = local.ip().to_canonical();
            ip.is_loopback() || only.contains(&ip)
        })
    }
}

fn addresses_text(addresses: Option<&[SocketAddr]>) -> Vec<String> {
    addresses
        .unwrap_or_default()
        .iter()
        .map(|a| a.to_string())
        .collect()
}

impl axum::serve::Listener for LanListener {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (TcpStream, SocketAddr) {
        let mut wait = None;
        loop {
            if let Some(accepted) = self.drained.pop() {
                return accepted;
            }
            let sleep = tokio::time::sleep(wait.unwrap_or(Duration::MAX));
            let listener = &self.listener;
            tokio::select! {
                Some(accepted) = async { Some(listener.as_ref()?.accept().await) } => {
                    #[cfg(test)]
                    if let Ok((_, peer)) = &accepted {
                        self.accepted.lock().unwrap().insert(*peer);
                    }
                    match accepted {
                        Ok(accepted) if self.admits(&accepted.0) => return accepted,
                        Ok(_) => tracing::debug!("refused a connection off the trusted network"),
                        Err(err) => {
                            // As axum's own listener does: connection errors are
                            // the peer's, others (out of files) need a moment.
                            tracing::debug!(%err, "accept failed");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                }
                Ok(()) = self.states.changed() => {}
                () = sleep, if wait.is_some() => {}
            }
            wait = self.update().await;
        }
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        Ok(self.local)
    }
}

/// A service (`_motif._tcp`, `_mpd._tcp`) with the engine key and name in
/// TXT (and the iroh UDP port, if given), withdrawn when dropped.
pub(crate) struct Advert {
    daemon: ServiceDaemon,
    name: String,
    iroh: Option<u16>,
    /// The engine's name in TXT.
    shown: String,
}

impl Advert {
    pub(crate) fn start(
        service: &str,
        pairing: &Pairing,
        port: u16,
        iroh: Option<u16>,
    ) -> Option<Self> {
        let key = pairing.engine_key();
        let short = &key[..8];
        let shown = pairing.engine_name();
        let txt: Vec<(&str, String)> = [("id", key.to_owned()), ("name", shown.clone())]
            .into_iter()
            .chain(iroh.map(|p| ("iroh", p.to_string())))
            .collect();
        let service = ServiceInfo::new(
            &format!("{service}.local."),
            // Unique on the LAN, which names needn't be; browsers show `name`.
            &format!("Motif {short}"),
            &format!("motif-{short}.local."),
            (),
            port,
            &txt[..],
        )
        .map(ServiceInfo::enable_addr_auto);
        let advert = service.and_then(|service| {
            let daemon = ServiceDaemon::new()?;
            let name = service.get_fullname().to_owned();
            daemon.register(service)?;
            Ok(Self {
                daemon,
                name,
                iroh,
                shown,
            })
        });
        advert
            .inspect_err(|err| tracing::warn!(%err, "can't advertise over mDNS"))
            .ok()
    }
}

impl Drop for Advert {
    fn drop(&mut self) {
        let _ = self.daemon.unregister(&self.name);
        let _ = self.daemon.shutdown();
    }
}

/// This machine's IPv4 LAN addresses with `port`, the likeliest first.
// shortcut: IPv4 only, so an IPv6-only LAN gets no address (mDNS still works); add IPv6 if someone has one.
/// Only those on interface `only`, if given.
fn lan_addresses(port: u16, only: Option<&str>) -> Vec<SocketAddr> {
    let found: Vec<(String, Ipv4Addr)> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.ip() {
            IpAddr::V4(ip) => Some((i.name, ip)),
            IpAddr::V6(_) => None,
        })
        .filter(|(_, ip)| !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified())
        .collect();
    pick(found, only)
        .into_iter()
        .map(|ip| SocketAddr::new(ip.into(), port))
        .collect()
}

/// `found`'s addresses on interface `only` (all if `None`), the likeliest first.
fn pick(mut found: Vec<(String, Ipv4Addr)>, only: Option<&str>) -> Vec<Ipv4Addr> {
    found.retain(|(name, _)| only.is_none_or(|only| name == only));
    found.sort_by_key(|(name, ip)| likeliness(name, *ip));
    found.dedup_by_key(|(_, ip)| *ip);
    found.into_iter().map(|(_, ip)| ip).collect()
}

/// Sort key, smallest likeliest: real interfaces before virtual ones
/// (containers, VMs, VPNs), then home networks' usual ranges.
fn likeliness(name: &str, ip: Ipv4Addr) -> (bool, u8) {
    const VIRTUAL: &[&str] = &[
        "docker",
        "br-",
        "veth",
        "virbr",
        "vmnet",
        "vboxnet",
        "lxc",
        "lxd",
        "podman",
        "cni",
        "flannel",
        "tun",
        "tap",
        "wg",
        "tailscale",
        "zt",
        "utun",
    ];
    let virtual_ = VIRTUAL.iter().any(|v| name.starts_with(v));
    let [a, b, ..] = ip.octets();
    let range = match (a, b) {
        (192, 168) => 0,
        (10, _) => 1,
        (172, 16..=31) => 2,
        _ => 3,
    };
    (virtual_, range)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Forgetting the phone's current Wi-Fi mid-jam (#354): the listener goes back to loopback and the
    /// jam's ticket loses its LAN addresses.
    #[tokio::test]
    async fn an_untrusted_network_shuts_the_listener_and_empties_the_ticket() {
        use axum::serve::Listener;
        let pairing = Pairing::in_memory();
        pairing.set_lan_network(crate::LanNetwork::Any);
        pairing.command(protocol::PairingCommand::StartJam).unwrap();
        let mut listener = LanListener::bind("127.0.0.1:0".parse().unwrap(), pairing.clone())
            .await
            .unwrap();
        assert!(pairing.subscribe().borrow().lan.open, "a jam opens it");
        // The listener follows the state while accepting, as under axum.
        let accepting = tokio::spawn(async move {
            loop {
                listener.accept().await;
            }
        });
        pairing.set_lan_network(crate::LanNetwork::Untrusted);
        let mut states = pairing.subscribe();
        tokio::time::timeout(Duration::from_secs(5), states.wait_for(|s| !s.lan.open))
            .await
            .expect("the LAN stayed open")
            .unwrap();
        assert!(!pairing.lan_wanted().0);
        let session = pairing.subscribe().borrow().jam.session.clone().unwrap();
        assert!(session.ticket.lan.is_empty(), "{:?}", session.ticket.lan);
        accepting.abort();
    }

    /// A phone on its trusted Wi-Fi lists only that, not its mobile data (#354).
    #[test]
    fn only_the_trusted_interface_is_listed() {
        let found = || {
            vec![
                ("rmnet_data1".to_string(), Ipv4Addr::new(10, 91, 33, 41)),
                ("wlan0".to_string(), Ipv4Addr::new(192, 168, 1, 117)),
            ]
        };
        let wifi = Ipv4Addr::new(192, 168, 1, 117);
        assert_eq!(pick(found(), Some("wlan0")), [wifi]);
        assert_eq!(pick(found(), None).len(), 2, "a computer lists all");
        assert_eq!(pick(found(), None)[0], wifi, "likeliest first");
    }

    #[test]
    fn home_networks_come_before_containers_and_vpns() {
        let mut found = [
            ("docker0", Ipv4Addr::new(172, 17, 0, 1)),
            ("wg0", Ipv4Addr::new(10, 8, 0, 2)),
            ("eth1", Ipv4Addr::new(10, 0, 0, 5)),
            ("wlan0", Ipv4Addr::new(192, 168, 1, 20)),
            ("eth2", Ipv4Addr::new(100, 64, 3, 1)),
        ];
        found.sort_by_key(|(name, ip)| likeliness(name, *ip));
        let names: Vec<_> = found.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["wlan0", "eth1", "eth2", "wg0", "docker0"]);
    }
}
