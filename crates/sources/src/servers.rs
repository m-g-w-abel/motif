//! Media servers (#381): Subsonic servers (Navidrome, Funkwhale, Gonic…)
//! and Jellyfin, added by address and sign-in. One source, `server`, plays
//! them all: its song ids are `<server>:<the server's song id>`. Each
//! server's whole song list goes into the library (library's servers.rs),
//! refreshed by the server crate; what a sign-in gives back (a Subsonic
//! token, a Jellyfin access token) is kept in the keyring, never the password.

use std::{
    collections::HashMap,
    io::{self, Read, Seek, SeekFrom},
    path::PathBuf,
    sync::{Mutex, OnceLock, Weak},
    time::SystemTime,
};

use engine::{ByteSource, Opened};
use library::catalog::CatalogTrack;
use md5::Digest;
use protocol::{MediaServer, ServerKind, ServerSignIn, SourceKind};
use reqwest::header::{AUTHORIZATION, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Fetched, Source, kept::Kept, online::client, ytdlp::Fetches};

/// The source's id: [`protocol::TrackRef::source`] of servers' songs.
pub const ID: &str = "server";

/// Songs asked for per page of a server's list.
const PAGE: usize = 500;

/// Subsonic API version asked for: 1.13 brought token sign-in.
const SUBSONIC_VERSION: &str = "1.16.1";

/// A server added, as kept in `servers.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Server {
    id: String,
    kind: ServerKind,
    /// With its scheme, without a trailing `/`.
    url: String,
    user: String,
    name: String,
    /// Subsonic's token is md5(password + salt): the salt is kept here, the
    /// token in the keyring, so the password itself is never kept.
    #[serde(default)]
    salt: String,
}

/// A song as a server lists it: its id there, its tags, its cover's id.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Song {
    pub id: String,
    pub track: CatalogTrack,
    pub cover: Option<String>,
}

#[derive(Default)]
pub struct Servers {
    /// Where the list is kept; `None` keeps nothing.
    file: Option<PathBuf>,
    list: Mutex<Vec<Server>>,
    host: OnceLock<Weak<crate::Host>>,
    /// Covers by art key: the server and its id for the cover, learned at
    /// each refresh so the art route can fetch them.
    covers: Mutex<HashMap<String, (String, String)>>,
    /// What each server's last refresh found: its song count, or why not.
    refreshed: Mutex<HashMap<String, Result<u32, String>>>,
    /// Album walks of servers that list no songs without a search.
    walks: Mutex<HashMap<String, Walked>>,
    /// The songs being measured, fetched whole ([`Source::fetch_whole`]);
    /// `None` where nothing is kept.
    fetches: Option<Fetches<(), Kept>>,
}

impl Servers {
    /// The servers kept in `file`, songs fetched into a folder beside it.
    pub(crate) fn open(file: Option<PathBuf>) -> Self {
        let list = (file.as_ref())
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let songs = file.as_ref().map(|f| f.with_file_name("sources"));
        Self {
            fetches: songs.map(|dir| Fetches::new(dir.join("servers"))),
            file,
            list: Mutex::new(list),
            ..Default::default()
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Server>> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, list: &[Server]) {
        let Some(file) = &self.file else { return };
        let kept = serde_json::to_vec_pretty(list)
            .map_err(io::Error::other)
            .and_then(|json| integrations::settings::replace(file, &json));
        if let Err(err) = kept {
            tracing::warn!(%err, "can't save the media servers");
        }
    }

    fn server(&self, id: &str) -> Option<Server> {
        self.lock().iter().find(|s| s.id == id).cloned()
    }

    fn host(&self) -> Option<crate::Sources> {
        Some(crate::Sources(self.host.get()?.upgrade()?))
    }

    fn secret(&self, server: &str) -> Option<String> {
        self.host()?.secret(&secret_of(server))
    }

    /// Signs in to the server `add` names and keeps it (in place of one
    /// with the same address and user). Blocks on the network.
    pub(crate) fn add(&self, add: &ServerSignIn) -> Result<(), String> {
        let host = self.host().ok_or("sign-ins can't be kept here")?;
        let (server, secret) = sign_in(add)?;
        host.keep_secret(&secret_of(&server.id), Some(&secret))?;
        let mut list = self.lock();
        list.retain(|s| s.id != server.id);
        list.push(server);
        self.save(&list);
        Ok(())
    }

    /// Forgets server `id` and its sign-in. Safe to repeat.
    pub(crate) fn remove(&self, id: &str) -> Result<(), String> {
        if let Some(host) = self.host() {
            host.keep_secret(&secret_of(id), None)?;
        }
        let mut list = self.lock();
        list.retain(|s| s.id != id);
        self.save(&list);
        self.refreshed.lock().unwrap().remove(id);
        self.walks.lock().unwrap().remove(id);
        Ok(())
    }

    pub(crate) fn ids(&self) -> Vec<String> {
        self.lock().iter().map(|s| s.id.clone()).collect()
    }

    /// Server `id`'s songs, for the library, each cover an art key. Blocks
    /// on the network; what it found is shown with the server.
    pub(crate) fn songs(&self, id: &str) -> Result<Vec<(String, CatalogTrack)>, String> {
        let found = (|| {
            let server = self.server(id).ok_or("no such server")?;
            let secret = self.secret(id).ok_or("signed out: add the server again")?;
            match server.kind {
                ServerKind::Subsonic => {
                    let mut walks = self.walks.lock().unwrap();
                    subsonic_songs(&server, &secret, walks.entry(id.to_owned()).or_default())
                }
                ServerKind::Jellyfin => jellyfin_songs(&server, &secret),
            }
        })();
        let counted = found.as_ref().map(|s| s.len() as u32).map_err(Clone::clone);
        self.refreshed
            .lock()
            .unwrap()
            .insert(id.to_owned(), counted);
        let mut covers = self.covers.lock().unwrap();
        Ok(found?
            .into_iter()
            .map(|song| {
                let mut track = song.track;
                track.art = song.cover.map(|cover| {
                    let key = art_key(id, &cover);
                    covers.insert(key.clone(), (id.to_owned(), cover));
                    key
                });
                (song.id, track)
            })
            .collect())
    }

    /// The URL of cover `key`, if it is a server's.
    pub(crate) fn cover_url(&self, key: &str) -> Option<String> {
        let (id, cover) = self.covers.lock().unwrap().get(key)?.clone();
        let server = self.server(&id)?;
        Some(match server.kind {
            ServerKind::Subsonic => {
                let secret = self.secret(&id)?;
                let cover = encode(&cover);
                subsonic_url(
                    &server,
                    &secret,
                    "getCoverArt",
                    &format!("id={cover}&size=600"),
                )
            }
            // Jellyfin serves pictures without a sign-in.
            ServerKind::Jellyfin => {
                format!(
                    "{}/Items/{}/Images/Primary?maxHeight=600",
                    server.url,
                    encode(&cover)
                )
            }
        })
    }

    /// The servers as Settings shows them.
    pub(crate) fn shown(&self) -> Vec<MediaServer> {
        let refreshed = self.refreshed.lock().unwrap();
        self.lock()
            .iter()
            .map(|s| MediaServer {
                id: s.id.clone(),
                kind: s.kind,
                url: s.url.clone(),
                user: s.user.clone(),
                name: s.name.clone(),
                songs: refreshed.get(&s.id).and_then(|r| r.as_ref().ok().copied()),
                error: refreshed.get(&s.id).and_then(|r| r.as_ref().err().cloned()),
            })
            .collect()
    }
}

impl Source for Servers {
    fn id(&self) -> &'static str {
        ID
    }

