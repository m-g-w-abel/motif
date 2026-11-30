//! What the download notification says (`DownloadService.kt`), from how downloading is going.

use protocol::{DownloadStatus, NetState};

/// The notification: the service stays up while songs `waiting`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Notice {
    pub waiting: u32,
    /// The songs coming now together, in percent; -1 before their first bytes.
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
        percent: match downloads.fetching.len() as i32 {
            0 => -1,
            n => {
                downloads
                    .fetching
                    .iter()
                    .map(|f| i32::from(f.percent))
                    .sum::<i32>()
                    / n
            }
        },
        paused: net.metered && !net.downloads_on_metered,
        failed: downloads.error.is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::Fetching;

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
    fn the_percent_is_the_songs_coming_now_together_or_minus_one() {
        let mut downloads = status(3, None);
        assert_eq!(notice(&downloads, &NetState::default()).percent, -1);
        let fetching = |n, percent| Fetching {
            source: format!("remote:e:{n}"),
            percent,
        };
        downloads.fetching = vec![fetching(1, 42)];
        assert_eq!(notice(&downloads, &NetState::default()).percent, 42);
        downloads.fetching = vec![fetching(1, 90), fetching(2, 30), fetching(3, 0)];
        assert_eq!(notice(&downloads, &NetState::default()).percent, 40);
    }
}
