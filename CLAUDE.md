# Motif

A music player for collectors: plays anything, desktop (Linux/Windows/macOS) and
Android, remote control, no central server. Architecture and roadmap:
[docs/PLAN.md](docs/PLAN.md). Layout file format: [docs/LAYOUT.md](docs/LAYOUT.md). Theme file format:
[docs/THEMES.md](docs/THEMES.md). How things move (animations, gestures):
[docs/ANIMATION.md](docs/ANIMATION.md). What a review looks for: [REVIEW.md](REVIEW.md).

Status: phases 1 (desktop player), 2 (looks great), 3 (cheap wins), 4 (remote control:
pairing, LAN, MPD), 5 (Android), 6 (P2P + sync) and 7 (jam / listen-along) are done; see the notes and
measurements in `docs/PLAN.md`. Phase 8 (streaming) is next. Local files play for real (decoder plugins → `pipeline.rs` →
cpal, in `crates/engine/src/audio/`), and the library (`crates/library`) is
scanned from the folders added in Settings. Data lives in the OS data
directory (`motif`; debug builds use `motif-dev`, so dev runs never touch the
installed app's library; `MOTIF_DATA_DIR` overrides both, handy for tests).

## Rules

- **Commit whenever a coherent, checked piece of work is done** (`scripts/check.sh`
  passes), with a clear message. Don't push without being asked.
- **The main branch is `master`**, not `main`.
- **Keep `README.md` current.** It's a showcase for people we're showing the
  project to (what works, notable engineering, how to build). When a change
  adds or finishes a user-visible feature or a phase, or moves a number it
  quotes, update the README in the same PR. Mention planned streaming sources
  only by their general kind, not by service name.
- **Keep `CHANGELOG.md` current.** An important new feature or system change
  adds a line to its newest section in the same PR; bug fixes and polish don't
  go in. The app bundles and shows it (Changelog in the phone menu and the left
  panel), so write for users, and name streaming sources only by their general kind.
- **The engine is playback-only.** Never put UI concerns (layouts, themes, view
  state, settings) into `crates/engine`, `crates/protocol` or `crates/server`.
  If something non-playback seems to belong there, explain why and ask first.
- **Layouts only arrange the desktop's All Songs view.** The left panel (the
  Library home) and player bar are fixed chrome, other views (`lib/views.svelte.ts`)
  show one widget each, and phones use no layouts; appearance lives in client-side settings. Widgets live in
  `apps/ui/src/lib/components/widgets/` and are reused everywhere (layouts and
  the now-playing sheet); layouts only place and configure them.
- **Reuse the shared components.** Before drawing something in the UI, look for
  what already draws it: songs are `SongList` rows, albums and playlists
  `AlbumCard` (`AlbumGrid` for a scrolling view of them), with covers in
  `Artwork`; touch goes through `gesture` (`lib/gestures.ts`), Select mode
  through `Picking` (`lib/picking.ts`), menus through `lib/menus.ts`. If the
  shared one doesn't fit, give it a prop or pull the part you need out of it
  for both to use; never copy its markup. A song or album must select, swipe,
  open its menu and look the same wherever it shows.
- Pin new dependencies to exact versions that are at least two weeks old.

## Writing code and tests

- Shape the data first, and make illegal states unrepresentable (enums and
  types over runtime checks). Commands and handlers should be safe to repeat:
  remote clients retry.
- Logic (state machines, parsers, protocol mappings) is test-first: write the
  failing test, see it fail, then make it pass. Visual changes are checked in
  WebKit instead (see Testing the UI).
- Test behaviour through the public interface. A test that would still pass if
  the function returned nothing or a default value proves nothing: fix it or
  delete it. Refactor only while tests pin the behaviour.
- Don't silence the compiler or linters (`#[allow]`, `@ts-ignore`,
  `svelte-ignore`); fix the cause, or explain in a comment why it can't be.
- Comments say why: a constraint, a measured number, a trap, what a quirk of
  WebKit or a device forces. Never what the code already says. A change that
  makes a comment wrong fixes or deletes it.

## Layout

