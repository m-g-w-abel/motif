//! What the download notification says (`DownloadService.kt`), from how downloading is going.

use protocol::{DownloadStatus, Fetching, NetState};

/// The notification: the service stays up while songs `waiting`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Notice {
    pub waiting: u32,
    /// The song coming now, in percent; -1 before its first bytes.
    pub percent: i32,
    /// Held for Wi-Fi: the network is metered and mobile data isn't allowed.
    pub paused: bool,
    /// The last attempt failed (no engine reachable yet); the retry comes by itself.
    pub failed: bool,
}

pub fn notice(downloads: &DownloadStatus, net: &NetState) -> Notice {
    Notice {
        // A failed song keeps the service: Android 12+ refuses to start it again from the background.
        waiting: downloads.waiting,
        percent: downloads
            .fetching
            .as_ref()
            .map_or(-1, |Fetching { percent, .. }| i32::from(*percent)),
        paused: net.metered && !net.downloads_on_metered,
        failed: downloads.error.is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(waiting: u32, error: Option<&str>) -> DownloadStatus {
        DownloadStatus {
            waiting,
            error: error.map(Into::into),
            ..Default::default()
        }
    }

    #[test]
    fn a_failed_attempt_keeps_the_songs_waiting_so_the_service_stays_up() {
        let notice = notice(
            &status(7, Some("no engine reachable")),
            &NetState::default(),
        );
        assert_eq!((notice.waiting, notice.failed), (7, true));
    }

    #[test]
    fn a_metered_network_pauses_unless_mobile_data_is_allowed() {
        let metered = |allowed| NetState {
            metered: true,
            downloads_on_metered: allowed,
            ..Default::default()
        };
        assert!(notice(&status(3, None), &metered(false)).paused);
        assert!(!notice(&status(3, None), &metered(true)).paused);
        assert!(!notice(&status(3, None), &NetState::default()).paused);
    }

    #[test]
    fn the_percent_is_the_song_coming_now_or_minus_one() {
        let mut downloads = status(3, None);
        assert_eq!(notice(&downloads, &NetState::default()).percent, -1);
        downloads.fetching = Some(Fetching {
            source: "remote:e:1".into(),
            percent: 42,
        });
        assert_eq!(notice(&downloads, &NetState::default()).percent, 42);
    }
}
