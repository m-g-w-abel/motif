# Changelog

New features and notable changes in Motif, newest first (bug fixes are left
out), grouped by phase of the plan. A release's version names its phase: 0.8.1 is
the second release of phase 8.

## Phase 8: Streaming

- **Download online songs**: Download now also works for songs, albums,
  artists and playlists from online sources that allow it (the public web
  archive so far), just as for those from your other devices. They play
  offline from tagged files in your download folder, and stream again when you
  remove the download.
- **Concert recordings from a public web archive**: Search online now finds
  live shows and other recordings a large public archive keeps for free, as
  albums to play or add to your library, lossless where it has them. Turn it
  off in Settings → Sources.
- **Playlists by link**: paste a playlist's link from the video site into
  search, look through its songs, and add it as a playlist of your own. Add the
  same link again later to get its new songs; your own changes stay.
- **Playlists from a streaming subscription**: a shared playlist's link from a
  big subscription service works too. Motif reads its songs and finds each one
  in your library or on your sources, says which it can't find, and adds the
  rest as a playlist. Where a source only has a song at another length, it says
  how far off that is and lets you listen to it. Add the exact matches only, or
  all matches. It can read the first 300 songs of a playlist.
- **Pick your app icon on Android**: Motif's new icon in white or black, in
  Settings → Interface → App icon.
- **Android releases**: signed APKs of Motif and its yt-dlp add-on on GitHub
  releases, installable next to a development build.
- **Update notice on Android**: if you say yes when Motif asks, it checks
  GitHub once a day and tells you when a newer version is out, with a
  Download button. Change it or check at once in Settings → About. It also
  tells you when the yt-dlp add-on needs a new version.
- **Media servers**: add your own self-hosted music server in Settings →
  Sources, and its songs join your library, marked with the server, with
  their covers. They play from the server unless you have the song nearer
  (a file, or a linked device on your network). The server's song list is
  fetched again every hour.
- **Internet radio**: a Radio entry in the Library finds stations from an
  open directory and plays them live. The song title the station sends shows
  as the song, with the station as its album, and changes as it does.
  With Search online on, the cover of that song shows (else the station's
  own picture, else a radio icon), and a station that sends "Title - Artist"
  is turned the right way round. Favourite stations are kept in your library
  and appear on your linked devices too. Settings → Sources turns it off.
- **Album pages for albums you don't have**: a record on an artist's page
  or an album found by Search online opens its track list, each song marked
  as in your library, streamable or nowhere to play. Play it, add it to
  your library (with its cover) or take it out again; an album you have part
  of shows its missing songs there too. It shows the edition your files are, else the usual one, and
  a switch picks another (a deluxe edition, a vinyl release…).
- **Artist pages**: tap an artist's name (in a song's menu, on an album's
  page, in Now Playing or in search) for their page: what you have of
  theirs, their picture and a short description, their whole discography
  in sections with each record marked as in your library, partly there
  (3/12), streamable or nowhere to play, and their popular songs. Bootlegs,
  remixes and demos wait behind "Show all". When several artists share a
  name, Motif asks which one once and remembers it on all your devices.
  With Search online off, the page shows your music only.
- **Skipped parts leave the song's time**: when the parts of a music video
  that aren't music are skipped, the song is as long as what plays: the bar
  starts at 0:00 and ends at the end, and the media controls and anyone
  listening along show the same. Links from the video site pasted into
  search skip them too.
- **Sign in for the video site's bot check**: when the video site asks
  this device to prove it isn't a bot, its songs say so, and Settings →
  Sources signs Motif in: with your browser's sign-in on a computer, a
  sign-in page on a phone, or an imported cookies.txt. Off until you set it;
  the sign-in goes only to that site.
- **Links from other sites**: paste a link from a video site, a mix site
  or an audio-sharing site into search and it plays, through the optional
  yt-dlp add-on. A computer uses its own yt-dlp if it has a recent one;
  otherwise Settings → Sources gets Motif's own copy, checked against
  yt-dlp's signature, which keeps itself up to date ("Update now" too). On
  a phone, the add-on is a separate app; without it, these songs play
  through a linked computer.
