// A muted test engine for checking the UI: starts motif-headless on its own
// port and data folder with a small generated FLAC library (covers, several
// artists), mutes it before anything plays, and loads the first album paused
// (the now-playing sheet and scripts/landing.mjs need a track loaded). Runs
// until killed; run it in the background and wait for the "ready" line.
//
//   cargo build -p headless
//   node scripts/test-engine.mjs [port]      (default 7722)
//   MOTIF_ENGINE=127.0.0.1:7722 npx vite --port 5182 --strictPort   (in apps/ui)
//
// BIN overrides the binary (default target/debug/motif-headless); TEST_DIR the
// work folder (default $TMPDIR/motif-test-<port>; the library is reused, the
// data folder is fresh each run). Needs ffmpeg. Never point it at 7700.
import { spawn, execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const port = Number(process.argv[2] ?? 7722);
if (port === 7700) throw new Error("7700 is the user's own engine; pick another port");
const addr = `127.0.0.1:${port}`;
const bin = process.env.BIN ?? "target/debug/motif-headless";
const dir = process.env.TEST_DIR ?? path.join(os.tmpdir(), `motif-test-${port}`);
const lib = path.join(dir, "lib");
const ALBUMS = 12, TRACKS = 4;

if (!fs.existsSync(path.join(lib, `a${ALBUMS}`, `${TRACKS}.flac`))) {
  const ff = (...args) => execFileSync("ffmpeg", ["-loglevel", "error", "-y", ...args]);
  for (let a = 1; a <= ALBUMS; a++) {
    const album = path.join(lib, `a${a}`);
    fs.mkdirSync(album, { recursive: true });
    const cover = path.join(album, "cover.jpg");
    ff("-f", "lavfi", "-i", `mandelbrot=s=600x600:start_scale=${1 + a / 6}`, "-frames:v", "1", cover);
    for (let t = 1; t <= TRACKS; t++) {
      ff("-f", "lavfi", "-i", `sine=frequency=${200 + a * 20 + t * 5}:duration=30`, "-i", cover,
        "-map", "0", "-map", "1", "-c:a", "flac", "-disposition:v", "attached_pic",
        "-metadata", `title=Track ${t}`, "-metadata", `artist=Artist ${a % 4 + 1}`,
        "-metadata", `album=Album ${a}`, "-metadata", `track=${t}`, path.join(album, `${t}.flac`));
    }
  }
}

const data = path.join(dir, "data");
fs.rmSync(data, { recursive: true, force: true });
const engine = spawn(bin, [], {
  env: { ...process.env, MOTIF_ADDR: addr, MOTIF_DATA_DIR: data, MOTIF_UI_DIR: "/nonexistent", RUST_LOG: "warn" },
  stdio: "inherit",
});
const stop = () => engine.kill();
process.on("exit", stop);
process.on("SIGINT", () => process.exit());
process.on("SIGTERM", () => process.exit());
engine.on("exit", (code) => { console.error(`engine exited (${code})`); process.exit(1); });

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function open() {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(`ws://${addr}/ws`);
    let id = 0;
    const waiting = new Map(), status = [];
    ws.onmessage = (e) => {
      const m = JSON.parse(e.data);
      if (m.event?.status) status.forEach((f) => f(m.event.status));
      if (m.id && waiting.has(m.id)) { waiting.get(m.id)(m); waiting.delete(m.id); }
    };
    const send = (key) => (body) => new Promise((r) => { const i = ++id; waiting.set(i, r); ws.send(JSON.stringify({ id: i, [key]: body })); });
    ws.onopen = () => resolve({ status, q: send("query"), c: send("command") });
    ws.onerror = reject;
  });
}

let e;
for (let i = 0; !e; i++) {
  await sleep(300);
  e = await open().catch(() => { if (i > 40) throw new Error(`no engine at ${addr}`); });
}
// Muted first: the volume is saved in this data folder, never the user's.
await e.c({ type: "set_volume", volume: 0 });
await new Promise((done) => {
  e.status.push((s) => s.tracks >= ALBUMS * TRACKS && !s.scanning && done());
  e.q({ type: "add_root", path: lib });
});
const albums = (await e.q({ type: "albums", search: null, sort: [], offset: 0, limit: 100 })).result.albums;
await e.q({ type: "play_album", album: albums[0].key, sort: [] });
await sleep(500);
await e.c({ type: "pause" });
console.log(`ready: muted test engine on ${addr} (${ALBUMS * TRACKS} tracks, a track loaded, paused)`);
