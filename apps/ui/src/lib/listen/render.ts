/**
 * What the listen-along worklet plays (worklet.ts), apart from the Web Audio API so it can be tested: decoded
 * chunks of the song, each at its song position (48 kHz frames), played from a set position at a set output
 * frame, resampled to the output's rate and steered by `rate`. Where nothing came it plays silence and keeps time,
 * so late audio lands where it belongs.
 */
import { RATE } from './sync';

type Chunk = { start: number; channels: Float32Array[] };

/** What the page tells the player (worklet.ts, or the main thread's on pages without one). */
export type ToWorklet =
  | { type: 'chunk'; start: number; channels: Float32Array[] }
  | { type: 'seek'; position: number; frame: number }
  | { type: 'rate'; rate: number }
  | { type: 'stop' };
/** What the player tells the page: `position` plays at output `frame`. */
export type FromWorklet = { frame: number; position: number };

/** Does what the page says. */
export function handle(render: Render, message: ToWorklet) {
  if (message.type === 'chunk') render.chunk(message.start, message.channels);
  else if (message.type === 'seek') render.seek(message.position, message.frame);
  else if (message.type === 'rate') render.rate = message.rate;
  else render.stop();
}

export class Render {
  /** How much faster or slower than real time it plays, to catch up with the host. */
  rate = 1;
  /** The song position of the next output frame; null while stopped. */
  position: number | null = null;
  #chunks: Chunk[] = [];
  /** The output frame that plays `position`. */
  #at = 0;
  /** Song frames per output frame at `rate` 1. */
  #step: number;

  constructor(sampleRate: number) {
    this.#step = RATE / sampleRate;
  }

  get buffered() {
    return this.#chunks.length;
  }

  /** Decoded audio from song position `start`, one array per channel. */
  chunk(start: number, channels: Float32Array[]) {
    let i = this.#chunks.length;
    while (i > 0 && this.#chunks[i - 1].start > start) i--;
    this.#chunks.splice(i, 0, { start, channels });
  }

  /** Plays from song position `position` at output frame `frame` (or as if it had, if that went by). */
  seek(position: number, frame: number) {
    this.position = position;
    this.#at = frame;
  }

  stop() {
    this.position = null;
    this.#chunks = [];
  }

  /** Fills `out` (one array per output channel) from output frame `frame` on. */
  render(out: Float32Array[], frame: number) {
    for (const channel of out) channel.fill(0);
    if (this.position === null) return;
    const step = this.#step * this.rate;
    const wait = this.#at - frame;
    if (wait >= out[0].length) return;
    // Its frame went by: as if it had played since.
    if (wait < 0) this.position -= wait * step;
    this.#play(out, Math.max(0, wait), step);
    this.#at = frame + out[0].length;
  }

  #play(out: Float32Array[], first: number, step: number) {
    let position = this.position!;
    let i = 0;
    for (let n = first; n < out[0].length; n++, position += step) {
      const whole = Math.floor(position);
      // Chunks are in order and only move forwards: those behind are done.
      while (i < this.#chunks.length && this.#end(this.#chunks[i]) <= whole) i++;
      const chunk = this.#chunks[i];
      if (!chunk || chunk.start > whole) continue;
      const at = whole - chunk.start;
      const t = position - whole;
      const next = at + 1 < this.#length(chunk) ? null : this.#chunks[i + 1];
      for (let c = 0; c < out.length; c++) {
        const samples = chunk.channels[Math.min(c, chunk.channels.length - 1)];
        const a = samples[at];
        let b = a;
        if (t > 0) {
          if (!next) b = samples[at + 1] ?? a;
          else if (next.start === whole + 1) b = next.channels[Math.min(c, next.channels.length - 1)][0];
        }
        out[c][n] = a + (b - a) * t;
      }
    }
    this.position = position;
    // Let go of what has played.
    while (this.#chunks.length && this.#end(this.#chunks[0]) <= Math.floor(position)) this.#chunks.shift();
  }

  #length = (chunk: Chunk) => chunk.channels[0].length;
  #end = (chunk: Chunk) => chunk.start + this.#length(chunk);
}
