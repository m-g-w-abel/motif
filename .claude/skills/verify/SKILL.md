---
name: verify
description: Check a Motif change in the running app, the way a user would, without disturbing the user's own engine, desktop or phone. Use after any UI, playback or library change, before saying it works.
---

# Verify a change in the app

`scripts/check.sh` proves the code builds and its tests pass. This proves the
change works in the app. Do both before calling work done.

## Never touch the user's setup

- **Engine on 7700 is the user's.** Never play through it (that includes
  `?dev-play` in your own checks) and never change its settings. Use a test
  engine of your own, muted (below). Review links you hand the user may use
  `dev-play`; they choose to listen.
- **The desktop is in use.** No MiniBrowser window captures (`import -window`),
  no `wmctrl`: they froze the user's screen once. Look with the built-in browser
  pane, a headless browser, or `xvfb-run`; or ask the user to look in WebKit.
- **The phone is the user's daily player.** Never `adb shell monkey` (turns on
  auto-rotate); launch with `adb shell am start -n io.github.mgwabel.motif.dev/io.github.mgwabel.motif.MainActivity`.
  Don't change its volume or settings; if a check must, read the value first and
  put it back. Scripts over its DevTools act only on a separate test page (the
  dev server's, through `adb reverse`), never on the app's own page or storage,
  which hold the user's engines and tokens.
- **Close what you start** (engines, dev servers, headless browsers) when the
  check is done, by PID (`ss -ltnp`), never `pkill -f`. RAM runs out otherwise.

## 1. Start a muted test engine

```bash
cargo build -p headless
node scripts/test-engine.mjs 7722      # in the background; wait for "ready"
```

It generates a small FLAC library with covers (reused between runs), uses a
fresh data folder, mutes before anything plays, and leaves the first album
loaded and paused. In a worktree, `BIN=` can point at the main checkout's
`target/debug/motif-headless` when the change has no Rust in it.

## 2. Start a dev server against it

```bash
cd apps/ui && MOTIF_ENGINE=127.0.0.1:7722 npx vite --port 5182 --strictPort
```

Open it in the built-in browser pane. URL parameters set up a state without
clicking (`dev-view=`, `dev-settings=`, `dev-sheet=`, `dev-theme=`, `dev-layout=`
and more; `grep -rn "'dev-" apps/ui/src` lists them with their values). `?dev-library` swaps in
the generated demo library instead of the engine's.

## 3. Use the change like a user

- Exercise exactly what changed, at desktop size and with the pane's mobile
  preset (phone layout is ≤ 700 px).
- Try one thing that should fail or be refused, and see that it is.
- Read state with `get_page_text` / `read_page` / `javascript_tool` (computed
  styles, element boxes) rather than screenshots where you can; it's cheaper.
- When the pane is hidden, real drags time out: dispatch `PointerEvent`s from
  `javascript_tool` instead (stub `setPointerCapture`).

## 4. Extra checks by kind of change

| Change | Also run |
|---|---|
| Screen changes, animations, gestures | `node scripts/landing.mjs http://localhost:5182` (headless Chromium) |
| Phone transitions | `landing.mjs` / `jank.mjs` with `CDP=http://127.0.0.1:9333` (see the android skill) |
| Engine memory, scanning, art | `node scripts/soak.mjs [mode] [seconds]` |
| Linked engines | `node scripts/linked.mjs` |
| Listen-along / jam | `node scripts/listen.mjs` |
| Anything visual | WebKitGTK differs from Chromium: say what you could not check in WebKit, or ask the user to look |

## 5. Report

Say what you exercised, what you saw (output, values, or a screenshot), what
you could not check (WebKit, the phone, real audio), and stop the engine and
server you started.
