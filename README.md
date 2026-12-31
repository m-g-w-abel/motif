# Motif

A music player for collectors: it plays almost any audio file, runs on Linux,
Windows, macOS and Android, can be controlled from any other device, and needs
no account or central server.

Motif is built around a **headless Rust engine**. Every interface, including the
desktop app's own window, is a client of the same WebSocket protocol, so remote
control isn't an add-on: it's the normal code path.

```
┌──────────────────────────── engine (Rust) ────────────────────────────┐
│   decode → resample → output  │  library (SQLite)  │  queue / state   │
└──────────────▲──────────────────────▲─────────────────────▲───────────┘
               │  WebSocket + JSON, types generated from Rust (ts-rs)
   desktop window (Tauri)    web UI (served by engine)    Android / MPD clients
```

## Install (Android)

1. Open the [latest release](https://github.com/m-g-w-abel/motif/releases/latest)
   on the phone and download `motif-…-arm64.apk`. Optional: also
   `motif-ytdlp-addon-….apk`, which lets the phone play YouTube songs without a
   desktop.
2. Open each file; Android asks once to allow installs from your browser.
3. Updates: Motif asks once whether it may check for new versions. If you say
   yes, it asks GitHub once a day and shows a notice whose Download button
   fetches the new APK in your browser; install it the same way (your library
   and settings stay). Settings → About changes the choice or checks at once.
   Or let [Obtainium](https://github.com/ImranR98/Obtainium) watch
   `https://github.com/m-g-w-abel/motif` and offer each new release.
   The add-on's Python and QuickJS seldom change (yt-dlp updates by itself);
   Motif says when they have and downloads the new APK the same way.

Desktop builds aren't released yet; build them from source (below).

## What works today

**Playback**
- Decoder plugins chosen per file, with fallback: Symphonia (FLAC, MP3, AAC,
  ALAC, Vorbis, WAV…), libopus, and FFmpeg as an isolated process for
  everything else (WavPack, APE, DSD, WMA…).
- Sample-exact **gapless** playback: the next track is decoded ahead and joined
  at the exact sample, with encoder delay and padding trimmed (LAME, iTunSMPB,
  Opus pre-skip). A test plays two halves of one sine wave back to back and
  checks for no discontinuity.
- A lock-free ring buffer between the decode thread and the audio callback.
  The playhead comes from samples actually played, not a timer.
- ReplayGain, with loudness measured on demand for untagged files.
- A restarted engine comes back paused to the same queue, track and position.
- Shuffle is engine state, like repeat: it shuffles what hasn't played yet and
  turning it off returns to the list's order from the current track (also
  MPD's `random`).
- What plays keeps up with its source: tracks added to the playing playlist,
  album or library view (a scan, an edit) get played without restarting,
  shuffled or not, and removed ones drop out.

**Library**
- Incremental scanning into SQLite with FTS5 search, folder watching, artwork
  extraction and audio hashes, so a track keeps its identity when it moves.
- Sorting, grouping and search run in SQL. The UI fetches only the rows in
  view, so a 50,000-track library never crosses the wire at once.
- Saved playlists live in the engine's library, so every paired device sees
  the same ones. Entries find moved files by audio hash, and every edit is
  safe for a remote to retry.

**Interface** (Svelte 5)
- The music area is arranged by **[layout files](docs/LAYOUT.md)** (KDL):
  track tables, album-grouped lists, a cover gallery, artwork, queue and lyrics,
  placed in resizable splits. Layouts are editable by dragging, and new ones
  install by dropping a file on the window.
- **[Theme files](docs/THEMES.md)**, colour palettes taken from the album art,
  a waveform seek bar, and a spectrum visualiser fed by an FFT in the engine.
- Stars or hearts, as you prefer: rate songs from 1 to 5 stars or love them,
  kept by audio hash so they follow moved files; shown on rows, sortable, and
  hearts have a Favourites view.
- Synced, karaoke-style lyrics from embedded tags, `.lrc` sidecars or LRCLIB.
- A navigation of views: a Library home (All Songs, Albums, Playlists, Recently
  Played, Recently Added, Favourites) that is the left panel on desktop and the first
  screen on phones, with album pages opening above it and back to return.
  Albums, playlists and recent albums show as a cover grid, a name list or a
  list with covers, with columns, titles, artists and order remembered per
  device for each kind of view. Album and playlist pages (big cover, title,
  artist and year) and the song lists of All Songs and the recents do the
  same for songs: a numbered list, a list with covers or a grid, drawing only
  the rows in view even at 50,000 songs. Each page searches within itself,
  plays its songs in its order, and has a Select mode to play, queue or add
  several songs to a playlist at once, and on a playlist's page to drag its
  songs into order.
  A Search view (the phone bar's Search, a button in the desktop left panel)
  filters by songs, albums, artists, album artists, folders or playlists as
  you type; All leads with the best-matching artist and their albums, then
  other albums, then songs.
  Phones show one widget per view, a bottom bar (mini player, progress,
  Library / Search / Menu, the menu holding the engine switcher, Settings,
  the in-app [changelog](CHANGELOG.md) and Help, also in the desktop left panel),
  a full-screen now-playing sheet that steps by drag or handle between now
  playing, a half and a full reorderable queue, and lyrics, and touch
  gestures (swipe right to go back and left on the Library home to go forward, swipe a song left to queue it or out of
  the queue, swipe now playing down to close it), each remappable in Settings, which on a phone is a list of groups
  with a search. Screen changes animate: an album's cover and title fly from
  its tile to its page, now playing grows out of the bar with each part moving
  to its place, and swipes move what they act on with the finger. All of it
  runs on one small motion foundation ([docs/ANIMATION.md](docs/ANIMATION.md)):
  every transition is a function of progress that a clock plays or a finger
  drives, shared elements are declared in markup, and a browser check (run
  headless and on the phone) fails any element that doesn't land exactly
  where it belongs, screens and now playing alike, or anything that jumps
  under the finger or starts anywhere but where it was (short transform and
  opacity transitions, nothing running while idle).

**Remote control and integrations**
- Device pairing by QR code, using ed25519 device keys and scoped, revocable
  tokens (Full, Control playback, View only). Discovery over mDNS. Each
  engine has one name (its computer's, or the phone's model, until renamed)
  that every list shows, and renames reach the other devices when they meet.
  Pairing two apps is mutual: one step, and each can control the other, with
  the tokens kept by the engines beside their keys.
- Linked engines (your desktop and phone) reach each other over
  [iroh](https://iroh.computer) on their identity keys: end-to-end encrypted,
  directly or through a relay (public, or your own), with no account or
  lookup service. They remember each other's last addresses instead.
- Linked engines keep playlists, play history, favourites and ratings in
  step, even through a device in between: a hand-rolled op log in SQLite
  (plays a grow-only set, names and marks last-writer-wins on Lamport
  stamps, playlist order by fractional positions, deletes as tombstones),
  property-tested across three engines meeting in random orders.
- Linked engines share their catalogs both ways as owner-versioned deltas
  in the same SQLite tables, so search and sort cover every device; the
  same audio on several devices is one track (dedupe by audio hash). Songs
  not on this device carry a mark, dim while no device holding them is
  reachable, and one filter limits every list to this device.
- Songs held only by a linked engine play by streaming from it: the
  original on the LAN, as byte-range reads over iroh, so decoders seek in it
  as in a file and the next track still starts gaplessly. The current and
  next tracks are fetched whole into an on-disk cache (the range the decoder
  needs first, stale read-ahead dropped on a seek), so playback rides out a
  dropped link and a seek into what's fetched is a local read. Away from home, lossless and high-bitrate files come as
  Opus 256 (128 on a metered phone network), encoded live from the point
  played at over 100× real time; lossy files at or below that come as they
  are. All settable, Original included. Now Playing's file info shows what
  arrives (Opus marked transcoded), the engine and, off the LAN, whether
  direct or relayed, updated as that changes. A song whose device can't be
  reached stops playback with Retry (or is skipped, counted, if set).
- Streaming sources (phase 8, in progress) are built-in Rust sources behind
  one trait outside the engine. Settings → Sources turns each on or off
  and signs it in; sign-ins go to the OS keyring (the Android Keystore on
  phones), never a settings file. The first, a large video site's music
  catalogue, searches and looks up songs, albums and artists in Rust and
  plays through yt-dlp. A stream's address expires within hours, so it is found only
  when the song opens: the engine opens the next song while this one plays,
  and the song is fetched whole into a file at once, so after a long pause
  the next one still starts without a gap. Seeking reads from that file.
  Parts of music videos that aren't music (crowd-sourced segments) are
  skipped, a setting that is on by default, and left out of the song's time:
  the decoder plays and seeks in the song's own time, so the bar, the OS
  media controls and listening guests all see the shorter song. Pasted links
  from the video site skip them too.
- A playlist's link from the video site, pasted into search, shows its name
  and songs, and one button makes it a playlist in Motif: 468 songs are read
  in about 2 s, with no search per song, and the add-on isn't needed for it.
  Songs the site no longer plays are listed greyed out and left out. Adding
  the same link again only brings its new songs, and never undoes a rename, a
  new order or a removal. The playlist syncs to linked devices.
- A shared playlist's link from a big subscription service works too, though
  nothing of that service plays in Motif: each song is found in the library or
  on the sources, by title, artist and length, and shown as it is found (30 of
  31 songs of a real playlist in about 20 s). Songs with no match are listed
  and left out, but one found only at another length says so ("Found, but 5 s
  shorter") and can be listened to: the playlist is added with the exact matches only, or
  with all. The service's page lists 300 songs at most; Motif says so when
  a playlist is longer.
- yt-dlp is an optional add-on. It plays the video site's songs, and a link
  from any site it knows (video sites, mix and audio-sharing sites), pasted
  into search, plays at once. A recent system yt-dlp is used if there is
  one; otherwise Settings → Sources fetches Motif's own copy from yt-dlp's
  latest release, installed only if the release's checksums carry a good
  signature by yt-dlp's key pinned in Motif and the file matches them, with
  QuickJS-NG (about 2.5 MB, SHA-256s pinned) as its JavaScript runtime. It
  checks for updates at most once a day while it plays, at once when a song
  fails, and from "Update now". Android won't run a downloaded program, so
  on phones the add-on is a separate app (`apps/ytdlp-addon`, about 15 MB:
  Python 3.12 and QuickJS as native libraries) that Motif runs only if it
  is signed with Motif's own key; Motif keeps yt-dlp itself up to date the
  same way. A phone without it plays those songs, and looks up pasted
  links, through a linked computer, which encodes them to Opus for it.
- When the video site asks a device to prove it isn't a bot, songs say so
  in plain words, and Settings → Sources signs yt-dlp in: with a browser's
  own sign-in on a computer, a sign-in page on a phone, or an imported
  cookies.txt (only that site's cookies are kept, in the keyring, and
  passed to yt-dlp only for that site's pages, in a file only the user can
  read that goes when yt-dlp ends). Off until set.
- A song keeps every place it was found: its own file, downloaded copies,
  linked engines (on the LAN or over the internet) and each streaming source
  it matched, with quality, match score and when it was checked. Each time it
  plays, the resolver picks the best one reachable now, in an order set in
  Settings → Playback, capped on mobile data (lowest quality, or no
  streaming); a pinned source comes first, and a stream that fails to open
  falls back to the next. Matches, pins and "Wrong match" marks (which can
  be taken back, last word winning) are ops in the synced log, so no linked
  device searches again. A streamed song that is fetched whole (YouTube,
  pasted links, a media server's song with no gain of its own) has its
  loudness measured from that file, for a queued song before it starts; one
  read as it plays (a server's on mobile data) is measured the first time it
  plays through. Neither is fetched twice. A linked device's song comes with
  the loudness its owner measured.
- Search online finds songs, albums and artists that aren't in the library.
  Every song and album shown is one a source has: the sources answer first,
  then MusicBrainz finds and names more, each of its recordings looked for on
  every source by ISRC where it can, else artist and title within
  3 s (5 s for video sites), with MusicBrainz's artist aliases and an
  album-first fallback for game music. One MusicBrainz client paces every
  search to its one request a second, caches answers and waits out its 503s
  instead of taking them for "not found"; a setting stops every request.
  Rows stay put as results fill in, and covers (a source's own picture, else
  the Cover Art Archive's) come through the engine like library art, so
  phones and remotes never contact those sites themselves.
- A public web archive of audio is a source, live concert recordings above
  all, with no account: search online finds its items by title and artist
  (podcasts, audiobooks and radio collections left out), each opens as an
  album, and its songs play as the original lossless file where there is one,
  seeking by range requests, or the smallest file on mobile data set to the
  lowest quality. A concert's songs carry its date, and its recordings play
  only as themselves: one never stands in for the studio song of that name,
  unless pinned.
- Internet radio is a source too: the Radio view searches an open station
  directory and plays a station as an endless, unseekable stream decoded
  with Symphonia, read on a thread of its own so a connection gone silent
  times out and is joined again instead of stalling playback. The stream's
  own metadata (ICY) is taken out of the audio and names the playing song
  ("Artist - Song" on the station's album) wherever the song shows: the
  player, media controls, remote clients. With Search online on, a song's
  recording is looked up once per title change (MusicBrainz, the same shared,
  paced client search uses): its release's cover shows, and a station found
  to send "Title - Artist" is remembered and turned round. A favourite station is a streamed
  library song, so it syncs to linked engines like any other.
- Artist pages: an artist's name anywhere (song menus, album pages, Now
  Playing, search) opens their page: their music in the library, then, with
  search online on, a picture and description from Wikidata, their
  discography from MusicBrainz release groups (albums, singles and EPs,
  compilations, live, appears on; bootlegs, remixes and demos behind a
  button), each cover marked owned, partly owned (3/12), streamable or nowhere
  to play, and their popular songs on a source. Each section shows its first
  few, and its heading opens the rest. The artist is the one their
  songs' MusicBrainz tags name, else the one of that name; a name several
  artists share is asked once, and the pick syncs to linked engines. Artists
  MusicBrainz lacks get the sources' pages. A page seen before shows at once,
  and is looked up anew once it is three days old.
- Album pages for albums you don't own: a record from an artist's
  discography or from search online opens its MusicBrainz track list, each
  song marked as in your library, streamed by a source, or nowhere to play,
  with Play, Add to library (which says how many songs no source has) and
  Remove from library; an album you own part of opens there from its
  artist's page, the missing songs from a source. The edition shown is the one your files are
  tagged with, else the one most of its releases share (earliest first); a
  switch picks another (date, country, format, song count). Albums
  MusicBrainz lacks show a source's track list. Search online's albums show
  their cover.
- Self-hosted media servers are a source: add one in Settings → Sources by
  address and sign-in (the two common server APIs are told apart by asking),
  and its whole song list joins the library like a linked engine's catalog,
  marked with the server, refreshed hourly (an unchanged refresh writes
  nothing). The password is checked and dropped: only the token the server
  gives back goes to the keyring. A song the
  library already has (by MusicBrainz id, ISRC, or title, artist and
  duration) shows once and plays from the nearest copy; a server ranks
  between linked engines on the LAN and over the internet. Its files stream
  as they are, through range requests, so they seek. A song still to be
  measured fills a temporary file on the way, wherever you seek first; the
  last three are kept.
- Streamed songs join the library: a song added from search online is a
  library song without a file, marked with its source, and an ordinary
  synced change (an op in the log, with the source as its match), so it goes
  in playlists, favourites and ratings, scrobbles, and shows and plays on
  every linked engine. Adding a song offers its whole album, and a setting
  fills albums you own part of with their other songs, streamed and marked
  with their source, until you add them (only songs nothing plays are dimmed).
  Remove from library (a song's, a selection's or an album's menu) takes
  streamed songs out again and leaves files alone. A file of the song found later (scanned here, or on a
  linked engine) takes its place, with its favourite, rating, playlist
  entries and plays.
- **Save as file** keeps online songs and albums as real files in your music
  folder, from the sources that allow it (the public web archive so far):
  its best playable file, lossless where offered, with title, artist, album,
  track number, date and cover written in. It runs in the background, resumes
  after a lost connection and never overwrites a file; the saved file takes
  the streamed song's place with its rating, playlists and plays.
- A **Downloaded** group per device: playlists (following their edits),
  albums, artists (later albums too) and single songs from linked engines
  are downloaded to Music/Motif at the download quality (Opus 256 by
  default, written as Ogg Opus with its tags) or one of their own (where
  they overlap, the highest wins; changing it re-downloads in the background,
  the old copy playing until replaced), scanned in as the same track
  as the source (by audio hash) so they're never streamed, and deleted when
  no member needs them. Three songs download at once (the owner encodes each
  on its own core); interrupted downloads resume from the chunks on disk.
  Optionally (off by default) it also fills up to a size cap with the most
  played songs (synced play counts), swapping in new favourites as counts
  change; songs added by hand never count against the cap.
  Download / Remove download sits in the menus and select mode of songs,
  albums, artists and playlists; downloaded copies and members are marked,
  and the Downloaded view lists each member with how much of it is here.
  On Android downloads keep going with the app closed (a progress
  notification, a foreground service) and wait for Wi-Fi unless you allow
  mobile data.
- Away from home, the app controls a linked engine over the same link: it
  tries the LAN first, then tunnels the same WebSocket protocol over an
  iroh stream through a loopback proxy, with the same token and scopes
  (and only from the engine that token was paired with). The connection
  shows whether it goes over the LAN, the internet or a relay.
- A linked engine's covers and seek bar waveforms are fetched from the owner on
  first view (one more ALPN) and cached like local ones.
- **Jam as a guest**: open a host's jam link (or scan its QR on a phone), pick a
  name, and the app shows the host's now playing, its queue with who added
  what, and its library to search and browse read-only, with Add. Songs held on a
  host's other device that it can't reach now show dimmed and can't be added. Joining
  pairs and links nothing: on the LAN it posts the ticket's secret for a
  session token, away from home the app's engine dials the host over iroh
  and proves the secret on every stream. Approvals, vote to skip, kicks and
  the end of the jam all show.
- **Listen along**: a guest's "Play here too" makes its own engine play what
  the host plays, in step with it (within ~8 ms between engines): NTP-style
  clock pings on the host's monotonic audio clock, a start timed to the
  moment, then a PI controller nudging the resampler's speed within ±0.5 %,
  a hard seek past 200 ms. Pausing quiets only that device; Play rejoins the
  host live. An output delay per device (Settings → Playback) fixes outputs
  that misreport their latency, by ear. A song the host streams from another
  of its devices is passed on from the host's own copy of it; one it streams
  from a streaming source (which guests may search online, and add) is
  played from that source again for each guest and sent as Opus, under an id
  the host makes up for it, so guests never resolve streams themselves.
- **Browser guests on the LAN**: the jam link opens the host's own page, so a
  phone or laptop without Motif joins in its browser, adds songs and plays
  along too. The host encodes the song to Opus 256 as the browser asks and
  sends it over the guest's WebSocket; the page follows the host's timeline
  with the same clock maths, starts each position at the output frame it
  should be heard, and steers by resampling (in step within a few ms by its
  own measure, in Chromium and WebKit). It decodes with WebCodecs into an AudioWorklet where
  the page is a secure context; on the host's plain-HTTP LAN page, which
  isn't, a WASM Opus decoder and the main thread stand in.
- **Browser guests over the internet**: the jam link opens a static page (on
  GitHub Pages, or your own: Settings → Devices → Jam page) that carries
  iroh compiled to WASM. It dials the host through its relay (browsers have
  no UDP), proves the jam's secret on each stream and speaks plain HTTP and
  WebSocket over them, so the same UI, `/ws` and tokens work as on the LAN;
  a service worker hands covers in `<img src>` to the page, which fetches
  them over iroh. Joining took 0.3–0.5 s through the public relay, and
  playing along held within ±1 ms by the page's measure in Chromium and
  WebKit. The public relay carries about 1 Mbit/s per host, so relayed
  listeners get Opus 128 and past 5 of them the next is refused, with a
  hint to set an own relay, which takes 32. The page checks the host's
  protocol version and says which side is too old.
- **A phone hosts a jam**: the Android app starts one from its menu and hosts
  the queue only, not listen-along. Its link always points to the hosted
  page; app guests reach it over iroh. The phone opens the LAN at all (jams,
  paired devices) only on a Wi-Fi the user trusted (by name, asked at the
  first jam there), and only on that interface, so guests on the same Wi-Fi
  skip the relay and mobile-data addresses never reach a ticket; the native
  network callback closes it the moment the phone leaves, even locked, and
  LAN browser guests are offered the hosted link.
- **Browser remote over the internet**: a browser paired on the LAN gets a
  link (Settings → Devices → Away from home) to the same static page, with
  an iroh identity the engine derives for that pairing. The page dials the
  engine's remote-control protocol through its relay as that key, which the
  handshake admits only for remote control (no sync), and sends its token as
  on the LAN. Revoking the browser refuses the key.
- An **MPD server**, so existing MPD clients can drive Motif.
- Scrobbling to Last.fm, ListenBrainz and Libre.fm, with an offline queue.
- Discord Rich Presence, plus OS media controls (MPRIS, SMTC, macOS Now
  Playing).

**Android**: the same engine runs in-process behind the same UI,
with background playback that held up through 30 minutes of forced deep Doze.
The phone's volume keys and Motif's volume are the same control, whichever
device sets it; while the phone controls another engine, the keys set that
engine's volume, and (opt-in) its track and buttons show in the notification
and on the lock screen. It adds another engine by scanning that host's pairing
QR with the camera, or by picking it from the LAN and typing its code; a QR
scanned with the phone's own camera opens a page whose Open in Motif button
pairs in the app. It
behaves like a good Android audio app: calls and alarms
pause it until they end, another player pauses it for good, unplugging
headphones pauses it, and navigation prompts duck it without touching the
user's volume. System back closes the topmost menu, dialog or screen, steps the sheet back,
then goes back through the views, before it leaves the app. It says when a newer
release is out, if you let it check (GitHub, once a day, nothing about you sent). Any view (an album, a playlist, a
category) can be pinned to the home screen as a shortcut that opens it. The app's own
icon comes in white or black, picked in Settings.

## Engineering notes

Some of the measured results (details in [docs/PLAN.md](docs/PLAN.md)):

- **Webview performance.** The desktop window is WebKitGTK, which turns off GPU
  rendering on NVIDIA. Profiling at 50k tracks found three causes of dropped
  frames: blurred shadows on scrolling content, a progress clock that forced
  layout on every frame, and composited animations that stalled the GPU
  renderer. Fixing them took the album grid from 12 to 62 fps on CPU rendering
  and cut the cost of playback from 9–43% of a core to about 2%.
- **Engine cost.** 0.1% of a core idle and 0.8% playing resampled FLAC, with no
  underruns while a full library scan reads the same USB drive.
- **Phone library.** 20,000 tracks scan in under 7 minutes on a phone, and an
  unchanged rescan takes 5 s. Embedded covers are read from the tracks
  instead of copied, which took the artwork cache from 894 MB to 6 MB.
- **Visualiser latency.** Spectrum frames land within about ±20 ms of the
  sound, and the tap costs nothing when no client subscribes.
- **Shared types.** The Rust protocol types generate the TypeScript bindings,
  so the engine and UI can't drift apart.
- **Test-first logic.** The player state machine, parsers and protocol
  mappings are unit-tested through their public interfaces. Audio tests run
  against small generated fixture files.

## Roadmap

Next: more sources, and audiophile output (bit-perfect/exclusive, EQ, crossfade). The full plan is
in [docs/PLAN.md](docs/PLAN.md).

## Repository layout

| Path | What |
|---|---|
| `crates/protocol` | Wire types shared by the engine and every client; generates TypeScript |
| `crates/engine` | Playback engine: queue and transport state machine, decoding, audio output |
| `crates/library` | Folder scanning, tags, SQLite, artwork, waveforms |
| `crates/integrations` | OS media controls, scrobbling, Discord, lyrics |
| `crates/sources` | Streaming sources behind one trait; their settings, and sign-ins in the OS keyring |
| `crates/server` | WebSocket `/ws` endpoint, pairing, MPD, static web UI hosting |
| `crates/net` | iroh transport between linked engines (one ALPN per purpose) |
| `crates/weblink` | A browser page's iroh link to an engine (WASM), for the internet jam page |
| `apps/ui` | Svelte 5 UI used by the desktop window, Android and browsers |
| `apps/desktop` | Tauri 2 shell embedding the engine (desktop and Android) |
| `apps/headless` | Engine daemon without a window, for a NAS or Raspberry Pi |
| `apps/ytdlp-addon` | Android companion app holding Python and QuickJS for the yt-dlp add-on |

## Building

Prerequisites:
- Rust (stable, 1.90+) via [rustup](https://rustup.rs)
- Node.js 24+
- Optional: a recent [yt-dlp](https://github.com/yt-dlp/yt-dlp) (2025.11.12
  or newer) on `PATH`, with Deno or Node 22+; without one, Settings → Sources
  fetches Motif's own copy
- Linux: `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libasound2-dev`
  (see the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for other platforms)

```bash
npm install
```

Desktop app (starts Vite and the Tauri window):

```bash
npm run tauri dev
```

Installable release (Linux `.deb`, shows in the launcher; run it again to
update). Debug builds keep their data in `motif-dev` next to the installed
app's `motif`, so the two never share a library:

```bash
scripts/release.sh
```

Web UI against a headless engine, in two terminals:

```bash
cargo run -p headless
```

```bash
npm run dev
```

Then open http://localhost:5173. After `npm run build`, `cargo run -p headless`
serves the built UI itself at http://127.0.0.1:7700.

Checks (run before every commit):

```bash
cargo test --workspace
```

```bash
npm run check
```

```bash
npm test
```

`cargo test -p protocol` also regenerates the TypeScript protocol bindings.

### Releasing Android

Versions are `0.<phase>.<increment>` (the first release of phase 8 is
`v0.8.0`) until 1.0, which comes once the planned features are done. Pushing a
tag `vX.Y.Z` (the version in both `Cargo.toml` and
`apps/desktop/tauri.conf.json`) runs
`.github/workflows/release.yml`: it builds the signed arm64 APKs of Motif and
the add-on into a draft GitHub release, which you then publish. Run by hand
(Actions → Release → Run workflow), it only builds the chosen branch and keeps
the APKs with the run for a week, to try them before tagging. It signs with
the repository secrets `MOTIF_KEYSTORE_BASE64` (`base64 -w0` of the keystore),
`MOTIF_KEYSTORE_PASSWORD`, `MOTIF_KEY_ALIAS` and `MOTIF_KEY_PASSWORD`. A local
release build signs only if `MOTIF_KEYSTORE` and those three are set. Installed
apps look for updates in the latest published release (not a pre-release), so
keep the repository's name, the `vX.Y.Z` tags and the APK's name
`motif-X.Y.Z-arm64.apk` as they are (`apps/ui/src/lib/updates.svelte.ts`);
without that APK the notice opens the release page. The add-on's notice opens
`motif-ytdlp-addon-X.Y.Z.apk` of the running version's release, and shows only
when `youtubedlAndroid` in `apps/ytdlp-addon/gradle.properties` rose. Debug
builds install as `io.github.mgwabel.motif.dev`, next to the release app.

### The Android yt-dlp add-on

`apps/ytdlp-addon` is a second, code-free Android app: youtubedl-android's
prebuilt Python and QuickJS (fetched from Maven Central by the build, its
SHA-256 pinned), unpacked on install where Motif can run them. Motif uses it
only if both are signed with the same key: release builds of both sign with
the key `MOTIF_KEYSTORE` names (debug builds use the `.dev` ids, debug-signed).
Because those binaries are prebuilt, F-Droid can't build this add-on as it
stands (Motif itself doesn't need it).

```bash
cd apps/ytdlp-addon && ./gradlew assembleDebug
```

```bash
adb install -r apps/ytdlp-addon/app/build/outputs/apk/debug/app-debug.apk
```

### The jam page

Jam links open the static guest page at https://m-g-w-abel.github.io/motif/
(`jam.ts`, `JAM_PAGE`). It is the UI built with relative paths plus the iroh
client in WASM. Building it needs the `wasm32-unknown-unknown` Rust target,
wasm-bindgen-cli 0.2.129 and a clang that targets wasm (ring's C; the Android
NDK's is used, from `$NDK_HOME`):

```bash
cargo install wasm-bindgen-cli --version =0.2.129 --locked
```

```bash
scripts/build-web.sh
```

GitHub does that and publishes it (`.github/workflows/jam-page.yml`, to the
`gh-pages` branch that GitHub Pages serves) whenever master changes the page.
The page only works with hosts on its own protocol version, so a change of
that waits for the next published release, or for Actions → Jam page → Run
workflow.

To host your own copy, serve the contents of `apps/ui/dist-web` from any
static host that serves `jam.html` at `…/jam`, and set its address in
Settings → Devices → Jam page.

## Licence

GPL-3.0-or-later. See [LICENSE](LICENSE).

The bundled Allo typeface (`apps/ui/src/fonts`) is under the SIL Open Font License 1.1 (`OFL.txt`).
The letter in Motif's icon is the musical mezzo sign from Noto Music, under the same licence
(`apps/ui/public/icon.svg`, from which `node scripts/icons.mjs` makes every other icon).