    fn name(&self) -> &'static str {
        "Media servers"
    }

    fn kind(&self) -> SourceKind {
        SourceKind::MediaServer
    }

    fn attach(&self, host: &crate::Sources) {
        let _ = self.host.set(std::sync::Arc::downgrade(&host.0));
    }

    /// Nothing: a server's songs are in the library, found there.
    fn search(&self, _: &str, _: Option<&str>) -> Result<Vec<crate::Item>, String> {
        Ok(Vec::new())
    }

    fn open(&self, id: &str, _: Option<&str>) -> io::Result<Opened> {
        self.play(id, self.remote(id)?)
    }

    fn fetch_whole(&self, id: &str) {
        if let Err(err) = self.remote(id).and_then(|file| self.keep(id, file)) {
            tracing::debug!(%err, "a server's song isn't kept; it is read as it plays");
        }
    }

    fn fetched(&self, id: &str) -> Option<Fetched> {
        let wait = self.fetches.as_ref()?.fetched(id)?;
        Some(Box::new(move || {
            let (kept, ()) = wait()?;
            Some(std::sync::Arc::new(move || {
                Ok(Opened::Bytes(Box::new(kept.reader())))
            }))
        }))
    }
}

impl Servers {
    /// Song `id` from the file it is being fetched into, if it is, else from
    /// its server.
    fn play(&self, id: &str, file: RemoteFile) -> io::Result<Opened> {
        let held = self.fetches.as_ref().and_then(|f| f.held(id));
        Ok(Opened::Bytes(match held {
            Some((kept, ())) => Box::new(kept.reader()),
            None => Box::new(Remote::open(file)?),
        }))
    }

    /// Fetches song `id` whole from now on, unless it is being already.
    fn keep(&self, id: &str, file: RemoteFile) -> io::Result<()> {
        if let Some(fetches) = &self.fetches {
            fetches.get(id, |path| Ok((Kept::start(file, path)?, ())))?;
        }
        Ok(())
    }

    /// Where song `id` (`<server>:<its id there>`) is read from.
    fn remote(&self, id: &str) -> io::Result<RemoteFile> {
        let missing = |why: &str| io::Error::new(io::ErrorKind::NotFound, why.to_owned());
        let (server, song) = id
            .split_once(':')
            .ok_or_else(|| missing("not a server's song"))?;
        let server = self
            .server(server)
            .ok_or_else(|| missing("that server was removed"))?;
        let secret = (self.secret(&server.id))
            .ok_or_else(|| missing("signed out of the server: add it again"))?;
        let (url, auth) = match server.kind {
            // Its own file, as it is: no transcoding.
            ServerKind::Subsonic => {
                let query = format!("id={}&format=raw", encode(song));
                (subsonic_url(&server, &secret, "stream", &query), None)
            }
            ServerKind::Jellyfin => (
                format!("{}/Audio/{}/stream?static=true", server.url, encode(song)),
                Some(jellyfin_auth(&server.id, jellyfin_token(&secret))),
            ),
        };
        Ok(RemoteFile { url, auth })
    }
}

/// The keyring name of server `id`'s sign-in.
fn secret_of(id: &str) -> String {
    format!("{ID}:{id}")
}

/// The art key of a server's cover: the same at every refresh.
fn art_key(server: &str, cover: &str) -> String {
    blake3::hash(format!("{ID}:{server}:{cover}").as_bytes()).to_hex()[..32].to_owned()
}

/// The addresses to try for what the user typed: as typed with a scheme,
/// else https, then http only on this network (servers on a LAN rarely
/// have https), so a sign-in never crosses the internet in clear. `None`
/// for nothing typed.
fn addresses(typed: &str) -> Option<Vec<String>> {
    let typed = typed.trim().trim_end_matches('/');
    if typed.is_empty() {
        return None;
    }
    if typed.contains("://") {
        return Some(vec![typed.to_owned()]);
    }
    let mut tried = vec![format!("https://{typed}")];
    if local(typed) {
        tried.push(format!("http://{typed}"));
    }
    Some(tried)
}

/// Whether the host of `typed` (`host[:port][/path]`) is on this network:
/// loopback, private or link-local, a `.local` or single-label name.
fn local(typed: &str) -> bool {
    use std::net::IpAddr;
    let authority = typed.split('/').next().unwrap_or(typed);
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(v6),
        None => authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host),
    };
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Ok(IpAddr::V6(ip)) => {
            let first = ip.segments()[0];
            ip.is_loopback() || first & 0xff00 == 0xfd00 || first & 0xffc0 == 0xfe80
        }
        Err(_) => host == "localhost" || host.ends_with(".local") || !host.contains('.'),
    }
}