- **Settings → Sources**: where streaming sources are turned on and off and
  signed in to, each with whether it works or what it needs. Sign-ins are
  kept in your system's keyring, never in a settings file. The sources
  themselves come in the next updates.
- **The first streaming source**: a large video site's music catalogue.
  Its songs, albums and artists are searched and looked up by Motif itself;
  on a computer they play once a recent yt-dlp is installed (with Deno or
  Node), or with the yt-dlp add-on. The next song is fetched while this one plays, so it starts
  without a gap even after a long pause. The parts of music videos that
  aren't music are skipped (a setting in Settings → Sources, on by default).
- **Several sources per song**: a song plays from the best place that has
  it and can be reached now: this device, a linked device, then streaming
  sources. Change the order in Settings → Playback, and choose what mobile
  data streams (as usual, the lowest quality, or nothing). Sources… in a
  song's menu picks the source it always plays from, throws out a wrong
  match or takes that back, on every linked device at once.
- **Search online**: a button in search finds songs, albums and artists
  that aren't in your library, on MusicBrainz and your streaming sources,
  and shows what would play each song, with its cover. Turn it off in Settings → Sources,
  and nothing is asked online.
- **Streamed songs in your library**: Add to library on a song found online
  makes it one of your songs, marked with where it streams from, on every
  linked device: put it in playlists, love or rate it, and it scrobbles. A
  button then offers to add its whole album. Turn on Missing songs in
  Settings → Library and an album you have part of shows the rest too,
  marked with their source, to play or add.
- **Streamed songs in a jam**: guests search online through the host's
  streaming sources too, each result marked with where it would play from,
  and add what they find. Everyone playing along, in the app or a browser,
  hears streamed songs in step: the host sends them, so guests need no
  sources of their own.

## Phase 7: Jam

- **Join a jam**: open a jam link from a friend's Motif (or scan its QR code
  on your phone), pick a name, and add songs to their queue from their
  library. Your songs play in turn with everyone else's; the host may approve
  them first, let you vote to skip, or let you pause and skip. Joining
  doesn't pair your device, and Leave jam takes you back to your own music.
- **Play here too**: as a jam guest in the app, play the host's music on your
  own device as well, in step with it; the jam shows whether you're in sync.
  Pausing quiets only your device, and Play picks up where the host is. If
  your speakers sound early or late, set Settings → Playback → Output delay
  by ear. The host sees who listens along.
- **Join from a browser**: on the same network, friends without Motif open
  the jam link in their phone's or laptop's browser to join, add songs, and
  turn on Play here too to hear the jam in step on their own device.
- **Join from a browser anywhere**: the jam link now opens a web page that
  reaches the host over the internet, so friends away from home join, add
  songs and play along in their browser too. Up to 5 can play along through
  the public relay (at a lower quality); set your own relay for more. Settings
  → Devices → Jam page can point links at your own copy of the page.
- **Your browser, away from home**: a browser paired at home can control
  your Motif from anywhere. Make its link under Settings → Devices → Away
  from home, open it once, and bookmark the page it opens. Removing the
  browser from your devices cuts it off.
- **Host a jam from your phone**: start a jam from the phone menu and share
  its link or QR code. Friends join from the app or a browser, anywhere, and
  add songs while your phone plays; Play here too needs a computer as host.
- **Trusted Wi-Fi for your phone**: your phone opens to the local network
  only on Wi-Fi you trust. The first jam on a Wi-Fi asks (or Settings →
  Devices → Trust this Wi-Fi); there, friends join your jam directly, at full
  quality, and paired devices connect directly. Elsewhere, and on mobile
  data, everything goes over the internet, and a jam carries on when you
  leave. Settings → Devices lists the trusted networks, each removable.
- **See which songs can play in a jam**: guests now see the cloud mark on the
  host's songs kept on its other devices, dimmed while that device is off,
  and adding one says where it is. Album tiles show the cloud mark too.

## Phase 6: Sync

- **A new look for text**: Motif now uses Allo, a rounded variable typeface
  bundled with the app, so it looks the same on every device. Settings →
  Interface → Font still picks another.
- **Pairing goes both ways**: pairing two Motif apps once lets each control
  the other, and Remove ends both directions. Devices you had already paired
  stay paired, nothing to redo.
