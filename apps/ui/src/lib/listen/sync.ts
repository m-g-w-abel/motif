/**
 * The maths of listening along in a browser (#335), as the app's engine does it (crates/server listen.rs,
 * crates/engine follow.rs): the host's clock from pings, where the host is in the song, where this page's
 * audio is, and how to steer it there. Times are µs; song positions are frames at Opus's 48 kHz.
 */
import type { ListenNow } from '../protocol/ListenNow';

/** Opus decodes at 48 kHz, whatever went in. */
export const RATE = 48_000;
/** Pings kept, and the quickest trusted (as listen.rs). */
const SAMPLES = 40;
const BEST = 5;

/** The offset between the host's clock and this page's (`performance.now()`), from pings. */
export class Clock {
  /** Round trip and offset of each, newest last. */
  #samples: [number, number][] = [];

  /** A ping sent at `sent` and answered at `back` (this clock), which the host's clock answered at `there`. */
  add(sent: number, there: number, back: number) {
    const trip = back - sent;
    if (trip < 0) return;
    // Halfway there, if the way is as long both ways.
    this.#samples.push([trip, there - (sent + trip / 2)]);
    if (this.#samples.length > SAMPLES) this.#samples.shift();
  }

  /** How far the host's clock is ahead of this one: the median of the quickest answers, which waited least. */
  offset(): number | null {
    if (this.#samples.length < BEST) return null;
    const quickest = [...this.#samples].sort((a, b) => a[0] - b[0]).slice(0, BEST);
    return quickest.map(([, offset]) => offset).sort((a, b) => a - b)[BEST >> 1];
  }
}

/** Where the host is in its song (µs) at `guestUs` on this page's clock, the host's being `offsetUs` ahead. */
export function hostAt(now: ListenNow, guestUs: number, offsetUs: number): number {
  return now.playing ? now.position_us + (guestUs + offsetUs - now.at_us) : now.position_us;
}

/** Readings of the audio clock kept: a few seconds' worth, so its drift against this page's clock shows. */
const READINGS = 50;
/** Latencies kept, whose middle is taken: they jitter by a block or two. */
const LATENCIES = 15;

/** What WebKitGTK's output takes, which it doesn't say (it reports 0, #328): PipeWire's usual, like Chromium's. */
const UNKNOWN_LATENCY_S = 0.03;
/** An output timestamp taken further from now than this is wrong: WebKitGTK's runs ahead (0.7 s, #335) and drifts. */
const STAMP_SANE_MS = 100;

/** A reading of the audio output: its clock (`currentTime`) read at `perfMs`, its timestamp of what plays now, and its latencies. */
export type OutputReading = {
  contextS: number;
  perfMs: number;
  stamp: { contextTime: number; performanceTime: number };
  baseS: number;
  outputS: number;
};

/**
 * How long sound takes from the audio clock to the ear (s). The browser's timestamp of what plays now says it
 * best, where it is sane; else the base latency (the browser's own buffering, which `outputLatency` leaves out:
 * 21 ms in Chromium with the `playback` hint, more on phones) plus the output's (or a default where it says 0).
 */
export function heardAfterS(r: OutputReading): number {
  const late = r.perfMs - r.stamp.performanceTime;
  if (r.stamp.contextTime > 0 && Math.abs(late) < STAMP_SANE_MS) return r.contextS - r.stamp.contextTime - late / 1000;
  return r.baseS + (r.outputS > 0 ? r.outputS : UNKNOWN_LATENCY_S);
}

/**
 * How much sooner than the ear's moment sound must leave the audio clock (µs): {@link heardAfterS}, less the
 * manual offset (Output delay), which moves the sound later where positive.
 */
export function latencyUs(heardS: number, offsetMs: number): number {
  return Math.round(heardS * 1e6) - offsetMs * 1000;
}

/**
 * The audio output: its clock (`AudioContext.currentTime`, s) on this page's clock (µs), and how long it takes to be
 * heard. The audio clock moves in steps of what the device takes at once, so the reading taken soonest after a
 * step says best when it was.
 */
export class OutputClock {
  #gaps: number[] = [];
  #latencies: number[] = [];

  add(reading: OutputReading) {
    this.#gaps.push(reading.perfMs * 1000 - reading.contextS * 1e6);
    if (this.#gaps.length > READINGS) this.#gaps.shift();
    this.#latencies.push(heardAfterS(reading));
    if (this.#latencies.length > LATENCIES) this.#latencies.shift();
  }

  #gap = () => (this.#gaps.length ? Math.min(...this.#gaps) : null);

  /** When the audio clock is at `contextS`, on this page's clock. */
  perfUs(contextS: number): number | null {
    const gap = this.#gap();
    return gap === null ? null : contextS * 1e6 + gap;
  }

  /** The audio clock at `perfUs`. */
  contextS(perfUs: number): number | null {
    const gap = this.#gap();
    return gap === null ? null : (perfUs - gap) / 1e6;
  }

  /** How long sound takes from the audio clock to the ear (s): the middle of the latest readings. */
  heardAfterS(): number | null {
    if (!this.#latencies.length) return null;
    return [...this.#latencies].sort((a, b) => a - b)[this.#latencies.length >> 1];
  }
}

/** A message of the song's audio from the host (`ClientMessage::ListenAudio` in crates/protocol). */
export type AudioMessage =
  | { id: number; kind: 'start'; channels: number; preSkip: number; fromMs: number }
  | { id: number; kind: 'packets'; packets: { data: Uint8Array; frames: number }[] };

/** Reads an audio message; null if it isn't one. */
export function parseAudio(buffer: ArrayBuffer): AudioMessage | null {
  if (buffer.byteLength < 5) return null;
  const view = new DataView(buffer);
  const id = view.getUint32(0);
  const kind = view.getUint8(4);
  if (kind === 0) {
    if (buffer.byteLength < 12) return null;
    return { id, kind: 'start', channels: view.getUint8(5), preSkip: view.getUint16(6), fromMs: view.getUint32(8) };
  }
  if (kind !== 1) return null;
  const packets = [];
  for (let at = 5; at < buffer.byteLength; ) {
    if (at + 4 > buffer.byteLength) return null;
    const length = view.getUint16(at);
    const frames = view.getUint16(at + 2);
    const end = at + 4 + length;
    if (end > buffer.byteLength) return null;
    packets.push({ data: new Uint8Array(buffer, at + 4, length), frames });
    at = end;
  }
  return { id, kind: 'packets', packets };
}

/** The OpusHead the decoder needs as its `description` (RFC 7845 §5.1): one or two channels, no mapping table. */
export function opusHead(channels: number, preSkip: number): Uint8Array {
  const head = new Uint8Array(19);
  head.set(new TextEncoder().encode('OpusHead'));
  const view = new DataView(head.buffer);
  view.setUint8(8, 1);
  view.setUint8(9, channels);
  view.setUint16(10, preSkip, true);
  view.setUint32(12, RATE, true);
  return head;
}

/**
 * Where a decoder's output for a packet lands in the song: it ends where the packet does (`end`), whether or not
 * the decoder dropped the stream's pre-skip; whatever falls before the stream's start (`from`) is pre-skip that
 * the decoder left in (WebKit does, #328) and is `skip`ped.
 */
export function place(end: number, frames: number, from: number): { start: number; skip: number } {
  const start = end - frames;
  return { start, skip: Math.max(0, from - start) };
}

/** Out by more than this, it starts again at the right place instead of steering (as the engine, 200 ms). */
const SEEK_PAST = 0.2 * RATE;
/** Close enough to count as in step (#333's goal, 20 ms). */
const IN_STEP = 0.02 * RATE;
/** How long steering takes to make up what is off, and how much faster or slower it may play (the engine's ±0.5 %). */
const STEER_OVER_S = 2;
const MAX_STEER = 0.005;

export type Steer = { seek: true } | { seek: false; rate: number; sync: 'in_sync' | 'catching_up' };

/** What to do about being `ahead` frames ahead of the host (behind if negative). */
export function steer(ahead: number): Steer {
  if (Math.abs(ahead) > SEEK_PAST) return { seek: true };
  const change = Math.max(-MAX_STEER, Math.min(MAX_STEER, -ahead / (RATE * STEER_OVER_S)));
  return { seek: false, rate: 1 + change, sync: Math.abs(ahead) < IN_STEP ? 'in_sync' : 'catching_up' };
}