/// Signs in to the server `add` names, Jellyfin's or else Subsonic's API:
/// the server, and the secret its calls take.
fn sign_in(add: &ServerSignIn) -> Result<(Server, String), String> {
    let user = add.user.trim();
    if user.is_empty() {
        return Err("a user name is needed".into());
    }
    let tried = addresses(&add.url).ok_or("no address given")?;
    let hint = match tried.len() {
        // https only: the user may mean plain http, which must be asked for.
        1 if !add.url.contains("://") => {
            "; for a server without https, type http:// before its address"
        }
        _ => "",
    };
    let mut why = String::new();
    for url in tried {
        let id = blake3::hash(format!("{url}\n{user}").as_bytes()).to_hex()[..12].to_owned();
        let server = |kind, name: String, salt: String| Server {
            id: id.clone(),
            kind,
            url: url.clone(),
            user: user.to_owned(),
            name,
            salt,
        };
        // Answered only by Jellyfin, without a sign-in.
        if let Ok(info) = get_json(&format!("{url}/System/Info/Public"), None)
            && let Some(name) = info.get("ServerName").and_then(Value::as_str)
        {
            let secret = jellyfin_sign_in(&url, &id, user, &add.password)?;
            return Ok((
                server(ServerKind::Jellyfin, name.to_owned(), String::new()),
                secret,
            ));
        }
        let salt = blake3::hash(format!("{url}{:?}", SystemTime::now()).as_bytes()).to_hex()[..12]
            .to_owned();
        let token = md5::Md5::digest(format!("{}{salt}", add.password));
        let token = format!("{token:x}");
        let found = server(ServerKind::Subsonic, String::new(), salt);
        match subsonic(&found, &token, "ping", "") {
            Ok(said) => {
                // OpenSubsonic servers say what they are ("navidrome").
                let name = (said.get("type").and_then(Value::as_str))
                    .map(capitalized)
                    .unwrap_or_else(|| host_of(&url));
                return Ok((Server { name, ..found }, token));
            }
            // It answered as Subsonic: no other address will do better.
            Err(Answer::Refused(refused)) => return Err(refused),
            Err(Answer::Unreachable(err)) => why = err,
        }
    }
    Err(format!(
        "no Subsonic or Jellyfin server answered there: {why}{hint}"
    ))
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest).to_owned()
}

/// `text` for a URL's query or path.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Why a server call failed: it said no, or it didn't answer as a server.
#[derive(Debug)]
enum Answer {
    Refused(String),
    Unreachable(String),
}

/// A request's failure without its URL, which holds Subsonic's token.
fn said(err: reqwest::Error) -> String {
    err.without_url().to_string()
}

fn get_json(url: &str, auth: Option<&str>) -> Result<Value, String> {
    let mut request = client()?.get(url);
    if let Some(auth) = auth {
        request = request.header(AUTHORIZATION, auth);
    }
    let response = request.send().map_err(said)?;
    if !response.status().is_success() {
        return Err(format!("the server answered {}", response.status()));
    }
    response.json().map_err(said)
}

fn subsonic_url(server: &Server, token: &str, call: &str, query: &str) -> String {
    let (user, salt) = (encode(&server.user), &server.salt);
    let and = if query.is_empty() { "" } else { "&" };
    format!(
        "{}/rest/{call}.view?u={user}&t={token}&s={salt}&v={SUBSONIC_VERSION}&c=Motif&f=json{and}{query}",
        server.url
    )
}

/// Subsonic call `call`: its answer's `subsonic-response`, refused where
/// that says it failed.
fn subsonic(server: &Server, token: &str, call: &str, query: &str) -> Result<Value, Answer> {
    let url = subsonic_url(server, token, call, query);
    let mut said = get_json(&url, None).map_err(Answer::Unreachable)?;
    let mut said = said
        .get_mut("subsonic-response")
        .map(Value::take)
        .ok_or_else(|| Answer::Unreachable("not a Subsonic server".into()))?;
    if said.get("status").and_then(Value::as_str) != Some("ok") {
        let error = said.get_mut("error").map(Value::take).unwrap_or_default();
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("refused");
        return Err(Answer::Refused(
            match error.get("code").and_then(Value::as_u64) {
                Some(40) => "wrong user name or password".into(),
                _ => format!("the server said: {message}"),
            },
        ));
    }
    Ok(said)
}

/// A server's songs found album by album, and what its album list was then.
type Walked = Option<(blake3::Hash, Vec<Song>)>;