- **Download quality per playlist, album or song**: Download quality… in
  their menus (and per row in Downloaded) downloads them at a quality of
  their own, or Default to follow the setting. A song in several gets the
  highest; changing it downloads them again in the background, the old
  copies playing until the new ones land.
- **Faster downloads**: three songs download at once, each with its own
  progress ring.
- **Downloads in the background on Android**: downloads carry on with the
  app closed and the screen off, with a progress notification. They wait for
  Wi-Fi (a metered network pauses them, Wi-Fi resumes them) unless you turn
  on Download on mobile data in Settings → Library.
- **Keep your most played songs offline**: an optional setting (off by
  default) fills the Downloaded group up to a size you choose with your most
  played songs across your devices, swapping them as your listening changes.
  What you added yourself stays and never counts against the size.
- **Downloads for offline listening**: each device has a Downloaded group.
  Playlists (their edits follow), albums, artists (their later albums too)
  and songs added to it download from your other devices to Music/Motif, as
  Opus 256 kbps by default, and play from there; taking them out deletes the
  copies nothing else in the group needs. Choose Download in the menu of a
  song, album, artist or playlist (or in select mode); Downloaded in the
  Library lists what's in the group and how much of each is here, and
  Settings → Library picks the folder and quality.
- **Streams ride out a dropped connection**: a song streamed from a linked
  device, and the next one, are fetched whole to a cache on disk, so a short
  network drop no longer stops playback and seeking within what has arrived
  is instant. Cached songs are deleted once they're neither playing nor next.
- **Control your desktop from anywhere**: a phone (or another desktop) whose
  engine is linked keeps controlling it away from home, over the same
  encrypted link, with the same permissions as at home. The connection shows
  whether it goes over the LAN, the internet or a relay.
- **Covers and seek bar waveforms of your other devices' songs**: a song that is
  only on a linked device shows its real cover and waveform, fetched from that
  device the first time and kept here.
- **Songs on your other devices show up in your library**: a linked device's
  songs mix in with yours (the same song on both shows once), marked with a
  cloud and dimmed while that device can't be reached. The sort menu's "Only
  songs on this device" narrows songs, albums, artists and search to what's here.
- **Play songs from your other devices**: a song that is only on a linked
  device plays here, streamed from it in its original quality, with seeking
  and gapless albums. If that device can't be reached, playback stops on
  the song and says so, with Retry in place of Play; or, with Settings →
  Playback → Skip songs that can't be reached, skips past it and says how
  many were skipped.
- **Smaller streams away from home**: off your home network, lossless and
  high-bitrate songs from a linked device come as Opus 256 kbps (128 on a
  metered phone network) instead of the original; lossy songs at or below
  that come as they are. Settings → Devices sets both, and the quality for
  downloads, Original included. Now Playing shows which device a song
  streams from and what arrives, and away from home whether it comes over
  the internet or a relay.
- **Scrobbles from every device**: a device with a scrobbling account also
  sends the plays synced from your devices without one (up to 14 days old),
  each play once.
- **Playlists, history and ratings sync**: linked devices share playlists
  (names, songs, order), what you played (so Recently Played and play counts
  cover every device) and favourites and ratings. Changes made apart merge
  when they meet, a deleted playlist stays deleted, and a device in between
  passes changes on.
- **Swipe left to go forward**: on a phone, swiping left on the Library home
  reopens the view you just went back from, as many steps as you went back.
- **Linked devices reach each other anywhere**: a desktop and phone that sync
  connect over an end-to-end encrypted link, directly or through a relay, at
  home or away, with no account. Settings → Devices shows how each is reached,
  can use your own relay instead of the slow public ones, and can keep them to
  the same network.
