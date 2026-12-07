// Listen-along (#333): two muted test engines. A hosts a jam and plays three
// 25 s FLACs; B plays along ("Play here too"), its audio made to run 0.2 %
// fast (MOTIF_TEST_DRIFT, a device clock that is off). Both say what they
// hear and when, on the machine's wall clock (the `heard` query): how far B
// is from A, steady, and after a seek, a skip and a pause.
//
//   cargo build -p headless
//   node scripts/listen.mjs [motif-headless] [work dir] [drift]
//
// Needs ffmpeg. Ports 7751 (A) and 7752 (B), HTTP and iroh alike.
import os from "node:os";
import { spawn, execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const [bin = "target/debug/motif-headless", dir = path.join(os.tmpdir(), "motif-listen"), drift = "0.002"] =
  process.argv.slice(2);
const PORTS = { a: 7751, b: 7752 };
// Within this, after this long to settle after a jump.
const WITHIN_MS = 20;
const SETTLE_MS = 1500;
fs.rmSync(dir, { recursive: true, force: true });
const music = path.join(dir, "music");
fs.mkdirSync(music, { recursive: true });
const cover = path.join(dir, "cover.png");
execFileSync("ffmpeg", ["-loglevel", "error", "-f", "lavfi", "-i", "color=c=red:s=64x64", "-frames:v", "1", cover]);
for (let t = 1; t <= 3; t++) {
  execFileSync("ffmpeg", ["-loglevel", "error", "-f", "lavfi", "-i", `anoisesrc=d=25:a=0.3:s=${t}`,
    // A cover, which B shows for the song it plays along to.
    "-i", cover, "-map", "0", "-map", "1", "-c:v", "png", "-disposition:v", "attached_pic",
    "-c:a", "flac", "-metadata", `title=T${t}`, "-metadata", "artist=Host", "-metadata", "album=Host",
    "-metadata", `track=${t}`, path.join(music, `${t}.flac`)]);
}
const logs = { a: "", b: "" };
const engines = {};
for (const me of ["a", "b"]) {
  fs.mkdirSync(path.join(dir, me), { recursive: true });
  const engine = spawn(bin, [], {
    env: { ...process.env, MOTIF_ADDR: `127.0.0.1:${PORTS[me]}`, MOTIF_DATA_DIR: path.join(dir, me),
      MOTIF_UI_DIR: "/nonexistent", RUST_LOG: "info,server=debug,engine=debug",
      ...(me === "b" ? { MOTIF_TEST_DRIFT: drift } : {}) },
  });
  engine.stderr.on("data", (d) => (logs[me] += d));
  engine.stdout.on("data", (d) => (logs[me] += d));
  engines[me] = engine;
}
process.on("exit", () => Object.values(engines).forEach((e) => e.kill()));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
await sleep(1500);

async function open(me) {
  const ws = new WebSocket(`ws://127.0.0.1:${PORTS[me]}/ws`);
  const waiting = new Map();
  const s = { state: null, pairing: null };
  ws.onmessage = (e) => {
    const msg = JSON.parse(e.data);
    if (msg.id && waiting.has(msg.id)) { waiting.get(msg.id)(msg); waiting.delete(msg.id); }
    const m = msg.type === "event" ? msg.event : {};
    if (m.type === "state") s.state = m.state;
    if (m.type === "pairing") s.pairing = m.state;
  };
  let id = 0;
  const send = (key) => (body) => new Promise((r) => { const i = ++id; waiting.set(i, r); ws.send(JSON.stringify({ id: i, [key]: body })); });
  await new Promise((r, j) => { ws.onopen = r; ws.onerror = j; });
  const c = send("command");
  const ok = async (key, body) => {
    const reply = await send(key)(body);
    if (reply.error) throw new Error(`${JSON.stringify(body)}: ${reply.error}`);
    return reply.result;
  };
  return { get: () => s, q: (b) => ok("query", b), c: (b) => ok("command", b), p: (b) => ok("pairing", b), raw: c };
}
const until = async (what, f, ms = 20000) => {
  const end = Date.now() + ms;
  while (!(await f())) {
    if (Date.now() > end) throw new Error(`timed out: ${what}\nB log:\n${logs.b.slice(-3000)}\nA log:\n${logs.a.slice(-2000)}`);
    await sleep(100);
  }
};

const a = await open("a");
const b = await open("b");
await a.c({ type: "set_volume", volume: 0 });
await b.c({ type: "set_volume", volume: 0 });
// On this machine only: no relay.
await a.p({ type: "set_internet", allowed: false });
await b.p({ type: "set_internet", allowed: false });
await a.q({ type: "add_root", path: music });
let tracks;
await until("A's library", async () => {
  tracks = (await a.q({ type: "tracks", search: null, sort: [], filter: {}, offset: 0, limit: 10 }))?.tracks;
  return tracks?.length === 3;
}, 30000);
const refs = tracks.map((t) => t.track).sort((x, y) => (x.title < y.title ? -1 : 1));
await a.c({ type: "set_context", tracks: refs, start: 0, kind: "album", label: "Host" });
await a.c({ type: "play" });
await a.p({ type: "start_jam" });
let ticket;
await until("a ticket with addresses", () => {
  ticket = a.get().pairing?.jam?.session?.ticket;
  return ticket?.direct?.length > 0;
});
const t0 = Date.now();
await b.p({ type: "listen_along", ticket, name: "B", offset_ms: 0 });

// How far B is from A (ms, positive: B is late), from what each hears.
async function offset() {
  const [ha, hb] = await Promise.all([a.q({ type: "heard" }), b.q({ type: "heard" })]);
  const [x, y] = [ha.heard, hb.heard];
  if (!x || !y || x.track.title !== y.track.title || !x.playing || !y.playing) return null;
  // A's position when B's was read.
  const aThen = x.position_us + (y.wall_us - x.wall_us);
  return (aThen - y.position_us) / 1000;
}
async function measure(label, ms) {
  const seen = [];
  const end = Date.now() + ms;
  while (Date.now() < end) {
    const o = await offset();
    if (o === null) throw new Error(`${label}: not on the same song, or not playing`);
    seen.push(o);
    await sleep(50);
  }
  const abs = seen.map(Math.abs).sort((x, y) => x - y);
  const worst = abs[abs.length - 1];
  const mean = seen.reduce((s, o) => s + o, 0) / seen.length;
  console.log(`${label}: ${seen.length} samples, mean ${mean.toFixed(2)} ms, median |${abs[abs.length >> 1].toFixed(2)}|, worst |${worst.toFixed(2)}| ms`);
  return worst;
}
// How long after `since` B is within WITHIN_MS of A again.
async function settles(label, since) {
  const seen = [];
  await until(`${label}: in step`, async () => {
    const o = await offset();
    seen.push(o === null ? "-" : o.toFixed(1));
    if (seen.length > 30) seen.shift();
    return o !== null && Math.abs(o) < WITHIN_MS;
  }, 10000).catch(async (e) => {
    const [x, y] = await Promise.all([a.q({ type: "heard" }), b.q({ type: "heard" })]);
    throw new Error(`last offsets ${seen.join(" ")}\nA ${JSON.stringify(x)}\nB ${JSON.stringify(y)}\n${e.message}`);
  });
  console.log(`${label}: in step ${Date.now() - since} ms after`);
  await sleep(SETTLE_MS);
}

const failures = [];
const check = (label, worst) => { if (worst > WITHIN_MS) failures.push(`${label}: ${worst.toFixed(1)} ms`); };
await settles("joining", t0);
// B shows the host's details and cover for the song it plays along to.
const playing = (await b.q({ type: "heard" })).heard.track;
const found = await b.q({ type: "lookup", paths: [playing.id] });
const art = found.tracks?.[0]?.art;
const coverStatus = art ? (await fetch(`http://127.0.0.1:${PORTS.b}/art/${art}`)).status : null;
console.log(`B's ${playing.source} song: details ${found.tracks?.length ? "found" : "missing"}, cover ${art} → ${coverStatus}`);
if (coverStatus !== 200) failures.push(`B shows no cover (${art} → ${coverStatus})`);
console.log("latency reported:", (await b.q({ type: "heard" })).heard.latency_us / 1000, "ms on B");
check("steady", await measure(`steady, ${drift * 100} % drift`, 15000));

let at = Date.now();
await a.c({ type: "seek", position_ms: 15000 });
await settles("seek", at);
check("after seek", await measure("after seek", 3000));

at = Date.now();
await a.c({ type: "next" });
await until("B on T2", async () => (await b.q({ type: "heard" })).heard?.track.title === "T2");
await settles("skip", at);
check("after skip", await measure("after skip", 3000));

await a.c({ type: "pause" });
await until("B paused", async () => (await b.q({ type: "heard" })).heard?.playing === false);
console.log("B paused with A");
await sleep(2000);
at = Date.now();
await a.c({ type: "play" });
await settles("resume", at);
check("after resume", await measure("after resume", 5000));

// Gapless into T3 at the end of T2 (A moves on by itself).
await until("T3 on both", async () => {
  const [x, y] = await Promise.all([a.q({ type: "heard" }), b.q({ type: "heard" })]);
  return x.heard?.track.title === "T3" && y.heard?.track.title === "T3";
}, 30000);
at = Date.now();
await settles("next song", at);
check("next song", await measure("next song", 3000));

const underruns = (logs.b.match(/audio underrun/g) || []).length;
if (process.env.SHOW) console.log(logs.b.split("\n").filter((l) => /underrun|start timed|listen/.test(l)).join("\n"));
console.log(`underrun warnings on B: ${underruns}`);
await b.p({ type: "stop_listening" });
if (failures.length) {
  console.log("FAILED:", failures.join("; "));
  process.exit(1);
}
console.log("ok");
process.exit(0);
