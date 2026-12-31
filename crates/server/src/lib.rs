//! Exposes an [`Engine`] and the [`Library`] over WebSocket at `/ws`, serves
//! artwork at `/art/<id>` (a track's other images listed at `/images`) and
//! the web UI.
//!
//! Clients on this machine (loopback peers, from pages served by this
//! machine) need no token; anyone else needs a paired device's token, got by
//! redeeming a one-time code at `POST /pair` (see [`Pairing`]). Other
//! machines reach the engine only while the LAN is open (see [`Pairing`]'s
//! [`protocol::LanState`]): the server then listens on every interface.
//!
//! MPD clients have a server of their own (see `mpd.rs`), off by default.

mod art;
mod catalog;
mod downloads;
mod files;
mod jam;
mod lan;
mod links;
mod listen;
mod live;
mod mpd;
mod online_art;
mod pairing;
pub mod playback;
mod resolver;
mod saves;
mod servers;
pub mod settings;
mod sync;
mod tunnel;

use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use axum::{
    Json, Router,
    extract::{
        ConnectInfo, Extension, Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use engine::Engine;
use futures_util::{SinkExt, StreamExt};
use library::Library;
use protocol::{
    ClientMessage, Command, Event, IntegrationSettings, JamCommand, JamOptions, LibraryQuery,
    PROTOCOL_VERSION, PairRequest, QueryResult, Scope, ServerMessage,
};
use tokio::sync::{Semaphore, mpsc, watch};
use tower_http::services::{ServeDir, ServeFile};

use pairing::Who;
pub use pairing::{Controlled, LanNetwork, Pairing, pair_url};
pub use resolver::LibraryResolver;
pub use tunnel::Tunnel;

pub struct Config {
    pub addr: SocketAddr,
    /// The web UI to serve, for browsers and for phones opening a pairing
    /// link. `None` serves only `/ws`, artwork and `POST /pair`.
    pub ui: Option<Ui>,
    pub library: Option<Library>,
    /// The host's integration settings, which clients read and replace.
    pub integrations: watch::Sender<IntegrationSettings>,
    /// The streaming sources, which clients turn on and sign in to.
    pub sources: sources::Sources,
    pub pairing: Pairing,
}

/// Where the web UI comes from.
pub enum Ui {
    /// A built UI folder (`apps/ui/dist`).
    Dir(PathBuf),
    /// A lookup of path (no leading `/`) to file bytes and MIME type, for a
    /// UI built into the app (the desktop's Tauri assets). It answers unknown
    /// paths with `index.html` itself so client-side routes work.
    Assets(AssetLookup),
}

/// Path to file bytes and MIME type; see [`Ui::Assets`].
pub type AssetLookup = Arc<dyn Fn(&str) -> Option<(Vec<u8>, String)> + Send + Sync>;

#[derive(Clone)]
struct AppState {
    engine: Engine,
    library: Option<Library>,
    integrations: watch::Sender<IntegrationSettings>,
    sources: sources::Sources,
    pairing: Pairing,
    live: live::Live,
    /// Limits artwork requests in flight. Each can hold a whole image or a
    /// decoded one (tens of MB), and a grid asks for hundreds at once.
    art_slots: Arc<Semaphore>,
    /// Covers and waveforms of linked engines' tracks.
    remote: Arc<art::Remote>,
    /// Pictures search online showed.
    online_art: Arc<online_art::OnlineArt>,
    /// Held while a jam add finds out which queue entries are new.
    jam_turn: Arc<tokio::sync::Mutex<()>>,
}

/// Artwork requests served at once, each until its body is sent. A browser
/// asks a host for 6 at a time anyway; more let several clients (or the soak
/// test) decode dozens of 3000 px covers together: 2.5 GB peaks (#133).
const ART_SLOTS: usize = 6;

/// Binds the listener and returns its address plus a future that serves it.
/// Binding first lets callers use port 0 and learn the real port. While the
/// LAN is open the server listens on every interface on that port. The
/// future also serves MPD while [`Pairing`] says so, and links engines over
/// iroh on the same port (UDP) while any are linked, whose apps can then
/// control it from away (tunnel.rs).
pub async fn bind(
    engine: Engine,
    config: Config,
) -> std::io::Result<(SocketAddr, impl Future<Output = std::io::Result<()>>)> {
    let listener = lan::LanListener::bind(config.addr, config.pairing.clone()).await?;
    let addr = listener.local_addr();
    // Tapping is a no-op; axum knows the peer address of tapped listeners.
    let listener = axum::serve::ListenerExt::tap_io(listener, |_| {});
    let live = live::Live::new(engine.clone());
    let mpd = mpd::serve(live.clone(), config.library.clone(), config.pairing.clone());
    let (pairing, library) = (config.pairing.clone(), config.library.clone());
    pairing.store().set_sources(config.sources.clone());
    let sources = config.sources.clone();
    let app = app(live, config);
    let (tunnels, tunnelled) = tunnel::serve(app.clone());
    if let Some(library) = &library {
        tokio::spawn(downloads::run(library.clone(), pairing.clone()));
        tokio::spawn(saves::run(
            library.clone(),
            pairing.clone(),
            sources.clone(),
        ));
        tokio::spawn(servers::run(sources, library.clone()));
    }
    tokio::spawn(listen::run(engine.clone(), pairing.clone()));
    let links = links::run(pairing, addr.port(), library, Some(tunnels));
    let app = app.into_make_service_with_connect_info::<SocketAddr>();
    Ok((addr, async move {
        tokio::select! {
            result = axum::serve(listener, app).into_future() => result,
            () = mpd => Ok(()),
            () = links => Ok(()),
            () = tunnelled => Ok(()),
        }
    }))
}

/// The routes; serve them with `ConnectInfo<SocketAddr>`, which says who is
/// local. `config.addr` is unused.
pub fn router(engine: Engine, config: Config) -> Router {
    app(live::Live::new(engine), config)
}

fn app(live: live::Live, config: Config) -> Router {
    if let Some(library) = &config.library {
        tokio::spawn(live.clone().follow(library.clone()));
        // Changes are logged under the engine's key, for sync (sync.rs).
        let (library, key) = (library.clone(), config.pairing.engine_key().to_string());
        tokio::task::spawn_blocking(move || {
            if let Err(err) = library.set_device(&key) {
                tracing::warn!(%err, "sync: can't log changes");
            }
        });
    }
    // A phone opening a pairing or jam QR code GETs /pair or /jam: the UI answers it.
    let page = |route: axum::routing::MethodRouter<AppState>| match &config.ui {
        Some(Ui::Dir(dir)) => route.get_service(ServeFile::new(dir.join("index.html"))),
        Some(Ui::Assets(lookup)) => {
            let lookup = lookup.clone();
            route.get(move |uri: Uri| asset(lookup, uri))
        }
        None => route,
    };
    // Without a UI to answer it (a dev build), a jam link opened in a browser says what it is.
    let jam_route = match &config.ui {
        Some(_) => page(post(join_jam)),
        None => post(join_jam).get(|| async { JAM_LINK_TEXT }),
    };
    config
        .sources
        .set_online_search(config.integrations.borrow().online_search);
    let gate = axum::middleware::from_fn_with_state(config.pairing.clone(), lan_gate);
    let router = Router::new()
        .route("/ws", get(upgrade))
        .route("/art/{key}", get(art))
        .route("/images", get(images))
        .route("/pair", page(post(pair)))
        .route("/away", get(away))
        .route("/jam", jam_route)
        .with_state(AppState {
            engine: live.engine().clone(),
            live,
            library: config.library,
            integrations: config.integrations,
            sources: config.sources,
            pairing: config.pairing,
            art_slots: Arc::new(Semaphore::new(ART_SLOTS)),
            online_art: online_art::OnlineArt::new(),
            remote: Arc::new(art::Remote::new()),
            jam_turn: Arc::default(),
        });
    let router = match config.ui {
        Some(Ui::Dir(dir)) => {
            // Unknown paths fall back to index.html so client-side routes work.
            let index = ServeFile::new(dir.join("index.html"));
            router.fallback_service(ServeDir::new(dir).fallback(index))
        }
        Some(Ui::Assets(lookup)) => router.fallback(move |uri: Uri| asset(lookup, uri)),
        None => router,
    };
    router.layer(gate)
}

/// What `GET /jam` answers where this engine serves no UI.
const JAM_LINK_TEXT: &str = "This is a link to join a jam in Motif. Open it in the Motif app: \
Jam, then Join a jam, and paste the whole link (with the part after #).\n";

/// A file of a built-in UI ([`Ui::Assets`]).
async fn asset(lookup: AssetLookup, uri: Uri) -> Response {
    match lookup(uri.path().trim_start_matches('/')) {
        Some((bytes, mime)) => ([(header::CONTENT_TYPE, mime)], bytes).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(serde::Deserialize)]
struct TokenParam {
    token: Option<String>,
}

/// The [`tunnel::Dialler`] of a tunnelled request.
type Dialler = Option<Extension<ConnectInfo<tunnel::Dialler>>>;

async fn upgrade(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    dialler: Dialler,
    Query(params): Query<TokenParam>,
    State(state): State<AppState>,
) -> Response {
    let key = dialler
        .as_ref()
        .map(|Extension(ConnectInfo(tunnel::Dialler(key)))| key.clone());
    let Some(who) = authorise(&state, peer, dialler, &headers, params.token.as_deref()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    ws.on_upgrade(move |socket| session(socket, state, who, peer, key))
}

/// Who a request comes from: the device whose token it carries (in
/// `Authorization: Bearer` or, for browsers' `<img>` and WebSocket, a
/// `token` parameter), else this machine if the peer is loopback and the
/// page (if any) is local. Tunnelled requests always need the token of the
/// device paired with the app of the engine that dialled. `None` is refused.
fn authorise(
    state: &AppState,
    peer: SocketAddr,
    dialler: Dialler,
    headers: &HeaderMap,
    token: Option<&str>,
) -> Option<Who> {
    if !reachable(state, peer) {
        return None;
    }
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if let Some(token) = bearer.or(token) {
        if let Some(guest) = state.pairing.jam_guest(token) {
            return Some(Who::Guest(guest));
        }
        let device = state.pairing.authenticate(token)?;
        let from = dialler.map(|Extension(ConnectInfo(tunnel::Dialler(key)))| key);
        let own = !tunnel::tunnelled(peer)
            || from.is_some_and(|k| state.pairing.key_of(&device) == Some(k));
        return own.then_some(Who::Device(device));
    }
    let origin = headers
        .get(header::ORIGIN)
        .map(|v| v.to_str().unwrap_or(""));
    (peer.ip().to_canonical().is_loopback() && origin_allowed(origin)).then_some(Who::Local)
}

/// Whether `peer` may talk to this engine at all: other machines only while
/// the LAN is open, which also cuts off their kept-alive connections, or
/// through the tunnel, which only linked engines can open.
fn reachable(state: &AppState, peer: SocketAddr) -> bool {
    peer.ip().to_canonical().is_loopback() || tunnel::tunnelled(peer) || state.pairing.lan_open()
}

/// A new device redeems a pairing code; the answer may wait for the host's
/// approval.
async fn pair(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(request): Json<PairRequest>,
) -> Response {
    // Pairing is for devices in the same room.
    if !reachable(&state, peer) || tunnel::tunnelled(peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match state.pairing.redeem(request, peer).await {
        Ok(paired) => Json(paired).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// A paired browser at home asks for what it needs to control this engine
/// from away (#337); the endpoint runs for it from then on.
async fn away(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(params): Query<TokenParam>,
) -> Response {
    if tunnel::tunnelled(peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(Who::Device(device)) =
        authorise(&state, peer, None, &headers, params.token.as_deref())
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let secret = match state.pairing.away(&device) {
        Ok(secret) => secret,
        Err(why) => return (StatusCode::FORBIDDEN, why).into_response(),
    };
    match state.pairing.home_relay().await {
        Ok(relay) => Json(protocol::Away {
            engine_key: state.pairing.engine_key().to_owned(),
            relay,
            secret: pairing::hex(&secret),
        })
        .into_response(),
        Err(why) => (StatusCode::SERVICE_UNAVAILABLE, why).into_response(),
    }
}

/// A jam guest joins with the ticket's secret, on the LAN or over iroh
/// (jam.rs), where its device key is known.
async fn join_jam(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    dialler: Dialler,
    Json(join): Json<protocol::JamJoin>,
) -> Response {
    if !reachable(&state, peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let key = dialler.map(|Extension(ConnectInfo(tunnel::Dialler(key)))| key);
    match state.pairing.jam_join(&join, key.as_deref()) {
        Ok(joined) => Json(joined).into_response(),
        Err(why) => (StatusCode::FORBIDDEN, why).into_response(),
    }
}

#[derive(serde::Deserialize)]
struct ImagesParams {
    /// The track's path in the library.
    track: String,
    token: Option<String>,
}

/// Artwork keys for all of a track's images (cover, back, booklet…), its
/// shown art first, for `/art/<key>`. Read by script from the UI's own
/// origin, so it answers the same pages `/ws` does.
async fn images(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    dialler: Dialler,
    Query(params): Query<ImagesParams>,
) -> Response {
    if authorise(&state, peer, dialler, &headers, params.token.as_deref()).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let origin = headers.get(header::ORIGIN).cloned();
    let Some(library) = state.library else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let track = params.track.clone();
    match tokio::task::spawn_blocking(move || library.images(&params.track)).await {
        Ok(Err(err)) => {
            tracing::warn!(track, %err, "can't list images");
            StatusCode::NOT_FOUND.into_response()
        }
        Ok(Ok(keys)) => {
            let mut response = axum::Json(keys).into_response();
            if let Some(origin) = origin {
                response
                    .headers_mut()
                    .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
            }
            response
        }
        Err(err) => {
            tracing::warn!(%err, "listing images failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[derive(serde::Deserialize)]
struct ArtParams {
    /// Fit within this many pixels; full size if absent.
    size: Option<u32>,
    token: Option<String>,
}

/// Artwork by id. Ids are content hashes, so responses never change and the
/// browser may cache them forever. 404 if there is none, 503 if it may come
/// (a picture found online, on its way or not to be had now).
async fn art(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    dialler: Dialler,
    Path(key): Path<String>,
    Query(params): Query<ArtParams>,
) -> Response {
    if authorise(&state, peer, dialler, &headers, params.token.as_deref()).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let origin = headers.get(header::ORIGIN).cloned();
    let Some(library) = state.library else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(slot) = state.art_slots.clone().acquire_owned().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // The resize holds the slot: a client that gives up (a card scrolled past)
    // can't cancel it, and freeing the slot early let a fast fling start dozens
    // at once, starving a phone's UI of CPU (#278).
    let read = |library: Library, key: String, slot| {
        tokio::task::spawn_blocking(move || (library.art_image(&key, params.size), slot))
    };
    // This engine's own copy first, so asking a linked engine (seconds, when
    // it doesn't answer) never holds up a cover that is here.
    let mut image = read(library.clone(), key.clone(), slot).await;
    let mut lacking = StatusCode::NOT_FOUND;
    if let Ok((Err(_), slot)) = image {
        // Not held while a linked engine is asked: slots bound the resizing,
        // and covers that are here mustn't queue behind one that doesn't answer.
        drop(slot);
        // A linked engine's copy of an album held here too: this engine's cover,
        // with no need to ask its owner (which may not answer).
        let stand_in = {
            let (library, key) = (library.clone(), key.clone());
            tokio::task::spawn_blocking(move || library.stand_in_art(&key))
                .await
                .ok()
                .flatten()
        };
        let key = match stand_in {
            Some(local) => local,
            None => {
                // A media server's covers are fetched whether or not search online is on.
                let online = state.integrations.borrow().online_search;
                if state.sources.server_art(&key)
                    || (online && state.sources.online_art(&key).is_some())
                {
                    let (sources, library, of) =
                        (state.sources.clone(), library.clone(), key.clone());
                    let fetch = move || online_art::fetch(&sources, &library, &of);
                    if state.online_art.get(&key, fetch).await == online_art::Got::Later {
                        lacking = StatusCode::SERVICE_UNAVAILABLE;
                    }
                } else if let Err(err) = state.remote.cover(&state.pairing, &library, &key).await {
                    tracing::debug!(key, %err, "can't fetch cover");
                }
                key
            }
        };
        let Ok(slot) = state.art_slots.clone().acquire_owned().await else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        image = read(library, key, slot).await;
    }
    let mut response = match image {
        Ok((Ok((bytes, media_type)), slot)) => {
            let length = bytes.len().to_string();
            let headers = [
                (header::CONTENT_LENGTH, length.as_str()),
                (header::CONTENT_TYPE, media_type),
                (
                    header::CACHE_CONTROL,
                    "private, max-age=31536000, immutable",
                ),
                (header::VARY, "origin"),
            ];
            // The body keeps the slot until it is sent or dropped, so the
            // images waiting for slow clients count too.
            let body = futures_util::stream::iter([Ok::<_, std::convert::Infallible>(bytes)]).map(
                move |chunk| {
                    let _ = &slot;
                    chunk
                },
            );
            (headers, axum::body::Body::from_stream(body)).into_response()
        }
        _ => lacking.into_response(),
    };
    // The desktop window's page has another origin than this server, and it
    // reads the cover's pixels for art colours, and whether to ask again.
    // `authorise` has already refused local pages from other origins.
    if let Some(origin) = origin {
        response
            .headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    response
}

/// Answers a library query. Play queries set the engine's context and follow its source.
async fn query(state: &AppState, query: LibraryQuery) -> Result<QueryResult, String> {
    if let LibraryQuery::Heard = query {
        let heard = state.engine.heard().await.map_err(|e| e.to_string())?;
        // The wall clock, read with the heard moment, compares engines on one machine.
        let wall = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .saturating_sub(
                heard
                    .as_ref()
                    .map_or_else(Default::default, |h| h.at.elapsed()),
            );
        let heard = heard.map(|heard| protocol::Heard {
            track: heard.entry.track,
            position_us: heard.position.as_micros() as u64,
            wall_us: wall.as_micros() as u64,
            playing: heard.playing,
            latency_us: heard.latency.as_micros() as u64,
        });
        return Ok(QueryResult::Heard { heard });
    }
    if let LibraryQuery::AlbumOnline { artist, title, on } = query {
        if !state.integrations.borrow().online_search {
            return Err("Search online is off in Settings".into());
        }
        let sources = state.sources.clone();
        let songs = tokio::task::spawn_blocking(move || sources.album_online(&artist, &title, &on));
        let songs = songs.await.map_err(|e| e.to_string())??;
        return Ok(QueryResult::AlbumOnline { songs });
    }
    if let LibraryQuery::AlbumPage {
        artist,
        title,
        musicbrainz,
        edition,
        on,
    } = query
    {
        if !state.integrations.borrow().online_search {
            return Err("Search online is off in Settings".into());
        }
        let (sources, library) = (state.sources.clone(), state.library.clone());
        let page = tokio::task::spawn_blocking(move || {
            // The edition the library's files are, if they say.
            let owned = (library.as_ref())
                .and_then(|l| l.album_releases(&artist, &title).ok())
                .unwrap_or_default();
            sources.album_page(
                &artist,
                &title,
                musicbrainz.as_deref(),
                edition.as_deref(),
                &owned,
                &on,
            )
        });
        let page = page.await.map_err(|e| e.to_string())?;
        return Ok(QueryResult::AlbumPage { page });
    }
    if let LibraryQuery::Stations { search } = query {
        let needle = search.trim().to_lowercase();
        let favourites = (state.library.as_ref())
            .and_then(|l| l.streamed_from("radio").ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.title.to_lowercase().contains(&needle))
            .map(|s| protocol::Station {
                id: s.id,
                name: s.title,
                country: s.artist,
                tags: String::new(),
                codec: String::new(),
                kbps: 0,
                art: s.art,
            })
            .collect();
        let sources = state.sources.clone();
        let found = tokio::task::spawn_blocking(move || sources.stations(&search));
        let found = found.await.map_err(|e| e.to_string())??;
        return Ok(QueryResult::Stations { favourites, found });
    }
    if let LibraryQuery::ArtistOnline { name, musicbrainz } = query {
        if !state.integrations.borrow().online_search {
            return Err("Search online is off in Settings".into());
        }
        let (sources, library) = (state.sources.clone(), state.library.clone());
        let found = tokio::task::spawn_blocking(move || {
            // Which artist of that name: the one asked for, else the one picked, else the one their tags name.
            let chosen = musicbrainz.or_else(|| library.as_ref()?.artist_id(&name).ok().flatten());
            let releases = match (&chosen, &library) {
                (None, Some(library)) => library.artist_releases(&name).unwrap_or_default(),
                _ => Vec::new(),
            };
            sources.artist_online(&name, chosen.as_deref(), &releases)
        });
        return Ok(match found.await.map_err(|e| e.to_string())? {
            sources::ArtistFound::Page(page) => QueryResult::ArtistOnline { page },
            sources::ArtistFound::Choose(choices) => QueryResult::ArtistChoices { choices },
        });
    }
    let library = state.library.clone().ok_or("this engine has no library")?;
    if let LibraryQuery::SaveAsFiles { songs } = &query {
        let mut from = songs.iter().filter_map(library::saves::stream_of);
        if let Some((source, _)) = from.find(|(source, _)| !state.sources.saves(source)) {
            return Err(format!("songs from {source} can't be saved as files"));
        }
    }
    // Covers found online are known only till the engine stops: keep added songs' now.
    let added: Vec<_> = match &query {
        LibraryQuery::SaveAsFiles { songs } => songs.iter().map(|s| &s.track).collect(),
        LibraryQuery::AddStreamed { songs } => songs.iter().map(|s| &s.track).collect(),
        LibraryQuery::ImportPlaylist { songs, .. } => songs.iter().map(|s| &s.track).collect(),
        _ => Vec::new(),
    };
    if state.integrations.borrow().online_search {
        for key in added.into_iter().filter_map(|t| t.art.clone()) {
            let (sources, library, of) = (state.sources.clone(), library.clone(), key.clone());
            let fetch = move || online_art::fetch(&sources, &library, &of);
            state.online_art.start(&key, fetch);
        }
    }
    // The song played along to (listen.rs) is the host's: its details came with it.
    if let LibraryQuery::Lookup { paths } = &query
        && let Some(along) = state.pairing.along().and_then(|a| a.details)
        && paths.contains(&along.track.id)
    {
        let paths = paths
            .iter()
            .filter(|p| **p != along.track.id)
            .cloned()
            .collect();
        let found =
            tokio::task::spawn_blocking(move || library.query(LibraryQuery::Lookup { paths }));
        let found = found
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let QueryResult::Tracks { mut tracks, .. } = found else {
            return Err("unexpected lookup result".into());
        };
        tracks.push(along);
        let total = tracks.len() as u32;
        return Ok(QueryResult::Tracks {
            total,
            offset: 0,
            tracks,
        });
    }
    if matches!(
        query,
        LibraryQuery::Play { .. }
            | LibraryQuery::PlayAlbum { .. }
            | LibraryQuery::PlayFolder { .. }
            | LibraryQuery::PlayPlaylist { .. }
    ) {
        state.live.play(&library, query).await?;
        return Ok(QueryResult::Done);
    }
    let lrclib = state
        .integrations
        .borrow()
        .lrclib
        .then_some(library::LRCLIB);
    if let LibraryQuery::Waveform { path } = &query
        && let Some(levels) = state.remote.waveform(&state.pairing, &library, path).await
    {
        return levels.map(|levels| QueryResult::Waveform { levels });
    }
    tokio::task::spawn_blocking(move || match query {
        LibraryQuery::Lyrics { path } => library
            .lyrics(&path, lrclib)
            .map(|lyrics| QueryResult::Lyrics { lyrics }),
        LibraryQuery::StreamedLyrics { track } => library
            .streamed_lyrics(&track, lrclib)
            .map(|lyrics| QueryResult::Lyrics { lyrics }),
        LibraryQuery::SaveLyrics { path, offset_ms } => library
            .save_lyrics(&path, offset_ms, lrclib)
            .map(|()| QueryResult::Done),
        query => library.query(query),
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

/// The scope a message needs; `None` if any client may send it.
fn required_scope(message: &ClientMessage) -> Option<Scope> {
    match message {
        ClientMessage::Command { command, .. } => Some(match command {
            Command::Play
            | Command::Pause
            | Command::TogglePlayback
            | Command::Stop
            | Command::Next
            | Command::Previous
            | Command::Seek { .. }
            | Command::SetVolume { .. }
            | Command::SetRepeat { .. }
            | Command::SetShuffle { .. }
            | Command::SetContext { .. }
            | Command::UpdateContext { .. }
            | Command::PlayItem { .. }
            | Command::Retry => Scope::Playback,
            Command::Enqueue { .. }
            | Command::EnqueueNext { .. }
            | Command::RemoveItem { .. }
            | Command::MoveItem { .. }
            | Command::ClearQueue => Scope::Queue,
            Command::SetDecoders { .. }
            | Command::SetOutput { .. }
            | Command::ListOutputs
            | Command::SetReplayGain { .. }
            | Command::SetSkipUnreachable { .. } => Scope::Settings,
        }),
        ClientMessage::Query { query, .. } => match query {
            LibraryQuery::Status
            | LibraryQuery::Tracks { .. }
            | LibraryQuery::Groups { .. }
            | LibraryQuery::Albums { .. }
            | LibraryQuery::Artists { .. }
            | LibraryQuery::Folders { .. }
            | LibraryQuery::RecentlyPlayed { .. }
            | LibraryQuery::RecentlyPlayedAlbums { .. }
            | LibraryQuery::AlbumPosition { .. }
            | LibraryQuery::Lookup { .. }
            | LibraryQuery::AlbumTracks { .. }
            | LibraryQuery::Waveform { .. }
            | LibraryQuery::Lyrics { .. }
            | LibraryQuery::StreamedLyrics { .. }
            | LibraryQuery::SongSources { .. }
            | LibraryQuery::Playlists
            | LibraryQuery::PlaylistTracks { .. }
            | LibraryQuery::Downloaded
            | LibraryQuery::Saves
            | LibraryQuery::Heard => None,
            // The host looks it up on the web, as it would play the songs.
            LibraryQuery::AlbumOnline { .. }
            | LibraryQuery::AlbumPage { .. }
            | LibraryQuery::Stations { .. }
            | LibraryQuery::ArtistOnline { .. } => Some(Scope::Playback),
            LibraryQuery::Play { .. }
            | LibraryQuery::PlayAlbum { .. }
            | LibraryQuery::PlayFolder { .. }
            | LibraryQuery::PlayPlaylist { .. } => Some(Scope::Playback),
            LibraryQuery::AddRoot { .. }
            | LibraryQuery::RemoveRoot { .. }
            | LibraryQuery::Rescan
            | LibraryQuery::SetWatching { .. }
            | LibraryQuery::SaveLyrics { .. }
            | LibraryQuery::SetFavourite { .. }
            | LibraryQuery::SetRating { .. }
            | LibraryQuery::PinSource { .. }
            | LibraryQuery::WrongMatch { .. }
            | LibraryQuery::AddStreamed { .. }
            | LibraryQuery::RemoveStreamed { .. }
            | LibraryQuery::SaveAsFiles { .. }
            | LibraryQuery::CancelSaves { .. }
            | LibraryQuery::ImportPlaylist { .. }
            | LibraryQuery::CreatePlaylist { .. }
            | LibraryQuery::RenamePlaylist { .. }
            | LibraryQuery::DeletePlaylist { .. }
            | LibraryQuery::AddToPlaylist { .. }
            | LibraryQuery::RemoveFromPlaylist { .. }
            | LibraryQuery::MovePlaylistItem { .. }
            | LibraryQuery::SetDownloaded { .. }
            | LibraryQuery::SetDownloadFolder { .. }
            | LibraryQuery::SetDownloadAuto { .. }
            | LibraryQuery::SetArtistId { .. } => Some(Scope::Library),
        },
        ClientMessage::Subscribe { .. } | ClientMessage::Clock { .. } => None,
        ClientMessage::Listen { .. } | ClientMessage::ListenAudio { .. } => None,
        // The host searches the web for it, as it would play the results.
        ClientMessage::SearchOnline { .. } => Some(Scope::Playback),
        ClientMessage::SetIntegrations { .. }
        | ClientMessage::SetSource { .. }
        | ClientMessage::SetRanking { .. } => Some(Scope::Settings),
        ClientMessage::Pairing { .. } | ClientMessage::Jam { .. } => Some(Scope::Pairing),
    }
}

/// What a jam guest may send: searching and browsing the library, searching
/// the host's sources online, and the jam commands that are theirs (adding
/// goes through the rules, never the queue commands). Skipping and pausing, and voting to skip, only where
/// the host's `options` grant them. Anything not listed is refused, new
/// queries too: not the host's folders, listening history or downloads.
fn guest_may(message: &ClientMessage, options: &JamOptions) -> bool {
    match message {
        ClientMessage::Command { command, .. } => {
            options.guest_transport
                && matches!(
                    command,
                    Command::Next | Command::Play | Command::Pause | Command::TogglePlayback
                )
        }
        ClientMessage::Jam { jam, .. } => match jam {
            JamCommand::Add { .. } | JamCommand::Withdraw { .. } | JamCommand::RemoveOwn { .. } => {
                true
            }
            JamCommand::VoteSkip { .. } => options.vote_skip,
            JamCommand::SetOptions { .. }
            | JamCommand::Approve { .. }
            | JamCommand::Deny { .. } => false,
        },
        ClientMessage::Query { query, .. } => matches!(
            query,
            LibraryQuery::Status
                | LibraryQuery::Tracks { .. }
                | LibraryQuery::Groups { .. }
                | LibraryQuery::Albums { .. }
                | LibraryQuery::Artists { .. }
                | LibraryQuery::AlbumTracks { .. }
                | LibraryQuery::AlbumPosition { .. }
                | LibraryQuery::Lookup { .. }
                | LibraryQuery::Playlists
                | LibraryQuery::PlaylistTracks { .. }
                | LibraryQuery::Waveform { .. }
                | LibraryQuery::Lyrics { .. }
                | LibraryQuery::StreamedLyrics { .. }
                | LibraryQuery::AlbumOnline { .. }
                | LibraryQuery::AlbumPage { .. }
                | LibraryQuery::ArtistOnline { .. }
        ),
        // The host's sources (#383): what it finds, it plays and relays.
        ClientMessage::SearchOnline { .. } => true,
        ClientMessage::Subscribe { .. }
        | ClientMessage::Clock { .. }
        | ClientMessage::Listen { .. }
        | ClientMessage::ListenAudio { .. } => true,
        ClientMessage::SetIntegrations { .. }
        | ClientMessage::SetSource { .. }
        | ClientMessage::SetRanking { .. }
        | ClientMessage::Pairing { .. } => false,
    }
}

/// Why `who` may not send `message`, if it may not.
fn refusal(pairing: &Pairing, who: &Who, message: &ClientMessage) -> Option<String> {
    match (who, required_scope(message)) {
        (Who::Guest(_), _) if !guest_may(message, &pairing.jam_options()) => {
            Some("not allowed: the host's jam rules don't let guests do that".into())
        }
        (Who::Guest(_), _) | (_, None) => None,
        (who, Some(scope)) => (!pairing.allows(who, scope))
            .then(|| format!("not allowed: needs the {scope:?} permission")),
    }
}

/// Browsers let any website open a WebSocket to localhost, so a page must come
/// from this machine or be the Tauri window. Clients that send no `Origin`
/// are not browsers and can't be driven by a website. Only asked for
/// loopback peers: anyone else could fake the header.
fn origin_allowed(origin: Option<&str>) -> bool {
    let Some(origin) = origin else { return true };
    let Ok(uri) = origin.parse::<Uri>() else {
        return false;
    };
    uri.scheme_str() == Some("tauri")
        || matches!(
            uri.host(),
            Some("localhost" | "127.0.0.1" | "[::1]" | "tauri.localhost")
        )
}

/// One connected client: forwards state changes out and commands in. `key`
/// is the engine that tunnelled it, if any.
async fn session(
    socket: WebSocket,
    state: AppState,
    who: Who,
    peer: SocketAddr,
    key: Option<String>,
) {
    let engine = state.engine.clone();
    let address = if tunnel::tunnelled(peer) {
        "internet".to_owned()
    } else {
        peer.to_string()
    };
    let (connection, close) = match who {
        Who::Guest(guest) => match state.pairing.jam_connected(guest) {
            Some(listed) => listed,
            // Kicked between authorising and now.
            None => return,
        },
        _ => state.pairing.connected(&who, address),
    };
    let (mut sink, mut stream) = socket.split();
    let (out_tx, mut out_rx) = mpsc::channel::<ServerMessage>(32);
    // A browser guest's audio (listen.rs), binary.
    let (audio_tx, mut audio_rx) = mpsc::channel::<Vec<u8>>(4);

    let writer = tokio::spawn(async move {
        loop {
            let message = tokio::select! {
                msg = out_rx.recv() => match msg {
                    Some(msg) => Message::Text(serde_json::to_string(&msg).expect("protocol types serialise").into()),
                    None => break,
                },
                Some(bytes) = audio_rx.recv() => Message::Binary(bytes.into()),
            };
            if sink.send(message).await.is_err() {
                break;
            }
        }
        sink
    });

    let hello = ServerMessage::Hello {
        protocol_version: PROTOCOL_VERSION,
        engine_version: env!("CARGO_PKG_VERSION").into(),
        engine_name: state.pairing.engine_name(),
        now_ms: engine::wall_clock_ms(),
    };
    let _ = out_tx.send(hello).await;

    let mut states = engine.subscribe();
    let mut queue = engine.subscribe_queue();
    let mut context = engine.subscribe_context();
    states.mark_changed();
    queue.mark_changed();
    context.mark_changed();
    let mut integrations = state.integrations.subscribe();
    integrations.mark_changed();
    let mut sources = state.sources.subscribe();
    sources.mark_changed();
    // Without a library, a channel that never changes stands in.
    let (no_library, mut library) = tokio::sync::watch::channel(Default::default());
    if let Some(lib) = &state.library {
        library = lib.subscribe();
        library.mark_changed();
    }
    let mut pairing = state.pairing.subscribe();
    pairing.mark_changed();
    let (pairing_handle, publisher_who) = (state.pairing.clone(), who.clone());
    let event_tx = out_tx.clone();
    let publisher = tokio::spawn(async move {
        let _no_library = no_library;
        // What this connection may do, as last sent.
        let mut scopes: Option<Vec<Scope>> = None;
        // What a guest last heard of its jam.
        let mut jam = None;
        // Integration and source settings name the host's accounts: only for those who may change them.
        let mut settings = pairing_handle
            .scopes(&publisher_who)
            .contains(&Scope::Settings);
        loop {
            // Biased towards the entries: the engine updates them before the
            // state that refers to them.
            let event = tokio::select! {
                biased;
                Ok(()) = context.changed() => {
                    let window = context.borrow_and_update().clone();
                    Event::Context { offset: window.offset, items: window.items }
                }
                Ok(()) = queue.changed() => Event::Queue { items: queue.borrow_and_update().clone() },
                Ok(()) = states.changed() => Event::State { state: states.borrow_and_update().clone() },
                Ok(()) = library.changed() => Event::Library { status: library.borrow_and_update().clone() },
                Ok(()) = integrations.changed(), if settings => Event::Integrations { settings: integrations.borrow_and_update().clone() },
                Ok(()) = sources.changed(), if settings => Event::Sources { state: sources.borrow_and_update().clone() },
                Ok(()) = pairing.changed() => {
                    let state = pairing.borrow_and_update().clone();
                    let now = pairing_handle.scopes(&publisher_who);
                    if scopes.as_ref() != Some(&now) {
                        scopes = Some(now.clone());
                        let may = now.contains(&Scope::Settings);
                        if may && !settings {
                            integrations.mark_changed();
                            sources.mark_changed();
                        }
                        settings = may;
                        let event = Event::Access { scopes: now.clone() };
                        if event_tx.send(ServerMessage::Event { event }).await.is_err() {
                            break;
                        }
                    }
                    if let Who::Guest(guest) = publisher_who {
                        let Some((host, guests, rules, linked)) = pairing_handle.jam_view(guest) else { continue };
                        let listen_along = !cfg!(target_os = "android");
                        let event = Event::Jam { host, guests, rules, listen_along, linked };
                        if jam.as_ref() == Some(&event) {
                            continue;
                        }
                        jam = Some(event.clone());
                        event
                    } else if now.contains(&Scope::Pairing) {
                        Event::Pairing { state }
                    } else {
                        continue;
                    }
                }
                else => break,
            };
            if event_tx.send(ServerMessage::Event { event }).await.is_err() {
                break;
            }
        }
    });

    // Forwards visualiser bands while subscribed; dropping it unsubscribes.
    let mut bands: Option<tokio::task::JoinHandle<()>> = None;
    // Told to close: a guest hears why.
    let mut told = false;
    // A connection from the LAN ends when the LAN closes, whoever it is (#354).
    let mut lan = state.pairing.subscribe();
    let from_lan = on_lan(peer);
    let mut lan_closed = false;
    // Tells a guest listening along what plays (listen.rs).
    let mut listening: Option<tokio::task::JoinHandle<()>> = None;
    // Sends a browser guest listening along the song's audio.
    let mut audio: Option<tokio::task::JoinHandle<()>> = None;
    // Forwards this connection's online search; dropping it stops the search.
    let mut online: Option<tokio::task::JoinHandle<()>> = None;
    loop {
        let msg = tokio::select! {
            msg = stream.next() => msg,
            () = close.notified() => {
                told = true;
                break;
            }
            Ok(_) = lan.wait_for(|s| !s.lan.open), if from_lan => {
                (told, lan_closed) = (true, true);
                break;
            }
        };
        let text = match msg {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Close(_)) | Err(_)) | None => break,
            _ => continue,
        };
        let message = serde_json::from_str::<ClientMessage>(&text);
        if let Ok(message) = &message
            && let Some(error) = refusal(&state.pairing, &who, message)
        {
            let error = Some(error);
            let reply = match *message {
                ClientMessage::Query { id, .. } => ServerMessage::QueryResult {
                    id,
                    error,
                    result: None,
                },
                ClientMessage::Command { id, .. }
                | ClientMessage::Subscribe { id, .. }
                | ClientMessage::SetIntegrations { id, .. }
                | ClientMessage::SetSource { id, .. }
                | ClientMessage::SetRanking { id, .. }
                | ClientMessage::Pairing { id, .. }
                | ClientMessage::Jam { id, .. }
                | ClientMessage::Clock { id, .. }
                | ClientMessage::Listen { id, .. }
                | ClientMessage::ListenAudio { id, .. }
                | ClientMessage::SearchOnline { id, .. } => ServerMessage::Response { id, error },
            };
            if out_tx.send(reply).await.is_err() {
                break;
            }
            continue;
        }
        let reply = match message {
            Ok(ClientMessage::Command { id, command }) => ServerMessage::Response {
                id,
                error: state.live.send(command).await.err().map(|e| e.to_string()),
            },
            Ok(ClientMessage::Query { id, query: q }) => {
                // Queries can take a moment; don't hold up commands behind them.
                let (state, out_tx) = (state.clone(), out_tx.clone());
                tokio::spawn(async move {
                    let (result, error) = match query(&state, q).await {
                        Ok(result) => (Some(result), None),
                        Err(error) => (None, Some(error)),
                    };
                    let _ = out_tx
                        .send(ServerMessage::QueryResult { id, error, result })
                        .await;
                });
                continue;
            }
            Ok(ClientMessage::Subscribe { id, bands: on }) => {
                if let Some(task) = bands.take() {
                    task.abort();
                }
                if on {
                    let mut rx = engine.subscribe_bands();
                    let out_tx = out_tx.clone();
                    bands = Some(tokio::spawn(async move {
                        while rx.changed().await.is_ok() {
                            let event = Event::Bands {
                                bands: rx.borrow_and_update().clone(),
                            };
                            if out_tx.send(ServerMessage::Event { event }).await.is_err() {
                                break;
                            }
                        }
                    }));
                }
                ServerMessage::Response { id, error: None }
            }
            Ok(ClientMessage::SetIntegrations { id, changes }) => {
                state.integrations.send_if_modified(|settings| {
                    let before = settings.clone();
                    if let Some(on) = changes.lrclib {
                        settings.lrclib = on;
                    }
                    if let Some(on) = changes.discord {
                        settings.discord = on;
                    }
                    if let Some(on) = changes.online_search {
                        settings.online_search = on;
                        state.sources.set_online_search(on);
                    }
                    for (new, old) in [
                        (changes.listenbrainz, &mut settings.listenbrainz),
                        (changes.lastfm, &mut settings.lastfm),
                        (changes.librefm, &mut settings.librefm),
                    ] {
                        if let Some(new) = new {
                            old.enabled = new.enabled;
                            old.sign_in = new.sign_in;
                        }
                    }
                    *settings != before
                });
                ServerMessage::Response { id, error: None }
            }
            Ok(ClientMessage::SetSource { id, set_source }) => {
                let sources = state.sources.clone();
                // Signing in may wait on the source's site.
                let error = tokio::task::spawn_blocking(move || sources.change(set_source))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|done| done)
                    .err();
                ServerMessage::Response { id, error }
            }
            Ok(ClientMessage::SetRanking { id, ranking }) => {
                state.sources.set_ranking(ranking);
                ServerMessage::Response { id, error: None }
            }
            Ok(ClientMessage::Jam { id, jam }) => ServerMessage::Response {
                id,
                error: jam::run(&state, &who, jam).await.err(),
            },
            Ok(ClientMessage::Pairing { id, pairing }) => ServerMessage::Response {
                id,
                error: state.pairing.command_as(&who, pairing).err(),
            },
            Ok(ClientMessage::Clock { id, clock }) => ServerMessage::Clock {
                id,
                clock,
                host_us: listen::clock_us(std::time::Instant::now()),
            },
            Ok(ClientMessage::Listen { id, listen: on }) => {
                if let Some(task) = listening.take() {
                    task.abort();
                    state.pairing.jam_unlisten(connection);
                }
                if let Some(task) = audio.take() {
                    task.abort();
                }
                let allowed = match who {
                    _ if cfg!(target_os = "android") => {
                        Err("phones don't host listen-along".into())
                    }
                    Who::Guest(_) => Ok(()),
                    _ => Err("only jam guests listen along".to_string()),
                };
                let error = match on {
                    false => None,
                    true => allowed
                        .and_then(|()| {
                            let relayed =
                                key.as_ref().is_some_and(|k| state.pairing.jam_relayed(k));
                            state
                                .pairing
                                .jam_listen(connection, key.as_deref(), relayed)
                        })
                        .map(|()| {
                            let (engine, library) = (engine.clone(), state.library.clone());
                            let pairing = state.pairing.clone();
                            let tell = listen::tell(engine, library, pairing, out_tx.clone());
                            listening = Some(tokio::spawn(tell));
                        })
                        .err(),
                };
                ServerMessage::Response { id, error }
            }
            Ok(ClientMessage::ListenAudio { id, file, from_ms }) => {
                if let Some(task) = audio.take() {
                    task.abort();
                }
                let error = match &state.library {
                    _ if listening.is_none() => Some("not listening along".to_owned()),
                    _ if !state.pairing.jam_plays(file) => Some("not a song that plays".to_owned()),
                    None => Some("no library".to_owned()),
                    Some(library) => {
                        let relayed = key.as_ref().is_some_and(|k| state.pairing.jam_relayed(k));
                        match listen::audio(
                            library.clone(),
                            state.pairing.store(),
                            id,
                            file,
                            from_ms,
                            relayed,
                        )
                        .await
                        {
                            Ok(mut messages) => {
                                let out = audio_tx.clone();
                                audio = Some(tokio::spawn(async move {
                                    while let Some(message) = messages.recv().await {
                                        if out.send(message).await.is_err() {
                                            return;
                                        }
                                    }
                                }));
                                None
                            }
                            Err(error) => Some(error),
                        }
                    }
                };
                ServerMessage::Response { id, error }
            }
            Ok(ClientMessage::SearchOnline { id, search_online }) => {
                if let Some(task) = online.take() {
                    task.abort();
                }
                let error = match search_online {
                    Some(_) if !state.integrations.borrow().online_search => Some(
                        match who {
                            // Not a setting it has.
                            Who::Guest(_) => "The host has Search online off",
                            _ => "Search online is off in Settings",
                        }
                        .to_owned(),
                    ),
                    Some(search) => {
                        online = Some(spawn_online_search(&state, search, out_tx.clone()));
                        None
                    }
                    None => None,
                };
                ServerMessage::Response { id, error }
            }
            Err(err) => {
                tracing::debug!(%err, "malformed client message");
                ServerMessage::Response {
                    id: 0,
                    error: Some(format!("malformed message: {err}")),
                }
            }
        };
        if out_tx.send(reply).await.is_err() {
            break;
        }
    }

    if let Some(task) = listening {
        task.abort();
        state.pairing.jam_unlisten(connection);
    }
    if let Some(task) = audio {
        task.abort();
    }
    if let Some(task) = online {
        task.abort();
    }
    match who {
        Who::Guest(guest) => {
            state.pairing.jam_disconnected(guest, connection);
            // Fewer voters may make the votes enough.
            jam::settle(&state).await;
        }
        _ => state.pairing.disconnected(connection),
    }
    publisher.abort();
    if let Some(task) = bands {
        task.abort();
    }
    drop(out_tx);
    if let (Ok(mut sink), Who::Guest(_), true) = (writer.await, &who, told) {
        // Kicks and ends both close it; only an end takes the session.
        let code = if lan_closed {
            GUEST_LAN_CLOSED
        } else if state.pairing.jam_on() {
            GUEST_KICKED
        } else {
            GUEST_ENDED
        };
        let frame = axum::extract::ws::CloseFrame {
            code,
            reason: "".into(),
        };
        let _ = sink.send(Message::Close(Some(frame))).await;
    }
}

/// Searches online for `search` on a thread of its own, sending what it
/// finds as it comes. The search stops at its next request once the task is
/// aborted (the client searched again or left) or online search is turned off.
fn spawn_online_search(
    state: &AppState,
    search: String,
    out: mpsc::Sender<ServerMessage>,
) -> tokio::task::JoinHandle<()> {
    let (found, mut results) = watch::channel(protocol::OnlineResults::default());
    results.mark_unchanged();
    let (sources, settings) = (state.sources.clone(), state.integrations.subscribe());
    let library = state.library.clone();
    let link = search.trim();
    let on_playlist = sources.playlist_link(link).map(|(_, on)| on);
    let playlists = matches!(
        on_playlist,
        Some(sources::PlaylistLink::Playlist(_) | sources::PlaylistLink::Listed(_))
    );
    if sources::is_link(link) && !playlists && !sources.takes_links_here() {
        // No yt-dlp here: a linked engine with it looks the link up (#382).
        let (pairing, link) = (state.pairing.clone(), link.to_owned());
        return tokio::spawn(async move {
            let results = match crate::files::look_up(&pairing, &link).await {
                Ok(found) => protocol::OnlineResults { search, ..found },
                Err(err) => protocol::OnlineResults {
                    search,
                    failed: vec![err],
                    in_playlist: on_playlist.and_then(|on| match on {
                        sources::PlaylistLink::Song { playlist, .. } => playlist,
                        sources::PlaylistLink::Playlist(_) | sources::PlaylistLink::Listed(_) => {
                            None
                        }
                    }),
                    musicbrainz: protocol::MusicBrainzStatus::Done,
                    done: true,
                    ..Default::default()
                },
            };
            let _ = out
                .send(ServerMessage::Event {
                    event: Event::Online { results },
                })
                .await;
        });
    }
    tokio::task::spawn_blocking(move || {
        let wanted = || !found.is_closed() && settings.borrow().online_search;
        let owned = |track: &protocol::TrackRef| library.as_ref()?.held(track);
        sources.search_online(&search, &owned, &wanted, &mut |r| {
            found.send_replace(r.clone());
        });
    });
    tokio::spawn(async move {
        while results.changed().await.is_ok() {
            let results = results.borrow_and_update().clone();
            let event = Event::Online { results };
            if out.send(ServerMessage::Event { event }).await.is_err() {
                break;
            }
        }
    })
}

/// Whether `peer` came over the LAN (not this machine, not a tunnel).
fn on_lan(peer: SocketAddr) -> bool {
    !tunnel::tunnelled(peer) && !peer.ip().to_canonical().is_loopback()
}

/// A connection from the LAN can outlive the LAN closing (HTTP keep-alive):
/// it gets nothing more, and closes (#354).
async fn lan_gate(
    State(pairing): State<Pairing>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if on_lan(peer) && !pairing.lan_open() {
        let close = [(header::CONNECTION, "close")];
        return (StatusCode::SERVICE_UNAVAILABLE, close, "the LAN is closed").into_response();
    }
    next.run(request).await
}

/// Close codes that tell a jam guest why its connection ended (`gone` in the UI's jam.ts).
const GUEST_KICKED: u16 = 4001;
const GUEST_ENDED: u16 = 4002;
/// The host closed its LAN (a phone off its trusted Wi-Fi, #354): the jam goes on, reached another way.
const GUEST_LAN_CLOSED: u16 = 4003;

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{Command, PlaybackStatus, TrackRef};
    use tokio::net::TcpListener;
    use tokio_tungstenite::{connect_async, tungstenite::Message as WsMessage};

    async fn next_message(
        ws: &mut (
                 impl StreamExt<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>> + Unpin
             ),
    ) -> ServerMessage {
        loop {
            if let WsMessage::Text(text) = ws.next().await.unwrap().unwrap() {
                return serde_json::from_str(&text).unwrap();
            }
        }
    }

    #[test]
    fn viewing_playlists_is_a_read_and_editing_needs_the_library_scope() {
        let query = |query| required_scope(&ClientMessage::Query { id: 1, query });
        assert_eq!(query(LibraryQuery::Playlists), None);
        assert_eq!(query(LibraryQuery::PlaylistTracks { id: "p".into() }), None);
        assert_eq!(
            query(LibraryQuery::PlayPlaylist {
                id: "p".into(),
                start: 0
            }),
            Some(Scope::Playback)
        );
        assert_eq!(
            query(LibraryQuery::DeletePlaylist { id: "p".into() }),
            Some(Scope::Library)
        );
    }

    #[tokio::test]
    async fn websocket_round_trip() {
        let engine = Engine::spawn(engine::LocalFiles);
        let config = Config {
            addr: "127.0.0.1:0".parse().unwrap(),
            ui: None,
            library: None,
            integrations: watch::channel(Default::default()).0,
            sources: Default::default(),
            pairing: Pairing::in_memory(),
        };
        config
            .pairing
            .command(protocol::PairingCommand::SetName {
                name: "Desk".into(),
            })
            .unwrap();
        let name = "Desk";
        let (addr, serve) = bind(engine, config).await.unwrap();
        tokio::spawn(serve);

        let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
        assert!(matches!(
            next_message(&mut ws).await,
            ServerMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                engine_name,
                ..
            } if engine_name == name
        ));
        assert!(matches!(
            next_message(&mut ws).await,
            ServerMessage::Event {
                event: Event::Context { .. }
            }
        ));
        assert!(matches!(
            next_message(&mut ws).await,
            ServerMessage::Event {
                event: Event::Queue { .. }
            }
        ));

        for (id, command) in [
            (
                1,
                Command::Enqueue {
                    tracks: vec![TrackRef {
                        source: "demo".into(),
                        id: "/a.flac".into(),
                        ..Default::default()
                    }],
                },
            ),
            (2, Command::Play),
        ] {
            let json = serde_json::to_string(&ClientMessage::Command { id, command }).unwrap();
            ws.send(WsMessage::Text(json.into())).await.unwrap();
        }

        let mut responses = 0;
        let mut playing = false;
        while responses < 2 || !playing {
            match next_message(&mut ws).await {
                ServerMessage::Response { error, .. } => {
                    assert_eq!(error, None);
                    responses += 1;
                }
                ServerMessage::Event {
                    event: Event::State { state },
                } => playing = state.status == PlaybackStatus::Playing,
                ServerMessage::Event {
                    event:
                        Event::Queue { .. }
                        | Event::Context { .. }
                        | Event::Integrations { .. }
                        | Event::Sources { .. }
                        | Event::Access { .. }
                        | Event::Pairing { .. },
                } => {}
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn subscribing_to_bands_is_acknowledged() {
        let config = Config {
            addr: "127.0.0.1:0".parse().unwrap(),
            ui: None,
            library: None,
            integrations: watch::channel(Default::default()).0,
            sources: Default::default(),
            pairing: Pairing::in_memory(),
        };
        let (addr, serve) = bind(Engine::spawn(engine::LocalFiles), config)
            .await
            .unwrap();
        tokio::spawn(serve);
        let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
        for (id, on) in [(1, true), (2, false)] {
            let json = serde_json::to_string(&ClientMessage::Subscribe { id, bands: on }).unwrap();
            assert_eq!(json, format!(r#"{{"id":{id},"bands":{on}}}"#));
            ws.send(WsMessage::Text(json.into())).await.unwrap();
            loop {
                if let ServerMessage::Response { id: got, error } = next_message(&mut ws).await {
                    assert_eq!((got, error), (id, None));
                    break;
                }
            }
        }
    }

    #[tokio::test]
    async fn integration_settings_reach_every_client() {
        let (integrations, _) = watch::channel(IntegrationSettings::default());
        let config = Config {
            addr: "127.0.0.1:0".parse().unwrap(),
            ui: None,
            library: None,
            integrations: integrations.clone(),
            sources: Default::default(),
            pairing: Pairing::in_memory(),
        };
        let (addr, serve) = bind(Engine::spawn(engine::LocalFiles), config)
            .await
            .unwrap();
        tokio::spawn(serve);
        let url = format!("ws://{addr}/ws");
        let (mut a, _) = connect_async(&url).await.unwrap();
        let (mut b, _) = connect_async(&url).await.unwrap();
        async fn settings(
            ws: &mut (
                     impl StreamExt<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>>
                     + Unpin
                 ),
        ) -> IntegrationSettings {
            loop {
                if let ServerMessage::Event {
                    event: Event::Integrations { settings },
                } = next_message(ws).await
                {
                    return settings;
                }
            }
        }
        assert!(settings(&mut b).await.lrclib);
        let send = |json: &str| WsMessage::Text(json.to_owned().into());
        a.send(send(
            r#"{"id":1,"changes":{"lrclib":false,"secrets_unencrypted":true,
                "listenbrainz":{"enabled":true,"user":"mallory"}}}"#,
        ))
        .await
        .unwrap();
        let got = settings(&mut b).await;
        assert!(!got.lrclib);
        assert!(
            !got.secrets_unencrypted,
            "only the host says where secrets are"
        );
        assert_eq!(got.listenbrainz.user, None, "only the host signs in");
        assert!(got.listenbrainz.enabled);

        // The host signs in to Last.fm while a's copy still says it is off:
        // a's next change mustn't turn it off again.
        integrations.send_modify(|s| s.lastfm.enabled = true);
        assert!(settings(&mut b).await.lastfm.enabled);
        a.send(send(r#"{"id":2,"changes":{"discord":true}}"#))
            .await
            .unwrap();
        let got = settings(&mut b).await;
        assert!(got.discord);
        assert!(got.lastfm.enabled && !got.lrclib, "the rest is kept");
    }

    #[tokio::test]
    async fn an_artist_page_has_what_the_sources_have_when_musicbrainz_is_offline() {
        let (integrations, _) = watch::channel(IntegrationSettings::default());
        let config = Config {
            addr: "127.0.0.1:0".parse().unwrap(),
            ui: None,
            library: None,
            integrations: integrations.clone(),
            sources: sources::Sources::offline(vec![Arc::new(sources::Tone::new("tone", false))]),
            pairing: Pairing::in_memory(),
        };
        let (addr, serve) = bind(Engine::spawn(engine::LocalFiles), config)
            .await
            .unwrap();
        tokio::spawn(serve);
        let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
        let send = |json: &str| WsMessage::Text(json.to_owned().into());
        let artist = r#"{"id":4,"query":{"type":"artist_online","name":"Motif test tones"}}"#;
        ws.send(send(artist)).await.unwrap();
        loop {
            if let ServerMessage::QueryResult { id: 4, result, .. } = next_message(&mut ws).await {
                let Some(QueryResult::ArtistOnline { page }) = result else {
                    panic!("{result:?}")
                };
                assert_eq!(page.name, "Motif test tones");
                assert!(page.failed.is_some());
                break;
            }
        }

        integrations.send_modify(|s| s.online_search = false);
        ws.send(send(
            r#"{"id":5,"query":{"type":"artist_online","name":"A"}}"#,
        ))
        .await
        .unwrap();
        loop {
            if let ServerMessage::QueryResult { id: 5, error, .. } = next_message(&mut ws).await {
                assert!(error.unwrap().contains("off"));
                break;
            }
        }
    }

    #[tokio::test]
    async fn online_search_sends_what_it_finds_and_obeys_the_setting() {
        let pairing = Pairing::in_memory();
        let (integrations, _) = watch::channel(IntegrationSettings::default());
        let config = Config {
            addr: "127.0.0.1:0".parse().unwrap(),
            ui: None,
            library: None,
            integrations: integrations.clone(),
            sources: sources::Sources::offline(vec![Arc::new(sources::Tone::new("tone", false))]),
            pairing: pairing.clone(),
        };
        let (addr, serve) = bind(Engine::spawn(engine::LocalFiles), config)
            .await
            .unwrap();
        tokio::spawn(serve);
        let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
        let send = |json: &str| WsMessage::Text(json.to_owned().into());
        ws.send(send(r#"{"id":1,"search_online":"tone 440"}"#))
            .await
            .unwrap();
        let results = loop {
            if let ServerMessage::Event {
                event: Event::Online { results },
            } = next_message(&mut ws).await
                && results.done
            {
                break results;
            }
        };
        assert_eq!(results.search, "tone 440");
        assert_eq!(results.songs.len(), 1);
        assert_eq!(results.songs[0].plays[0].id, "440");
        assert!(
            matches!(
                results.musicbrainz,
                protocol::MusicBrainzStatus::Failed { .. }
            ),
            "offline here"
        );

        // An album's songs as a source streams them, named as asked.
        let album = r#"{"id":3,"query":{"type":"album_online","artist":"Motif test tones","title":"Test tones"}}"#;
        ws.send(send(album)).await.unwrap();
        let songs = loop {
            if let ServerMessage::QueryResult { id: 3, result, .. } = next_message(&mut ws).await {
                let Some(QueryResult::AlbumOnline { songs }) = result else {
                    panic!("{result:?}")
                };
                break songs;
            }
        };
        let got: Vec<_> = songs
            .iter()
            .map(|s| (s.track.id.as_str(), s.track_no, s.track.album.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("220", Some(1), Some("Test tones")),
                ("440", Some(2), Some("Test tones")),
                ("880", Some(3), Some("Test tones"))
            ]
        );

        // Its page: MusicBrainz is out of reach here, so the source's track list.
        let page = r#"{"id":4,"query":{"type":"album_page","artist":"Motif test tones","title":"Test tones"}}"#;
        ws.send(send(page)).await.unwrap();
        let page = loop {
            if let ServerMessage::QueryResult { id: 4, result, .. } = next_message(&mut ws).await {
                let Some(QueryResult::AlbumPage { page }) = result else {
                    panic!("{result:?}")
                };
                break page;
            }
        };
        let plays: Vec<_> = (page.tracks.iter())
            .filter_map(|t| Some(t.plays.as_ref()?.track.id.as_str()))
            .collect();
        assert_eq!(plays, ["220", "440", "880"]);
        assert!(page.failed.is_some());

        integrations.send_modify(|s| s.online_search = false);
        ws.send(send(r#"{"id":2,"search_online":"tone"}"#))
            .await
            .unwrap();
        loop {
            if let ServerMessage::Response { id: 2, error } = next_message(&mut ws).await {
                assert!(error.unwrap().contains("off"));
                break;
            }
        }
        ws.send(send(album)).await.unwrap();
        loop {
            if let ServerMessage::QueryResult { id: 3, error, .. } = next_message(&mut ws).await {
                assert!(
                    error.unwrap().contains("off"),
                    "looked up only while search online is on"
                );
                break;
            }
        }

        // A jam guest is told it's the host's setting, not one of its own (#383).
        pairing.command(protocol::PairingCommand::StartJam).unwrap();
        // A jam opens the LAN, moving the listener; a connect in that gap is reset (#141).
        lan_open(&pairing, true).await;
        let body = format!(r#"{{"secret":"{}","name":"Ann"}}"#, jam_secret(&pairing));
        let response = http(addr, "POST", "/jam", &body).await;
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let joined: protocol::JamJoined = serde_json::from_str(body).unwrap();
        let url = format!("ws://{addr}/ws?token={}", joined.token);
        let (mut guest, _) = connect_async(&url).await.unwrap();
        let error = reply_error(&mut guest, r#"{"id":1,"search_online":"tone"}"#).await;
        assert_eq!(error.as_deref(), Some("The host has Search online off"));
    }

    /// Serves to clients that all appear to come from another machine, with
    /// the LAN open.
    async fn lan_server(pairing: Pairing) -> SocketAddr {
        lan_server_for(Engine::spawn(engine::LocalFiles), pairing).await
    }

    async fn lan_server_for(engine: Engine, pairing: Pairing) -> SocketAddr {
        pairing.set_lan(Some(Vec::new()));
        let config = Config {
            addr: "127.0.0.1:0".parse().unwrap(),
            ui: None,
            library: None,
            integrations: watch::channel(Default::default()).0,
            sources: Default::default(),
            pairing,
        };
        let app = router(engine, config).layer(axum::extract::connect_info::MockConnectInfo(
            SocketAddr::from(([192, 168, 1, 20], 5000)),
        ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        addr
    }

    async fn token(pairing: &Pairing, preset: protocol::Preset) -> String {
        token_for(pairing, preset, None).await
    }

    /// The token of a device whose app's engine has `key`.
    async fn token_for(pairing: &Pairing, preset: protocol::Preset, key: Option<&str>) -> String {
        pairing
            .command(protocol::PairingCommand::SetAutoApprove {
                preset: Some(preset),
            })
            .unwrap();
        let request = PairRequest {
            code: pairing.start().code,
            name: "Phone".into(),
            public_key: key.map(str::to_owned),
        };
        let peer = "192.168.1.20:5000".parse().unwrap();
        pairing.redeem(request, peer).await.unwrap().token
    }

    async fn http_status(addr: SocketAddr, path: &str) -> u16 {
        http(addr, "GET", path, "").await[9..12].parse().unwrap()
    }

    /// The whole response, headers and body.
    async fn http(addr: SocketAddr, method: &str, path: &str, body: &str) -> String {
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: motif\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        tokio::task::spawn_blocking(move || {
            use std::io::{Read, Write};
            let mut stream = std::net::TcpStream::connect(addr).unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            response
        })
        .await
        .unwrap()
    }

    /// Waits until the LAN is `open` or not.
    async fn lan_open(pairing: &Pairing, open: bool) -> protocol::LanState {
        let mut states = pairing.subscribe();
        let state = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            states.wait_for(|s| s.lan.open == open),
        );
        state.await.unwrap().unwrap().lan.clone()
    }

    // 127.0.0.2 is loopback too, but a socket bound to 127.0.0.1 doesn't
    // answer it: only one on every interface does (on Linux).
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_lan_opens_and_closes_at_runtime() {
        let pairing = Pairing::in_memory();
        let config = Config {
            addr: "127.0.0.1:0".parse().unwrap(),
            ui: None,
            library: None,
            integrations: watch::channel(Default::default()).0,
            sources: Default::default(),
            pairing: pairing.clone(),
        };
        let (addr, serve) = bind(Engine::spawn(engine::LocalFiles), config)
            .await
            .unwrap();
        tokio::spawn(serve);
        let other = SocketAddr::from(([127, 0, 0, 2], addr.port()));
        let reachable = || async move { tokio::net::TcpStream::connect(other).await.is_ok() };
        assert!(!reachable().await, "loopback only at first");

        let code = pairing.start().code;
        let lan = lan_open(&pairing, true).await;
        assert!(reachable().await);
        assert!(lan.allowed);
        for (address, url) in lan.addresses.iter().zip(&lan.pair_urls) {
            assert!(url.starts_with(&format!("http://{address}/pair?code={code}&id=")));
        }

        // Nothing left to pair: the LAN closes, the switch stays on.
        pairing.command(protocol::PairingCommand::Cancel).unwrap();
        assert!(lan_open(&pairing, false).await.allowed);
        assert!(!reachable().await);
        let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
        assert!(matches!(
            next_message(&mut ws).await,
            ServerMessage::Hello { .. }
        ));

        // A paired device keeps it open until the switch closes it.
        token(&pairing, protocol::Preset::Full).await;
        lan_open(&pairing, true).await;
        pairing.command(protocol::PairingCommand::Cancel).unwrap();
        assert!(reachable().await, "a device is paired");
        pairing.allow_lan(false);
        let lan = lan_open(&pairing, false).await;
        assert!(!lan.allowed && lan.addresses.is_empty());
        assert!(!reachable().await);
        assert_eq!(
            pairing.subscribe().borrow().devices.len(),
            1,
            "nobody is revoked"
        );
    }

    /// Moving the listener mustn't reset connections waiting to be accepted
    /// (#141), such as the desktop UI's own reconnecting WebSocket.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn moving_the_listener_resets_no_connection() {
        let pairing = Pairing::in_memory();
        let config = Config {
            addr: "127.0.0.1:0".parse().unwrap(),
            ui: None,
            library: None,
            integrations: watch::channel(Default::default()).0,
            sources: Default::default(),
            pairing: pairing.clone(),
        };
        let listener = lan::LanListener::bind(config.addr, pairing.clone())
            .await
            .unwrap();
        let addr = listener.local_addr();
        let accepted = listener.accepted.clone();
        // As in `bind`: axum knows the peer address of tapped listeners.
        let listener = axum::serve::ListenerExt::tap_io(listener, |_| {});
        let app = router(Engine::spawn(engine::LocalFiles), config)
            .into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let client = tokio::task::spawn_blocking({
            let done = done.clone();
            move || {
                use std::io::{ErrorKind, Read, Write};
                let (mut served, mut refused, mut reset) = (0, 0, Vec::new());
                // On a busy machine the moves may end before any answer: wait for one.
                while served == 0 || !done.load(std::sync::atomic::Ordering::Relaxed) {
                    // A handshake under way as the old socket closes, or one in
                    // the moment before the new one binds, fails at once
                    // (refused or reset) and the client retries: unavoidable
                    // without SO_REUSEPORT. One the server accepted must be
                    // answered, or the test fails.
                    let mut stream = match std::net::TcpStream::connect(addr) {
                        Ok(stream) => stream,
                        Err(err)
                            if matches!(
                                err.kind(),
                                ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset
                            ) =>
                        {
                            refused += 1;
                            continue;
                        }
                        Err(err) => panic!("{err}"),
                    };
                    let me = stream.local_addr().unwrap();
                    let limit = Some(std::time::Duration::from_secs(5));
                    stream.set_read_timeout(limit).unwrap();
                    let mut response = Vec::new();
                    let got = stream
                        .write_all(
                            b"GET /nothing HTTP/1.1\r\nHost: motif\r\nConnection: close\r\n\r\n",
                        )
                        .and_then(|()| stream.read_to_end(&mut response));
                    // Forgotten again, as a later connection may reuse the port.
                    let accepted = accepted.lock().unwrap().remove(&me);
                    match got {
                        Ok(_) if response.starts_with(b"HTTP/1.1") => served += 1,
                        // Completed on the old socket after its backlog was
                        // drained, before it closed (#141's gap): no accept ever
                        // returned it, so the client retries as if refused. The
                        // OS resets it, or on Linux may first send a FIN (seen in
                        // a packet capture), which reads as a clean end.
                        Ok(_) if response.is_empty() && !accepted => refused += 1,
                        Err(err)
                            if response.is_empty()
                                && !accepted
                                && matches!(
                                    err.kind(),
                                    ErrorKind::ConnectionReset | ErrorKind::BrokenPipe
                                ) =>
                        {
                            refused += 1
                        }
                        Ok(_) => reset.push(format!("closed after {} bytes", response.len())),
                        Err(err) => reset.push(err.to_string()),
                    }
                }
                (served, refused, reset)
            }
        });
        for _ in 0..100 {
            pairing.start();
            lan_open(&pairing, true).await;
            pairing.command(protocol::PairingCommand::Cancel).unwrap();
            lan_open(&pairing, false).await;
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        let client = tokio::time::timeout(std::time::Duration::from_secs(10), client);
        let (served, refused, reset) = client.await.expect("the client hangs").unwrap();
        eprintln!(
            "served {served}, failed to connect {refused}, reset {}",
            reset.len()
        );
        assert_eq!(reset, Vec::<String>::new());
    }

    #[tokio::test]
    async fn closing_the_lan_cuts_other_machines_off() {
        let pairing = Pairing::in_memory();
        let addr = lan_server(pairing.clone()).await;
        let token = token(&pairing, protocol::Preset::Full).await;
        pairing.set_lan(None);
        assert_eq!(
            http_status(addr, &format!("/images?track=a&token={token}")).await,
            503,
            "refused whatever the token"
        );
    }

    #[tokio::test]
    async fn a_pairing_link_opens_the_ui() {
        let dir = std::env::temp_dir().join(format!("motif-ui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<p>Motif</p>").unwrap();
        let config = Config {
            addr: "127.0.0.1:0".parse().unwrap(),
            ui: Some(Ui::Dir(dir.clone())),
            library: None,
            integrations: watch::channel(Default::default()).0,
            sources: Default::default(),
            pairing: Pairing::in_memory(),
        };
        let (addr, serve) = bind(Engine::spawn(engine::LocalFiles), config)
            .await
            .unwrap();
        tokio::spawn(serve);
        assert_eq!(http_status(addr, "/pair?code=ABCD&id=00").await, 200);
        // A jam's QR too: the ticket is in the fragment, which never comes.
        assert_eq!(http_status(addr, "/jam").await, 200);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An engine that serves no UI (a dev build) still answers a jam link
    /// opened in a browser: with how to open it in the app, not a 404.
    #[tokio::test]
    async fn a_jam_link_says_how_to_open_it_without_a_ui() {
        let addr = lan_server(Pairing::in_memory()).await;
        let response = http(addr, "GET", "/jam", "").await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("Motif app"), "{response}");
    }

    #[tokio::test]
    async fn a_built_in_ui_answers_pairing_links() {
        let files = |path: &str| -> Option<(Vec<u8>, String)> {
            match path {
                "assets/app.js" => Some((b"run()".to_vec(), "text/javascript".into())),
                _ => Some((b"<p>Motif</p>".to_vec(), "text/html".into())),
            }
        };
        let pairing = Pairing::in_memory();
        let config = Config {
            addr: "127.0.0.1:0".parse().unwrap(),
            ui: Some(Ui::Assets(Arc::new(files))),
            library: None,
            integrations: watch::channel(Default::default()).0,
            sources: Default::default(),
            pairing: pairing.clone(),
        };
        let (addr, serve) = bind(Engine::spawn(engine::LocalFiles), config)
            .await
            .unwrap();
        tokio::spawn(serve);
        for (path, mime, body) in [
            ("/pair?code=ABCD&id=00", "text/html", "<p>Motif</p>"),
            ("/jam", "text/html", "<p>Motif</p>"),
            ("/assets/app.js", "text/javascript", "run()"),
            ("/some/route", "text/html", "<p>Motif</p>"),
        ] {
            let response = http(addr, "GET", path, "").await.to_lowercase();
            assert!(response.starts_with("http/1.1 200"), "{path}: {response}");
            assert!(
                response.contains(&format!("content-type: {mime}")),
                "{path}"
            );
            assert!(response.ends_with(&body.to_lowercase()), "{path}");
        }
        pairing
            .command(protocol::PairingCommand::SetAutoApprove {
                preset: Some(protocol::Preset::Full),
            })
            .unwrap();
        let code = pairing.start().code;
        // The code opens the LAN: don't connect while the listener moves.
        lan_open(&pairing, true).await;
        let response = http(
            addr,
            "POST",
            "/pair",
            &format!(r#"{{"code":"{code}","name":"Phone"}}"#),
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains(r#""token":"#));
    }

    #[tokio::test]
    async fn other_machines_need_a_token() {
        let pairing = Pairing::in_memory();
        let addr = lan_server(pairing.clone()).await;
        assert!(connect_async(format!("ws://{addr}/ws")).await.is_err());
        assert!(
            connect_async(format!("ws://{addr}/ws?token=guess"))
                .await
                .is_err()
        );
        assert_eq!(http_status(addr, "/art/abc").await, 401);
        assert_eq!(http_status(addr, "/images?track=a").await, 401);

        let token = token(&pairing, protocol::Preset::ViewOnly).await;
        let (mut ws, _) = connect_async(format!("ws://{addr}/ws?token={token}"))
            .await
            .unwrap();
        assert!(matches!(
            next_message(&mut ws).await,
            ServerMessage::Hello { .. }
        ));
        // Past the auth check: this engine has no library.
        assert_eq!(
            http_status(addr, &format!("/art/abc?token={token}")).await,
            404
        );
    }

    #[tokio::test]
    async fn view_only_devices_cant_control_playback() {
        let pairing = Pairing::in_memory();
        let addr = lan_server(pairing.clone()).await;
        let token = token(&pairing, protocol::Preset::ViewOnly).await;
        let (mut ws, _) = connect_async(format!("ws://{addr}/ws?token={token}"))
            .await
            .unwrap();
        for (id, json) in [
            (1, r#"{"id":1,"command":{"type":"play"}}"#),
            (2, r#"{"id":2,"pairing":{"type":"start"}}"#),
        ] {
            ws.send(WsMessage::Text(json.into())).await.unwrap();
            loop {
                match next_message(&mut ws).await {
                    ServerMessage::Response { id: got, error } => {
                        assert_eq!(got, id);
                        assert!(error.unwrap().starts_with("not allowed"));
                        break;
                    }
                    ServerMessage::Event {
                        event: Event::Pairing { .. },
                    } => panic!("pairing state is for Full devices"),
                    _ => {}
                }
            }
        }
        assert_eq!(pairing.subscribe().borrow().code, None);
    }

    #[tokio::test]
    async fn devices_hear_what_they_may_do() {
        let pairing = Pairing::in_memory();
        let addr = lan_server(pairing.clone()).await;
        let token = token(&pairing, protocol::Preset::ViewOnly).await;
        let (mut ws, _) = connect_async(format!("ws://{addr}/ws?token={token}"))
            .await
            .unwrap();
        let mut access = async || loop {
            if let ServerMessage::Event {
                event: Event::Access { scopes },
            } = next_message(&mut ws).await
            {
                break scopes;
            }
        };
        assert_eq!(access().await, vec![]);
        let device = pairing.subscribe().borrow().devices[0].id.clone();
        pairing
            .command(protocol::PairingCommand::SetPreset {
                device,
                preset: protocol::Preset::ControlPlayback,
            })
            .unwrap();
        assert_eq!(access().await, protocol::Preset::ControlPlayback.scopes());
    }

    /// Reads `ws` until `until` matches; whether integration or source
    /// settings (which name the host's accounts) came first.
    async fn settings_before(
        ws: &mut (
                 impl StreamExt<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>> + Unpin
             ),
        until: impl Fn(&Event) -> bool,
    ) -> bool {
        let mut seen = false;
        loop {
            if let ServerMessage::Event { event } = next_message(ws).await {
                seen |= matches!(event, Event::Integrations { .. } | Event::Sources { .. });
                if until(&event) {
                    return seen;
                }
            }
        }
    }

    #[tokio::test]
    async fn only_who_may_change_settings_hears_them() {
        let pairing = Pairing::in_memory();
        let addr = lan_server(pairing.clone()).await;
        let token = token(&pairing, protocol::Preset::ViewOnly).await;
        let (mut ws, _) = connect_async(format!("ws://{addr}/ws?token={token}"))
            .await
            .unwrap();
        // Settings would be sent before Access (the publisher is biased that way).
        let access = |e: &Event| matches!(e, Event::Access { .. });
        assert!(!settings_before(&mut ws, access).await, "view only");
        let device = pairing.subscribe().borrow().devices[0].id.clone();
        pairing
            .command(protocol::PairingCommand::SetPreset {
                device,
                preset: protocol::Preset::Full,
            })
            .unwrap();
        let sources = |e: &Event| matches!(e, Event::Sources { .. });
        assert!(settings_before(&mut ws, sources).await, "now Full");

        pairing.command(protocol::PairingCommand::StartJam).unwrap();
        let body = format!(r#"{{"secret":"{}","name":"Ann"}}"#, jam_secret(&pairing));
        let response = http(addr, "POST", "/jam", &body).await;
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let joined: protocol::JamJoined = serde_json::from_str(body).unwrap();
        let (mut guest, _) = connect_async(format!("ws://{addr}/ws?token={}", joined.token))
            .await
            .unwrap();
        let jam = |e: &Event| matches!(e, Event::Jam { .. });
        assert!(!settings_before(&mut guest, jam).await, "jam guest");
    }

    #[tokio::test]
    async fn revoking_a_device_closes_its_connection() {
        let pairing = Pairing::in_memory();
        let addr = lan_server(pairing.clone()).await;
        let token = token(&pairing, protocol::Preset::Full).await;
        let (mut ws, _) = connect_async(format!("ws://{addr}/ws?token={token}"))
            .await
            .unwrap();
        let device = loop {
            if let ServerMessage::Event {
                event: Event::Pairing { state },
            } = next_message(&mut ws).await
                && let Some(connection) = state.connected.first()
            {
                break connection.device.clone().unwrap();
            }
        };
        pairing
            .command(protocol::PairingCommand::Revoke { device })
            .unwrap();
        let closed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while let Some(Ok(_)) = ws.next().await {}
        })
        .await;
        assert!(closed.is_ok(), "the socket closes");
        assert!(
            connect_async(format!("ws://{addr}/ws?token={token}"))
                .await
                .is_err()
        );
        let state = pairing.subscribe();
        let state = state.borrow();
        assert!(state.devices.is_empty() && state.connected.is_empty());
    }

    #[test]
    fn only_local_pages_may_connect() {
        for origin in [
            None,
            Some("http://localhost:5173"),
            Some("http://127.0.0.1:7700"),
            Some("http://[::1]:7700"),
            Some("tauri://localhost"),
            Some("http://tauri.localhost"),
        ] {
            assert!(origin_allowed(origin), "{origin:?}");
        }
        for origin in [
            "https://evil.example",
            "http://localhost.evil.example",
            "http://evil.example:7700",
            "null",
        ] {
            assert!(!origin_allowed(Some(origin)), "{origin}");
        }
    }

    /// Serves as linked engines reach it from away, over the tunnel, with
    /// the LAN closed; each call opens a new stream to it from the engine
    /// with `key`.
    fn tunnel_server(pairing: Pairing) -> impl Fn(&str) -> tokio::io::DuplexStream {
        let config = Config {
            addr: "127.0.0.1:0".parse().unwrap(),
            ui: None,
            library: None,
            integrations: watch::channel(Default::default()).0,
            sources: Default::default(),
            pairing,
        };
        let (streams, serve) = tunnel::serve(router(Engine::spawn(engine::LocalFiles), config));
        tokio::spawn(serve);
        move |key| {
            let (ours, theirs) = tokio::io::duplex(64 * 1024);
            streams.try_send((theirs, key.to_owned())).unwrap();
            ours
        }
    }

    /// The status line of `method path` over a tunnelled stream.
    async fn tunnel_status(
        mut stream: tokio::io::DuplexStream,
        method: &str,
        path: &str,
    ) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let body = r#"{"code":"ABCDEFGH","name":"Phone","public_key":null}"#;
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: motif\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response.lines().next().unwrap_or_default().to_owned()
    }

    /// A paired browser away from home (#337) asks on the LAN for its key,
    /// then tunnels with it and its token; not with another key, and not
    /// once revoked. Apps and guests get no key, and nobody over the tunnel.
    #[tokio::test]
    async fn a_browser_away_from_home_tunnels_with_its_own_key() {
        let pairing = Pairing::in_memory();
        let token = token(&pairing, protocol::Preset::Full).await;
        let device = pairing.authenticate(&token).unwrap();
        let lan = lan_server(pairing.clone()).await;
        let open = tunnel_server(pairing.clone());
        assert_eq!(http_status(lan, "/away").await, 401);
        let away = format!("/away?token={token}");
        assert_eq!(
            tunnel_status(open(pairing.engine_key()), "GET", &away).await,
            "HTTP/1.1 403 Forbidden",
            "asked at home only"
        );
        let app = token_for(
            &pairing,
            protocol::Preset::Full,
            Some(&net::public_key(&[9; 32])),
        )
        .await;
        assert_eq!(http_status(lan, &format!("/away?token={app}")).await, 403);

        let key = net::public_key(&pairing.away(&device).unwrap());
        let ws = |from: &str, path: String| {
            tokio_tungstenite::client_async(format!("ws://motif{path}"), open(from))
        };
        let with_token = format!("/ws?token={token}");
        assert!(
            ws(&net::public_key(&[7; 32]), with_token.clone())
                .await
                .is_err()
        );
        assert!(ws(&key, with_token.clone()).await.is_ok());
        pairing
            .command(protocol::PairingCommand::Revoke { device })
            .unwrap();
        assert!(ws(&key, with_token).await.is_err());
    }

    /// The same token and scope checks as on the LAN, and the token must be
    /// the one paired with the app of the engine that opened the tunnel.
    #[tokio::test]
    async fn tunnelled_clients_need_their_own_token_and_get_its_scopes() {
        let pairing = Pairing::in_memory();
        assert!(!pairing.lan_open());
        let (phone, other) = (Pairing::in_memory(), Pairing::in_memory());
        let (phone, other) = (phone.engine_key(), other.engine_key());
        let open = tunnel_server(pairing.clone());
        let ws = |from: &str, path: String| {
            tokio_tungstenite::client_async(format!("ws://motif{path}"), open(from))
        };
        assert!(
            ws(phone, "/ws".into()).await.is_err(),
            "no token: never taken for this machine"
        );
        assert!(ws(phone, "/ws?token=guess".into()).await.is_err());
        let status = |from, method, path: String| {
            let stream = open(from);
            async move { tunnel_status(stream, method, &path).await }
        };
        assert_eq!(
            status(phone, "GET", "/art/abc".into()).await,
            "HTTP/1.1 401 Unauthorized"
        );
        assert_eq!(
            status(phone, "POST", "/pair".into()).await,
            "HTTP/1.1 403 Forbidden"
        );

        let token = token_for(&pairing, protocol::Preset::ViewOnly, Some(phone)).await;
        let with_token = format!("/ws?token={token}");
        assert!(
            ws(other, with_token.clone()).await.is_err(),
            "another engine can't use the phone's token"
        );
        let (mut ws, _) = ws(phone, with_token).await.unwrap();
        ws.send(WsMessage::Text(
            r#"{"id":1,"command":{"type":"play"}}"#.into(),
        ))
        .await
        .unwrap();
        loop {
            if let ServerMessage::Response { id: 1, error } = next_message(&mut ws).await {
                assert!(error.unwrap().starts_with("not allowed"));
                break;
            }
        }
        // Past the auth check: this engine has no library.
        let art = format!("/art/abc?token={token}");
        assert_eq!(
            status(phone, "GET", art.clone()).await,
            "HTTP/1.1 404 Not Found"
        );
        assert_eq!(status(other, "GET", art).await, "HTTP/1.1 401 Unauthorized");
        let shown = pairing.subscribe().borrow().connected[0].address.clone();
        assert_eq!(shown, "internet");
    }

    fn jam_secret(pairing: &Pairing) -> String {
        let state = pairing.subscribe();
        let state = state.borrow();
        state.jam.session.as_ref().unwrap().ticket.secret.clone()
    }

    /// Sends `json` and waits for the reply to it (`id` 1): its error.
    async fn reply_error(
        ws: &mut (
                 impl StreamExt<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>>
                 + SinkExt<WsMessage>
                 + Unpin
             ),
        json: &str,
    ) -> Option<String> {
        let _ = ws.send(WsMessage::Text(json.into())).await;
        loop {
            match next_message(ws).await {
                ServerMessage::Response { id: 1, error }
                | ServerMessage::QueryResult { id: 1, error, .. } => return error,
                ServerMessage::Event {
                    event: Event::Pairing { .. },
                } => {
                    panic!("pairing state is for the host")
                }
                _ => {}
            }
        }
    }

    /// A LAN guest joins with the secret, hears the jam, may add but do
    /// nothing else, and is cut off when kicked.
    #[tokio::test]
    async fn jam_guests_join_on_the_lan_and_may_only_add() {
        let pairing = Pairing::in_memory();
        let addr = lan_server(pairing.clone()).await;
        let join = |secret: &str| {
            let body = format!(r#"{{"secret":"{secret}","name":"Ann"}}"#);
            async move { http(addr, "POST", "/jam", &body).await }
        };
        assert!(
            join("guess").await.starts_with("HTTP/1.1 403"),
            "no session"
        );
        pairing.command(protocol::PairingCommand::StartJam).unwrap();
        let refused = join("guess").await;
        assert!(refused.starts_with("HTTP/1.1 403") && refused.contains("wrong secret"));
        let response = join(&jam_secret(&pairing)).await;
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let joined: protocol::JamJoined = serde_json::from_str(body).unwrap();

        let url = format!("ws://{addr}/ws?token={}", joined.token);
        let (mut ws, _) = connect_async(&url).await.unwrap();
        loop {
            if let ServerMessage::Event {
                event: Event::Jam { host, guests, .. },
            } = next_message(&mut ws).await
            {
                assert_eq!(
                    (host, guests),
                    (pairing.engine_name(), vec!["Ann".to_owned()])
                );
                break;
            }
        }
        let add = r#"{"id":1,"jam":{"type":"add","client_id":1,"tracks":[{"source":"demo","id":"/a.flac"}]}}"#;
        assert_eq!(reply_error(&mut ws, add).await, None);
        // Guests search the host's sources too (#383).
        for json in [
            r#"{"id":1,"search_online":"tone"}"#,
            r#"{"id":1,"query":{"type":"album_online","artist":"A","title":"B"}}"#,
            r#"{"id":1,"query":{"type":"artist_online","name":"A"}}"#,
        ] {
            assert_eq!(reply_error(&mut ws, json).await, None, "{json}");
        }
        // A song only on a linked engine the host can't reach is refused (#351).
        let away = r#"{"id":1,"jam":{"type":"add","client_id":2,"tracks":[{"source":"local","id":"remote:k:1","title":"Song"}]}}"#;
        assert_eq!(
            reply_error(&mut ws, away).await.as_deref(),
            Some("“Song” is on another device, which can’t be reached now")
        );
        for json in [
            // Adds go through the jam's rules, not the queue.
            r#"{"id":1,"command":{"type":"enqueue","tracks":[]}}"#,
            r#"{"id":1,"command":{"type":"play"}}"#,
            r#"{"id":1,"jam":{"type":"set_options","options":{"approve_adds":true,"vote_skip":true,"guest_transport":true}}}"#,
            r#"{"id":1,"jam":{"type":"approve","pending":1}}"#,
            r#"{"id":1,"jam":{"type":"vote_skip","item_id":1}}"#,
            r#"{"id":1,"command":{"type":"clear_queue"}}"#,
            r#"{"id":1,"pairing":{"type":"end_jam"}}"#,
            r#"{"id":1,"query":{"type":"rescan"}}"#,
            // Not the host's folders or listening history.
            r#"{"id":1,"query":{"type":"folders","search":null,"offset":0,"limit":10}}"#,
            r#"{"id":1,"query":{"type":"recently_played","offset":0,"limit":10}}"#,
        ] {
            let error = reply_error(&mut ws, json).await.expect(json);
            assert!(error.starts_with("not allowed"), "{json}: {error}");
        }
        assert!(
            pairing.subscribe().borrow().connected.is_empty(),
            "guests aren't devices"
        );

        pairing
            .command(protocol::PairingCommand::KickGuest {
                guest: joined.guest,
            })
            .unwrap();
        assert_eq!(close_code(&mut ws).await, Some(GUEST_KICKED));
        assert!(connect_async(&url).await.is_err(), "the token died with it");

        // Ending the session says so too.
        let response = join(&jam_secret(&pairing)).await;
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let joined: protocol::JamJoined = serde_json::from_str(body).unwrap();
        let url = format!("ws://{addr}/ws?token={}", joined.token);
        let (mut ws, _) = connect_async(&url).await.unwrap();
        next_message(&mut ws).await;
        pairing.command(protocol::PairingCommand::EndJam).unwrap();
        assert_eq!(close_code(&mut ws).await, Some(GUEST_ENDED));
    }

    /// A phone leaving its trusted Wi-Fi (or forgetting it) closes the LAN (#354): every connection from
    /// the LAN goes with it, a guest's saying why, and keep-alive requests get nothing more.
    #[tokio::test]
    async fn closing_the_lan_cuts_off_lan_guests_and_requests() {
        let pairing = Pairing::in_memory();
        let addr = lan_server(pairing.clone()).await;
        pairing.command(protocol::PairingCommand::StartJam).unwrap();
        let body = format!(r#"{{"secret":"{}","name":"Ann"}}"#, jam_secret(&pairing));
        let response = http(addr, "POST", "/jam", &body).await;
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let joined: protocol::JamJoined = serde_json::from_str(body).unwrap();
        let (mut ws, _) = connect_async(format!("ws://{addr}/ws?token={}", joined.token))
            .await
            .unwrap();
        next_message(&mut ws).await;

        pairing.set_lan(None);
        assert_eq!(close_code(&mut ws).await, Some(GUEST_LAN_CLOSED));
        assert_eq!(
            http_status(addr, "/jam").await,
            503,
            "nothing more over the LAN"
        );
    }

    /// The code of the close frame the socket ends with, if any.
    async fn close_code(
        ws: &mut (
                 impl StreamExt<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>> + Unpin
             ),
    ) -> Option<u16> {
        let closed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while let Some(Ok(message)) = ws.next().await {
                if let WsMessage::Close(frame) = message {
                    return frame.map(|f| u16::from(f.code));
                }
            }
            None
        });
        closed.await.expect("the socket stayed open")
    }

    /// Guests add through the rules: the host's real queue ends up in
    /// round-robin order, and the host's options widen what guests may do.
    #[tokio::test]
    async fn jam_adds_go_round_robin_into_the_real_queue() {
        let pairing = Pairing::in_memory();
        let engine = Engine::spawn(engine::LocalFiles);
        let addr = lan_server_for(engine.clone(), pairing.clone()).await;
        let track = |t: &str| TrackRef {
            source: "demo".into(),
            id: format!("/{t}.flac"),
            title: Some(t.into()),
            ..Default::default()
        };
        // The host's own queue before the jam (nothing plays here).
        let host = ["h1", "h2", "h3"].map(track).to_vec();
        engine
            .send(Command::Enqueue { tracks: host })
            .await
            .unwrap();
        pairing.command(protocol::PairingCommand::StartJam).unwrap();
        let secret = jam_secret(&pairing);
        let mut guests = Vec::new();
        for name in ["Ann", "Bob"] {
            let body = format!(r#"{{"secret":"{secret}","name":"{name}"}}"#);
            let response = http(addr, "POST", "/jam", &body).await;
            let joined: protocol::JamJoined =
                serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap();
            let url = format!("ws://{addr}/ws?token={}", joined.token);
            guests.push(connect_async(&url).await.unwrap().0);
        }
        let add = |id: u32, titles: &[&str]| {
            let tracks =
                serde_json::to_string(&titles.iter().map(|t| track(t)).collect::<Vec<_>>());
            format!(
                r#"{{"id":1,"jam":{{"type":"add","client_id":{id},"tracks":{}}}}}"#,
                tracks.unwrap()
            )
        };
        let (bob, ann) = (guests.pop().unwrap(), guests.pop().unwrap());
        let (mut ann, mut bob) = (ann, bob);
        assert_eq!(reply_error(&mut ann, &add(1, &["a1", "a2"])).await, None);
        // A retry of the same add changes nothing.
        assert_eq!(reply_error(&mut ann, &add(1, &["a1", "a2"])).await, None);
        assert_eq!(reply_error(&mut bob, &add(1, &["b1"])).await, None);
        let titles = || {
            let queue = engine.subscribe_queue();
            let queue = queue.borrow();
            queue
                .iter()
                .map(|i| i.track.title.clone().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(titles(), ["h1", "a1", "b1", "h2", "a2", "h3"]);

        // Skipping and pausing aren't theirs until the host says so.
        let next = r#"{"id":1,"command":{"type":"next"}}"#;
        assert!(
            reply_error(&mut ann, next)
                .await
                .unwrap()
                .starts_with("not allowed")
        );
        let options = protocol::JamOptions {
            guest_transport: true,
            ..Default::default()
        };
        pairing.with_jam(|s| s.rules.options = options).unwrap();
        assert_eq!(reply_error(&mut ann, next).await, None);
        // Guests remove their own songs, not the host's.
        let id_of = |t: &str| {
            let queue = engine.subscribe_queue();
            let queue = queue.borrow();
            queue
                .iter()
                .find(|i| i.track.title.as_deref() == Some(t))
                .map(|i| i.id)
        };
        let remove =
            |id: u64| format!(r#"{{"id":1,"jam":{{"type":"remove_own","item_id":{id}}}}}"#);
        let theirs = id_of("b1").unwrap();
        assert!(
            reply_error(&mut ann, &remove(theirs))
                .await
                .unwrap()
                .contains("host")
        );
        assert_eq!(reply_error(&mut bob, &remove(theirs)).await, None);
        assert_eq!(
            reply_error(&mut bob, &remove(theirs)).await,
            None,
            "a retry"
        );
        assert!(!titles().contains(&"b1".to_owned()));
    }

    /// A bound engine without internet, and its iroh port once it has one.
    async fn offline_engine() -> Pairing {
        let pairing = Pairing::in_memory();
        pairing
            .command(protocol::PairingCommand::SetInternet { allowed: false })
            .unwrap();
        let config = Config {
            addr: "127.0.0.1:0".parse().unwrap(),
            ui: None,
            library: None,
            integrations: watch::channel(Default::default()).0,
            sources: Default::default(),
            pairing: pairing.clone(),
        };
        let (_, serve) = bind(Engine::spawn(engine::LocalFiles), config)
            .await
            .unwrap();
        tokio::spawn(serve);
        pairing
    }

    async fn iroh_port_of(pairing: &Pairing) -> Option<u16> {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match pairing.iroh_port() {
                    Some(port) => return port,
                    None => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
                }
            }
        })
        .await
        .ok()
    }

    /// An app joins a jam over iroh through its own engine, which starts its
    /// endpoint for it and stops it once the app leaves; it joins under its
    /// engine's key and links nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_app_joins_a_jam_through_its_engines_tunnel() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (host, guest) = (offline_engine().await, offline_engine().await);
        host.command(protocol::PairingCommand::StartJam).unwrap();
        let port = iroh_port_of(&host)
            .await
            .expect("the jam started no endpoint");
        let mut ticket = host
            .subscribe()
            .borrow()
            .jam
            .session
            .clone()
            .unwrap()
            .ticket;
        ticket.direct = vec![format!("127.0.0.1:{port}")];

        let tunnel = guest.jam_tunnel(&ticket).await.unwrap();
        let mut stream = tunnel.open().await.unwrap();
        let body = format!(r#"{{"secret":"{}","name":"Ann"}}"#, ticket.secret);
        let request = format!(
            "POST /jam HTTP/1.1\r\nHost: motif\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let state = host.subscribe().borrow().clone();
        let guests = state.jam.session.unwrap().guests;
        assert_eq!(guests[0].key.as_deref(), Some(guest.engine_key()));
        assert!(host.linked().is_empty() && guest.linked().is_empty());

        guest.jam_left();
        let stopped = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while guest.iroh_port().is_some() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        });
        assert!(stopped.await.is_ok(), "the endpoint kept running");
    }

    /// Listen-along (#333): a guest asks the host's clock and, playing
    /// along, hears what plays; only guests may.
    #[tokio::test]
    async fn jam_guests_ask_the_clock_and_hear_what_plays() {
        let pairing = Pairing::in_memory();
        let addr = lan_server(pairing.clone()).await;
        pairing.command(protocol::PairingCommand::StartJam).unwrap();
        let body = format!(r#"{{"secret":"{}","name":"Ann"}}"#, jam_secret(&pairing));
        let response = http(addr, "POST", "/jam", &body).await;
        let body = response.split("\r\n\r\n").nth(1).unwrap();
        let joined: protocol::JamJoined = serde_json::from_str(body).unwrap();
        let url = format!("ws://{addr}/ws?token={}", joined.token);
        let (mut ws, _) = connect_async(&url).await.unwrap();

        let before = listen::clock_us(std::time::Instant::now());
        ws.send(WsMessage::Text(r#"{"id":2,"clock":1234}"#.into()))
            .await
            .unwrap();
        let host_us = loop {
            if let ServerMessage::Clock { id, clock, host_us } = next_message(&mut ws).await {
                assert_eq!((id, clock), (2, 1234), "the ping's own time comes back");
                break host_us;
            }
        };
        let after = listen::clock_us(std::time::Instant::now());
        assert!(
            (before..=after).contains(&host_us),
            "{before} {host_us} {after}"
        );

        // A browser guest's song: only while listening, only one that plays.
        let refused = reply_error(&mut ws, r#"{"id":1,"file":5,"from_ms":0}"#).await;
        assert!(refused.is_some_and(|e| e.contains("not listening")));
        assert_eq!(
            reply_error(&mut ws, r#"{"id":1,"listen":true}"#).await,
            None
        );
        loop {
            if let ServerMessage::Event {
                event: Event::Listen { now },
            } = next_message(&mut ws).await
            {
                assert_eq!(now, None, "nothing plays");
                break;
            }
        }
        let refused = reply_error(&mut ws, r#"{"id":1,"file":5,"from_ms":0}"#).await;
        assert!(refused.is_some_and(|e| e.contains("not a song that plays")));
        assert_eq!(
            reply_error(&mut ws, r#"{"id":1,"listen":false}"#).await,
            None
        );

        let device = token(&pairing, protocol::Preset::ControlPlayback).await;
        let local = format!("ws://{addr}/ws?token={device}");
        let (mut device, _) = connect_async(&local).await.unwrap();
        let refused = reply_error(&mut device, r#"{"id":1,"listen":true}"#).await;
        assert!(refused.is_some_and(|e| e.contains("only jam guests")));
    }

    /// Whether `conn` gets closed soon (a wrong secret, the session ended).
    async fn closed_soon(conn: &net::Connection) -> bool {
        tokio::time::timeout(std::time::Duration::from_secs(5), conn.closed())
            .await
            .is_ok()
    }

    /// An app guest over iroh: let in for any key while the session is open,
    /// every stream proves the secret first, then it joins as on the LAN
    /// with its key known; ending the session or blocking it shuts it out.
    #[tokio::test(flavor = "multi_thread")]
    async fn jam_guests_join_over_iroh_with_the_secret() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let pairing = Pairing::in_memory();
        pairing
            .command(protocol::PairingCommand::SetInternet { allowed: false })
            .unwrap();
        let config = Config {
            addr: "127.0.0.1:0".parse().unwrap(),
            ui: None,
            library: None,
            integrations: watch::channel(Default::default()).0,
            sources: Default::default(),
            pairing: pairing.clone(),
        };
        let (_, serve) = bind(Engine::spawn(engine::LocalFiles), config)
            .await
            .unwrap();
        tokio::spawn(serve);
        assert_eq!(pairing.iroh_port(), None, "no links, no jam: no endpoint");
        pairing.command(protocol::PairingCommand::StartJam).unwrap();
        let port = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match pairing.iroh_port() {
                    Some(port) => return port,
                    None => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
                }
            }
        })
        .await
        .expect("the jam started no endpoint");
        let ticket = pairing
            .subscribe()
            .borrow()
            .jam
            .session
            .clone()
            .unwrap()
            .ticket;
        assert!(!ticket.direct.is_empty(), "the ticket says where to dial");

        let guest = net::Net::bind([7; 32], 0, &net::Relays::Off, Arc::new(|_, _| true))
            .await
            .unwrap();
        let at = net::PeerAddr {
            direct: vec![([127, 0, 0, 1], port).into()],
            relay: None,
        };
        let dial = || guest.connect(pairing.engine_key(), &at, net::Alpn::Jam);
        // A stream that proves `secret` first.
        let open = async |conn: &net::Connection, secret: &str| {
            let (mut send, recv) = conn.open_bi().await.unwrap();
            send.write_all(secret.as_bytes()).await.unwrap();
            tokio::io::join(recv, send)
        };

        let conn = dial().await.unwrap();
        let mut stream = open(&conn, &ticket.secret).await;
        let body = format!(r#"{{"secret":"{}","name":"Ann's phone"}}"#, ticket.secret);
        let request = format!(
            "POST /jam HTTP/1.1\r\nHost: motif\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let joined: protocol::JamJoined =
            serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        let guests = pairing
            .subscribe()
            .borrow()
            .jam
            .session
            .clone()
            .unwrap()
            .guests;
        assert_eq!(guests[0].key.as_deref(), Some(guest.key().as_str()));
        assert_eq!(
            pairing.subscribe().borrow().jam.known[0].name,
            "Ann's phone"
        );

        let url = format!("ws://motif/ws?token={}", joined.token);
        let (mut ws, _) = tokio_tungstenite::client_async(&url, open(&conn, &ticket.secret).await)
            .await
            .unwrap();
        let add = r#"{"id":1,"jam":{"type":"add","client_id":1,"tracks":[{"source":"demo","id":"/a.flac"}]}}"#;
        assert_eq!(reply_error(&mut ws, add).await, None);

        // Ending drops the guest, saying why before its connection goes (#352), and refuses new connections.
        pairing.command(protocol::PairingCommand::EndJam).unwrap();
        assert_eq!(close_code(&mut ws).await, Some(GUEST_ENDED));
        assert!(closed_soon(&conn).await);
        // Else refused, or gone: the endpoint stops with no session.
        if let Ok(Ok(conn)) = tokio::time::timeout(std::time::Duration::from_secs(5), dial()).await
        {
            assert!(closed_soon(&conn).await, "let in after the end");
        }

        // Started while the last session's endpoint shuts down, its port would
        // still be the one shown: wait for it to go.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while pairing.iroh_port().is_some() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the endpoint outlived its last session");

        // Blocked: refused at the gate, in later sessions too.
        pairing.command(protocol::PairingCommand::StartJam).unwrap();
        let mut port = None;
        while port.is_none() {
            port = pairing.iroh_port();
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let at = net::PeerAddr {
            direct: vec![([127, 0, 0, 1], port.unwrap()).into()],
            relay: None,
        };
        let dial = || guest.connect(pairing.engine_key(), &at, net::Alpn::Jam);
        // A wrong secret closes the connection.
        let conn = dial().await.unwrap();
        let _ = open(&conn, &"0".repeat(32)).await;
        assert!(closed_soon(&conn).await, "a wrong secret was let in");

        let secret = jam_secret(&pairing);
        let join = protocol::JamJoin {
            secret,
            name: "Ann".into(),
            token: None,
        };
        let joined = pairing.jam_join(&join, Some(&guest.key())).unwrap();
        pairing
            .command(protocol::PairingCommand::BlockGuest {
                guest: joined.guest,
            })
            .unwrap();
        match tokio::time::timeout(std::time::Duration::from_secs(5), dial()).await {
            Ok(Ok(conn)) => {
                assert!(closed_soon(&conn).await, "a blocked key was let in");
                assert!(net::refused(&conn));
            }
            Ok(Err(err)) => assert!(err.refused, "{err}"),
            Err(_) => panic!("neither let in nor refused"),
        }
    }
}