- **Stars or hearts**: rate songs with stars (a rating column in the table, the
  now-playing sheet) or love them with a heart (a song's menu), as you choose
  in Settings → Interface; the other is hidden and nothing is lost by
  switching. Lists sort by it, hearts have a Favourites view in the Library,
  and both follow a file when it moves.

## Phase 5: Android

- **Long press selects**: on phones, a long press on a song, album or playlist
  starts select mode with it picked; taps then pick more. Albums and playlists
  act on all their songs in order. A long press no longer queues (swipe left
  still does), and on phones it never opens a menu.
- **Select bar in the player bar's place**: on phones, selecting fades the
  player bar into a select bar of the same size, with Play, Add to queue, Add
  to playlist and ⋮ where the Library, Search and menu buttons were.
- **Simpler Library home on phones**: Add folder and Rescan moved from the
  Library home's ⋮ menu to Settings → Library.
- **Cover colours pick background and accent separately**: the background
  comes from the colour covering most of the cover, the accent from its
  strongest other colour.
- **No back button at the top of phone screens**: go back with the system back
  button or by swiping right.
- **Animated screen changes**: views slide in and out, an album's or
  playlist's cover and title fly from its tile to its page and back, and
  swiping back moves the screen with your finger. Now playing grows out of the
  bar and steps between the queue and lyrics as one move you can drag and
  catch halfway; menus, dialogs and sheets rise from the bottom.
- **Search**: one field for the whole library, with filters for songs,
  albums, artists, album artists, folders and playlists. All shows the
  best-matching artist and their albums first, then other albums, then songs.
  Tap a folder to play it, or an artist to see their albums and songs.
- **Swipes** on touch screens: swipe right to go back, swipe a song left to
  add it to the queue (or, in the queue, to remove it), and swipe down anywhere
  on now playing to close it. Settings → Gestures remaps them.
- **Changelog and Help**: this changelog, in the menu on phones and the left
  panel on desktop, and Help, which opens the project's documentation online.
- The phone's now-playing sheet steps, by drag or its handle, between now
  playing, a half queue under the cover, a full reorderable queue, and lyrics.
- A shuffle button next to repeat, in the player and the bar.
- The same engine runs inside the Android app, with background playback that
  holds up through deep Doze, a notification and lock-screen controls.
- The phone's volume keys and Motif's volume are one control; while the phone
  controls another engine, the keys set that engine's volume.
- Calls, alarms, other players, unplugged headphones and navigation prompts
  pause or duck playback the way a good Android audio app should.
- Pair with another engine by scanning its QR code with the camera, or by
  picking it from the LAN and typing its code.
- System back closes the topmost menu, dialog, screen or sheet, then goes back
  through the views.
- A Library home (All Songs, Albums, Playlists, Recently Played, Recently
  Added), with album and playlist pages, per-view searching, and a Select mode
  to play, queue or add several songs at once.
- Albums, playlists and songs show as a grid, a list or a list with covers,
  remembered per device for each kind of view.
- Saved playlists live in the engine, so every paired device sees the same
  ones.
- Shuffle is engine state, and what plays keeps up with its source as tracks
  are added or removed.
- Phones get a bottom bar with a mini player and a menu, a full-screen
  now-playing sheet, and remappable touch gestures.
- Any view can be pinned to the phone's home screen as a shortcut.
- 20,000 tracks scan in under 7 minutes on a phone.

## Phase 4: remote control

- Pair devices by QR code, with device keys and scoped, revocable tokens (Full,
  Control playback, View only).
- Find engines on the LAN over mDNS, and switch between them.
- An MPD server, so existing MPD clients can drive Motif.

## Phase 3: cheap wins

- Synced, karaoke-style lyrics from embedded tags, `.lrc` sidecars or LRCLIB.
- Scrobbling to Last.fm, ListenBrainz and Libre.fm, with an offline queue.
- Discord Rich Presence.
- ReplayGain, with loudness measured on demand for untagged files.

## Phase 2: looks great

- Theme files, and colour palettes taken from the album art.
- Layouts are editable by dragging, and new layouts and themes install by
  dropping a file on the window.
- A waveform seek bar and a spectrum visualiser.
- Large webview performance fixes: the album grid went from 12 to 62 fps on CPU
  rendering.

## Phase 1: desktop player

- Local files play through decoder plugins (Symphonia, libopus, and FFmpeg for
  everything else) with sample-exact gapless playback.
- A library scanned from your folders into SQLite, with search, folder
  watching and artwork.
- A play queue that survives a restart, coming back paused at the same track
  and position.
- OS media controls (MPRIS, SMTC, macOS Now Playing).

## Phase 0: foundations

- A headless engine, a WebSocket protocol with generated TypeScript types, and
  a Svelte interface arranged by layout files.
