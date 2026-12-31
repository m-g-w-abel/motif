//! Other sites (#382): any page yt-dlp plays (Niconico, Mixcloud,
//! Bilibili, SoundCloud, …), pasted into search as a link. A song's id is
//! its page's URL; there is no searching by words.

use std::{io, path::PathBuf};

use engine::Opened;
use protocol::SourceStatus;

use crate::{
    Album, Fetched, Item, Source, Track,
    online::is_link,
    youtube::{Skip, fetched, off_topic_while, skipping, video_id},
    ytdlp::{Fetches, SignIn, YtDlp, is_youtube},
};

pub struct Links {
    /// Songs being fetched, and the parts of a YouTube video's to skip.
    fetches: Fetches<Skip>,
}

impl Links {
    /// Fetches songs into `dir`, emptied first.
    pub fn new(dir: PathBuf) -> Self {
        Self {
            fetches: Fetches::new(dir),
        }
    }

    fn look_up(&self, url: &str, secret: Option<&str>) -> Result<Item, String> {
        // Remote clients send ids, and yt-dlp takes more than links ("ytsearch:").
        if !is_link(url) {
            return Err("that isn't a link".into());
        }
        let jar = self.fetches.scratch().map_err(|e| e.to_string())?;
        ytdlp(url, secret)?.look_up(url, &jar)
    }
}

/// The yt-dlp for `url`, signed in to YouTube with `secret` (YouTube Music's)
/// for YouTube's own pages only.
fn ytdlp(url: &str, secret: Option<&str>) -> Result<YtDlp, String> {
    let ytdlp = YtDlp::find().map_err(|status| format!("{status:?}"))?;
    let sign_in = secret
        .filter(|_| is_youtube(url))
        .and_then(|s| SignIn::parse(s).ok());
    Ok(ytdlp.signed_in(sign_in))
}

impl Source for Links {
    fn id(&self) -> &'static str {
        "links"
    }

    fn name(&self) -> &'static str {
        "Other sites (yt-dlp)"
    }

    fn status(&self) -> SourceStatus {
        match YtDlp::find() {
            Ok(_) => SourceStatus::Working,
            Err(status) => status,
        }
    }

    fn takes_links(&self) -> bool {
        true
    }

    fn sign_in_of(&self) -> &'static str {
        "youtube"
    }

    fn search(&self, query: &str, secret: Option<&str>) -> Result<Vec<Item>, String> {
        match is_link(query) {
            true => Ok(vec![self.look_up(query, secret)?]),
            false => Ok(Vec::new()),
        }
    }

    fn track(&self, id: &str, secret: Option<&str>) -> Result<Track, String> {
        match self.look_up(id, secret)? {
            Item::Track(track) => Ok(track),
            _ => Err("that link is a playlist, not a song".into()),
        }
    }

    fn album(&self, id: &str, secret: Option<&str>) -> Result<Album, String> {
        match self.look_up(id, secret)? {
            Item::Album(album) => Ok(album),
            _ => Err("that link is a song, not a playlist".into()),
        }
    }

    fn open(&self, id: &str, secret: Option<&str>) -> io::Result<Opened> {
        let (download, skip) = self.fetches.get(id, |file| {
            let ytdlp = ytdlp(id, secret).map_err(io::Error::other)?;
            let fetch = || ytdlp.fetch(id, "bestaudio/best", file);
            match video_id(id) {
                // Skipped as YouTube Music's songs are (#409).
                Some(video) => off_topic_while(&video, fetch),
                None => Ok((fetch()?, Skip::new())),
            }
        })?;
        skipping(download, skip)
    }

    fn fetched(&self, id: &str) -> Option<Fetched> {
        fetched(&self.fetches, id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn an_id_that_isnt_a_link_never_reaches_yt_dlp() {
        let dir = std::env::temp_dir().join(format!("motif-links-id-{}", std::process::id()));
        let links = Links::new(dir);
        for id in ["ytsearch:band", "file:///etc/passwd", "--version"] {
            assert_eq!(links.album(id, None).unwrap_err(), "that isn't a link");
        }
    }

    /// Plays links for real, through yt-dlp on PATH:
    /// `cargo test -p sources -- --ignored`.
    #[test]
    #[ignore = "reaches Niconico and Mixcloud; needs a recent yt-dlp"]
    fn niconico_and_mixcloud_links_play() {
        let dir = std::env::temp_dir().join(format!("motif-links-{}", std::process::id()));
        let links = Arc::new(Links::new(dir.clone()));
        for (link, seconds) in [
            ("https://www.nicovideo.jp/watch/sm9", 320.0),
            ("https://www.mixcloud.com/dholbach/cryptkeeper/", 3723.0),
        ] {
            let found = links.search(link, None).unwrap();
            let [Item::Track(song)] = &found[..] else {
                panic!("one song: {found:?}");
            };
            assert_eq!(song.id, link);
            let opener = links.clone();
            let id = song.id.clone();
            let stream = engine::Source::Stream {
                name: format!("links:{link}"),
                open: Arc::new(move || opener.open(&id, None)),
                streamed: tokio::sync::watch::channel(None).1,
                observe: None,
            };
            let plugins = engine::audio::decoder::all();
            let mut song = engine::audio::decoder::open(&stream, &plugins).unwrap();
            let (rate, channels) = (song.sample_rate() as f64, song.channels() as f64);
            let reached = song.seek(std::time::Duration::from_secs(60)).unwrap();
            assert!(reached.as_secs_f64() > 59.0, "seeks: {reached:?}");
            let mut out = Vec::new();
            while song.decode(&mut out).unwrap() {}
            let heard = 60.0 + out.len() as f64 / (rate * channels);
            assert!(
                (heard - seconds).abs() < 3.0,
                "{link}: {heard} s of {seconds}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
