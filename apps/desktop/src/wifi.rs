//! Wi-Fi networks trusted for jams (#354), by name (SSID): on one, a phone's
//! jam opens the LAN, so guests on the same Wi-Fi skip the relay. Mobile data
//! and networks with no name (Location off or not allowed) never do. Kept by
//! the shell, not the engine: the phone's network callback reports here with
//! the window paused, and the result goes to `Pairing::set_jam_lan`.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use serde::Serialize;
use tauri::State;

use crate::remote::OwnEngine;

/// The phone's network now, and whether a jam may use its LAN.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Now {
    /// On Wi-Fi (else mobile data, or nothing).
    pub wifi: bool,
    /// The Wi-Fi's name, when Android gives it (precise Location allowed and on).
    pub ssid: Option<String>,
    pub trusted: bool,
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

    /// The network changed (or only its details): whether a jam may open the LAN now. Only phones report.
    #[cfg(any(test, target_os = "android"))]
    pub fn seen(&self, wifi: bool, ssid: Option<String>) -> bool {
        let mut inner = self.lock();
        let ssid = ssid.filter(|_| wifi);
        let trusted = ssid.as_ref().is_some_and(|s| inner.0.contains(s));
        inner.1 = Now {
            wifi,
            ssid,
            trusted,
        };
        trusted
    }

    pub fn now(&self) -> Now {
        self.lock().1.clone()
    }

    pub fn trusted(&self) -> Vec<String> {
        self.lock().0.clone()
    }

    /// Trusts network `ssid`, or forgets it; whether a jam may open the LAN now. Safe to repeat.
    pub fn trust(&self, ssid: &str, trusted: bool) -> bool {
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
        now.trusted
    }
}

/// Tells this app's engine whether a jam may open the LAN.
fn tell(own: &OwnEngine, lan: bool) {
    if let Some(pairing) = &own.0 {
        pairing.set_jam_lan(lan);
    }
}

/// The phone's network now, for the trust prompt.
#[tauri::command]
pub fn jam_wifi(wifi: State<'_, Arc<Wifi>>) -> Now {
    wifi.now()
}

/// The trusted networks, for Settings.
#[tauri::command]
pub fn trusted_wifi(wifi: State<'_, Arc<Wifi>>) -> Vec<String> {
    wifi.trusted()
}

/// Forgets trusted network `ssid`; a jam on it closes the LAN at once.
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
        wifi.seen(true, Some(ssid.clone()));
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

    #[test]
    fn only_a_trusted_named_wifi_opens_the_lan() {
        let wifi = Wifi::open(None);
        assert!(!wifi.seen(true, home()), "not trusted yet");
        assert!(wifi.trust("Home-5G", true));
        assert!(wifi.now().trusted);
        assert!(!wifi.seen(false, None), "mobile data");
        assert!(!wifi.seen(true, None), "a Wi-Fi with no name");
        assert!(!wifi.seen(true, Some("Cafe".into())));
        assert!(wifi.seen(true, home()), "back home");
    }

    #[test]
    fn mobile_data_never_opens_it_whatever_name_came_with_it() {
        let wifi = Wifi::open(None);
        wifi.trust("Home-5G", true);
        assert!(!wifi.seen(false, home()));
        assert_eq!(wifi.now().ssid, None);
    }

    #[test]
    fn forgetting_the_network_in_use_closes_it_and_others_dont() {
        let wifi = Wifi::open(None);
        wifi.seen(true, home());
        wifi.trust("Home-5G", true);
        assert!(wifi.trust("Work", true), "trusting another keeps this one");
        assert!(wifi.trust("Work", false));
        assert!(!wifi.trust("Home-5G", false));
        assert!(!wifi.now().trusted);
        assert!(wifi.trusted().is_empty());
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
        assert!(again.seen(true, home()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
