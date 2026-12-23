//! Wi-Fi networks the phone trusts (#354), by name (SSID): only on one does it
//! open the LAN at all (jams, paired devices, pairing), and only on that
//! Wi-Fi's interface, so guests on the same Wi-Fi skip the relay. Mobile data
//! and networks with no name (Location off or not allowed) never do. Kept by
//! the shell, not the engine: the phone's network callback reports here with
//! the window paused, and the result goes to `Pairing::set_lan_network`.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use serde::Serialize;
use server::LanNetwork;
use tauri::State;

use crate::remote::OwnEngine;

/// The phone's network now, and whether it is trusted.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Now {
    /// On Wi-Fi (else mobile data, or nothing).
    pub wifi: bool,
    /// The Wi-Fi's name, when Android gives it (precise Location allowed and on).
    pub ssid: Option<String>,
    pub trusted: bool,
    /// The Wi-Fi's interface ("wlan0"), the only one the LAN opens on.
    #[serde(skip)]
    interface: Option<String>,
}

impl Now {
    fn network(&self) -> LanNetwork {
        match (&self.interface, self.trusted) {
            (Some(interface), true) => LanNetwork::Trusted {
                interface: interface.clone(),
            },
            _ => LanNetwork::Untrusted,
        }
    }
}

pub struct Wifi {
    /// Where the trusted names are kept; `None`: in memory only.
    file: Option<PathBuf>,
    inner: Mutex<(Vec<String>, Now)>,
}