/// Server `server`'s songs; `walked` keeps an album walk, reused while the
/// album list is unchanged (one call per album is slow on a big library).
fn subsonic_songs(server: &Server, token: &str, walked: &mut Walked) -> Result<Vec<Song>, String> {
    let call = |call: &str, query: &str| {
        subsonic(server, token, call, query).map_err(|e| match e {
            Answer::Refused(why) | Answer::Unreachable(why) => why,
        })
    };
    let mut songs = Vec::new();
    // An empty search lists every song on most servers (Navidrome, Gonic).
    loop {
        let query = format!(
            "query=%22%22&artistCount=0&albumCount=0&songCount={PAGE}&songOffset={}",
            songs.len()
        );
        let page = parse_subsonic(&call("search3", &query)?["searchResult3"]["song"]);
        let last = page.len() < PAGE;
        songs.extend(page);
        if last {
            break;
        }
    }
    if !songs.is_empty() {
        return Ok(songs);
    }
    // Others (Funkwhale) search for something only: album by album.
    let mut albums = Vec::new();
    loop {
        let query = format!(
            "type=alphabeticalByName&size={PAGE}&offset={}",
            albums.len()
        );
        let list = call("getAlbumList2", &query)?;
        let page = list["albumList2"]["album"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let last = page.len() < PAGE;
        albums.extend(page);
        if last {
            break;
        }
    }
    let mut fingerprint = blake3::Hasher::new();
    for album in &albums {
        for field in ["id", "songCount", "changed", "created"] {
            fingerprint.update(album[field].to_string().as_bytes());
        }
    }
    let fingerprint = fingerprint.finalize();
    if let Some((held, songs)) = walked
        && *held == fingerprint
    {
        return Ok(songs.clone());
    }
    for album in &albums {
        let Some(id) = album["id"].as_str() else {
            continue;
        };
        let album = call("getAlbum", &format!("id={}", encode(id)))?;
        songs.extend(parse_subsonic(&album["album"]["song"]));
    }
    *walked = Some((fingerprint, songs.clone()));
    Ok(songs)
}

/// Subsonic's songs (`child` entries); OpenSubsonic's fields where given.
fn parse_subsonic(songs: &Value) -> Vec<Song> {
    let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let int = |v: &Value| v.as_u64().map(|n| n as u32);
    let list = songs.as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .filter(|s| s["isVideo"] != json!(true))
        .filter_map(|s| {
            let id = text(&s["id"])?;
            let gain = &s["replayGain"];
            let album_artist = text(&s["displayAlbumArtist"])
                .or_else(|| text(&s["albumArtists"][0]["name"]))
                .or_else(|| text(&s["albumArtist"]));
            Some(Song {
                id,
                cover: text(&s["coverArt"]),
                track: CatalogTrack {
                    title: text(&s["title"]),
                    artist: text(&s["artist"]),
                    album: text(&s["album"]),
                    album_artist,
                    track_no: int(&s["track"]),
                    disc_no: int(&s["discNumber"]),
                    year: int(&s["year"]),
                    genre: text(&s["genre"]),
                    duration_ms: s["duration"].as_u64().map(|d| d * 1000),
                    codec: text(&s["suffix"]).map(|c| codec(&c)),
                    sample_rate: int(&s["samplingRate"]),
                    bit_depth: int(&s["bitDepth"]),
                    channels: int(&s["channelCount"]),
                    bitrate: int(&s["bitRate"]),
                    musicbrainz_recording: text(&s["musicBrainzId"]),
                    isrc: text(&s["isrc"][0]),
                    rg_track_gain: gain["trackGain"].as_f64(),
                    rg_track_peak: gain["trackPeak"].as_f64(),
                    rg_album_gain: gain["albumGain"].as_f64(),
                    rg_album_peak: gain["albumPeak"].as_f64(),
                    added: text(&s["created"]).and_then(|d| unix_time(&d)),
                    ..Default::default()
                },
            })
        })
        .collect()
}

/// Jellyfin's `Authorization` header, with the access token once signed in.
fn jellyfin_auth(device: &str, token: Option<&str>) -> String {
    let version = env!("CARGO_PKG_VERSION");
    let token = token
        .map(|t| format!(", Token=\"{t}\""))
        .unwrap_or_default();
    format!(
        "MediaBrowser Client=\"Motif\", Device=\"Motif\", DeviceId=\"{device}\", Version=\"{version}\"{token}"
    )
}

/// A Jellyfin secret is `<user id>:<access token>`.
fn jellyfin_token(secret: &str) -> Option<&str> {
    secret.split_once(':').map(|(_, token)| token)
}

fn jellyfin_sign_in(url: &str, device: &str, user: &str, password: &str) -> Result<String, String> {
    let response = client()?
        .post(format!("{url}/Users/AuthenticateByName"))
        .header(AUTHORIZATION, jellyfin_auth(device, None))
        .json(&json!({ "Username": user, "Pw": password }))
        .send()
        .map_err(said)?;
    match response.status().as_u16() {
        200 => {}
        401 => return Err("wrong user name or password".into()),
        status => return Err(format!("the server answered {status}")),
    }
    let answer: Value = response.json().map_err(said)?;
    match (
        answer["User"]["Id"].as_str(),
        answer["AccessToken"].as_str(),
    ) {
        (Some(user), Some(token)) => Ok(format!("{user}:{token}")),
        _ => Err("the server's answer had no access token".into()),
    }
}

fn jellyfin_songs(server: &Server, secret: &str) -> Result<Vec<Song>, String> {
    let (user, token) = secret
        .split_once(':')
        .ok_or("signed out: add the server again")?;
    let auth = jellyfin_auth(&server.id, Some(token));
    let mut songs = Vec::new();
    loop {
        let url = format!(
            "{}/Items?userId={user}&IncludeItemTypes=Audio&Recursive=true&SortBy=SortName\
             &Fields=MediaSources,ProviderIds,DateCreated,Genres&StartIndex={}&Limit={PAGE}",
            server.url,
            songs.len()
        );
        let page = get_json(&url, Some(&auth))?;
        let found = parse_jellyfin(&page["Items"]);
        let total = page["TotalRecordCount"].as_u64().unwrap_or(0) as usize;
        let last = found.is_empty() || songs.len() + found.len() >= total;
        songs.extend(found);
        if last {
            return Ok(songs);
        }
    }
}

/// Jellyfin's `Audio` items.
fn parse_jellyfin(items: &Value) -> Vec<Song> {
    let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let int = |v: &Value| v.as_u64().map(|n| n as u32);
    let list = items.as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .filter_map(|item| {
            let id = text(&item["Id"])?;
            let source = &item["MediaSources"][0];
            let streams = source["MediaStreams"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let audio = streams
                .iter()
                .find(|s| s["Type"] == "Audio")
                .unwrap_or(&Value::Null);
            // The album's cover, else the song's own.
            let cover = match (text(&item["AlbumId"]), &item["AlbumPrimaryImageTag"]) {
                (Some(album), Value::String(_)) => Some(album),
                _ => item["ImageTags"]["Primary"].is_string().then(|| id.clone()),
            };
            let artists = item["Artists"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let artists: Vec<&str> = artists.iter().filter_map(Value::as_str).collect();
            let genres = item["Genres"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let genres: Vec<&str> = genres.iter().filter_map(Value::as_str).collect();
            Some(Song {
                track: CatalogTrack {
                    title: text(&item["Name"]),
                    artist: (!artists.is_empty())
                        .then(|| artists.join(", "))
                        .or_else(|| text(&item["AlbumArtist"])),
                    album: text(&item["Album"]),
                    album_artist: text(&item["AlbumArtist"]),
                    track_no: int(&item["IndexNumber"]),
                    disc_no: int(&item["ParentIndexNumber"]),
                    year: int(&item["ProductionYear"]),
                    genre: (!genres.is_empty()).then(|| genres.join("; ")),
                    // In ticks of 100 ns.
                    duration_ms: item["RunTimeTicks"].as_u64().map(|t| t / 10_000),
                    codec: (text(&audio["Codec"]).or_else(|| text(&source["Container"])))
                        .map(|c| codec(&c)),
                    sample_rate: int(&audio["SampleRate"]),
                    bit_depth: int(&audio["BitDepth"]),
                    channels: int(&audio["Channels"]),
                    bitrate: source["Bitrate"].as_u64().map(|b| (b / 1000) as u32),
                    musicbrainz_recording: text(&item["ProviderIds"]["MusicBrainzRecording"]),
                    musicbrainz_album: text(&item["ProviderIds"]["MusicBrainzAlbum"]),
                    // Jellyfin's loudness normalization: ReplayGain's gain, in dB.
                    rg_track_gain: item["NormalizationGain"].as_f64(),
                    added: text(&item["DateCreated"]).and_then(|d| unix_time(&d)),
                    ..Default::default()
                },
                cover,
                id,
            })
        })
        .collect()
}

/// A codec as the library names a scanned file's (tags.rs).
fn codec(name: &str) -> String {
    match name.to_ascii_lowercase().as_str() {
        "flac" => "FLAC".into(),
        "mp3" => "MP3".into(),
        "opus" => "Opus".into(),
        "ogg" | "oga" | "vorbis" => "Vorbis".into(),
        "m4a" | "aac" => "AAC".into(),
        "wav" => "WAV".into(),
        "aif" | "aiff" => "AIFF".into(),
        "wv" | "wavpack" => "WavPack".into(),
        "ape" => "APE".into(),
        other => other.to_ascii_uppercase(),
    }
}

/// Seconds since 1970 of an ISO 8601 time (`2024-03-01T12:00:00Z`), read
/// to the second and taken as UTC.
fn unix_time(iso: &str) -> Option<i64> {
    let number = |range: std::ops::Range<usize>| iso.get(range)?.parse::<i64>().ok();
    let (y, m, d) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (h, min, s) = (number(11..13)?, number(14..16)?, number(17..19)?);
    // Days from civil (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + min * 60 + s)
}

/// A song's file on a server.
#[derive(Clone)]
pub(crate) struct RemoteFile {
    pub url: String,
    pub auth: Option<String>,
}

/// A server's answer to being asked for a file from some byte on.
pub(crate) struct Part {
    pub body: reqwest::blocking::Response,
    /// Where in the file `body` starts: 0 if the server ignored the range.
    pub at: u64,
    pub ranges: bool,
    /// The whole file's length.
    pub len: u64,
}

impl RemoteFile {
    /// The file from byte `at` on.
    pub(crate) fn from(&self, at: u64) -> io::Result<Part> {
        let mut request = client().map_err(io::Error::other)?.get(&self.url);
        request = request.header(RANGE, format!("bytes={at}-"));
        if let Some(auth) = &self.auth {
            request = request.header(AUTHORIZATION, auth);
        }
        let body = request.send().map_err(|e| io::Error::other(said(e)))?;
        let status = body.status();
        // Subsonic says why it won't in JSON, with 200.
        let kind = body
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok());
        if !status.is_success() || kind.is_some_and(|t| t.contains("json") || t.contains("xml")) {
            return Err(io::Error::other(format!("the server answered {status}")));
        }
        let total = (body.headers().get(CONTENT_RANGE))
            .and_then(|v| v.to_str().ok()?.rsplit('/').next()?.parse().ok());
        let (at, ranges, len) = match (status.as_u16(), total) {
            (206, Some(total)) => (at, true, total),
            _ => {
                let len = body.content_length().ok_or_else(|| {
                    io::Error::other("the server sent no length; can't play or seek it")
                })?;
                (0, false, len)
            }
        };
        Ok(Part {
            body,
            at,
            ranges,
            len,
        })
    }
}

/// A song's file on a server, read with range requests so it seeks.
pub(crate) struct Remote {
    file: RemoteFile,
    len: u64,
    at: u64,
    body: Option<reqwest::blocking::Response>,
}

impl Remote {
    fn open(file: RemoteFile) -> io::Result<Self> {
        let Part { body, len, .. } = file.from(0)?;
        Ok(Self {
            body: Some(body),
            ..Self::new(file, len)
        })
    }

    /// `file`, known to be `len` bytes long, asked for at the first read.
    pub(crate) fn new(file: RemoteFile, len: u64) -> Self {
        Self {
            file,
            len,
            at: 0,
            body: None,
        }
    }

    /// The file from `self.at`.
    fn request(&self) -> io::Result<reqwest::blocking::Response> {
        let Part { mut body, at, .. } = self.file.from(self.at)?;
        // No ranges: the whole file again, read up to where it was.
        io::copy(&mut (&mut body).take(self.at - at), &mut io::sink())?;
        Ok(body)
    }
}

impl Read for Remote {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at >= self.len {
            return Ok(0);
        }
        let body = match &mut self.body {
            Some(body) => body,
            None => self.body.insert(self.request()?),
        };
        let read = body.read(buf)?;
        self.at += read as u64;
        Ok(read)
    }
}

impl Seek for Remote {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let to = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.len.checked_add_signed(n),
            SeekFrom::Current(n) => self.at.checked_add_signed(n),
        }
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        if to != self.at {
            (self.at, self.body) = (to, None);
        }
        Ok(to)
    }
}