| Path | What |
|---|---|
| `crates/protocol` | Wire types; `cargo test -p protocol` regenerates `apps/ui/src/lib/protocol/*.ts` (commit them; CI fails if stale) |
| `crates/engine` | Queue and transport state machine (`player.rs` is pure and unit-tested) |
| `crates/library` | Library: scan, tags, SQLite (`db.rs` holds sort orders and migrations), artwork, waveforms |
| `crates/integrations` | OS media controls |
| `crates/server` | WebSocket `/ws` + static UI hosting; `pairing.rs` (engine identity, paired devices, scoped tokens; loopback needs none) |
| `crates/weblink` | The internet jam page's iroh client (wasm only); `scripts/build-web.sh` builds the page into `apps/ui/dist-web` |
| `apps/desktop` | Tauri 2 shell embedding engine + server (binary `motif`) |
| `apps/headless` | Engine without a window on `127.0.0.1:7700` (binary `motif-headless`) |
| `apps/ytdlp-addon` | Android companion app with Python + QuickJS for the yt-dlp add-on (#382); `./gradlew assembleDebug` there |
| `apps/ui` | Svelte 5 + Vite SPA (no SvelteKit). `lib/layout/` parser, presets and store; `lib/themes.ts` (built-ins), `lib/themeFile.ts` + `lib/userThemes.svelte.ts` (user themes); `lib/sort.svelte.ts`; `lib/settings.svelte.ts` |

## Commands

```bash
npm install
npm run tauri dev          # desktop app with hot reload
scripts/release.sh         # release .deb of this checkout, installed with apt (--no-install: build only)
cargo run -p headless      # engine for browser testing; then `npm run dev`, open :5173
scripts/check.sh           # every check (svelte-check, vitest, fmt, clippy, cargo test, protocol bindings)
```

Android builds, the phone, logcat and its WebView DevTools: the `android`
skill (`.claude/skills/android/`). Checking a change in the running app (muted
test engine via `scripts/test-engine.mjs`, dev server, browser checks,
`landing.mjs`, `soak.mjs` and the other scripts): the `verify` skill. Run
`scripts/check.sh` and the verify steps before saying work is done. GitHub CI
runs the same script on every PR (the Rust part only when Rust changed, and only
on Linux; Windows and macOS after merging), but the verify steps only happen locally.
In a new git worktree, run `scripts/seed-build.sh` before the first build: it
copies the main checkout's compiled dependencies (never share one build folder
between checkouts; cargo would mix their workspace crates). Add `--android` only in
a worktree that builds APKs.
`scripts/prune-builds.sh` (run weekly by a user systemd timer) deletes the build
folders of removed worktrees, cleans our own crates in the rest, and rebuilds the
main checkout's debug build from scratch so seeds stay lean; never delete
single build files by age instead (it breaks build-script outputs).
Never use `pkill -f` or `pgrep -f` (the pattern matches the shell running it;
a hook refuses them): kill by PID from `ss -ltnp` or `/proc/<pid>/cmdline`, and
wait on builds by running them in the background.

## Testing the UI

- The desktop window is **WebKitGTK**, not Chromium, and they differ, so
  visual changes need a WebKit look too (the verify skill says how without
  disturbing the user's desktop).
- Dev builds read URL parameters to set up a state without clicking
  (`dev-view=`, `dev-settings=`, `dev-sheet=`, `dev-theme=`, `dev-layout=`,
  `dev-play=`, `dev-scrub=` and more; `dev-view=release:<artist>|<title>` opens an
  album online; `grep -rn "'dev-" apps/ui/src` lists them). `?dev-library` shows the
  generated demo library; `?dev-stress&dev-library=50000` runs the webview
  stress test (results in `docs/PLAN.md`).
- Performance rules from that test: nothing may run every frame while idle
  (update on a timer only as often as the change is visible, and move things
  with `transform`); no long-running CSS/Web Animations, which stall
  WebKitGTK's GPU renderer for seconds; no
  blurred `box-shadow`/`filter` on things that scroll or sit over scrolling
  content; render only the rows in view. WebKitGTK may draw on the CPU (it
  does on NVIDIA unless the desktop shell's GPU workaround applies), so check
  performance there too.
- Avoid native `<input type="range">` (renders differently in WebKit); use
  `components/Slider.svelte`.
- Vite injects component CSS from JS in dev (`emitCss` only for builds)
  because WebKit's module cache otherwise loses styles across dev-server
  restarts. Don't revert that.
- Phone layout is anything at or below 700px wide: the left panel goes, the
  Library home and each view fill the music area (one widget each, no
  layouts), the now-playing sheet goes full screen.
