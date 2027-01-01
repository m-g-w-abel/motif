# Implementation plan

A music player for collectors and audio enthusiasts: plays anything, looks great,
runs on desktop and Android, remote-controllable, and needs no central server.

## Decisions

| Topic | Decision | Consequence |
|---|---|---|
| Licence | **GPL-3.0-or-later** | Free to use GPL FFmpeg builds, libopenmpt, game-music-emu, FluidSynth, soxr, etc. |
| Mobile | **Android only** for now; iOS deferred | No App Store constraints; iOS is a later port of the same UI |
| Distribution | GitHub releases, F-Droid, Flathub/AUR; **no Play Store** | Streaming sources (YouTube etc.) ship in every build |
| UI | **Svelte 5 + Vite** (plain SPA, no SvelteKit) | The same static bundle is loaded by Tauri and served by the engine to browsers |
| Shell | **Tauri 2** | One Rust core + one web UI for Linux/Windows/macOS/Android |
| Scope | All "missed features" below are in scope | Grouped into phase 9+ |

## Architecture

Everything is built around a **headless engine**. Every UI is a client of the
same protocol, including the desktop app's own window.

```
┌──────────────────────────── engine (Rust) ────────────────────────────┐
│ decode → DSP → output │ library DB │ queue/state │ p2p net │ plugins  │
└──────────────▲──────────────────────▲─────────────────────▲───────────┘
               │  WebSocket + JSON, types generated from Rust (ts-rs)
   desktop window (Tauri)    web UI (served by engine)    Android app / other devices
```

Consequences:
- Remote control is the normal code path, not an add-on.
- The web interface is the same frontend build the desktop window loads.
- A jam guest is just a client with a restricted permission set.

### Repository layout

```
crates/
  protocol/      wire types (Command, Event, PlayerState…), exported to TypeScript
  engine/        playback state machine, queue, audio pipeline
  server/        HTTP + WebSocket server, serves the web UI
  library/       (phase 1) scanning, tags, SQLite, artwork, smart playlists
  net/           (phase 6) iroh transport, pairing, discovery, sync, jam
  sources/       (phase 8) source plugins: local, YouTube, radio, Subsonic…
  acquire/       (phase 11) wanted list, Soulseek (slskd) search/download, post-processing
  integrations/  (phase 3) scrobbling, Discord, lyrics, OS media controls
apps/
  ui/            Svelte app (desktop, Android, web)
  desktop/       Tauri shell (+ Android native plugins under gen/android later)
  headless/      engine daemon for NAS / Raspberry Pi / web-only use
```

### Stack