impl ByteSource for Remote {
    fn byte_len(&self) -> u64 {
        self.len
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::Arc,
    };

    use engine::audio::decoder;

    use super::*;

    /// What a mock server answers: status, content type, body.
    type Reply = (u16, &'static str, Vec<u8>);

    /// A server on a port of its own answering `route(method, target,
    /// authorization, body)`; byte ranges are cut from bodies as asked.
    pub(crate) fn serve(
        route: impl Fn(&str, &str, &str, &str) -> Reply + Send + Sync + 'static,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let route = Arc::new(route);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let route = route.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let mut parts = line.split_whitespace();
                    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                    let (mut auth, mut range, mut length) = (String::new(), None, 0);
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).unwrap();
                        let Some((name, value)) = header.trim_end().split_once(": ") else {
                            break;
                        };
                        match name.to_ascii_lowercase().as_str() {
                            "authorization" => auth = value.to_owned(),
                            "content-length" => length = value.parse().unwrap(),
                            "range" => {
                                range = value
                                    .strip_prefix("bytes=")
                                    .and_then(|r| r.split_once('-'))
                                    .and_then(|(from, to)| {
                                        Some((from.parse::<usize>().ok()?, to.parse().ok()))
                                    })
                            }
                            _ => {}
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let (status, kind, mut reply) =
                        route(method, target, &auth, &String::from_utf8_lossy(&body));
                    let (mut status, mut extra) = (status, String::new());
                    let unsized_ = kind == "audio/unsized";
                    if let (Some((from, to)), 200, false) = (range, status, unsized_) {
                        let total = reply.len();
                        let to: usize = to.unwrap_or(total);
                        reply.truncate(to.saturating_add(1));
                        reply.drain(..from.min(total));
                        status = 206;
                        extra = format!(
                            "Content-Range: bytes {from}-{}/{total}\r\n",
                            to.min(total.max(1) - 1)
                        );
                    }
                    let mut stream = stream;
                    let length = match unsized_ {
                        true => String::new(),
                        false => format!("Content-Length: {}\r\n", reply.len()),
                    };
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\n{length}{extra}Connection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&reply);
                });
            }
        });
        url
    }

    fn json(value: Value) -> Reply {
        (200, "application/json", value.to_string().into_bytes())
    }

    fn subsonic_ok(mut body: Value) -> Reply {
        body["status"] = json!("ok");
        body["type"] = json!("navidrome");
        json(json!({ "subsonic-response": body }))
    }

    fn navidrome_song(id: &str, title: &str) -> Value {
        json!({
            "id": id, "title": title, "album": "Served", "artist": "Remote Band",
            "displayAlbumArtist": "Remote Band", "track": 2, "discNumber": 1, "year": 2001,
            "genre": "Rock", "coverArt": "al-1", "duration": 2, "bitRate": 1411,
            "suffix": "flac", "samplingRate": 44100, "bitDepth": 16, "channelCount": 2,
            "musicBrainzId": "mb-1", "isrc": ["US1234567890"],
            "replayGain": { "trackGain": -6.5, "trackPeak": 0.9 },
            "created": "2024-03-01T12:00:00.000Z"
        })
    }

    /// A Subsonic server with `songs`; `searches` false where an empty
    /// search finds nothing (Funkwhale), so the albums are walked.
    fn subsonic_server(songs: Vec<Value>, searches: bool) -> String {
        let token = format!("{:x}", md5::Md5::digest(b"hunter2"));
        serve(move |_, target, _, _| {
            let query: HashMap<&str, &str> = (target.split_once('?').map_or("", |(_, q)| q))
                .split('&')
                .filter_map(|kv| kv.split_once('='))
                .collect();
            let salt = query.get("s").copied().unwrap_or_default();
            // md5("hunter2" + salt), unless the salt is empty (tests' own token).
            let wanted = format!("{:x}", md5::Md5::digest(format!("hunter2{salt}")));
            if query.get("t") != Some(&wanted.as_str()) && query.get("t") != Some(&token.as_str()) {
                return json(json!({ "subsonic-response": {
                    "status": "failed", "error": { "code": 40, "message": "Wrong username or password" }
                }}));
            }
            let path = target.split('?').next().unwrap();
            match path {
                "/rest/ping.view" => subsonic_ok(json!({})),
                "/rest/search3.view" => {
                    let offset: usize = query["songOffset"].parse().unwrap();
                    let page: Vec<Value> = match searches {
                        true => songs.iter().skip(offset).take(PAGE).cloned().collect(),
                        false => Vec::new(),
                    };
                    subsonic_ok(json!({ "searchResult3": { "song": page } }))
                }
                "/rest/getAlbumList2.view" => {
                    subsonic_ok(json!({ "albumList2": { "album": [{ "id": "al-1" }] } }))
                }
                "/rest/getAlbum.view" => subsonic_ok(json!({ "album": { "song": songs } })),
                "/rest/stream.view" if query["format"] == "raw" => {
                    (200, "audio/wav", crate::tone::wav(440.0))
                }
                _ => (404, "text/plain", Vec::new()),
            }
        })
    }

    fn signed_in(url: &str, password: &str) -> Result<(Server, String), String> {
        sign_in(&ServerSignIn {
            url: url.into(),
            user: "me".into(),
            password: password.into(),
        })
    }

    fn remote(url: &str, auth: Option<String>) -> io::Result<Remote> {
        let url = url.to_owned();
        Remote::open(RemoteFile { url, auth })
    }

    /// The 440 Hz tone a server streams, decoded as the engine would, with
    /// a seek there and back as decoders' probes do.
    fn plays_a_tone(open: impl Fn() -> io::Result<Remote> + Send + Sync + 'static) {
        let mut bytes = open().expect("opened");
        assert_eq!(bytes.byte_len(), crate::tone::wav(440.0).len() as u64);
        bytes.seek(SeekFrom::End(-4)).unwrap();
        let mut tail = [0; 8];
        assert_eq!(bytes.read(&mut tail).unwrap(), 4, "ranges from the end");
        let source = engine::Source::Stream {
            name: "served".into(),
            open: Arc::new(move || Ok(Opened::Bytes(Box::new(open()?)))),
            streamed: tokio::sync::watch::channel(None).1,
            observe: None,
        };
        let mut decoder = decoder::open(&source, &decoder::all()).unwrap();
        let mut samples = Vec::new();
        while decoder.decode(&mut samples).unwrap() {}
        assert_eq!(
            (decoder.sample_rate(), samples.len()),
            (44_100, 2 * 44_100),
            "the whole tone"
        );
    }

    #[test]
    fn a_subsonic_server_signs_in_lists_its_songs_and_streams_them() {
        let songs: Vec<Value> = (0..PAGE + 3)
            .map(|i| navidrome_song(&format!("s{i}"), &format!("Song {i}")))
            .collect();
        let url = subsonic_server(songs, true);
        let wrong = signed_in(&url, "nope").unwrap_err();
        assert_eq!(wrong, "wrong user name or password");
        let (server, token) = signed_in(&format!("{url}/"), "hunter2").unwrap();
        assert_eq!(
            (server.kind, server.name.as_str()),
            (ServerKind::Subsonic, "Navidrome")
        );
        assert_eq!(server.url, url, "no trailing slash");
        assert!(!token.contains("hunter2"), "the password isn't kept");
        // The same address and user: the same server.
        assert_eq!(signed_in(&url, "hunter2").unwrap().0.id, server.id);

        let found = subsonic_songs(&server, &token, &mut None).unwrap();
        assert_eq!(found.len(), PAGE + 3, "every page");
        let first = &found[0];
        assert_eq!(
            (first.id.as_str(), first.cover.as_deref()),
            ("s0", Some("al-1"))
        );
        assert_eq!(
            first.track,
            CatalogTrack {
                title: Some("Song 0".into()),
                artist: Some("Remote Band".into()),
                album: Some("Served".into()),
                album_artist: Some("Remote Band".into()),
                track_no: Some(2),
                disc_no: Some(1),
                year: Some(2001),
                genre: Some("Rock".into()),
                duration_ms: Some(2000),
                codec: Some("FLAC".into()),
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                channels: Some(2),
                bitrate: Some(1411),
                musicbrainz_recording: Some("mb-1".into()),
                isrc: Some("US1234567890".into()),
                rg_track_gain: Some(-6.5),
                rg_track_peak: Some(0.9),
                added: Some(1_709_294_400),
                ..Default::default()
            }
        );
        let servers = Servers::open(None);
        servers.lock().push(server.clone());
        // No host: a sign-in can't be read, so it can't play.
        assert!(servers.open(&format!("{}:s0", server.id), None).is_err());
        let url = subsonic_url(&server, &token, "stream", "id=s0&format=raw");
        plays_a_tone(move || remote(&url, None));
    }

    #[test]
    fn a_subsonic_server_whose_search_finds_nothing_is_walked_album_by_album() {
        let url = subsonic_server(vec![navidrome_song("f1", "Walked")], false);
        let (server, token) = signed_in(&url, "hunter2").unwrap();
        let found = subsonic_songs(&server, &token, &mut None).unwrap();
        assert_eq!(
            found.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["f1"]
        );
    }

    #[test]
    fn a_jellyfin_server_signs_in_lists_its_songs_and_streams_them() {
        let url = serve(|method, target, auth, body| {
            let signed = auth.contains("Token=\"tok\"");
            match (method, target.split('?').next().unwrap()) {
                ("GET", "/System/Info/Public") => json(json!({ "ServerName": "Den", "Id": "x" })),
                ("POST", "/Users/AuthenticateByName") if body.contains("\"Pw\":\"hunter2\"") => {
                    json(json!({ "AccessToken": "tok", "User": { "Id": "u1" } }))
                }
                ("POST", "/Users/AuthenticateByName") => (401, "text/plain", Vec::new()),
                ("GET", "/Items") if signed && target.contains("userId=u1") => json(json!({
                    "TotalRecordCount": 1,
                    "Items": [{
                        "Id": "j1", "Name": "Wide", "Album": "Served", "AlbumArtist": "Remote Band",
                        "Artists": ["Remote Band", "Guest"], "IndexNumber": 3, "ParentIndexNumber": 1,
                        "ProductionYear": 1999, "RunTimeTicks": 20_000_000u64, "Genres": ["Jazz"],
                        "ProviderIds": { "MusicBrainzRecording": "mb-j", "MusicBrainzAlbum": "mb-al" },
                        "AlbumId": "alb", "AlbumPrimaryImageTag": "tag", "NormalizationGain": -7.25,
                        "DateCreated": "2024-03-01T12:00:00.0000000Z",
                        "MediaSources": [{ "Container": "flac", "Bitrate": 900_000,
                            "MediaStreams": [{ "Type": "Audio", "Codec": "flac", "SampleRate": 48000,
                                "BitDepth": 24, "Channels": 2 }] }]
                    }]
                })),
                ("GET", "/Audio/j1/stream") if signed => {
                    (200, "audio/wav", crate::tone::wav(440.0))
                }
                _ => (401, "text/plain", Vec::new()),
            }
        });
        assert_eq!(
            signed_in(&url, "nope").unwrap_err(),
            "wrong user name or password"
        );
        let (server, secret) = signed_in(&url, "hunter2").unwrap();
        assert_eq!(
            (server.kind, server.name.as_str()),
            (ServerKind::Jellyfin, "Den")
        );
        let found = jellyfin_songs(&server, &secret).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].id.as_str(), found[0].cover.as_deref()),
            ("j1", Some("alb"))
        );
        let track = &found[0].track;
        assert_eq!(track.artist.as_deref(), Some("Remote Band, Guest"));
        assert_eq!(
            (track.track_no, track.duration_ms, track.year),
            (Some(3), Some(2000), Some(1999))
        );
        assert_eq!(
            (track.codec.as_deref(), track.sample_rate, track.bit_depth),
            (Some("FLAC"), Some(48_000), Some(24))
        );
        assert_eq!(
            (track.bitrate, track.rg_track_gain),
            (Some(900), Some(-7.25))
        );
        assert_eq!(track.musicbrainz_recording.as_deref(), Some("mb-j"));
        assert_eq!(track.added, Some(1_709_294_400));
        let auth = jellyfin_auth(&server.id, jellyfin_token(&secret));
        let stream = format!("{url}/Audio/j1/stream?static=true");
        plays_a_tone(move || remote(&stream, Some(auth.clone())));
        assert!(
            remote(&format!("{url}/Audio/j1/stream"), None).is_err(),
            "signed out"
        );
    }

    #[test]
    fn a_song_fetched_whole_plays_and_is_measured_from_one_download() {
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = asked.clone();
        let url = serve(move |_, _, _, _| {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            (200, "audio/wav", crate::tone::wav(440.0))
        });
        let dir = std::env::temp_dir().join(format!("motif-served-{}", std::process::id()));
        // What a crash left goes at the next start.
        let folder = dir.join("sources/servers");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("0"), "left").unwrap();
        let servers = Servers::open(Some(dir.join("servers.json")));
        assert!(!folder.exists());
        let file = RemoteFile { url, auth: None };
        let read = |opened: Opened| {
            let Opened::Bytes(mut bytes) = opened else {
                panic!("bytes")
            };
            let mut all = Vec::new();
            bytes.read_to_end(&mut all).unwrap();
            all
        };
        let tone = crate::tone::wav(440.0);
        assert_eq!(read(servers.play("nd:7", file.clone()).unwrap()), tone);
        assert!(servers.fetched("nd:7").is_none(), "read as it plays");
        assert!(!folder.exists(), "and written nowhere");

        for _ in 0..2 {
            servers.keep("nd:7", file.clone()).unwrap();
            assert_eq!(read(servers.play("nd:7", file.clone()).unwrap()), tone);
        }
        let open = servers.fetched("nd:7").unwrap()().expect("whole");
        assert_eq!(read(open().unwrap()), tone);
        let asked = asked.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(asked, 2, "once as it played, once to keep");
        // Only the last three stay.
        drop(open);
        for id in ["nd:8", "nd:9", "nd:10"] {
            servers.keep(id, file.clone()).unwrap();
        }
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_address_without_a_scheme_tries_http_only_on_the_local_network() {
        // Names and addresses on this network may fall back to plain http.
        for local in [
            "127.0.0.1:4533",
            "10.0.0.2",
            "172.20.1.1",
            "192.168.1.5:8096",
            "169.254.3.4",
            "[::1]:4533",
            "[fd12::5]",
            "[fe80::1]",
            "nas.local:4533",
            "nas:4533",
            "localhost",
        ] {
            assert_eq!(addresses(local).unwrap().len(), 2, "{local}");
            assert!(
                addresses(local).unwrap()[1].starts_with("http://"),
                "{local}"
            );
        }
        assert_eq!(
            addresses(" music.example.org:4533/ ").unwrap(),
            ["https://music.example.org:4533"],
            "never a sign-in in clear over the internet"
        );
        for public in ["8.8.8.8", "172.32.0.1", "[2001:db8::1]", "music.lan"] {
            assert_eq!(addresses(public).unwrap().len(), 1, "{public}");
        }
        assert_eq!(
            addresses("http://music.example.org").unwrap(),
            ["http://music.example.org"]
        );
        assert_eq!(addresses("  "), None);
        let url = subsonic_server(Vec::new(), true);
        let typed = url.strip_prefix("http://").unwrap();
        assert_eq!(signed_in(typed, "hunter2").unwrap().0.url, url);
        assert!(
            signed_in("127.0.0.1:1", "x")
                .unwrap_err()
                .contains("no Subsonic or Jellyfin")
        );
        let public = signed_in("motif-test.invalid", "x").unwrap_err();
        assert!(
            public.contains("http://"),
            "says how to use plain http: {public}"
        );
    }

    #[test]
    fn errors_never_show_a_servers_token() {
        let server = Server {
            id: "x".into(),
            kind: ServerKind::Subsonic,
            url: "http://127.0.0.1:1".into(),
            user: "me".into(),
            name: String::new(),
            salt: "salty".into(),
        };
        let listed = subsonic_songs(&server, "secret-token", &mut None).unwrap_err();
        let url = subsonic_url(&server, "secret-token", "stream", "id=1");
        let streamed = remote(&url, None).err().unwrap().to_string();
        for said in [listed, streamed] {
            assert!(
                !said.contains("secret-token") && !said.contains("t="),
                "{said}"
            );
        }
    }

    #[test]
    fn a_stream_with_no_length_is_refused_rather_than_played_as_nothing() {
        let url = serve(|_, _, _, _| (200, "audio/unsized", crate::tone::wav(440.0)));
        let refused = remote(&format!("{url}/song"), None).err().unwrap();
        assert!(refused.to_string().contains("no length"), "{refused}");
    }

    #[test]
    fn an_album_walk_is_reused_until_the_album_list_changes() {
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
        let (walked, count) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(1)));
        let (w, c) = (walked.clone(), count.clone());
        let url = serve(
            move |_, target, _, _| match target.split('?').next().unwrap() {
                "/rest/search3.view" => subsonic_ok(json!({ "searchResult3": {} })),
                "/rest/getAlbumList2.view" => subsonic_ok(json!({ "albumList2": { "album": [
                { "id": "al-1", "songCount": c.load(Relaxed) }
            ] } })),
                "/rest/getAlbum.view" => {
                    w.fetch_add(1, Relaxed);
                    subsonic_ok(json!({ "album": { "song": [navidrome_song("f1", "Walked")] } }))
                }
                _ => (404, "text/plain", Vec::new()),
            },
        );
        let server = Server {
            id: "f".into(),
            kind: ServerKind::Subsonic,
            url,
            user: "me".into(),
            name: String::new(),
            salt: String::new(),
        };
        let mut cache = None;
        for _ in 0..2 {
            assert_eq!(subsonic_songs(&server, "t", &mut cache).unwrap().len(), 1);
        }
        assert_eq!(walked.load(Relaxed), 1, "walked once");
        count.store(2, Relaxed);
        subsonic_songs(&server, "t", &mut cache).unwrap();
        assert_eq!(
            walked.load(Relaxed),
            2,
            "walked again once an album changed"
        );
    }

    #[test]
    fn covers_have_the_same_key_at_every_refresh() {
        assert_eq!(art_key("a", "al-1"), art_key("a", "al-1"));
        assert_ne!(art_key("a", "al-1"), art_key("b", "al-1"));
        assert!(library::catalog::valid_art_key(&art_key("a", "al-1")));
    }
}