impl Wifi {
    pub fn open(file: Option<PathBuf>) -> Self {
        let trusted = file
            .as_ref()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            file,
            inner: Mutex::new((trusted, Now::default())),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (Vec<String>, Now)> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The network changed (or only its details): where the LAN may open now. Only phones report.
    #[cfg(any(test, target_os = "android"))]
    pub fn seen(&self, wifi: bool, ssid: Option<String>, interface: Option<String>) -> LanNetwork {
        let mut inner = self.lock();
        let ssid = ssid.filter(|_| wifi);
        let trusted = ssid.as_ref().is_some_and(|s| inner.0.contains(s));
        inner.1 = Now {
            wifi,
            ssid,
            trusted,
            interface: interface.filter(|_| wifi),
        };
        inner.1.network()
    }

    pub fn now(&self) -> Now {
        self.lock().1.clone()
    }

    pub fn trusted(&self) -> Vec<String> {
        self.lock().0.clone()
    }

    /// Whether to keep the app going in the background so other devices reach it (`ReachService.kt`).
    /// Also away from the trusted Wi-Fi: Android refuses to start the service from the background,
    /// so stopped there, the phone would stay out of reach on coming home until it is opened.
    #[cfg(any(test, target_os = "android"))]
    pub fn keeps_reachable(&self, pairing: &protocol::PairingState) -> bool {
        let lan = &pairing.lan;
        lan.open || lan.allowed && !pairing.devices.is_empty() && !self.lock().0.is_empty()
    }

    /// Trusts network `ssid`, or forgets it; where the LAN may open now. Safe to repeat.
    pub fn trust(&self, ssid: &str, trusted: bool) -> LanNetwork {
        let mut inner = self.lock();
        inner.0.retain(|s| s != ssid);
        if trusted {
            inner.0.push(ssid.to_owned());
        }
        if let Some(file) = &self.file {
            let json = serde_json::to_vec(&inner.0).expect("strings serialize");
            if let Err(err) = std::fs::write(file, json) {
                tracing::warn!(%err, "can't keep the trusted Wi-Fi networks");
            }
        }
        let (list, now) = &mut *inner;
        now.trusted = now.ssid.as_ref().is_some_and(|s| list.contains(s));
        now.network()
    }
}

/// Tells this app's engine where the LAN may open.
fn tell(own: &OwnEngine, network: LanNetwork) {
    if let Some(pairing) = &own.0 {
        pairing.set_lan_network(network);
    }
}

/// The phone's network now, for the trust prompt and Settings.
#[tauri::command]
pub fn wifi_now(wifi: State<'_, Arc<Wifi>>) -> Now {
    wifi.now()
}

/// The trusted networks, for Settings.
#[tauri::command]
pub fn trusted_wifi(wifi: State<'_, Arc<Wifi>>) -> Vec<String> {
    wifi.trusted()
}

/// Forgets trusted network `ssid`; on it, the LAN closes at once.
#[tauri::command]
pub fn forget_wifi(ssid: String, wifi: State<'_, Arc<Wifi>>, own: State<'_, OwnEngine>) {
    tell(&own, wifi.trust(&ssid, false));
}

/// Trusts the Wi-Fi in use, asking Android for its name (and Location, the first time): its name, or why
/// it can't tell.
#[tauri::command]
pub async fn trust_wifi(
    app: tauri::AppHandle,
    wifi: State<'_, Arc<Wifi>>,
    own: State<'_, OwnEngine>,
) -> Result<String, String> {
    #[cfg(target_os = "android")]
    {
        use tauri::Manager;
        let name =
            crate::media::wifi_name(&app.state::<crate::media::Kotlin<tauri::Wry>>()).await?;
        let ssid = match name {
            crate::media::WifiName {
                ssid: Some(ssid), ..
            } => ssid,
            crate::media::WifiName { allowed: false, .. } => {
                return Err("Motif isn't allowed precise Location, which Android needs to name Wi-Fi networks.".into());
            }
            crate::media::WifiName {
                location_on: false, ..
            } => {
                return Err(
                    "Location is off, and Android names Wi-Fi networks only with it on.".into(),
                );
            }
            _ => return Err("Android didn't name this Wi-Fi network.".into()),
        };
        // The network listener has heard the name too (`Metered.relisten`), in either order.
        tell(&own, wifi.trust(&ssid, true));
        Ok(ssid)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, wifi, own);
        Err("only phones trust networks".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> Option<String> {
        Some("Home-5G".into())
    }

    fn wlan() -> Option<String> {
        Some("wlan0".into())
    }

    fn trusted() -> LanNetwork {
        LanNetwork::Trusted {
            interface: "wlan0".into(),
        }
    }

    #[test]
    fn only_a_trusted_named_wifi_opens_the_lan_and_only_on_its_interface() {
        let wifi = Wifi::open(None);
        assert_eq!(
            wifi.seen(true, home(), wlan()),
            LanNetwork::Untrusted,
            "not trusted yet"
        );
        assert_eq!(wifi.trust("Home-5G", true), trusted());
        assert!(wifi.now().trusted);
        assert_eq!(
            wifi.seen(false, None, Some("rmnet0".into())),
            LanNetwork::Untrusted,
            "mobile data"
        );
        assert_eq!(
            wifi.seen(true, None, wlan()),
            LanNetwork::Untrusted,
            "a Wi-Fi with no name"
        );
        assert_eq!(
            wifi.seen(true, Some("Cafe".into()), wlan()),
            LanNetwork::Untrusted
        );
        assert_eq!(
            wifi.seen(true, home(), None),
            LanNetwork::Untrusted,
            "no interface to listen on"
        );
        assert_eq!(wifi.seen(true, home(), wlan()), trusted(), "back home");
    }

    #[test]
    fn mobile_data_never_opens_it_whatever_name_came_with_it() {
        let wifi = Wifi::open(None);
        wifi.trust("Home-5G", true);
        assert_eq!(wifi.seen(false, home(), wlan()), LanNetwork::Untrusted);
        assert_eq!(wifi.now().ssid, None);
    }

    #[test]
    fn forgetting_the_network_in_use_closes_it_and_others_dont() {
        let wifi = Wifi::open(None);
        wifi.seen(true, home(), wlan());
        wifi.trust("Home-5G", true);
        assert_eq!(
            wifi.trust("Work", true),
            trusted(),
            "trusting another keeps this one"
        );
        assert_eq!(wifi.trust("Work", false), trusted());
        assert_eq!(wifi.trust("Home-5G", false), LanNetwork::Untrusted);
        assert!(!wifi.now().trusted);
        assert!(wifi.trusted().is_empty());
    }

    #[test]
    fn it_stays_reachable_only_for_paired_devices_on_some_trusted_wifi() {
        let mut state = protocol::PairingState::default();
        let wifi = Wifi::open(None);
        wifi.trust("Home-5G", true);
        state.lan.allowed = true;
        assert!(!wifi.keeps_reachable(&state), "nobody paired");
        state.devices.push(protocol::PairedDevice {
            id: "desk".into(),
            name: "Desk".into(),
            public_key: None,
            scopes: Vec::new(),
            paired_at_ms: 0,
            last_seen_ms: None,
        });
        assert!(wifi.keeps_reachable(&state), "closed LAN: away from home");
        state.lan.allowed = false;
        assert!(!wifi.keeps_reachable(&state), "switched off");
        state.lan.open = true;
        assert!(wifi.keeps_reachable(&state), "a jam opened it");
        (state.lan.open, state.lan.allowed) = (false, true);
        wifi.trust("Home-5G", false);
        assert!(!wifi.keeps_reachable(&state), "no Wi-Fi it could open on");
    }

    #[test]
    fn trusting_twice_keeps_one_and_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("motif-wifi-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("trusted-wifi.json");
        let wifi = Wifi::open(Some(file.clone()));
        wifi.trust("Home-5G", true);
        wifi.trust("Home-5G", true);
        let again = Wifi::open(Some(file));
        assert_eq!(again.trusted(), vec!["Home-5G".to_string()]);
        assert_eq!(again.seen(true, home(), wlan()), trusted());
        let _ = std::fs::remove_dir_all(dir);
    }
}