| Concern | Choice |
|---|---|
| Decoding | Built-in decoder plugins chosen per file: Symphonia, libopus, FFmpeg as an external program for the rest ("plays anything") |
| Exotic formats | libopenmpt (trackers), game-music-emu (SPC/NSF/VGM…), FluidSynth (MIDI + soundfonts) |
| Output | cpal + exclusive/bit-perfect paths: WASAPI exclusive, ALSA `hw:`, CoreAudio hog mode, Android AAudio |
| Resampling | libsoxr (rubato as pure-Rust fallback) |
| Tags | lofty |
| Library DB | SQLite (sqlx) + FTS5; `notify` for folder watching |
| P2P | iroh: QUIC, hole punching, mDNS on LAN, relay fallback (self-hostable) |
| Sync | Op log in SQLite for metadata (#239); files by audio hash over iroh |
| Shared types | ts-rs → `apps/ui/src/lib/protocol/` (CI fails if stale) |

## Feature design

**Plays any audio file.** Decoders are built-in plugins behind one interface;
for each file the engine picks the best one that can open it and falls back to
the next on failure (details in the phase 1 plan).
Support gapless playback, CUE sheets (external and embedded), and ReplayGain /
EBU R128 (scanned in the background).

**Looks great + customisable layout.** The look is dense and sharp (Tauon /
Poweramp rather than soft cards). The window has fixed chrome (the left bar
for choosing what to browse, and the player bar) around a **music area**
arranged by **KDL layout files** ([LAYOUT.md](LAYOUT.md)): track lists (table
or album-grouped), cover gallery, artwork, track info, queue, in splits, like
foobar2000's or Tauon's view modes. Built-in layouts sit on toolbar buttons;
users install more by dropping a `.kdl` file onto the window. Appearance
(theme, user [theme files](THEMES.md), accent, density, bar vs floating player) is a separate client-side
setting. Layouts and settings never touch the engine, which stays
playback-only. The player bar expands into a full now-playing screen
(dragged up on phones).

**Remote control.** JSON over WebSocket with state subscriptions. Devices pair
with a QR code and get a scoped, revocable token. The engine also speaks the
**MPD protocol**, so existing MPD clients work.

**Android + gestures.** The phone can play locally or remote-control another
device. Default gestures: swipe to skip, swipe down to minimise, long-press to
select (#213; it queued before), vertical drag for volume or seek. Every gesture can be remapped.
Background playback needs a native `MediaSessionService` foreground service.
That is the biggest technical risk, so it gets a spike in phase 0.

**No central server.** LAN uses mDNS and direct connections. Over the internet,
iroh hole-punches and falls back to a relay that only sees encrypted traffic.
Public relays are the default and users can point at their own. Nothing needs
an account.

**Jam + listen-along (no login).** The host shares a ticket as a link or QR
code. Guests join from the app or from a browser; browser guests connect
directly on LAN or through the relay, since iroh runs in WASM.
- *Jam:* one shared queue with permissions (add / vote / skip / host approval).
  Audio plays on the host.
- *Search:* guests find songs without leaving Motif. The jam page searches
  everything the **host** can play: its local library plus its catalog
  sources (YouTube Music, and Spotify if the host has signed in through a
  Spotify source plugin). Results show where each track would play from.
  This needs no guest account and works for browser guests. Guests' own
  streaming libraries (e.g. their Spotify playlists) are deliberately not
  supported: Spotify's official API caps third-party apps at five users, and
  the alternatives break its terms.
- *Listen-along:* every guest plays audio locally. The host broadcasts
  `(track, position, wall-clock)` and clocks align with an NTP-style offset
  estimate. Guests get audio either as an Opus stream from the host (local
  files) or by resolving the stream themselves (streaming sources). Drift is
  corrected with small rate adjustments, and hard seeks happen only past a
  threshold.

**Sync between devices.** Playlists, ratings, play counts and history merge
through a CRDT. Files sync selectively (e.g. "these playlists + 2 GB of most
played") and can be transcoded to Opus for the phone. Offline scrobbles from
every device merge into one queue.

**Streaming.** Implemented as source plugins: YouTube on desktop via a yt-dlp
sidecar, on Android via rustypipe or by asking a paired desktop to resolve
streams. The same plugin interface covers SoundCloud, Bandcamp purchases,
internet radio and Subsonic/Jellyfin servers.

Queue items are source-independent track references (source IDs plus title,
artist, album, duration and ISRC), resolved to something playable by the
device that plays them: a local copy first (collectors prefer their own
files), then the original source, then a match on another source. A track
nothing can play is reported, not silently dropped. This keeps jam and
listen-along working when devices have different sources available. Design
the reference format during phase 1 so the queue doesn't need reworking
when sources arrive.

**Soulseek acquisition.** Automatically finds and downloads music from
Soulseek into the main library. This is permanent *acquisition* and is
separate from the per-device "Downloaded" group, which only controls offline
copies on a device.
- *Client:* the engine talks to **slskd** through its REST API. slskd is a
  mature Soulseek daemon that can be bundled as a sidecar or run separately
  (Docker/NAS). This sits behind an `Acquirer` trait so a native Rust Soulseek
  client can replace it later. Android doesn't run slskd: it adds wants and
  the paired desktop/headless engine does the downloading.
- *Wanted list:* tracks, albums or whole artists. Wants can come from:
  - manual "want this" on any search result, artist or album page;
  - library gaps (missing albums from an artist's MusicBrainz discography,
    incomplete albums);
  - a streamed track (YouTube etc.), as "get a lossless copy";
  - Last.fm/ListenBrainz loved tracks, and imported playlists.
- *Search + scoring:* searches run on a schedule with rate limiting, since the
  network bans aggressive searchers. Each candidate gets a score from:
  - format and quality preferences (default FLAC, then 320 kbps MP3);
  - for albums, whether the folder's track count and durations match the
    MusicBrainz release;
  - the peer's free slots, queue length and upload speed;
  - blocklists of users and filename patterns.
  
  Albums download as whole folders. Results below a threshold go to a
  review queue instead of downloading.
- *Automation levels* (per want, with a global default): search only / ask
  before downloading / fully automatic. Failed or stalled transfers retry
  with the next-best candidate.
- *Post-processing:* decode-check every file and run the fake-lossless
  detector (reject or flag). Tag from MusicBrainz, rename and move into the
  library with a naming template, then rescan. Notify the user, and play
  counts or ratings from a matching streamed track carry over.
- *Sharing:* the Soulseek network expects sharing and bans leechers. Shared
  folders (default: the library, read-only), upload slots and speed limits
  are all settings. A listening port is needed, opened via UPnP/NAT-PMP or
  manual port forwarding.
- *Account:* Soulseek requires a username/password on its own server. This is
  a third-party network like YouTube, so it doesn't conflict with "no central
  server" for the app itself. Credentials go in the OS keyring.
- Every behaviour above is a setting; the values given are defaults.

**Scrobbling.** Last.fm, ListenBrainz and Libre.fm, using the standard rule
(half the track or 4 minutes) and an offline queue.

**Discord.** Rich Presence over local IPC using the "Listening to" activity
type, with artwork URLs from the Cover Art Archive. Android shows presence
through a paired desktop.

**Lyrics.** Lookup order: embedded USLT/SYLT tags, then a sidecar `.lrc`, then
LRCLIB. Synced lyrics display karaoke-style with an adjustable offset, and can
be saved back to the file or a sidecar.

## Roadmap

| Phase | Goal | Contents |
|---|---|---|
| **0** | Foundations | Workspace, protocol crate + TS bindings, engine skeleton, WS server, Svelte shell, Tauri shell, headless daemon, CI. **Spike: Android background audio.** |
| **1** | Desktop player | Symphonia/FFmpeg decode, cpal output, gapless, queue, library scan + DB, OS media controls (MPRIS, SMTC, macOS Now Playing) |
| **2** | Looks great | User themes, album-art palettes, drag/resize editing of layouts, per-device layouts, waveform seekbar, visualiser, artwork. (The layout file format, views and now-playing bar/widget were pulled forward into phase 0.) |
| **3** | Cheap wins | Lyrics, scrobbling, Discord, ReplayGain |
| **4** | Remote control | Pairing (device keys + scoped tokens, the one pairing system phase 6 reuses), LAN exposure + mDNS, pairing UI, MPD protocol |
| **5** | Android | Android build, MediaSession plugin, gestures, local + remote modes |
| **6** | P2P + sync | iroh transport for devices paired in phase 4 (encrypted, over the internet), CRDT metadata, selective file sync, transcoding |
| **7** | Jam / listen-along | Sessions, permissions, browser guests, clock sync |
| **8** | Streaming | Several sources per song, source trait, YouTube, KHinsider, radio, Subsonic/Jellyfin, yt-dlp add-on, SoundCloud, Bandcamp, Internet Archive; search online, artist pages |
| **9** | Audiophile | Exclusive output, sample-rate switching, DSD (DoP/native), crossfade, PEQ + AutoEQ, convolution, crossfeed, speed/pitch, A-B repeat, sleep timer |
| **10** | Collection management | Tag editor + MusicBrainz, classical metadata, editions, library health, fake-lossless detection, spectrogram, DR meter, smart playlists + query language, folder view, imports (foobar2000/MusicBee/iTunes/Last.fm) |
| **11** | Soulseek acquisition | slskd integration, wanted list, scheduled search + scoring, automation levels, post-processing (verify, MusicBrainz tag, file into library), sharing settings, gap detection from discographies |
| **12** | Sources & outputs | SMB/WebDAV/SFTP folders, Subsonic API server, podcasts, audiobooks, Chromecast, AirPlay, UPnP/DLNA, Snapcast multi-room |
| **13** | Discovery & stats | bliss-rs similarity radio, ListenBrainz similar artists, local year-in-review |
| **14** | Platform & power users | Android Auto, widgets, Wear OS, media keys, command palette, WASM plugin API, accessibility, i18n, library backup/export |

## Phase 4 decisions (2026-11-03)

- **One pairing system.** Phase 4 builds it around device keys (ed25519, iroh's
  key type) and a paired-devices list with scoped, revocable tokens. Phase 6
  adds iroh as a second transport for the same devices; it does not pair again.
- **LAN in phase 4 is plain HTTP/WebSocket plus a token.** Someone sniffing
  the same network could read a token; the encrypted path is iroh (phase 6).
  Logins (sources, media servers, scrobblers, the MPD password) never go that
  way: the app sends them over iroh, and a browser on the LAN refuses to.
  Loopback stays trusted without a token.
- **Discovery:** the QR code carries the address; the engine also advertises
  `_motif._tcp` (and `_mpd._tcp` when MPD is on) over mDNS.
- **Permissions** are stored as scopes (playback, queue, library, settings,
  pairing) so phase 7 jam guests fit; the UI offers Full / Control playback /
  View only.
- **Pairing flow:** the host shows a QR (address + one-time code); the new
  device opens it and the host approves it (approval is on by default and
  can be switched off). Headless prints the QR in its terminal, and any Full
  device can start or approve pairing.
- **Exposure:** loopback only until pairing starts, which opens the LAN. It
  stays open while any LAN device is paired; a switch closes it without
  revoking anyone.
- **MPD** is off by default, loopback only unless LAN is also allowed; a
  password gives control, without one it is read-only.

## Phase 5 decisions (2026-11-04)

*Done 2026-11-19: all 55 tickets in the milestone. Signed release builds
and F-Droid metadata were deferred (below).*

Tickets #117–#133 (milestone "Phase 5").
- **Storage:** All files access (`MANAGE_EXTERNAL_STORAGE`) with plain paths,
  so the scanner and sidecars work unchanged. Fine off the Play Store.
- **One engine at a time:** the app shows "This phone" or one paired engine
  and switches between them; local playback keeps going in the background.
  Engines and their tokens are client settings.
- **Adding an engine:** mDNS list + code, in-app QR scan, and pairing links
  that open the app.
- **The phone is not a pairable host in phase 5,** but "This phone" is an
  engine entry like any other so it can become one later.
- **Remote playback controls** (notification, lock screen) are opt-in, off
  by default. Volume keys control the remote engine in remote mode.
- **Gestures** (touch only, also on touchscreen desktops): swipe the bar or
  artwork to skip, swipe a row to queue, long-press it to select (#213), vertical drag on the artwork
  for volume. All remappable (Settings → Gestures: also seek, queue next or none).
- **Untagged tracks play at once** (#224, 2026-11-19; replaces #84's "wait
  rather than change level mid-track"): the first play of a file without
  ReplayGain tags used to wait for its loudness measurement, a whole-file
  decode of ~1 s per track on the phone. It now starts at the untagged level,
  is measured in the background, and fades to the measured level over 1.5 s
  (`MEASURED_FADE` in `crates/engine/src/audio/mod.rs`).
- **Backups leave the engine's identity behind** (2026-11-19): Android's
  backup and phone-to-phone transfer skip `identity.key`, `pairing.json` and
  the artwork cache (`res/xml/data_extraction_rules.xml`), so a restored
  phone is a new engine, not a copy of the old one. Playlists, history and
  settings move with it.
- **Deferred:** signed release builds, F-Droid metadata and battery-killer
  testing on release builds.

## Phase 6 decisions (2026-11-20)

*Done 2026-12-01: every ticket in the milestone is closed.*

Tickets #233–#248 (milestone "Phase 6").
- **Track identity across devices:** lossy files hash their compressed
  packets (libopus decodes differently on ARM, so `pcm-b3:` of Opus never
  matched); lossless keeps FLAC MD5 / PCM. One rehash; data follows the hash.
- **Links:** pairing from an app that has an engine sends that engine's key,
  so both engines know each other. A new **Sync** scope (Full preset only)
  decides who gets your data. Old pairings upgrade in place, no re-pairing.
  Links are symmetric; the phone still takes no pairing codes.
- **Transport:** iroh on the engine's identity key, linked keys only. Public
  relays by default, own relay settable. **No lookup service:** devices
  remember each other's addresses and home relay. Remote control over the
  internet goes through it (LAN direct first); browser clients and MPD stay
  LAN-only until phase 7 (browsers reach it since #337).
- **Synced:** playlists, play history, favourites + 5-star ratings (new).
  Not engine settings. Changes spread transitively, as a hand-rolled op log
  in SQLite (#239): plays a grow-only set, fields last-writer-wins, playlist
  order by fractional positions. No Automerge.
- **Combined library:** every linked engine shares its catalog both ways;
  other devices' tracks are mixed in with a mark, dim while unreachable, and
  a filter shows only this device. The same audio is one track. Tracks not
  here stream from a device that has them.
- **Quality:** Opus 256 for lossless and high-bitrate files; lossy files at
  or below that go as they are; LAN streams send originals. All settable.
- **Downloaded group** per device (playlists following edits, albums,
  artists, songs; optional most-played fill up to N GB, off). Files go to
  Music/Motif (settable). On Android downloads run in the background, on
  Wi-Fi only by default.
- **Scrobbles:** a device with an account scrobbles synced plays too and
  marks them done, so each listen is sent once.

## Phase 7 decisions (2026-12-01)

*Done 2026-12-11: every ticket in the milestone is closed.*

Milestone "Phase 7"; a spike comes first and blocks the rest.
- **Scope:** jam (shared queue), listen-along, browser guests (LAN and
  internet), and browser remote control of your own engine over the internet.
  Jam search covers the host's combined library; streaming sources wait for
  phase 8.
- **Hosts:** desktop and headless host jam and listen-along; the phone hosts
  jam only (no listen-along hosting; its guests come through iroh, browsers
  through the hosted page, and on a trusted Wi-Fi over the LAN too, #354).
- **One session:** every guest is in the jam; "Play here too" makes a guest
  listen along. Lasts until the host ends it or quits; the ticket dies with
  it. At most 32 guests.
- **Queue:** the host's real queue. Guests' songs play round-robin by guest
  (the host counts as one). Guests add freely by default; host options, off by
  default: approval for adds, vote to skip (threshold settable), guest
  skip/pause. No up/down votes.
- **Guests:** a name prompt prefilled from the device name (or a random one);
  app guests are remembered by device key. The host can kick or block. Guests
  search and browse the host's library read-only, with Add.
- **Listen-along sync:** within ~20 ms; small rate corrections, a hard seek
  past ~200 ms. Output latency: what the platform reports, plus a manual
  offset per device.
- **Guest page off the LAN:** a static build on GitHub Pages by default, or a
  URL the user sets; the ticket sits in the URL fragment so the page's host
  never sees it. On the LAN the host serves the page itself.
- **Relay listeners (2026-12-01, after #328):** listeners on the relay get
  Opus 128; past ~5 of them "Play here too" is refused with a reason and a
  hint to set an own relay, which allows the full 32. LAN and direct
  listeners keep Opus 256. The jam without audio still takes 32 guests.

## Phase 8 decisions (2026-12-12)

Tickets #371–#390 (milestone "Phase 8"); the spike #371 comes first and blocks the rest.
- **Sources:** built-in Rust sources behind one trait (no WASM or sidecar
  plugins; third-party plugins wait for phase 14). Phase 8: YouTube /
  YouTube Music, KHinsider, internet radio (radio-browser.info),
  Subsonic/Jellyfin, a yt-dlp add-on, then SoundCloud, Bandcamp, Internet
  Archive, VGMdb (metadata), Audius / Jamendo / Free Music Archive. Tracker
  and chip-music sites (The Mod Archive, HVSC, VGMRips, Zophar) wait until
  those formats play. Paid lossless services come later as optional sources.
- **Several sources per song:** a library song keeps every source it was
  found on (kind, id, quality, match score, when checked); the resolver picks
  the best each time it plays. Default order: own file or downloaded copy,
  linked engine on the LAN, Subsonic/Jellyfin, linked engine over the
  internet, lossless web sources (KHinsider FLAC, Bandcamp purchases,
  archive.org), SoundCloud, YouTube. The user can reorder it; mobile data can
  cap it. Matches are stored and synced through the op log; any song offers
  "Wrong match" and "Pin this source". Streamed songs get loudness measured on
  first play; since 2026-12-31, those yt-dlp fetches whole are measured from
  the fetched file instead, a queued one before it starts. This second
  decode took 0.7 s for each of two 4-minute YouTube songs (desktop, dev
  build). Media servers' songs follow the same way: see "Loudness of media
  servers' and linked songs".
- **YouTube:** rustypipe on desktop and Android (search, artist and album
  data, playback). yt-dlp is an optional add-on for other sites (Niconico,
  Mixcloud, Bilibili), pasted URLs and a fallback: a recent system yt-dlp if
  installed, otherwise a managed copy downloaded from Settings that updates
  itself. On Android too (Python bundled in the add-on, not the APK); without
  it those songs play through a linked desktop.
- **Search online:** a button in search. MusicBrainz first, each source then
  searched for that recording (ISRC where it can, else artist + title with
  duration within ~3 s); direct source results merged in, grouped under a
  MusicBrainz match where there is one (MusicBrainz is thin on game music and
  doujin). Cached and debounced (MusicBrainz allows 1 request/s); a setting
  turns it off.
- **Adding to the library:** a streamed song becomes a library song without
  a file, marked, and is a library change like any other (playlists,
  favourites, sync, scrobbles). Adding a song offers to add its album.
  Filling partly owned albums with streamed tracks is a setting, off by
  default.
- **Saving as files:** KHinsider, archive.org and Bandcamp purchases save as
  real files. Saving YouTube audio and Bandcamp's free 128 kbps streams is
  supported too, off by default with a warning (against those sites' terms).
- **Artist page (new):** header (picture from Wikidata, else the source's;
  Play all, Shuffle, Add); your music; discography from MusicBrainz release
  groups (Albums, Singles & EPs, Compilations, Live, Appears on; bootlegs,
  remixes and demos behind "Show all"), each marked owned / partly owned /
  streamable / nowhere to play; popular songs. Artists missing from
  MusicBrainz fall back to the sources' pages. A name shared by several
  MusicBrainz artists is picked once, remembered and synced.
  Built (#377, 2026-12-18): a first visit to a big artist (Nirvana: 172
  release groups) took about 8 s, nearly all MusicBrainz's one request a
  second (artist, two pages of releases, the releases they appear on);
  the page is then kept on disk and shows at once on later visits, looked
  up anew in the background once it is three days old.
  Since 2026-12-28 each section shows its first few (5 popular songs; one
  row of covers, or two where fewer than four fit) and its heading, with a
  chevron where there is more, opens all of it as a view of its own. The
  popular songs are the shared song list (select, swipe to queue, menus),
  whose header and footer are the rest of the page. "Show all" became "Show
  bootlegs, remixes and demos", on the page and in a section's view.
  Its albums are the album grid's cards (`AlbumCard`): one Select mode picks
  songs and albums together, and Add to library takes what streams of them.
- **Album page:** albums you don't own show the MusicBrainz track list with
  what would play each row; default edition is the one matching your files,
  else the most common, with a switch.
- **After the spike (2026-12-12),** these replace what is above where they differ:
  - **YouTube:** rustypipe for search and metadata, yt-dlp for playback, so
    the yt-dlp add-on (#382) is P1.
  - **yt-dlp on Android** ships as a separate companion add-on APK (Android
    won't run a downloaded program from the app's own folders).
  - **KHinsider (#379):** the user passes Cloudflare's challenge once in a
    web view; Motif then reuses its `cf_clearance` cookie with the same
    User-Agent. Until then the source shows "blocked by the site".
  - **Game music matching (#375):** MusicBrainz aliases, a release-first
    search, and ±5 s duration for YouTube.
  - **VGMdb (#388)** is P2.
- **Playlist by link (#389, 2026-12-30), YouTube part:**
  - `youtube_playlist.rs` reads YouTube Music's listing of the playlist
    (rustypipe's raw `browse`, 100 songs a page, at most 60 pages): title,
    artists, album, cover and length come with it, so nothing is asked per
    song. 468 songs took 2.1 s, 213 took 1.3 s. No yt-dlp needed.
  - Greyed-out songs are shown and left out. Private and deleted ones YouTube
    only counts, so Motif gives their number. A private playlist and one that
    doesn't exist get the same answer from YouTube, so they share a message.
  - A song's link that carries `list=` stays that song, and offers its playlist
    (not mixes, Liked songs or Watch later, which others can't read).
  - The Motif playlist's id comes from the YouTube one's, and each entry's from
    its song, so importing again (or on two linked devices) adds only what is
    new, at the end, and leaves renames, order and removals alone. One deleted
    in Motif is made anew. 461 songs import in 0.2 s (debug build).
- **Apple Music playlists by link (2026-12-31):**
  - Apple Music is no source (nothing of it plays), so it isn't in Settings or
    the ranking: `Sources::playlist_link` knows its links beside the sources'
    (`PlaylistLink::Listed`), and `apple_playlist.rs` reads the public page's
    JSON, from `music.apple.com` over https only, redirects too.
  - The page holds at most 300 songs, and its own count then says 300 as well:
    only `nextIntent` tells that there are more. The rest is on an API that
    wants the web player's token, which Motif doesn't take, so it says that the
    playlist goes on and offers the first 300.
  - Each song is the library's if it has it, else the first match on the
    sources in the user's order (`Search::ask`, the matcher of search online).
    0.5 to 0.6 s a song; the button waits until all are looked for, and three
    songs in a row that couldn't be asked for stop it.
  - 30 of the 31 songs of a real playlist matched, none wrongly; the one missed
    is 5.3 s longer than YouTube's (5 s are allowed). YouTube's answers vary:
    of 43 songs asked for twice, 4 got another upload. So an entry's id comes
    from Apple's song id (`ImportedSong::listed_as`), not from what plays it.
  - A song no source has within the length allowed offers the nearest version
    the same requests turned up (`OnlinePlaylistSong::other_length`: title and
    artist must still pass, and the very title goes before one with more to
    it). Its row says how far off it is and plays it. The header then has two
    buttons: "Exact matches only" leaves these out, "All matches" has them in
    their places. All after exact adds just these, at the end as anything new
    is; exact after all adds nothing.
- **yt-dlp add-on (#382, 2026-12-13):**
  - Desktop uses a recent system yt-dlp, else a managed copy from yt-dlp's
    GitHub release: checked against SHA2-256SUMS, whose GPG signature is
    verified against yt-dlp's key pinned in Motif. Its JS runtime is
    QuickJS-NG, version and SHA-256s pinned in Motif.
  - Updates are checked at most once a day while a yt-dlp song plays, at
    once when a song fails, and from "Update now" in Settings → Sources.
  - Android: a companion APK (`apps/ytdlp-addon`) with youtubedl-android's
    prebuilt Python and QuickJS; Motif fetches and updates the yt-dlp script
    the same way and runs it with the add-on's Python. Settings links to the
    APK on the GitHub release. The prebuilt Python means F-Droid can't build
    the add-on as it stands.
  - A phone without it streams those songs, and looks up pasted links,
    through a linked desktop (a P2P request for a source's song).
  - Measured (2026-12-13, desktop): yt-dlp 2026.12.12 finds a YouTube song
    in about 13 s with QuickJS-NG 0.18 against 4 s with Node 24 (three
    songs each), so a system Deno or Node is still used first. Most other
    sites (Niconico, Mixcloud, SoundCloud) need no JS runtime; their HLS
    streams have no known size and are fetched whole before playing (a
    one-hour mix took about 20 s).
  - Measured on the phone (2026-12-14, debug build): Motif runs the
    add-on's Python from the add-on's own library folder (SELinux allows
    it); "Get yt-dlp" took 3 s. Time to sound, phone alone: Niconico 8 to
    18 s, a one-hour Mixcloud mix 40 s, YouTube 23 s (QuickJS). Cold
    Niconico songs come slowly one HLS fragment at a time, so yt-dlp fetches
    four at once (`--concurrent-fragments 4`: 14 to 18 s instead of 33 to
    45 s on desktop). Through a linked desktop, Niconico and Mixcloud
    started in 5.5 to 6.3 s; the phone now waits up to 3 minutes for the
    desktop to fetch a song, where 5 s had made every one fail.
  - Why a YouTube song took about 35 s on the phone (2026-12-29, release
    build, two songs): measured on desktop in the phone's setup (Python 3.12
    running yt-dlp 2026.12.12's script) with QuickJS-NG 0.18 standing in for
    the add-on's QuickJS 2025-04-26. yt-dlp prepares YouTube's 5 MB player
    again for every song, and running from its zip it also compiles its
    Python again. Motif's own copy now keeps the prepared players (a plugin
    switches on yt-dlp's own cache for them; the newest four, per yt-dlp
    version), and Android's script runs unpacked, so Python keeps its
    bytecode. Seconds, three songs, before (6 runs) and after (5 runs):

    | Phase | Before | After |
    |---|---|---|
    | Python and yt-dlp start | 1.1 to 1.3 | 0.4 to 0.6 |
    | YouTube requests | 1.2 to 1.4 | 1.3 to 1.5 |
    | QuickJS | 11.0 to 12.6 | 0.6 to 1.2 |
    | Choosing the format | 0.1 to 0.3 | 0.1 to 0.2 |
    | Wait YouTube asks for (an ad's 5 s) | 0, spent in QuickJS | 5 to 6 |
    | First bytes at | 13.8 to 15.4 | 7.7 to 8.6 |

    The first song with each player still takes the "before" time: YouTube
    serves a few at once (two within 15 minutes here) and new ones every day
    or two. On the phone (2026-12-29, release build) songs were ready in 9 to
    11 s, also after a restart; two took 34 to 35 s, the first fetched and
    one later (probably a second player). Asking as another client (`visionos`) needs no JS, but got 403 in two of three tries.
- **Internet radio (#380, 2026-12-18):**
  - A station is a song of source `radio` whose id is the directory's
    station id; a favourite station is a streamed library song (path
    `stream:radio:<id>`), so favourites sync like any added song. They also
    show in All Songs, as a streamed song does.
  - The stream plays through `Opened::Decoded`: Symphonia over a reader that
    can't seek or go back (`decoder::live`). It is read on a thread of its
    own so a silent connection times out (20 s) and is joined again (3
    tries); a pause stops the thread's reads, so resuming plays what was
    buffered, not the live edge.
  - ICY metadata is taken out of the stream; its `StreamTitle` reaches the
    player as an `AudioEvent::Title`, and the current entry is shown as that
    song ("Artist - Song" is the artist's song on the station's album; with
    no " - ", the title by the station), in every client and the media
    controls, with no field of its own in `PlayerState`.
  - Stations come from radio-browser.info (mirrors de1, de2, fi1 in turn),
    most clicked first; HLS stations and ones it found down are left out;
    playing one asks `/json/url/<id>`, which counts the listen for it.
    The station's `favicon` is its art key (`Station.art`), shown until the
    song has a cover, else a radio icon.
  - What a station plays is looked up once per title change, on a thread, only
    with Search online on (`Sources::set_online_search`): a MusicBrainz
    recording search ("artist:A AND recording:B", shared pacing and cache),
    the release's front cover if the Cover Art Archive has one (HEAD). The
    order is a per-station flag learned from the first match: unknown, "A - B"
    is tried, then "B - A" (two requests); learned, only that way (one). A
    swapped match turns the title round for every client; no match leaves the
    title as sent and the station's picture. Nothing runs while paused (the
    title only changes as the decoder reads).
- **Internet Archive (#387, 2026-12-31):** `crates/sources/src/archive.rs`
  - An item is an album (search returns items only; songs show on its page).
    A song's id is `<item>/<file name without its extension>`: the archive
    keeps each in several formats, and which plays is picked when it opens:
    FLAC, then WAV / AIFF / ALAC, then lossy ones (the uploaded file before
    those made from it, the bigger first). Shorten isn't decoded, so those
    concerts play the archive's MP3; its listed lengths of `.shn` files are
    wrong and aren't used. With mobile data at "Lowest quality" on a metered
    network the smallest file plays.
  - Search asks for every word in the title or the creator, most downloaded
    first. The archive's plain search also reads descriptions: "grateful
    dead" then found mostly podcasts. Left out: `access-restricted-item`
    (lending, and the soundboards the Grateful Dead allow to be streamed but
    not downloaded) and the podcast, audiobook, radio, sermon and news
    collections. Audiobooks people upload to the community collection can't be
    told from music, and remain.
  - Never matched by itself (`Source::stands_in`): not asked for MusicBrainz's
    recordings or albums, an artist's page or a playlist by link, and an item
    opens as it is, not as the record of that title. In the library a song
    without identity keys is known by artist and title, so every night's
    "Dark Star" would share its matches: a concert's songs get " (Live
    <date>)", and the resolver plays such a source's match only for the song
    itself or where the user pinned it.
  - One API request at a time, 10 s at most, answers kept for the session. A
    failure or an answer of another shape shows the source as not working, and
    it is left alone for 30 s or as long as it says (Retry-After).
  - A request takes the archive 0.5 to 2 s, at times 9, and opening a FLAC
    made six (start, end and start again, twice), a seek seven more:
    `ranged.rs` keeps the 4 MiB read last, shared by every opening of the
    file, and fetches 256 KiB before a jump, where the decoder's next halving
    steps land. It also asks for the rest where the archive hung up, as it
    does on a song paused for two minutes. A concert's FLAC then starts after
    3.7 s and seeks in 0.9 s (8 and 12.5 before).
- **Downloading online songs (2027-01-01):** part of the Downloaded group, not
  a feature of its own: the same action, folder, quality, mobile data rule and
  three at a time as songs of linked engines, built once for every source, the
  Internet Archive first. `Source::downloads` says whether a source allows it
  and `Source::song_file` which file to fetch (`crates/sources/src/save.rs`,
  `crates/library/src/downloads.rs`, `crates/server/src/online.rs`).
  - A streamed song has no audio hash, so once downloaded it and its copy both
    go by its path (`stream:<source>:<id>`) in the hash's place. Rating, plays
    and playlist entries so stay with it as the copy comes and goes. That hash
    stays on this engine, and linked engines aren't offered the copy: they
    would take it for a file and end the song's streaming everywhere.
  - Its format is only known once it is fetched: a lossless file is encoded at
    the download quality, a lossy one that gains nothing is kept. The file gets
    the library's tags, and the album folder its cover.
  - Songs of sources that don't allow it are left out of a member's count. One
    its source no longer has is named in the status, left out too, and asked
    for again after an hour or a restart.
  - The user's own file of the song, found later, ends its streaming and the
    copy goes. Auto-fill takes linked engines' songs only.

## UI rework decisions (2026-11-08)

Phase 5 ends with a new navigation and look, designed from the user's phone
screens (layout only, not colours, sizes, fonts or icons). Clickable mock-up:
[docs/design/mockup/index.html](design/mockup/index.html). It is one design
language for phone and desktop, not a separate mobile UI.
- **Navigation:** Library home (All Songs, Albums, Playlists, Recently
  Played, Recently Added) → a category → an album or playlist page; Search
  and Settings are views too. On the phone a bottom bar (mini player,
  progress, Library / Search / Menu) replaces the drawer; Menu holds the
  connection and engine switcher, Settings, Changelog and Help. On desktop
  the left panel is the Library home and the player bar stays; views open in
  the music area with a back button.
- **Desktop layouts stay as they are** and keep arranging the library (All
  Songs) view. Phones show the new views instead, one widget per view (no
  stacked splits, which closes #157).
- **Collection views** (albums, playlists): cover grid, name list or list
  with covers; grid columns and title/artist visibility configurable.
  **Song views** (album, playlist, All Songs, recents): song list first,
  also list with covers and grid. View options are per device, per kind of
  view, and per playlist.
- **New data:** play history (Recently Played) and saved playlists are
  built now. Auto-radio suggestions after the queue wait for similarity
  radio (phase 13).
- **⋮ menus** hold view options, sort, Rescan and Add to launcher (an
  Android home-screen shortcut to that view; not on desktop).
- **Changelog** is a bundled CHANGELOG.md; **Help** opens the docs on GitHub.
- **Later in the phase:** swipe right = back (not in now playing), swipe
  left on a song = queue it (in the queue: remove it), tapping the cover in
  now playing cycles the album's images, swipe down closes now playing;
  screen changes animate with shared elements (cover, title) moving into
  place.
- **Motion (#180, 2026-11-10):** every screen change animates, elements on
  both screens move to their new places, and **every transition that comes
  with a motion follows the finger, then completes or springs back on
  release** (swipe back with the screen it returns to drawn beneath, now
  playing's drag down, the sheet's queue and lyrics steps, row swipes,
  Android's predictive back). Closing mirrors opening; transform and opacity
  only, short, nothing while idle, reduced motion respected (`docs/ANIMATION.md`).

## Phase 0 checklist

- [x] Licence, workspace, repository layout
- [x] `protocol` crate with ts-rs bindings
- [x] `engine` actor: queue + transport state machine (no audio yet)
- [x] `server`: `/ws` endpoint + static UI hosting
- [x] `headless` daemon
- [x] Svelte UI: connection, transport, queue, theme tokens
- [x] Tauri desktop shell embedding engine + server
- [x] CI (fmt, clippy, tests, binding freshness, UI check/build)
- [x] Music-area layouts (KDL) with built-in presets and drag-and-drop install; widgets: track list (table/grouped, resizable columns), album grid, artwork, track info, queue; settings (theme, accent, density, bar/floating player); expanding now-playing sheet
- [x] Webview stress test on WebKitGTK (results below)
- [x] Android background-audio spike (results below)
- [x] P2P spike: iroh on desktop and Android (#234, results below; go)
- [x] iroh transport between linked engines (#236): `crates/net`, notes below
- [x] Jam spike: browser iroh, browser Opus, clock sync, rate correction (#328, results below; go, with an own relay for big internet jams)
- [x] Streaming spike: rustypipe, yt-dlp, MusicBrainz matching, KHinsider (#371, results below; rustypipe search only, yt-dlp go, KHinsider blocked)
- [x] Source host (#373): one `Source` trait in `crates/sources` (search, song/album/artist lookup, open a stream, optional download, sign-in, status: working, needs sign-in / add-on / JS runtime, blocked by the site, broken), used by the server's resolver after local, downloaded and linked copies; Settings → Sources (on/off, sign-in, status); sign-ins in the OS keyring (Android Keystore). Dev builds list a test tone source.

### Webview stress test (2026-10-24)

`?dev-stress&dev-library=50000` scrolls every track list and album grid each
frame under a panel with `backdrop-filter` blur, a blurred artwork layer and a
64-bar canvas visualiser, and shows the frame rate (`window.stress` for
scripts). `?dev-stress=scroll` leaves the panel out. WebKitGTK 2.52.6, X11,
RTX 3060 (NVIDIA driver), 1280×800, 50k tracks:

| | Track list | Album grid | List + grid |
|---|---|---|---|
| Software rendering, before | 62 | 12 | 18 |
| Software rendering, after | 62 | 62 | 62 |
| GPU rendering (SHM) | 60 | 60 | 60 |

With the blurred panel on top, software rendering now gives 54–59 fps.

What was wrong, and the fixes:
- **WebKitGTK turns GPU rendering off on NVIDIA's driver.** Its GBM buffers
  fail there, so the hardware acceleration policy is forced to "never" and
  the CPU draws everything. The desktop shell restarts itself with
  `WEBKIT_FORCE_DMABUF_RENDERER=1 WEBKIT_DMABUF_RENDERER_FORCE_SHM=1` when it
  finds the NVIDIA driver, unless the user set those variables. The
  surfaceless mode (`WEBKIT_DMABUF_RENDERER_DISABLE_GBM`) draws a blank window.
- **Blurred `box-shadow` is slow on CPU rendering.** Album cards had one, and
  the grid repaints on every scroll; a 1px border took the grid from 12 to
  62 fps. Keep shadows to popups that don't sit over scrolling content.
- **The playback clock ran every frame.** It changed `--fraction` (forcing
  layout) and `aria-valuenow` on every progress bar 60 times a second: 9% of
  a core while playing, 43% with the now-playing sheet open. The clock now
  ticks once per second, and bars advance a pixel at a time on a timer,
  moved with transforms. Playing now costs 1.4–2.2%.
- **Composited animations stall WebKit's GPU renderer.** A first version of
  the bars used the Web Animations API; with GPU rendering on, the phone
  layout then froze for ~1.4 s every 2 s. Plain timer updates don't.

Android (2026-11-06, #131): Sony Xperia (XQ-DC54, 60 Hz), Android 15,
Android System WebView 156, debug APK's WebView navigated to the dev server
over `adb reverse`, 50k tracks. Portrait (384×896 CSS px, phone layout):

| | Track list | Album grid | List + grid (stacked) |
|---|---|---|---|
| With the blurred panel | 60 | 60 | 12–33 |
| Scroll only | 60 | 60 | — |

Renderer memory stays near 300 MB for one widget, but the stacked list +
grid renders all 50,000 rows and every card (2.2–2.7 GB): the first run got
the renderer killed by Android's low-memory killer, taking the app and its
playback with it. Tickets: #157 (stacked splits), #158 (survive a renderer
death). Landscape (896×384, desktop layout) gave 60 everywhere except list
+ grid scroll-only at 46–51.

**The playback clock looped on phones.** Its tick read the clock state it
had just written, so the effect that starts it reran on its own write for
as long as `Date.now()` moved on between runs: on the phone Svelte's update
limit was hit every tick, with ~500 forced style and layout passes a
second. Phone Chrome 156 with the same page (the app's WebView can't reach
a test engine): playing cost 62% of a core with the sheet closed, 76% open,
87% on the lyrics view. Fixed: 7.1%, 7.3%, 8.6% (paused: 4.5%).

### Android background-audio spike (2026-10-24)

The generated Tauri Android project (minSdk 26, for AAudio) is on master. The
branch `spike/android-audio` adds what was tested on top: a foreground
`mediaPlayback` service with a media session and notification
(`PlaybackService.kt`), and a quiet 440 Hz cpal tone while the engine plays
(`apps/desktop/src/spike_tone.rs`). Sony Xperia XQ-DC54, Android 15, debug
build:

- The UI loads from the APK and talks to the in-process engine over its
  loopback WebSocket (the server's origin check accepts the Android WebView).
- Screen off, battery unplugged (simulated) and Doze forced into deep idle
  for 30 minutes: same process the whole time and the AAudio stream stayed
  `started`. Android froze other background apps (WhatsApp, Snapchat) during
  the run but not Motif. The tone was audible throughout and the
  notification showed.

Still to do in phase 5: bring the service back from the branch, running only
while something plays, with its buttons wired to the engine (a Tauri
plugin); apply the system bar insets: the player bar sits under
the navigation bar and the toolbar under the status bar. Not tested yet:
real (not forced) overnight Doze, Sony's STAMINA mode, other vendors'
battery killers, and release builds.

### Background playback (#119, 2026-11-04)

Without a foreground service, Android freezes Motif about 3 s after it
goes to the background on battery, even mid-track (Sony, Android 15,
`dumpsys battery unplug`; on USB power it was never frozen, which hides
the problem). `PlaybackService.kt` now runs as a `mediaPlayback` foreground
service while the engine plays or is paused, with a media session for the
notification, lock screen and headset. `MediaPlugin.kt` is a Tauri plugin
registered from the shell (`apps/desktop/src/media.rs`): Rust follows the
engine with `integrations::media_controls::follow` and calls `show`; the
buttons come back over a Rust `Channel` as plain `protocol::Command` JSON.
Kotlin-to-Rust calls for later Android work can use the same pattern.

- The notification needs no `POST_NOTIFICATIONS` permission: media-session
  notifications are exempt, so none is asked.
- Android 12+ refuses to start a foreground service from the background.
  Playback started from the UI is fine, and the service stays up while
  paused, so the media buttons never need to start it. Playback started by
  a remote client while Motif is in the background plays without the
  service (so it can be frozen) until Motif is next opened. Fine while the
  phone is not a pairable host.

### Remote playback controls (#126, 2026-11-06)

With Settings → Devices → Remote playback controls on, a remote engine's
playback takes over the phone's one media session (`Playback` in
`PlaybackService.kt` keeps the phone's and the remote's state apart and
shows the remote's while it's set). The UI's existing connection drives it:
`apps/ui/src/lib/remoteMedia.ts` sends the remote's track, state and
artwork URL to `MainActivity.setRemoteMedia` on every change, Kotlin
downloads the art, and the buttons come back as `protocol::Command` JSON
that the UI sends to the remote engine. Nothing goes through the phone's
engine. Disconnected, stopped or nothing queued sends `null`: the phone's
engine shows again and the service stops if that is idle too. Audio focus
stays with the phone's engine.

- The connection stays in the WebView. Wry's `onPause` calls
  `WebView.onPause()`, which doesn't pause JavaScript, and the foreground
  service keeps the process from being frozen, so the socket stays up.
  Moving it to the native side would mean a second client with its own
  pairing token; only worth it if the phone test shows the WebView dropping
  it.
- Phone test (Sony, Android 15, 2026-11-06, a muted headless engine on
  the LAN): track and art show in the notification and on the lock screen;
  play, pause, next, previous and seek from both reach the remote (checked
  against its state); stopping it, killing it (back within 4 s) or turning
  the setting Off hands the session back to the phone's engine, and
  reconnecting brings the remote back. The phone's engine had a paused
  queue, so its own notification showed then instead of none, as designed.
  With the setting Off, the phone's own playback and buttons work as before.
- Not checked yet: the connection over minutes in the background with the
  screen locked (the buttons were tried on the lock screen right after
  locking), and the hour-idle battery number.

### Background library work (#140, 2026-11-05)

Without the playback service, Android killed a backgrounded Motif for
"excessive cpu" mid-hash: `top -H` showed the `library-scan` thread at one
full core (nice -10). Now `MediaPlugin.kt` reports "hold" while the app is
out of sight (`onStop`) and `PlaybackService` isn't running, and the shell
calls `Library::hold_background`: hashing and thumbnails wait, scans still
run. Backgrounded 11 min on `dumpsys battery unplug` + `deviceidle
force-idle` mid-hash (3069 files left), the thread used no CPU and Motif
survived; opening it resumed hashing.

### Big library on the phone (#133, 2026-11-07)

Sony XQ-DC54, Android 15. A separate muted `motif-headless` (cross-built,
run from `/data/local/tmp` with its own data dir) scanned the real
collection in `/storage/emulated/0/Music` (8,181 tracks, through Android's
FUSE) plus 12,000 generated two-second FLACs (one 500 px `cover.jpg` per
album): 20,181 tracks. Desktop numbers are in phase 1, milestone 5.

| | Before | After |
|---|---|---|
| First scan (tags, no hashing) | 398 s (~20 ms a file) | not re-run (scan code unchanged) |
| Unchanged rescan, also at every start | 5.1 s, 0 files re-read | 5.3 s |
| Database (with WAL) | 17.2 MB after the scan, 19.2 MB hashed | 19.2 MB |
| Artwork cache | 894 MB (630 full-size copies, 710 bar thumbnails) | 6 MB (thumbnails only) |
| Engine RSS | 114 MB just after the scan (peak 245 MB while scanning), 26 MB hashing after a restart | 49 MB just after start-up |
| Waveforms | made on demand, ~1 KB a track in the DB | unchanged |

The real app's cache on the phone was 951 MB for 8,181 tracks (631 copies,
up to 36 MB each), with 3.1 GB free on the phone. **Fix:** embedded covers are
no longer copied. The art row points at the track, and the full-size cover is
read from its tags when asked for. Thumbnails are cached as before,
including the 128 px bar size made for every cover at scan. DB version 10
re-points old copies at a present track and deletes them. After the upgrade
on the phone, 40 of 40 full-size album covers were served from the tracks.
If the track a cover is read from is gone or has a new cover, it is read
from another present track that shows it. Limit (a `shortcut:` in
`scan.rs`): once every track with a cover is missing (an unplugged SD card),
only its thumbnails already made show. A copy whose tracks are all missing
at upgrade is kept.

**Rescan after every restart: ruled out.** A start-up scan of the unchanged
20k library re-reads nothing and takes 5 s. Full re-reads do happen once
after installing a build that raises the DB version (versions 7–9 each set
`mtime = -1` for every track). That costs about 20 ms a file on this phone,
roughly 3 min for the real collection, which is likely what was seen.

**Memory while browsing and playing** (master 7f32ffd debug build, the real
app with the 8,181-track collection; `ATTACH=127.0.0.1:7799 ADB_PID=<pid>
node scripts/soak.mjs mix 1800`, app-process RSS: Rust engine and Java,
not the WebView's renderer): 275 MB at the start, then a sawtooth between
about 145 MB and 1.9 GB for 30 minutes (50 rounds), ending at 170 MB. Nothing
accumulates. The peaks probably come from the `art` step, which asks for every album's
cover at once, at a new thumbnail size each round plus full size, so
hundreds of 3000 px covers are read from their tracks and decoded together.
Browsing asks only for the rows in view, so it doesn't do this, but a
smaller phone could kill the app at such a peak. A separate `art` run (10
min, 20 rounds, library re-hashing in the background) reached 1.3 GB, so
the covers do cause it. Serving 6 covers at once instead of 50 (`ART_SLOTS`)
made no difference (1.17 GB, 22 rounds), so it isn't the decodes at once.
**Where it went** (desktop, 2026-11-19, the soak's `art` step for 2 min on
100 albums with 4 MB 3000 px embedded covers; `peak` is VmHWM, which the
soak now logs, as the once-a-minute samples miss peaks):

| `ART_SLOTS` | Slot held | Peak RSS | Rounds |
|---|---|---|---|
| 50 | until the handler returns | 2,483 MB | 305 in 3 min |
| 6 | until the handler returns | 493 MB | 240 |
| 6 | until the body is sent | 442 MB | 244 |

So it is the decodes at once (each 3000 px cover is ~30–40 MB decoded):
`ART_SLOTS` is now 6, as many as a browser asks one host for anyway. The
phone's 6-slot run likely showed no change because the slot was given back
before the body was sent, so every full-size cover waiting for the client
(up to 36 MB each there) was outside the limit; now the body keeps it.

On the phone (2026-11-19, the real app with its 8,181-track collection,
`ATTACH=127.0.0.1:7799 ADB_PID=<pid> node scripts/soak.mjs art 600`):
before, master's build peaked at 1,962 MB (20 rounds); after, 663 MB (22
rounds), RSS 360 MB once the requests stop. Not slower: 22 rounds, not 20.

The soak also showed that the library listed every Opus track as damaged
("unsupported feature: core (codec)"): its hash/waveform/loudness decoder
was Symphonia alone. Fixed in d46a987 (libopus for Opus, DB version 11
checks noted files again). Opus files with covers over 16 MB (#137) couldn't
play or be hashed on the phone (Symphonia's Ogg reader refuses packets over
16 MiB, and Android has no FFmpeg): `engine::audio::ogg::source` now reads
their comment header as an empty one, without moving a byte (2026-11-19;
DB version 12 checks damaged files again, 13 reads the tags of files stored without any).

Not measured yet: hashing time for the whole library (the generated files
hash much faster than real ones) and a first scan with the new build.

### P2P spike (#234, 2026-11-20)

Branch `claude/spike-iroh-234-4dcc17`: `crates/server/src/p2p_spike.rs` runs an
iroh endpoint on its own runtime in desktop, headless and the APK, and
`crates/server/examples/p2p_spike.rs` connects to it and measures. Pins:
`iroh = "=1.4.1"` (1.4.2/1.5.0 are a day old), `n0-future = "=0.3.2"`.
Builds clean next to `ed25519-dalek = "=3.0.0"` (iroh takes `>=3.0.0-rc.0, <4`,
so the lock keeps one copy). Cargo resolved iroh's own crates (`iroh-base`,
`iroh-relay`, `iroh-dns`, `noq*`) to 1.5.0, a day old; the numbers below are
with those. #236 pins them to the 1.4.x matching `iroh`. Discovery off throughout: `presets::Minimal` (no pkarr/DNS lookup) plus the
default public relays; the client gets only the node id, remembered addresses
and the home relay URL. Test data is incompressible bytes (FLAC doesn't
compress, and QUIC doesn't compress anyway). Phone: Sony XQ-DC54, Android 15,
debug APK; desktop on the same Wi-Fi.

- [x] **Identity:** `SecretKey::from_bytes(identity.key)` gives a node id equal
  to `Pairing::engine_key()` (asserted at start-up on desktop and phone), so the
  key paired devices know is the iroh address. No key conversion needed.
- [x] **Builds:** desktop, headless and the aarch64 APK. Stripped `libdesktop_lib.so`
  33.4 → 45.2 MB (+11.7 MB, +4.2 MB gzipped, which is about what the APK grows).
  Measured on debug builds, whose dependencies are optimised; a release build
  with LTO should be smaller.
- [x] **Direct on LAN** (phone ↔ desktop, Wi-Fi): connect 10–170 ms, request
  round trip 2–4 ms. 200 MB phone → desktop 129 Mbit/s, desktop → phone
  293 Mbit/s. Desktop ↔ desktop: connect 2 ms, ~2.4 Gbit/s.
- [x] **Discovery off:** with only the node id and home relay URL the first
  connection goes through the relay in ~150 ms (first request ~70 ms), then
  moves to a direct path 60–100 ms later. Holds for the locked phone too.
- [x] **Relay fallback** (direct paths disabled on the client, public relay
  `euc1-1.relay.n0.iroh.link`): connect ~140 ms, round trip ~50 ms, but
  **~4 Mbit/s** both ways: the public relay rate-limits ("The relay is rate-limiting
  this endpoint"). Fine for remote control and an Opus 256 stream, too slow for
  FLAC sync downloads or streaming originals (a 30 MB album takes ~1 minute).
  Settable own relay (decided) is the answer for heavy relay use.
- [ ] **Across NAT via hole punching (phone on mobile data):** not run (no OK
  for mobile data this time). The LAN case above already goes relay → direct
  by hole punching, but not through a carrier NAT; run it before #236 ships.
- [x] **Memory:** desktop headless idle (no transfers) 68–70 MB RSS vs 38 MB
  with the endpoint off: +24 MB mimalloc heap, +7 MB code pages. Phone: total
  PSS 192 MB vs 165 MB on master (WebView-dominated and noisy; fits the
  desktop figure). Worth trimming in #236: share the engine's runtime instead
  of a second one, and look at noq's per-socket buffers.
- [x] **Wakeups:** desktop, iroh's threads idle at 250–340 context switches a
  minute (~5/s: relay keep-alives, net reports, portmapper); the process goes
  1,330 → 1,630/min. Phone locked (screen off, on USB so no deep Doze), app
  paused: the process kept running (not frozen) and reachable; everything
  but the audio threads came to ~1,600/min, an upper bound for iroh (threads
  that touch JNI are renamed `Thread-N`, so iroh's can't be told apart).
  Battery not measured directly.
- Seen in passing, not the spike: while paused and locked, the phone's
  `audio-decode` and `AudioTrack` threads wake ~6,400 and ~4,800 times a
  minute: the output keeps running while paused (#254). That costs far more than iroh.

**Go.** iroh 1.4 builds everywhere next to our pins, takes the engine key as
it is, connects in well under a second without a lookup service and upgrades
relay to direct on its own. Things to carry into #236: own relay setting
(public relays throttle to ~4 Mbit/s), one runtime and a memory budget
(~25–30 MB now), pin iroh's own crates alongside `iroh`, and the
mobile-data and unplugged-Doze runs still to do.

### iroh transport (#236, 2026-11-20)

`crates/net` wraps iroh 1.4.1 (its own crates pinned to 1.4.1, noq to 1.4.0);
`crates/server/src/links.rs` runs it on the engine's tokio runtime, only
while some engine is linked (no linked engine, no endpoint, no memory cost).
- **Gate:** an `after_handshake` hook refuses every key that isn't linked,
  before any stream, both ways.
- **ALPNs:** `motif/{link,remote,sync,catalog,files}/1`. `link` is held open
  to each linked engine and swaps addresses (`net::hello`); the others are
  refused until #237/#239/#241 handle them (`keep_links` in `links.rs`).
- **Address book:** `pairing.json` keeps each linked engine's last direct
  addresses and home relay. Refreshed on every iroh meeting (what it says
  replaces what we had) and on every LAN meeting, found two ways:
  - **mDNS browse** (user's choice): the `_motif._tcp` advert carries the
    iroh port in TXT (`iroh=`), and an engine with links browses
    `_motif._tcp` while its LAN switch is on; a linked key found there goes
    first in its book and is dialled. Two engines with empty books, relays
    off, met within a second. **Costs mDNS wakeups** on engines with links
    and the LAN on: mdns-sd's thread, its queries (backing off) and every
    `_motif._tcp` answer on the network. Not measured yet.
  - The app passes the addresses it reached another engine at to
    `link_engine`. The endpoint binds UDP on the HTTP server's port number
    so `ip:port` reaches it (another port if taken; the advert says which).
- **Relays:** public by default, own URL settable, internet switch off =
  no relays and only LAN addresses dialled. Changing them rebinds.
- **Reach:** the link's selected path (direct / relayed), unreachable without
  a link; redialled every 60 s while unreachable.
- Not done: the mobile-data NAT run and the unplugged-Doze run from #234.

### Metadata sync (#239, 2026-11-24)

`crates/library/src/sync.rs` holds the op log; `crates/server/src/sync.rs`
runs a session over `motif/sync/1`.
- **Log:** `ops (device, seq, at, op)`: `device` is the engine key (not
  backed up, so a restored phone logs as a new engine), `seq` counts from 1
  per engine, `at` is a Lamport time in ms (later than every op seen), `op`
  JSON. Every local change to playlists, plays and marks is logged and
  applied by the same code that applies other engines' ops; a change that
  changes nothing logs nothing, so retried commands stay out of the log.
  The first time an engine knows its key, what its library already held
  becomes ops; changes made before the key is known are claimed after.
- **Merge:** plays insert-or-ignore (a grow-only set; the same track at the
  same second is one listen); playlist names, item positions, favourite and
  rating last-writer-wins by (`at`, key), stamps in `stamps`; deletes and
  removals are tombstones there, so they win and stay. Positions are f64
  halfway between neighbours (only the moved item changes). Ops apply in
  `at` order, which puts causes first (an item never arrives before its
  playlist).
- **Tracks** travel as audio hash, MusicBrainz ID, ISRC and tags, never
  paths; the receiver finds its own file. One it doesn't have is kept by
  hash (plays, items, marks) and shows once that audio arrives.
- **Session:** both send their versions (last seq per engine), then the ops
  the other lacks, 500 at a time, applied as they come; an interrupted
  session resumes. Each end runs one when a link comes up and one second after
  each change to playlists, plays or marks (including ones synced in, which
  passes them on). A failed session (a lost connection) is tried again
  5 s later.
- Not done: compaction (a play is ~300 bytes of log, 100k plays ~30 MB);
  ops for a track neither hashed nor found on the receiver are logged but
  show nowhere until the catalog (#241).

### Catalog sharing (#241, 2026-11-24)

`crates/library/src/catalog.rs` holds catalogs; `crates/server/src/catalog.rs`
swaps them over `motif/catalog/1` with directly linked engines only (not
passed on), when a link comes up and after each library change, and again
5 s after a failed one, as sync does.
- **Rows in `tracks`:** another engine's track is a row with its key in
  `device` and path `remote:<key>:<its id>` (paths stay home), so search,
  sort, FTS and every list query work unchanged. The scanner, hashing,
  folders and `LibraryStatus.tracks` only count this engine's rows.
- **Owner-versioned deltas:** triggers number each change to this engine's
  rows (`tracks.version`, `catalog_clock`) and deletions (`catalog_gone`);
  a session sends the changes after the last one the other holds
  (`catalogs`), 1000 a page. Missing or damaged files go as deletions. A
  new library on the owner (another `catalog_epoch`) replaces what was
  held. Applying a change again is skipped, so it's safe to repeat and an
  interrupted exchange resumes. A page is refused if it comes from an older
  library than the one held (epochs are creation times, so a session held
  up from before the owner's library was made anew can't wipe the new
  copy), or doesn't follow on from what is held (each page says which
  change it follows); the session then fails and is tried again. Unlinking
  drops that engine's rows.
- **Dedupe:** `shadowed` is kept by triggers on every insert, hash change
  and delete: a row is hidden if a row with its audio hash has a smaller
  `device` ('' = here, so a local copy wins, then the smallest key). Lists
  filter `shadowed = 0`; tracks without a hash never merge.
- **`LibraryTrack.devices`:** the keys of the engines holding the audio
  (this engine's own key for a file here); the UI joins it with reach.
- **Timings** (`catalog::tests::timings`, desktop, debug build with
  optimised SQLite, load ~5 from another build; a 200-row page at offset
  20,000):

| | 58k local | 8k local + 50k remote |
|---|---|---|
| Tracks page | 13–15 ms | 15–20 ms |
| Search | 36–39 ms | 41–57 ms |
| Albums page | 100–109 ms | 101–167 ms |
| Artists page | 62–67 ms | 61–131 ms |
| Groups (whole list) | 66–75 ms | 67–107 ms |
| First merge of the 50k catalog | – | 5.8–10.5 s (~180 µs a track, 1000 per transaction) |

  Within the #133 phone budgets once scaled (the phone is ~3× slower). The
  first merge holds the database ~0.2 s a page here, so a phone browsing
  while it runs waits up to ~0.5 s a query.
- Not done: other engines' artwork (follow-up ticket; their tracks show the
  placeholder), playing them (#243) and the UI mark (#242).

### Loudness of media servers' and linked songs (2026-12-31)

- **Media servers** (`crates/sources/src/kept.rs`): the gain the server says
  (Jellyfin's `NormalizationGain`, Subsonic's `replayGain`) is used, and such
  a song is read as it plays, as is any with ReplayGain off or already
  measured. One still to be measured goes into a temporary file in
  `sources/servers`, once: playback reads it as it fills, a seek past what
  has come moves the fetch there with a new range request and the gap is
  filled after, and the whole file is then measured as yt-dlp's are. The last
  three stay (emptied at start), and one over 200 MB isn't kept, so at most
  about 600 MB. On a metered network, asked about as the song opens, it is
  read as it plays; a fetch already going is finished. If the disk is full or
  the connection keeps dropping, the reader goes on from the server itself.
- **Measured** (desktop, dev build, mock server, FLACs of 25 and 21 MB): the
  second song started at its measured gain; the process wrote 46.5 MB for
  45.5 MB of songs (1 MB before, when nothing was kept). On one 2 MB/s link
  with 80 ms of latency the first second was decoded after 0.33 s (0.60 s
  read as it plays, as each decoder's probe asks anew) and a seek past what
  had come took 0.82 s (1.04 s).
- **Linked engines**: a catalog track carries what its owner measured
  (`CatalogTrack::measured`); the listener keeps it in its own `loudness` by
  audio hash, so album gain and "a tag wins" work as for files here. A new
  measurement numbers its tracks as a change (a trigger on `loudness`), so
  only those are sent. Older engines read past the field. On upgrading
  (database version 19) an engine sends what it had measured, and asks each
  linked engine for its catalog once more from the start. On one machine a
  measurement reached the listener 1.2 s after its owner started the song. A
  song its owner hasn't measured is measured there when a linked engine opens
  it (or downloads it), from the owner's file, unless it is a phone holding
  its background work; until then it plays at the untagged level.

### Playing from linked engines (#243, 2026-11-24)

`crates/server/src/files.rs`. The resolver (`LibraryResolver`) tries a file
here, then a downloaded copy (none yet, the slot is kept), then a linked
engine holding the track (`Library::copies`: the row's own `remote:` path or
the same audio hash, directly linked engines only). Resolving never touches
the network, so a queue restored before links are up keeps such tracks; the
engine gets an `engine::Source::Stream` whose `open` dials on the decode
thread, reachable engines first. Nothing reachable, or a link lost mid-track,
fails that entry with the reason (`QueueItem.error`) and playback moves on or
stops: never a hang, and never a silent end (a lost read is an error, not an
end of file). The engine stays playback-only: it just reads a `ByteSource`
(`Read + Seek` + length), as it would a file.
- **Wire (`motif/files/1`):** a connection per playing track; each range is a
  QUIC stream of its own: a `{id, offset, len}` frame (sync's framing: u32
  length + JSON), the answer `{"Ok": file size}` or `{"Err": why}`, then up to
  `len` raw bytes (fewer only at the end) and the stream's end. The owner
  serves only its own present tracks, by id (`Library::own_file`), never a
  path, and only to linked engines: the endpoint's gate at the handshake,
  then every range, so an engine unlinked mid-track gets no more. Ranges are
  at most 64 KiB, 8 answered at once a connection, each within 8 s.
  Originals only here; Opus off the LAN came with #244 (below).
- **Reader:** 64 KiB ranges; reading straight through fetches up to 2 MiB
  ahead (32 ranges, ~16 s of CD FLAC), 4 in flight at once, lowest first: 32
  at once arrived in any order, so the one needed next came last (6 s to
  start at 8 Mb/s, timeouts at 2 Mb/s). A jump (a seek probing the file)
  fetches only what it reads; the range being waited for is always fetched.
  The first and last ranges stay (every decoder plugin probes them), and the
  plugins tried in turn share one connection. A range taking over 8 s is a
  lost link; a failed range is asked for again when read again, a late
  answer to a range asked for since is dropped, and a range whose answer
  gives another file size fails (the file changed on its owner: no
  splicing). Fetches still in flight count against the 4 after a seek, and
  a reader dropped (a skip) stops reading ahead. A range lost because its
  connection closed (the owner restarted or closed it) is asked for once
  more on a new connection to the same engine, found where it is now and
  only while it is still linked, so a track that started plays on; a failed
  redial is shared by the reads waiting (for 5 s), not tried by each. A
  range that stalls on a live connection still fails after 8 s: a silent
  network change shows so, as the connection stays open until it times out.
- **Accepting (2026-11-25 phone test):** the first track of an album often
  skipped after a moment, the phone logging "aborted by peer … closed
  during the handshake" and "connection lost". The owner's link loop raced
  `Net::accept` against its other events in a `select!`, and accept awaited
  the handshake inside it: a sync session ending or a pairing change
  (playing a track changes both) dropped the half-done handshake. Each
  incoming handshake now runs on its own task and `accept` takes finished
  ones from a channel (safe to race; one slow handshake holds up no other;
  16 at once, more are refused, since anyone can call through a relay).
  On the LAN a new connection goes direct from the start (selected within
  ~1 ms in a test with public relays on); the relay is only its backup path,
  so the relay's "rate-limiting" warning seen then is about that backup
  traffic, not where the stream went.
- **Forgetting (2026-11-25 phone test):** songs still played from an engine
  after forgetting it. The phone's Forget only dropped the engine from the
  app's list, and Remove on the desktop dropped one entry while the same
  engine, paired twice, stayed linked under another. Now Remove drops every
  entry with that engine key, Forget in the app unlinks its own engine too
  (`unlink_engine`), and the other end forgets as well: a live link is
  closed "not linked" (code 1, only the peer's key can send it, encrypted),
  and one away is refused at its next dial. Either way it drops the link,
  its catalog rows and its connections, without telling back. The
  forgetting end closes every connection with it, sync, catalog and file
  sessions it accepted too. It keeps the key (`to_tell` in pairing.json)
  and its endpoint up until that engine has been told: refused at a dial,
  or 150 s after its link was closed (one that missed the close calls again
  by then), and for 30 days at most (a wiped phone never calls); pairing or
  linking with that key again clears it. Linking from the app sends this
  engine's key to the other first (`SetEngineKey`), then links: dialled
  before it knew the key, the other would refuse and unlink it here.
- **A snippet of the last song (2026-11-25 phone test):** a burst of noise,
  maybe the previous song, as a streamed song started. Not the stream: every
  fixture decodes to the same samples from a stream as from its file
  (`streams_decode_to_the_same_samples_as_their_files`). Pausing pauses the
  device stream, which keeps the audio it holds so playing resumes without
  a gap; but a load, seek or stop made while paused left that audio from
  before, and the device played it first on resuming (on Android, AAudio's
  pause; cpal has no flush), then silence while the linked engine answered,
  which made it stand out. Such a cut now marks the device's audio stale,
  decided as the commands are sent (a play sent just after a load would
  resume it before the decode thread's flush), and playing then starts a
  new stream on the same buffers instead.
- **Opening off the decode thread:** tracks asked for and preloads open (and
  move to their start) on two long-lived threads beside the decode thread
  (`audio::opener`), so a dial or a slow disk never starves the 0.5 s output
  buffer nor holds up stop, skip or seek. A preload still opening at the end
  of a track gets 100 ms; then the track ends and the engine loads the next
  (a gap, not a freeze). Long-lived threads, not one per open: a thread each
  grew the `soak.mjs play` RSS without end (100 → 164 MB in 7 min, glibc
  arenas); with long-lived ones it stays flat.
- **Slow link** (`files::tests::slow_link_buffering`, ignored; a paced link,
  each range answered `latency` late; 20 s tracks at CD bitrate, 1411 kb/s,
  more than CD FLAC ~900 kb/s; decoding modelled into the real 0.5 s ring
  buffer; three runs on the desktop, debug build):

| Link | Open | Start | Preload open | Seek | Underruns | Starved |
|---|---|---|---|---|---|---|
| 100 Mb/s, 1 ms (LAN) | 0.02–0.03 s | 0.04 s | 0.03 s | 0.06–0.07 s | 0 | 0 |
| 8 Mb/s, 20 ms | 0.17–0.30 s | 0.30–0.43 s | 0.17–0.43 s | 0.54–0.62 s | 0 | 0 |
| 2 Mb/s, 50 ms | 0.6–1.6 s | 1.6–2.5 s | 0.6–1.6 s | 2.4–3.4 s | 0–1 | 0–0.5 s |
| 1.6 Mb/s, 50 ms | 0.7–2.0 s | 1.4–3.1 s | 1.4–2.0 s | 2.7–4.3 s | 0–3 | 0–1.2 s |
| 1.2 Mb/s, 50 ms (below the bitrate) | 0.9–1.8 s | 1.4–3.5 s | 2.2–2.7 s | 3.1–3.6 s | 20–50 | 2–7 s of 25 |

  On a LAN it is as quick as a local file. Below ~3× the bitrate a seek
  takes seconds and the start of a track may stutter once; below the bitrate
  it can't keep up, which is what transcoding (#244) is for.
- **Two engines** (`node scripts/linked.mjs`: two muted headless engines
  linked through their pairing files, 25 s FLACs on A only): B starts A's
  track in ~0.3 s, a seek holds, the next track follows gaplessly with no
  underrun; killing A mid-track is reported on that track after its
  buffered audio plus 8 s ("the linked engine stopped sending") and on the
  next ("no linked engine with it is reachable"), and B stops.
- Not done: FFmpeg-only formats (WMA, APE…) don't stream (FFmpeg reads files
  only); a reader blocked on a range doesn't jump ahead of reads in flight
  (QUIC stream priorities could), which is most of a slow seek. A seek in a
  playing track, and a read waiting on a range, still run on the decode
  thread: on a stalled link, stop and skip wait for them (up to 8 s; pause
  doesn't, it goes to the output).

### Opus for linked engines (#244, 2026-11-25)

- **Rule** (`library::transcode::plan`): at an Opus quality, lossless files
  (FLAC, WAV, AIFF, WavPack, APE) and files above its bitrate (ALAC shows by
  its bitrate) are encoded; lossy files at or below it, or of unknown
  bitrate, go as they are. Streams on the LAN (the selected path direct, to
  a private, link-local or loopback address: `net::lan`) always get the
  original. Settings, kept in pairing.json as the internet switch is
  (`NetState::quality`, `SetQuality`): streams off the LAN (Opus 256),
  streams on a metered network (Opus 128, a suggested default) and downloads
  (Opus 256, for #245); each Original or Opus 256/192/128/96. Android says
  whether the default network is metered (`MediaPlugin.kt` `listenNetwork`
  → `Pairing::set_metered`); elsewhere it never is.
- **Encoder** (`library::transcode::Encode`): the engine's decoders, its
  resampler to 48 kHz (`pipeline::Stream`), libopus in 20 ms packets, from
  any point; each packet says how many of its frames are audio, so the end
  is exact (the look-ahead, `pre_skip`, is trimmed at the start). It yields
  packets, so a download can wrap them in Ogg. Surround keeps front left and
  right only. 60 s of 44.1 kHz stereo to Opus 256 takes 0.48 s in a release
  build on a Ryzen 5 3600 (124× real time, resampling included).
- **Wire:** on `motif/files/1` a stream may ask `{id, from_ms, quality}`
  instead of a range. The answer frame is `Opus {channels, pre_skip,
  from_ms, audio_hash}` (where the encode starts, as near as the file
  seeks; the source's audio hash, which a downloaded copy keeps so it
  dedupes with it) or `Original` (read ranges instead), then packets (u16
  length, u16 frames of audio, the packet) as the reader takes them (QUIC
  flow control paces the encoder) and the stream's end; an encode that fails
  resets the stream, so it never reads as the end. These streams hold no
  range slot and no 8 s limit (a paused track holds one open).
- **Copies and their sources:** a downloaded copy lists its source's engine in
  `devices` whatever the two are hashed as (the Remove download warning
  "only on this device" counts on it), and a scan gives copies hashed on
  their own (older versions, or a source hashed after the download) their
  source's current hash, which the copy then publishes. A copy whose file the
  user deleted is dropped by the scan (its `tracks` and `downloads` rows),
  not left marked missing: that row shadowed the linked engine's, and the
  plan thought the song downloaded. A member still wanting it fetches it
  again.
  The download folder is the app's own, so with its directory there an empty
  one is the user's deleting the downloads, not an unplugged drive (other
  roots keep that rule, and so does the download folder once its directory is
  gone); rows left in it that are missing with no download behind them go too.
- **Reader:** off the LAN it asks for Opus first; `Original` falls back to
  ranges. The engine gets the track decoded already (`engine::Opened::Decoded`)
  and a seek asks again from there. A packet lost because the connection
  closed is asked for again, on a new connection, from where it was.

### Whole tracks on disk and the Downloaded group (#282, #245, 2026-11-26)

- **Store** (`server::files::Store`, `<data dir>/streams`, outside the music
  folder): one file per linked engine's track being played or downloaded,
  shared by every stream of it (the engine's current and preloaded tracks,
  a download). A track's file is deleted once nothing holds it (the engine
  holds only the current and next tracks), unless a download keeps it; the
  downloader deletes what is left from an engine that stopped, but for its
  own downloads still to make.
- **Ranges** (the original, on the LAN and for lossy files off it): fetched
  whole into a sparse file of the track's size, four 64 KiB ranges
  at a time, the chunk the decoder reads first, then on to the end and round
  from the start; a byte per chunk in `<file>.have` says what is there, so a
  fetch stopped part way carries on (the size must match, or it starts
  again). A seek into fetched bytes is a read from the file; past them, the
  chunk is asked for at once and ranges in flight that aren't needed soon
  are dropped (fetched again later), so the needed one doesn't share the
  link with them. Fetches hold the track weakly and stop when it goes.
- **Opus** (encoded live off the LAN): the packets are taken as fast as the
  owner encodes them (over 100× real time), into a file of the store and an
  index, and decoders read them from there. A seek into them decodes from 80
  ms before (Opus needs that to settle) with no request; one before or past
  them asks again from there, as before. Either way playback rides out a
  lost link once the bytes are here, and only fails on reaching bytes that
  aren't. An engine encodes one track at a time for another (encoding
  faster than real time is a burst of work, and it may be a phone): the next
  track's packets wait for the current one's to be in (a few seconds), and
  waiting for that turn isn't a lost link. A seek's packets don't wait. A
  track encoded for playing that becomes a download (or the other way
  round), at the same quality, is fetched and encoded once: the download
  writes the Ogg Opus file from the packets already coming.
- **Downloaded group** (`library::downloads`): members (playlist, album key,
  album artist, track by path and audio hash) are matched against the
  library every time, so playlist edits and an artist's later albums
  follow. The plan: linked engines' tracks they take in with no copy here
  (by audio hash) and not downloaded already, and the downloaded copies
  (`downloads` table) that no member takes in any more, which are deleted
  with their track and the folders they leave empty. Only files Motif
  downloaded are deleted. Membership is this device's own (not a sync op).
- **Downloader** (`server::downloads`): runs the plan whenever the library or
  playlists change, and a minute after a failure. Each track comes at the
  download quality (#244's rules; Opus 256 by default) whole into the store,
  then moves (renamed, or copied to another disk) to
  `Music/Motif/<album artist>/<album>/<disc-><no> <title>.<ext>`, which joins
  the library folders, with the album cover next to it. Opus copies are Ogg
  Opus files (`library::transcode::OggOpus`) carrying the catalog's tags. A
  copy takes its source's audio hash at the scan (an Opus copy hashes
  differently otherwise), so it is the same track: it shadows the linked
  engine's, plays from here and is never streamed. `LibraryStatus.downloads`
  says how many wait and why the last failed ("the disk is full", "no linked
  engine has it").
- **Background downloads** (#248, Android): while songs wait, `media.rs`
  tells `DownloadService` (a `dataSync` foreground service, like
  `PlaybackService`) how many wait and how far the one coming is, and the
  notification shows it; the app keeps going with it swiped away and the
  screen off. Swiping the app away destroys its activity, which made Tauri
  exit the process (a static destructor aborts it, the `FORTIFY ... destroyed
  mutex` lines in logcat) even with a foreground service up, and playback was
  killed the same way. `keep_alive` in `lib.rs` now prevents that exit, so the
  engine lives on with the service; Android still kills the process on a swipe
  when no service runs. Tauri hears nothing of an activity made later, so
  `MainActivity.onCreate` tells Rust (`Activities`, `listenActivity`) and
  `activity_created` builds a new window (on its own thread). Checked on the
  phone over adb: swipe with a download running keeps the process, the
  service and the downloads going (also screen off), reopening draws the UI. The downloader waits for a network that isn't metered
  (`NetState::metered`, from the `NetworkCallback` that already serves
  stream quality) unless Settings → Library → Download on mobile data
  (`NetState::downloads_on_metered`, off by default) is on: a download in
  flight is dropped when the network turns metered (it keeps its chunks) and
  carries on from them when Wi-Fi is back. A failed song (no engine
  reachable) keeps the service and notification up ("waiting for a connection") until its retry: Android 12+ refuses to start it again from the background. Limits: Android
  12+ refuses to start the service from the background, so downloads that
  begin there (a playlist edit synced in) run unprotected until the app is
  next opened; Android 15 ends a `dataSync` service after about 6 hours a day: `DownloadService.onTimeout` stops it (or the app would crash), and the refused restart waits for the app to be opened.
  The notification is updated over JNI (`crates/android-jni`, the one place
  `unsafe` is allowed: the user chose it over polling a file): wry's plugin
  calls (`run_mobile_plugin`) are dropped once the activity is gone and their
  caller waits forever, which froze the notification after a swipe-away.
  The playback notification (`Media.show`), `setVolume` and the Keystore
  secrets (the scrobbler reads them) go that way too. Plugin calls remain
  only for the one-time `listen*` and `model` setup, made while the activity exists.

- **Measured** (`slow_link_buffering`, as for #243 above, one run, debug
  build, desktop):

| Link | Open | Start | Preload open | Seek | Underruns | Starved |
|---|---|---|---|---|---|---|
| 100 Mb/s, 1 ms (LAN) | 0.04 s | 0.04 s | 0.02 s | 0.05 s | 0 | 0 |
| 8 Mb/s, 20 ms | 0.23 s | 0.23 s | 0.23 s | 0.53 s | 0 | 0 |
| 2 Mb/s, 50 ms | 1.64 s | 1.64 s | 1.64 s | 1.84 s | 0 | 0 |
| 1.6 Mb/s, 50 ms | 2.02 s | 2.02 s | 1.04 s | 2.30 s | 0 | 0 |
| 1.2 Mb/s, 50 ms (below the bitrate) | 2.66 s | 2.66 s | 0.91 s | 3.51 s | 26 | 1.7 s of 25 |

  Seeks are quicker than before (1.8 s against 2.4–3.4 s at 2 Mb/s) and the
  stutters at 1.6–2 Mb/s are gone. Reads of a file's first and last chunks
  are a decoder probing it, not a seek: counted as one, they dropped the
  read-ahead just started (start 0.8 s at 8 Mb/s, seeks slower than before).
  The paced link books a range's time when it is asked for, so a dropped
  range still costs it there; over QUIC a reset stream stops sending.
  `scripts/linked.mjs` now kills A mid-track and B plays the current and
  next tracks to their ends.
- **Covers (#303):** a download keeps its album's cover as the folder's
  `cover.jpg`/`cover.png` (written once, never over an image already there),
  not inside each file: Opus copies carry no picture, and a 6 MB original in
  24 files would be 190 MB. The size is 500 px, or the owner's original with
  "Full-size covers in downloads" (`Ask::Art { full }` on the art stream, not
  stored in the art route's cache, which keeps the 1024 px copy); if the
  original can't be fetched the 500 px one is kept. An album with only hidden
  linked-engine copies shows their art (`ALBUM_ART`).
- Not done: an Opus download stopped part way starts again (ranges carry
  on); the phone's seek time against master isn't measured yet; UI (#247),
  auto-fill (#246), Android background downloads (#248).

### Why downloads were slow (#312, 2026-11-30)

Measured on the desktop (the owner) with one 4 min 37 s 44.1 kHz FLAC
encoded to Opus 256 (`transcode::Encode`, 8.9 MB out):

| Build | Decode | Decode + resample to 48 kHz | Whole encode |
|---|---|---|---|
| dev (`npm run tauri dev`), before | 0.5 s | 9.1 s | 11.9 s (23x real time) |
| dev, `engine` optimised | 0.3 s | 0.5 s | 2.8 s (99x) |
| release | 0.2 s | 0.4 s | 2.5 s (110x) |

- **The bottleneck was the dev build's resampler.** rubato's generic code is
  instantiated in `crates/engine`, which dev builds left unoptimised, so a
  12-song album took about 2.5 minutes to encode one song after another. Dev
  builds now optimise `engine` (`Cargo.toml`); release builds were never slow.
- **The encoder itself** (libopus, already optimised) is about 2 s a song,
  one core: the rest of the time per song. Downloads now run 3 at once
  (#313): each encoded on a core of its own, without waiting for the
  one-track-at-a-time turn the playing tracks take, which also kept a
  download from holding up a track started meanwhile.
- **On the phone** (2026-11-30, dev desktop with `engine` optimised, home
  Wi-Fi): a 9-song FLAC album (32 min) downloaded as Opus 256 in about 8 s,
  three songs landing together, twice. One at a time its encoding alone
  would take about 20 s. About 61 MB in 8 s (7.7 MB/s): the link was
  direct; the relay is rate-limited. The notification counted the songs
  down and two rings filled at once.
- **The wire** carries 8.9 MB a song encoded; ranges (copies as they are)
  keep four 64 KiB requests in flight, so 256 KiB a round trip: 25 MB/s at a
  10 ms Wi-Fi round trip, 2.5 MB/s at 100 ms (a sleeping phone radio or the
  relay). Not measured on the phone yet (it wasn't connected): whether a
  download goes direct or through the relay is checked with #313.

### Jam spike (#328, 2026-12-01)

Branch `claude/spike-jam-328` (not for merging): `spike/jam/` has the test
pages (`opus.html`, `iroh.html`, `clock.html`), a small result server
(`serve.mjs`), the raw results (`results.jsonl`) and `spike/jam/iroh`, a
separate crate on iroh 1.4.1 that builds as a native host/guest and as a wasm
guest. `crates/engine/examples/jam_spike_{rate,latency}.rs` cover the engine.
Desktop: Linux Mint, PipeWire (cpal's ALSA host). Phone: Sony XQ-DC54 on the
same Wi-Fi. Everything muted (gain 0 / silence); no mobile data used.

- [x] **iroh in the browser: go.** Built for `wasm32-unknown-unknown` (iroh
  with only `tls-ring`; ring's C needs a wasm-capable clang, the NDK's works).
  4.56 MB wasm, **1.26 MB gzipped**, before `wasm-opt`. Public relay
  `euc1-1`, relay only, guest and host on this desktop:

  | Browser | Connect | Round trip | Download | Clock error |
  |---|---|---|---|---|
  | Chromium 158 | 229 ms | 43 ms | 1.0 Mbit/s | ≤ 0.24 ms |
  | Firefox 161 | 224 ms | 44 ms | 1.0 Mbit/s | 0.6–1.1 ms (timer rounding) |
  | WebKitGTK 2.52 (MiniBrowser) | 191 ms | 43 ms | 1.0 Mbit/s | 0.4–0.9 ms |
  | Phone Chrome 158 (Wi-Fi) | 326 ms | 47 ms | 1.0 Mbit/s | (below) |
  | Native, for comparison | 123 ms | 43 ms | 1.0 Mbit/s | ≤ 0.1 ms |

  Endpoint bind 1–25 ms; wasm init 80–640 ms. **WebKit can't reach a relay
  whose host name ends in a dot**, as iroh's default URLs do
  (`https://euc1-1.relay.n0.iroh.link./`): it times out; without the dot it
  works. Strip the dot in tickets. Safari/iOS not tested (no Mac).
  Our `crates/net` doesn't build for wasm as it is: the workspace's tokio
  (`net`, `rt-multi-thread`) pulls in mio. The guest side needs its own
  wasm-friendly target section (iroh, n0-future, wasm-bindgen) or a small
  client crate.
- [x] **Relay load: no-go for 32 internet guests on the public relay.**
  The public relay now holds one endpoint to **~1 Mbit/s** (it was ~4 in
  #234), and that is the host's total, shared by all its guests (one copy
  per guest, 15 s of paced 20 ms packets):

  | Guests × Opus | Delivered | Late (p99) | Behind at end |
  |---|---|---|---|
  | 2 × 256 | 255 kbit/s each | 3 ms | 1 ms |
  | 3 × 256 | 255 | 54 ms (bursts to 94) | 1 ms |
  | 4 × 256 | 232 | 1.5 s | 1.5 s, growing |
  | 6 × 128 | 128 | 220 ms (bursts to 255) | 1 ms |
  | 8 × 128 | 104 | 3.4 s | 3.4 s, growing |
  | 32 × 256, own relay (`iroh-relay --dev` 1.4.1, localhost) | 256 | 1.3 ms | 1 ms |

  So the public relay carries about 3 guests at Opus 256 or 6 at 128. 32
  needs an own relay (no limit of its own; then the host's upload is the
  limit: 8.2 Mbit/s at 256, 4.1 at 128), or guests that aren't on the relay
  (LAN page, app guests on a direct path). Decision asked in #336.
- [x] **Opus in browsers: go, no fallback decoder needed.** WebCodecs
  `AudioDecoder` with `codec: "opus"` (OpusHead as `description`) and an
  `AudioWorklet` work everywhere tested; 10 s of Opus 256 stereo:

  | Browser | Decode speed | `outputLatency` | `baseLatency` | Context rate |
  |---|---|---|---|---|
  | Chromium 158 (desktop) | 77–111× real time | 24–40 ms (settles) | 10.7 ms | 48 kHz |
  | Firefox 161 | 31× | 44.8 ms | 0 | 48 kHz |
  | WebKitGTK 2.52 | 164× | **0** (not reported) | 2.9 ms | 44.1 kHz |
  | Android Chrome 158 | 15× | 24 ms | 4 ms | 48 kHz |

  WebKitGTK reports no output latency and its `getOutputTimestamp` drifts,
  so WebKit guests rely on the manual offset (or a fixed default). WebKit
  also doesn't drop the Opus pre-skip (312 frames, 6.5 ms) the others drop:
  trim it ourselves there or the browser plays 6.5 ms late. Its context runs
  at 44.1 kHz here (it resamples). All but Chromium start the context
  suspended without a tap. The phone's WebView (157) is the same engine as
  the Chrome run; tested in Chrome, not inside our app. iOS Safari not tested.
- [x] **Clock sync: go, well inside 20 ms.** NTP-style, best 5 of 40
  exchanges by round trip:
  - Same desktop (true offset 0): iroh direct 0.003 ms error, own relay
    0.03 ms, public relay ≤ 0.1 ms native, ≤ 1.1 ms in browsers (timer
    rounding), despite a 43 ms round trip: the relay path is symmetric.
  - Phone (Chrome) ↔ desktop: LAN over HTTP 1595.5 ± 1 ms across runs; over
    the public relay with iroh wasm 1595.6 ms (46 ms round trip): the two
    paths agree within 0.5 ms. An independent `adb shell` reference said
    1591.9 ± 5.5 ms (its own round trip is 11 ms, and asymmetric).
  - **Sync the clocks the audio uses, not wall clocks:** Node's
    `performance.timeOrigin + now()` ran 17.9 ms off the system clock, and
    browsers' differ from `Date.now()` by 0.3–0.6 ms. Measure the offset
    between the host's playback clock and the guest's (`performance.now()`
    / the AudioContext clock), never through `Date`.
  - Not done: two devices playing into one mic (the tests stay muted). The
    remaining error is output latency, see above and below.
- [x] **Rate correction in the engine: go, no new dependency.** The
  pipeline's `rubato::Fft` is fixed-ratio (`as_adjustable()` is `None`), but
  rubato 5.0.1, already in, has `Async` with `set_resample_ratio_relative`.
  1 kHz sine (worst case), 48 kHz stereo, steps to ±0.1 % and ±0.5 % with
  ramping:

  | Resampler | THD+N while correcting | Clicks at a step | CPU (per second of audio) |
  |---|---|---|---|
  | `Async` sinc 256 | −135 dB | none (at the −70 dB floor) | 7–11 ms |
  | `Async` sinc 128 | −138 dB | none | 5 ms |
  | `Async` cubic polynomial | −114 dB | none | 1.2 ms |
  | `Slip` (drops/repeats frames) | −30 dB | none | 0.8 ms |

  Use `Async` sinc 128 for listen-along (it must run at 48→48 kHz too, where
  the pipeline resamples nothing today). `Slip` is audible at these rates.
- [x] **Output latency from cpal: yes on every backend.** cpal 0.18.2 fills
  `OutputCallbackInfo::timestamp().playback`; `playback − callback` here
  (ALSA via PipeWire, 1024-frame buffer) is **21–32 ms**. AAudio computes it
  from `AAudioStream_getTimestamp`, WASAPI from buffered frames + stream
  latency, CoreAudio from buffer + device latency (read in cpal's source;
  only ALSA measured, the phone's native output not run). The engine doesn't
  read these timestamps yet.
- [x] **GitHub Pages: branch deploys need Actions.** GitHub's docs: every
  Pages site deploys through an Actions workflow run, even from a branch, and
  with Actions disabled for a repo no workflow runs. Motif's case is
  different: only the CI workflow is disabled (`disabled_manually`); Actions
  itself is on, so a branch deploy (GitHub's own `pages-build-deployment`)
  should run and needs no workflow file. Not tried on a repo (that publishes
  a site).

**Go**, with changes carried into the tickets: strip the trailing dot from
relay URLs (#336, #337); a wasm-friendly client side for `crates/net`
(#336); `Async` sinc resampling and cpal's playback timestamps (#333);
WebKit's missing `outputLatency` and pre-skip (#335); and a decision on
internet jams past ~3 guests at Opus 256 (#336).

### Listen-along engine (#333, 2026-12-02)

How it works: the guest's engine joins the jam over iroh (`motif/jam/1`)
and uses the host's `/ws` like any guest. It pings the host's monotonic
clock (best 5 of the last 40, a burst of 40 then 5 every 2 s), and the
host sends the entry and position it hears and when, on every change and
every second (`server/src/listen.rs`). The song comes over `motif/files/1`,
which lets listening guests in: originals on the LAN, Opus 256 direct,
Opus 128 through the relay, where a sixth listener is refused unless the
host has its own relay. The engine (`engine/src/follow.rs`) starts audio at
an exact moment: the device callback holds silence until then, or skips
what is late, timed from cpal's playback timestamp. It then steers with
rubato's `Async` sinc speed (PI, at most ±0.5 %) and hard-seeks past
200 ms. Three things mattered: decoders land up to 85 ms off the position
asked for, so the start is timed for where they really land; the host
tells a new position only once its own audio plays it (300 ms after a
change); and the engine actor's `now` is taken before it waits, so
steering takes a fresh one.

**Songs on a linked engine (#360).** A jam song the host streams from a
device it is linked to is keyed by the host's own library id for it, like
its own files, and passed on from the copy the host fetches to play it
(`files::Song`, the stream store): never fetched again for each guest. The
original's ranges go as they are (or Opus, encoded from that copy); a copy
that came as Opus goes on as it came, whatever was asked, so guests ask
for Opus first even on the LAN. A guest ahead of what the host has fetched
waits for it, without moving the host's own fetching. A song the host
really can't send (no file and no linked copy) shows browser guests the
same reason as app guests: "the host plays a song it can't send".

`node scripts/listen.mjs` (two muted headless engines, B's audio made
0.2 % fast with `MOTIF_TEST_DRIFT`; each reports what it hears and when on
the shared wall clock; debug build, PipeWire, both on this desktop, so
equal output latencies cancel), four runs:

| Phase | Worst \|B − A\| | Mean |
|---|---|---|
| Steady 15 s, 0.2 % drift (learning it) | 3.3–15.2 ms | −0.7 to −1.2 ms |
| After a seek (in step 0.2–0.5 s later) | 0.03–0.17 ms | ~0 |
| After a skip | 0.04–5.7 ms | ~0 to −2.1 ms |
| After pause and resume | 0.03–10.8 ms | ~0 to −3.4 ms |
| Into the next song (A gapless, B starts it) | 0.04–7.0 ms | ~0 to −5.1 ms |

With 1 % drift (past the ±0.5 % allowed) B falls ~50 ms behind and the
run fails, so the check catches drift. Not measured: two devices into one
microphone (the tests stay muted), the Opus and relay paths, and
Android's AAudio latency.

Fixes from the first run on a phone (2026-12-07; a muted test engine as
host, the phone on the same Wi-Fi, clocks compared over adb, ±16 ms):

- **Starts land tight.** The phone started ~78 ms late and the speed steering
  (≤0.5 %) took ~12 s to make it up, overshooting by 15 ms. Now the first
  check after a start that is off by more than 25 ms starts again, earlier
  by what it missed, and keeps that correction for later starts (at most
  two restarts per jump, then speed steering takes what is left). After:
  flat from the first sample (−6 to −13 ms between runs, within the adb
  clock error; under 0.3 ms of spread within a run), after a seek too.
- **The original on the same network.** The phone streamed Opus 256 over
  a direct path to the host's global IPv6 address: `net::lan` counted only
  private addresses. A global IPv6 address in the same /64 as our end of
  the path now counts as the LAN, and a new connection waits up to 1 s for
  a direct path before the quality is chosen (the handshake often runs
  through the relay). After: `original`, route `lan`.
- **Covers.** The host sends its library details of the song with what it
  plays; the guest answers lookups of the `jam` song with them, and fetches
  the cover from the host (listening guests may ask for covers, nothing
  else, over `motif/art`).

### Browser guests on the LAN (#335, 2026-12-08)

The jam link opens the host's own page (the full UI, which joins as a guest;
the pair page's "open it in Motif" is gone). "Play here too" in a browser
(`apps/ui/src/lib/listen/`) asks the host for the song as Opus 256 from a
point (`ClientMessage::ListenAudio`), which comes as binary messages on the
guest's `/ws`, encoded as the page takes them (`server/src/listen.rs`). The
page pings the host's clock like the app guest, decodes 2 s ahead, starts
each position at the output frame it is heard at (the host's timeline,
mapped through the audio clock and `outputLatency`, 30 ms where WebKitGTK
says 0, plus Output delay) and steers by resampling within ±0.5 %, starting
over past 200 ms. Pre-skip: each decoder output is placed by where its packet
ends, so what falls before the stream's start (WebKit's and the WASM
decoder's 312 frames) is cut.

**The spike missed one thing:** WebCodecs and AudioWorklet exist only in a
secure context, and the host's page on the LAN is plain HTTP (the spike ran
on localhost). There the page loads `opus-decoder` (WASM, 66 kB gzipped, only
then) and renders on the main thread (ScriptProcessorNode, 4096 frames): a
busy page can drop out. The #336 page on GitHub Pages is HTTPS and gets the
first path.

Checked muted (host volume 0, the page's output through a zero gain), host
and browsers on this desktop, so the figures are the page's own estimate,
not two speakers into a mic:

| Browser, page | Path | Start | Steady |
|---|---|---|---|
| Chromium (pane), localhost | WebCodecs + worklet | −7 ms (outputLatency moved 80→72 ms) | ±0.01 ms after a seek |
| WebKitGTK 2.52, localhost | WebCodecs + worklet | 0.01 ms | 0.00–0.01 ms |
| WebKitGTK 2.52, LAN page | WASM + main thread | −11 ms | ±1 ms |
| Chromium (pane), LAN page | WASM + main thread | the right song (602 Hz tone found) | "In sync" |

Fixes after the user's first phone test (#348: Output delay couldn't bring
the phone in step, even at −500 ms):

- **Output delay ran backwards**, in the browser and the app's engine alike
  (#334): positive moved the sound earlier, while Settings and the protocol
  say later. Sliding a late phone toward "earlier, below 0" made it later.
- **Base latency was left out.** `outputLatency` doesn't count the browser's
  own buffering (`baseLatency`): Chromium's output timestamp put what is
  heard 91.6 ms behind the audio clock with the `playback` hint, against an
  `outputLatency` of 72 ms. The page now takes that timestamp (the middle of
  the last 15), and base + output latency where the timestamp is wrong
  (WebKitGTK's ran 0.7 s ahead of the page clock). The ScriptProcessorNode
  path was checked too: its audio plays exactly at its `playbackTime` in
  both engines, 0 frames off.
- **Off and on again started 16 s late:** a new AudioContext kept the old
  one's clock readings.

Not done here: phones and the listen test by ear (the user's), the next song
should start ~1 s late in the browser, by design, not measured (the host tells a new entry 300 ms in, and
the page then fetches it), and relayed browser guests at Opus 128 (#336).

### Browser guests over the internet (#336, 2026-12-09)

Jam links of a host on a relay open the static guest page (GitHub Pages by
default, Settings → Devices → Jam page for an own copy; README, "The jam
page"). It is the same UI, built with relative paths, plus `crates/weblink`:
iroh 1.4.1 (only `tls-ring`) for wasm, which dials the ticket's relay (its
endpoint homes on that relay too, so an own relay carries both ways), opens
bi streams and writes the secret on each, as `Tunnel::open` does. The page
(`lib/weblink.ts`) speaks HTTP/1.0 (one request per stream, the host closes
it) and WebSocket framing over them: `POST /jam`, then `/ws` as on the LAN,
so the server needed nothing new but the bitrate. `<img src>` can't use a
stream, so a service worker (`public/link-worker.js`) hands requests under
`link/` to the page, which fetches them over iroh. The page dials only when
it carries `weblink/` (its HEAD answers JavaScript), so the host's own page
and the dev server keep the LAN way. Relayed browser listeners get Opus 128,
and the cap of 5 relay listeners without an own relay (#333) counts them too
(they have keys like app guests). The hello's protocol version names the
side that is too old.

WASM: 4.4 MB (`opt-level = "s"`, LTO; no `wasm-opt` here). Checked with a
muted headless host on this desktop, the static build served from
127.0.0.1, the public relay (`euc1-1`), figures by the page's own estimate:

| Browser | Join (dial + `POST /jam`) | `/ws` open | Steady |
|---|---|---|---|
| Chromium (pane) | 315 ms | 47 ms | 2–12 ms ahead while `outputLatency` fell 83→68 ms, rate at the 0.5 % limit |
| Chromium 158 headless | | | ±0.8 ms |
| WebKitGTK 2.52 (Xvfb) | 466 ms | 57 ms | −0.02 ms (after a tap; it starts the context interrupted) |

Covers came through the service worker in headless Chromium and WebKitGTK;
the pane's embedded browser refuses to register service workers, so covers
don't show there (nor anywhere service workers are off). A guest's add
reached the host's queue; a page expecting protocol v10 against a v9 host
said so.

**Short links.** The link was base64 JSON of the whole ticket, 664 characters
on this desktop. Now it is packed bytes in base64url (`jam.ts`): a version
byte, the 32-byte key, a 16-byte secret (shortened at the source), the relay
as its region for iroh's public ones (`euc1-1`) or its URL, and each IPv4 LAN
address as 4 + 2 bytes; direct UDP addresses are left out. 125 characters
for the Pages link with one LAN address (133 here, which also lists Docker's
bridge). Without direct addresses an app guest's first dial goes through the
relay, which exposed a bug: an endpoint that had just started dialled before
its own home relay was known, so iroh opened a second relay connection under
the same id, the relay dropped the first (#334), and joining took 13.4 s
(a 10 s request timeout and the 3 s retry). The dial now waits up to 3 s for
the home relay first. Two muted engines on this desktop, fresh guest each
run, "listen along" to playing along, 5 runs:

| Ticket | Before the fix | After |
|---|---|---|
| With direct addresses | 227–230 ms | 379–448 ms |
| Without (short link) | 13.4 s | 455–481 ms (once 1.3 s) |

**Covers through the relay.** Right after joining, guests saw a spotty
connection and the host logged the relay's "rate-limiting" warning. Measured
on a relayed phone-sized guest (headless Chromium, 400×860 at DPR 2.5, muted,
playing along, Albums view; 80 albums of 1000 px covers), counting what the
page pulled in its first 30 s: the service worker answered every cover twice,
cached nothing, and asked for covers at device pixels. Now one answer per
request, covers kept in Cache Storage (keyed without the token) and fetched
once while in flight, at most 4 link requests at a time, and through the
relay covers are asked for at CSS pixels, at most 512 px:

| First 30 s | Covers | Audio (Opus 128) | JSON |
|---|---|---|---|
| Before | 160 requests, 572 KB, none shown | 381–414 KB | 135–170 KB |
| Answered once, cached, 4 in flight | 85 requests, 2.58 MB (5 at 1024 px: 2.29 MB) | 458 KB | 161 KB |
| And CSS pixels, 512 px at most | 93 requests, 0.48–0.55 MB, all 94 shown | 620–840 KB | 160–215 KB |

Audio grew because it is encoded and sent as fast as the guest reads it,
which the covers had been crowding out. The warning came in 1 of 6 joins
(once, 34 ms after the tunnel opened, on the fresh host's first guest), and
in neither of a listen-only and a covers-only join; pacing the relayed audio
would be the next step if it shows up again.

Not done here: publishing the page (the user's), a phone on mobile data, the
listen test by ear, and the guest page on a host's LAN: the internet page
goes through the relay even then (browsers can't probe plain-HTTP LAN
addresses from HTTPS), so such guests count against the cap; the host's own
page (`http://<lan>/jam`) still avoids it.

### Browser remote over the internet (#337, 2026-12-10)

A paired browser controls its engine from away through the hosted page
(#336). The LAN page can't hand it anything directly: the hosted page is
another origin (no shared storage), HTTPS (no plain-HTTP LAN fetches) and
the LAN page has no secure context (no WebCrypto ed25519). So Settings →
Devices → Away from home asks `GET /away` (LAN only, with the browser's
token) and builds a link to the hosted page with, in the fragment, the
engine's key and home relay, the token, and an iroh secret the engine
derives for that pairing (keyed BLAKE3 of the device id and pairing time,
so asking again gives the same). Opened once in the same browser, the page
saves the engine and drops the fragment. From then on it dials
`motif/remote/1` as that key through the relay and speaks HTTP/WebSocket
over the streams as the jam page does, with no stream secret.

On the engine the pairing entry keeps that key (`away`): the handshake gate
admits it for `Remote` only, so it never syncs or fetches files; the
endpoint runs while any browser has one; tunnelled requests need the token
paired with the dialling key, as for apps. Revoking the browser drops the
key, so the handshake is refused and open connections close.

shortcut: the link holds the relay the engine had when it was made; if the
engine's home relay changes (public relays are picked by latency), make the
link again. Not done here: a check from mobile data (the user's).

### Phone hosts a jam (#338, 2026-12-11)

The phone hosts jams only (no listen-along): the session runs on its iroh
endpoint and a jam doesn't open the LAN listener (`Pairing::lan_wanted`), so
its link always goes to the hosted page. Checked by the user: a desktop app
guest, a desktop browser and another phone's browser on mobile data joined
and added songs, the host phone locked.

**Wakeups** (as #234: context switches over a minute from `/proc`, debug
APK, Sony XQ-DC54, Android 15, locked, on USB so no deep Doze, playing, one
browser guest through the relay): 15,100/min in all, of which the audio
threads `audio-decode` 6,600 and `AudioTrack` 5,100 (they run whenever it
plays, jam or not). The rest came to ~3,400/min (tokio workers 1,070,
JNI-renamed `Thread-N` ~1,800, mDNS 90), against ~1,600/min for iroh idle
in #234, so hosting with a guest costs roughly 1,800/min (~30/s) on top of
playing, a quarter of what the audio threads take. Battery not measured
directly.

Keeping it awake: the playback foreground service runs while something
plays or is paused. A jam with nothing queued and the phone locked may be
frozen by Android, and guests can't reach it until it is opened again
(not seen in testing; a jam always had songs).
Found while testing: #351 (guests can't tell which songs can play), #352
(connection errors on slow loads over the relay; the guest page redials
an ended jam).

### Phone jams on trusted Wi-Fi (#354, 2026-12-11)

A phone opens the LAN listener at all (jam, the Other devices switch, a
pairing code) only on a trusted Wi-Fi, and lists and accepts only that
Wi-Fi interface's addresses, so mobile data never reaches a ticket (the
first build gated only jams; the phone test found tickets carrying its
mobile-data address, since Other devices was on with paired devices). On a
trusted Wi-Fi, browsers there reach a jam at full speed through "I'm on
the same Wi-Fi" instead of the relay. Networks are told apart by SSID, which Android gives only with
precise Location (asked at the first trust prompt) and Location on; without
a name, or on mobile data, the LAN stays shut. The trust list lives in the
shell (`apps/desktop/src/wifi.rs`, `trusted-wifi.json`), not the engine: the
native network callback (`Metered` in `MediaPlugin.kt`, the same one that
reports metered networks) reports the network with the window paused, and
the shell sets one unsaved value, `Pairing::set_lan_network` (`Any` on a
computer, `Trusted { interface }` or `Untrusted` on a phone), which gates
all of `lan_wanted` and replaced #338's `cfg!(target_os = "android")`. Leaving the network
closes the listener (and LAN connections) at once; a LAN browser guest's
reconnect notice links to the hosted page built from its ticket. The phone
test then found connections outliving a closed LAN (forgetting the network
while on it): closing the listener closes no accepted connection, and
`set_lan(None)` closed only `inner.connections`, which holds devices, not
jam guests' sockets nor HTTP keep-alive. Now a `/ws` session from a LAN peer
ends itself when `lan.open` goes false (a guest hears close code 4003: a
browser is offered the jam link, an app rejoins over iroh), and a layer
answers 503 with `Connection: close` to any LAN request while it is closed.
MPD stays on loopback off a trusted network too. Android 9
and older report no Wi-Fi names to the callback, so they stay off the LAN.

**Reachable in the background (2026-12-23).** With nothing playing or paused
no foreground service ran, so Android froze the app (#119) and paired devices
lost it; and in the background Android leaves the SSID out of the network
callback, which closed the LAN even while playing. `ReachService.kt`
(`connectedDevice|location`) now runs while `Wifi::keeps_reachable`: the LAN
is open, or Other devices is on with a device paired and some Wi-Fi trusted.
It stays up away from that Wi-Fi, since Android wouldn't let it start again
on coming home. The location type keeps "while in use" Location, so new
connections are named too; the same connection also keeps the name it had.
No wake or Wi-Fi lock is held. Checked on the Sony (Android 15), nothing
playing: answered in the background, screen off and in forced deep Doze on
simulated battery, then for the user unplugged and asleep for 10 minutes, and
after Wi-Fi went off and on in the background. Battery cost not measured.

### Streaming spike (#371, 2026-12-12)

Branch `claude/spike-371-21e41a` (not for merging): `spike/sources/` is a
separate crate with `rp` (rustypipe: search, player, first 64 KiB, `FULL=1`
fetches the whole stream in 1 MiB ranges as a player would), `rpsearch`
(YouTube Music search as JSON) and `base` (tokio + reqwest 0.13 on
rustls/ring, what Motif links already, for the size baseline);
`spike/sources/match/` has the sample picker, the matcher and its results.
Desktop: Linux Mint, home connection. No phone was connected, so nothing
ran on the phone; Android numbers are from the cross-compiled binaries.
Bot checks (PO tokens, Cloudflare challenges) were recorded, not worked
around.

**In short:** rustypipe go for search and metadata, no-go for playback
(broken and unmaintained); yt-dlp go, with a JS runtime, and on Android
only as an APK (companion or bundled), not a downloaded file; MusicBrainz
go (83% found, ≈4% wrong YouTube matches), but throttled; KHinsider
no-go until they allow automated access; `crates/sources` fits. Tickets
changed: #374, #379 and #382 now need a decision (comments there), #375
and #373 got the matching and throttling notes.

- [x] **rustypipe: go for search and metadata, no-go for playback as
  released.** rustypipe 0.11.4 (GPL-3.0, fits our GPL-3.0-or-later).
  - **Size added:** desktop x86_64 **+7.0 MB** stripped (3.60 → 10.62 MB;
    gzip +2.9 MB), Android aarch64 **+6.5 MB** (3.44 → 9.93 MB; about
    **+2.6 MB in the APK**, which deflates `.so` files). It brings its own
    reqwest 0.12 (we use 0.13), QuickJS (`rquickjs`, for the player JS) and
    fancy-regex. Android needs `rquickjs`'s `bindgen` feature (no prebuilt
    bindings) with the NDK's libclang and `-I<ndk clang>/include`; then it
    builds.
  - **Search:** YouTube Music track search **median 340 ms, p90 550 ms**
    (first query of a process 750 ms); searching a quoted ISRC works.
  - **Stream URL:** the player call takes **100–180 ms**, but only the iOS
    client still returns usable URLs: every other client (desktop, music,
    mobile, TV, Android) fails with "deobfuscation error: could not get
    deobf data", i.e. the JS challenge (signature / n parameter) solver no
    longer understands YouTube's player.
  - **First audio:** the first 64 KiB of an iOS URL arrive in **15–180 ms**,
    but the next ranged request gets **HTTP 403** (5 of 5 songs; at most the
    first 1 MiB comes through). Unauthenticated streams now need a PO token,
    which rustypipe gets only from `rustypipe-botguard`, a separate 47 MB
    V8 binary (deno_core; Linux, macOS, Windows, no Android build) that runs
    YouTube's bot check. Not run here (it solves a bot check).
  - **How often it breaks:** 14 deobfuscator / nsig fixes between July 2024
    and April 2025 (one every 3–4 weeks), then nothing: the last release is
    0.11.4 (2025-04-23), the last code change 2025-06-18, and it has been
    broken for playback since YouTube's late-2025 player changes (yt-dlp
    moved to an external JS runtime then). Open issues ask "Please update
    the library" (March 2026). Effectively unmaintained.
- [x] **yt-dlp: go (works today), but it needs a JS runtime to be
  reliable.** 2026.12.06, the 3.1 MB zipapp, with the system Python 3.14.
  The distro's yt-dlp (2024.04.09) fails ("Requested format is not
  available"), so "a recent system yt-dlp" must check the version.
  - **Without a JS runtime:** resolve **2.5–2.9 s** per song, with a
    deprecation warning; 1 of 5 downloads got HTTP 403.
  - **With Node 24** (`--js-runtimes node`): resolve **3.7–4.3 s**, 5 of 5
    downloaded in full (9–10 s for the whole song).
  - **JS runtimes** (yt-dlp's EJS page): Deno is the default and
    recommended (2.3+; 43 MB zip on x86_64, 41 MB zip on
    aarch64 Linux, no Android build), Node 22+, Bun (deprecated), QuickJS /
    QuickJS-NG (≈1 MB; older QuickJS builds take minutes, versions from
    2025-04-26 / NG 0.12 are fast enough). A system Node or Deno is enough
    on desktop; otherwise QuickJS is the small one to manage.
  - **Android, `youtubedl-android`:** 0.18.1 (2025-11-16; yt-dlp updates
    itself at run time). Its arm64 part is Python 14.3 MB + QuickJS 0.9 MB +
    yt-dlp 3.2 MB ≈ **18 MB** (FFmpeg and aria2c are separate, and we don't
    need them). **It can't be a plain downloaded file:** since Android 10 an
    app may not `exec()` files from its own data folders (W^X), which is why
    the library ships Python as a `.so` inside the APK. So the add-on is
    either a separate companion APK (Motif runs its binary from that app's
    `nativeLibraryDir`) or Python goes into Motif's APK (+18 MB). Not tried
    on the phone (no phone connected); per-song time there unmeasured.
  - **F-Droid:** the inclusion policy allows downloading add-ons only "with
    explicit user consent", opt-in, telling the user they bypass F-Droid's
    checks. My reading: a YouTube source probably earns the NonFreeNet
    anti-feature label, not a rejection.
- [x] **MusicBrainz matching: go, with three fixes; YouTube Music finds
  68% of the sample (game music 50%); ≈4% of its matches are wrong.**
  Sample: 200 songs of the user's library (read-only, from Motif's library
  database, which holds the files' tags): 70 mainstream, 70 game and film
  soundtracks, 60 other (Touhou and other doujin, Vocaloid, indie, no
  genre), at most two per album, seeded (`match/sample.py`). 198 carry a
  MusicBrainz recording ID in their tags (Picard), so a blind search
  (artist + title, then duration within 3 s) can be checked against it.

  | | Mainstream | Game / film | Other | All |
  |---|---|---|---|---|
  | MusicBrainz: tagged recording among the top 10 | 81% | 69% | 87% | 79% |
  | MusicBrainz: a pick (title, ±3 s) | 83% | 71% | 90% | **81%** |
  | … which is the tagged recording | 63% | 62% | 65% | 63% |
  | ISRC known (MusicBrainz pick, else the file's tag) | 79% | 69% | 65% | 71% |
  | YouTube Music by ISRC, accepted (of those with one) | 71% | 52% | 62% | 62% |
  | YouTube Music by artist + title, accepted | 79% | 44% | 70% | 64% |
  | YouTube Music, either way | 83% | 50% | 72% | **68%** |
  | … with ±5 s instead of ±3 s | 89% | 51% | 73% | 71% |

  - **A pick that isn't the tagged recording is mostly not wrong:**
    MusicBrainz often has several recordings of the same take (one per
    release). The misses are mostly popular songs whose album recording
    isn't in the top 10 (live and compilation copies are), plus titles
    MusicBrainz lacks.
    Adding the duration to the query (`dur:[a TO b]`) rescues 4 of the 38
    misses (3 of them the tagged recording), so 83%. The other 34, mostly
    game music, are in MusicBrainz (their files carry the ID) under another
    title or credit (romaji, the composer, the series), which a search by
    the file's tags doesn't reach; aliases or a release-first search (find
    the album, then its track) would.
  - **Wrong matches: 5 of 136 accepted (3.7%)**, found by hand: two live
    versions, a BBC session, a single mix and a US stereo mix, all within
    3 s. No music videos (the search asks for songs only). Ten more flagged
    matches were right: the artist written in another script or credited
    to a label ("Team Shanghai Alice" for 上海アリス幻樂団, "Bandai Namco
    Game Music"), so the artist check needs MusicBrainz aliases.
  - **±3 s is a little tight for YouTube:** ±5 s adds 3 points with no new
    wrong match in this sample.
  - **Game music is where YouTube Music is weak** (50%): soundtracks there
    are often credited to the label or series and titled in romaji. That is
    the gap KHinsider was meant to fill, and it's blocked (below).
  - **MusicBrainz throttles hard:** a search takes 163 ms (median) when
    answered, but at 1 request/s with a proper User-Agent it refused (503)
    236 times while matching the last 129 songs, and for stretches of 10+
    minutes nearly every request; the 200 songs took about 80 minutes.
    Online search has to show source results first, fill in MusicBrainz
    groups as they come, cache everything and back off (never count a 503
    as "no match").
  - **KHinsider matches:** not measured (blocked).
- [x] **KHinsider: no-go for a scraper.** `downloads.khinsider.com/search`
  answers a plain client (honest User-Agent, one request) with **HTTP 403
  `cf-mitigated: challenge`**, Cloudflare's managed challenge that only a
  real browser passes. Album and track pages, FLAC share and rate limits
  were therefore not measured (no further requests after a challenge, and
  no browser imitation). A source needs KHinsider's permission or an
  allow-listed client, or it opens in a web view where the user passes the
  challenge themselves.
- [x] **Where the code lives: fits `crates/sources`.** The engine already
  takes any `Source::Stream` through an `Opener` (`crates/engine/src/resolve.rs`),
  so sources need nothing new in `crates/engine`. `crates/server`'s
  `LibraryResolver` (`resolver.rs`) gains a step after linked engines that
  asks `crates/sources`; that crate depends on `protocol` and `library`
  (matches), never the other way round. rustypipe's or yt-dlp's process
  handling, keyring and HTTP clients stay there. YouTube's audio is Opus in
  WebM (itag 251) or AAC in MP4 (itag 140): Symphonia (all features)
  demuxes both; whether the libopus plugin takes WebM packets is to check
  in #374. `Source::Stream`'s `open` already runs on the decode thread and
  may block on the network, so a stream URL is resolved there (yt-dlp's
  3–4 s hidden by preloading the next song), not in `resolve`.

## Phase 1 plan: desktop player

*Done 2026-10-26: all eight milestones below. CUE sheets and tracker, game
and MIDI formats were left for phase 10.*

Goal: point Motif at your music folders on Linux, Windows or macOS and it
plays them: gapless, every common format, real library browsing with
artwork, and the OS media keys and widgets work. Android keeps compiling
(the engine's audio code is cross-platform) but is tested in phase 5.

### Where things live

- **`crates/engine`**: the audio pipeline (decode → resample → volume →
  output), the decoder plugins and the queue. Still playback-only.
- **`crates/library`** (new): folder scanning, tags, identity keys, the
  SQLite database, artwork extraction, file watching. It knows nothing about
  playback; the engine knows nothing about it.
- **`crates/protocol` / `crates/server`**: library queries go over the same
  WebSocket; artwork is served over HTTP (`/art/<id>`) so the UI can use
  plain `<img>` tags and the browser cache. Library data is not a UI concern,
  so this fits the engine rule; layouts, themes and view state still stay out.
- **`apps/desktop` / `apps/headless`**: wire engine + library + server
  together, supply the engine's resolver (below), and own OS integration
  (media controls).

### Decoder plugins

All decoders implement one `Decoder` trait and are compiled in; nothing is
loaded at runtime.

- Each plugin declares what it can open (file signatures, extensions,
  codecs) and a quality rank per format.
- For each file the engine tries the best-ranked plugin that claims it and
  falls back to the next on failure (corrupt header, FFmpeg missing).
- The order is a user setting with defaults that just work.
- Each platform builds the plugins that suit it (cargo features); Android
  leaves out the FFmpeg process.

Phase 1 plugins:

| Plugin | Formats | Notes |
|---|---|---|
| Symphonia | FLAC, MP3, AAC/ALAC (MP4), Vorbis, WAV/AIFF/CAF, ADPCM | Pure Rust, sample-exact seeking |
| libopus | Opus | The most common format Symphonia lacks; exact seeking and gapless |
| FFmpeg (external program) | WavPack, APE, DSD (as PCM), WMA, TTA, anything else | Uses `ffmpeg` from the PATH or bundled with releases (an audio-only GPL build); seeking restarts the process; a crash only kills that process |

Later plugins (libopenmpt, game-music-emu, FluidSynth, native DSD) slot in the
same way.

### One library per device

Each device keeps its own library database, because only it knows which
files it has and where they are. On one computer the desktop app and the
headless engine share it: it lives in the user's data directory, the first
engine to start owns it, and the other connects to that engine as a remote
instead of starting its own. Ratings, play counts, playlists and history are
shared between devices by sync in phase 6, not by sharing the database.

The library database is the source of truth for what a device has. A file
that disappears is marked missing rather than forgotten, and a file that
won't decode is marked with the reason, so the library can later offer to
find or fetch them again (library health, phase 10). Removing a folder in
Motif is the only thing that deletes tracks. Library management happens in
Motif first; changes other programs make to the folders are picked up as
they happen when "pick up changes made outside Motif" is on (the default),
and by Rescan either way.

So a queue item can be played by whichever device has it, every track gets
**identity keys** when it is scanned:
- MusicBrainz recording/release IDs and ISRC from tags, when present;
- normalised artist, title, album and duration, as a fallback;
- a hash of the audio data only (tag edits don't change it), to recognise
  the exact same file. Hashing reads every file in full, so it runs in the
  background after the scan and never delays browsing or playback.

The engine resolves queue items through a **resolver** it is given rather
than knowing about the library: "what on this device can play this
reference?". The order is a local file on this device, then a synced or
downloaded copy (phase 6), then the original streaming source, then a match
on another source (phase 8). A track nothing can play is reported, not
skipped silently.

### Milestones

Each milestone ends with every check passing, a commit, and something you can
try.

1. **Track references.** *(done)* Replace `TrackInfo` in queue items with the
   source-independent reference: `source` + `id`, identity keys when known,
   plus title, artist, album and duration for display. The engine plays a
   reference through the resolver; for now the resolver only knows local
   paths. Protocol v4.
2. **It makes sound.** *(done)* The decoder trait and the Symphonia plugin. One
   decode thread feeds a lock-free ring buffer that the cpal output callback
   drains. Play, pause, seek and volume act on real audio; position comes
   from samples actually played, replacing the simulated clock. Volume is a
   smoothed software gain. Output runs in shared mode at the device's rate,
   and tracks at other rates go through rubato.
3. **Gapless.** *(done; AAC in MP4 keeps ~23 ms of encoder delay because Symphonia ignores the edit list)* Decode the next queue item ahead of time and splice it into
   the same buffer at the exact sample, honouring encoder delay and padding
   (LAME/iTunSMPB, Opus pre-skip). One resampler carries on across tracks
   that share a sample rate, so even resampled tracks join seamlessly; a rate
   change flushes it at the boundary. Test: two halves of one sine
   wave played back to back show no discontinuity.
4. **More decoders.** *(done; the order is not saved across restarts until milestone 6)* The libopus plugin, then the FFmpeg plugin. Choosing
   and falling back between plugins, the order setting, and a per-file
   reason when nothing can play it ("needs FFmpeg").
5. **Library scan.** *(done. Measured on an 8,267-track library on a USB
   hard drive through NTFS-3G: first scan 7 minutes, disk-bound at ~50 ms a
   file, and parallel reads didn't help; unchanged rescan 0.5 s; playback
   doesn't underrun while hashing.)* `library` walks the configured folders, reads tags with
   lofty, and stores tracks/albums/artists with their identity keys in SQLite
   (rusqlite with its bundled SQLite, FTS5 for search). Rescans are
   incremental by path, size and mtime; `notify` picks up changes while
   running; audio hashes fill in in the background. Embedded and folder
   artwork (`cover.jpg`, `folder.png`…) is extracted once into a cache with
   thumbnails. The resolver now matches references to library tracks by
   identity key. The library-owner rule for desktop + headless lands here.
   Targets: 50k tracks scanned in under 2 minutes on an SSD (hashing
   excluded), unchanged rescans in seconds.
6. **Library in the UI.** *(done)* The demo library goes (it stays as the
   `dev-library` stress-test generator). Track lists and the album grid
   fetch windows of rows from the server, with sorting, grouping and search
   done in SQL, so 50k tracks never cross the wire at once. Settings get a
   Library section: folders (native picker under Tauri, a path field in a
   browser), rescan, scan and hashing progress, decoder order. Album art
   replaces the placeholder gradients.
7. **OS media controls.** *(done; verified on Linux/MPRIS, Windows and macOS only compile in CI)* souvlaki in the desktop and headless apps: MPRIS
   on Linux, SMTC on Windows, Now Playing on macOS, so media keys, the
   lock screen and desktop widgets show and control Motif.
8. **Hardening.** *(done. Measured: no underruns while a full scan or
   background hashing reads the same USB drive as playback; engine CPU 0.1%
   of a core idle, 0.5% paused, 0.8% playing FLAC resampled to 48 kHz. Not
   tested: unplugging a real output device.)*
   - Unreadable, missing or corrupt files are skipped with a visible reason.
   - A lost output device (headphones unplugged) pauses rather than
     erroring, and an output device picker is added.
   - CI installs ALSA headers for cpal on Linux and runs decode and gapless
     tests against small generated fixture files.
   - Performance budgets: playback stays glitch-free while scanning and
     hashing, and idle CPU stays under 1%.

### Deferred on purpose

Bit-perfect/exclusive output, sample-rate switching, native DSD, crossfade
and EQ (phase 9); ReplayGain (phase 3); CUE sheets and tracker/game/MIDI
formats (late in phase 1 if time allows, otherwise phase 10); tag editing
(phase 10); libsoxr (phase 9, rubato until then); AcoustID fingerprints as
an identity key (phase 10); measuring background hashing cost on phones
(phase 5).

## Phase 2 notes

*Done 2026-10-30: everything in the roadmap row (user themes, album-art
palettes, layout editing, per-device layouts, waveform seek bar, visualiser,
artwork). Phase 3 is next.*

### Waveform seek bar (2026-10-29, #16)

The library decodes a track's waveform when it is first asked for (the
playing track and the next two), 1000 RMS levels of a byte each, and caches
them by audio hash in `library.db`; nothing runs over the whole library.
Timed over `/ws` against a release `motif-headless` on a Ryzen 5 3600:

| File | First request | Cached |
|---|---|---|
| 4 min FLAC, 16-bit/44.1 kHz stereo | 142 ms | 1 ms |
| 1 hour FLAC, same format | 1.86 s | 1 ms |
| 4 min MP3 192 kbps (also hashed in the same decode) | 210 ms | 1 ms |

An answer is about 3.9 KB of JSON. The full seek bar shows the plain line
until it arrives. Formats the library's Symphonia decode can't read (those
the engine plays with libopus or FFmpeg) keep the plain line.

### Visualiser (#17, 2026-10-29)

**Choice: the engine computes spectrum bands** (option 1 in #17). While at
least one client subscribes (`{"id":…,"bands":true}`), the output callback
copies what it plays, before the volume, into a second lock-free ring buffer
(wait-free, no allocation, dropped if full). Every 33 ms the engine task runs
a 2048-point FFT (`realfft`, already built for rubato) over the latest
samples and publishes 32 log-spaced bands, 40 Hz–16 kHz, as bytes (0 = 60 dB
down, 255 = full scale) in `Event::Bands`. The engine notices subscribers on
its existing 100 ms tick; without any, the tap is off and nothing extra runs.
The `visualiser` widget draws bars on a canvas as frames arrive, and
subscribes only while playing, on screen and in a visible window. MilkDrop
(raw PCM) is a possible later bonus.

Measured with a release `motif-headless` (volume 0) and WebKitGTK 2.52.6
MiniBrowser, X11, Ryzen 12 threads, RTX 3060, a 300×120 widget:

| | Cost |
|---|---|
| Engine CPU (tap, FFT, JSON, WebSocket) | +0.4% of a core (0.75% → 1.2% while playing) |
| Engine CPU, unsubscribed | unchanged; no frames sent after unsubscribing |
| Bandwidth | 30.3 frames/s × 116 B = 3.5 KiB/s |
| WebKit, CPU rendering (default on NVIDIA) | +5% of a core (2.0–2.5% → 6.6–7.5%): ~1.2% receiving frames, ~3.7% painting |
| WebKit, GPU rendering (desktop shell's SHM mode) | +9% (2.7% → 12%) |
| WebKit, paused | 0.1% |

Latency: bands describe audio as the callback hands it to the device, and
reach the client 0–33 ms later (half a tick on average; loopback WebSocket
under 1 ms), then wait up to a display frame. The device plays it about
32 ms after the callback (cpal timestamps, 512-frame callbacks through
PipeWire), so pictures land within roughly ±20 ms of the sound, on average
slightly early. That is inside what viewers notice (lip-sync guidance allows
~45 ms early, ~125 ms late). Remote clients would add their network delay.

Painting is the main cost and scales with the frame rate (each frame
recomposites the window); if that matters on slow machines, draw fewer
frames.
