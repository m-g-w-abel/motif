/**
 * "Play here too" in a browser (#335): the guest's own connection to the host (engine.svelte.ts lends it) asks
 * the host's clock and what it plays, and the song as Opus (`ListenAudio`), which WebCodecs decodes a little
 * ahead into the worklet (worklet.ts). The worklet starts each song position at the output frame the host's
 * timeline says, and is steered by speed (sync.ts), as the app's engine plays along.
 *
 * WebCodecs and AudioWorklet need a secure context, which the host's own page on the LAN (plain HTTP) isn't: there
 * a WASM Opus decoder (`opus-decoder`, loaded only then) and a ScriptProcessorNode on the main thread stand in.
 */
import type { ClientMessage } from '../protocol/ClientMessage';
import type { Listening } from '../protocol/Listening';
import type { ListenNow } from '../protocol/ListenNow';
import type { ListenStatus } from '../protocol/ListenStatus';
import type { PairingCommand } from '../protocol/PairingCommand';
import type { ServerMessage } from '../protocol/ServerMessage';
import { Clock, OutputClock, RATE, hostAt, latencyUs, opusHead, parseAudio, place, steer } from './sync';
import { Render, handle, type FromWorklet, type ToWorklet } from './render';
import type { OpusDecoder } from 'opus-decoder';
import workletUrl from './worklet.ts?worker&url';

/** The guest's connection to the host, while it is open. */
export interface HostLink {
  /** Sends a message with a fresh id; resolves once answered, rejects with the host's refusal. */
  ask(build: (id: number) => ClientMessage): Promise<void>;
  /** Sends a message whose answer comes as its own message (a clock ping). */
  post(build: (id: number) => ClientMessage): void;
}

/** Whether this browser can play along: Web Audio, and WebCodecs or WebAssembly to decode Opus. */
export const canPlayHere = () => typeof AudioContext !== 'undefined' && (typeof AudioDecoder !== 'undefined' || typeof WebAssembly !== 'undefined');

/** Clock pings: a burst to start with, then a few now and then (as listen.rs). */
const FIRST_PINGS = 40;
const PINGS = 5;
const PING_GAP_MS = 25;
const PINGS_EVERY_MS = 2000;
/** How often it checks where it is while playing along: as often as the worklet says. */
const TICK_MS = 100;
/** How far ahead of the ear a start is set, at least: for the decoder to get there. */
const LEAD_US = 400_000;
/** Decoded this far ahead of what plays. */
const AHEAD = 2 * RATE;
/** Decoded before where it starts, for the decoder to settle (Opus's recommended pre-roll, RFC 7845 §4.6). */
const PREROLL = 0.08 * RATE;
/** Packets the decoder may hold at once. */
const DECODING = 20;
/**
 * Frames the main thread renders at once without an AudioWorklet: 85 ms at 48 kHz, which rides out short stalls.
 * shortcut: a page busier than that (a long list rendering) still drops out; give the LAN page a secure context to avoid it.
 */
const MAIN_THREAD_FRAMES = 4096;

const now = () => performance.now() * 1000;

/** `?dev-mute` (dev builds): plays silently, and logs how in step it is, for tests that mustn't be heard. */
const testing = import.meta.env.DEV && typeof location !== 'undefined' && new URLSearchParams(location.search).has('dev-mute');

type Packet = { data: Uint8Array; end: number };
/** The song as the host sends it, from `from` (song frames) on. */
type Stream = { id: number; entry: number; file: number; from: number; preSkip: number; channels: number; packets: Packet[]; frames: number } | null;

/** Decodes one stream's packets, handing back each one's audio (a array per channel) and where it ends in the song. */
type Decoder = { decode(data: Uint8Array, end: number): void; queued(): number; close(): void };
type Decoded = (channels: Float32Array[], end: number) => void;

/** WebCodecs' decoder; the OpusHead says what the packets are. */
function webCodecs(stream: NonNullable<Stream>, out: Decoded, fail: (problem: string) => void): Decoder {
  const ends: number[] = [];
  const decoder = new AudioDecoder({
    output: (data) => {
      const end = ends.shift();
      const channels = [];
      for (let c = 0; c < data.numberOfChannels; c++) {
        const samples = new Float32Array(data.numberOfFrames);
        data.copyTo(samples, { planeIndex: c, format: 'f32-planar' });
        channels.push(samples);
      }
      data.close();
      if (end !== undefined) out(channels, end);
    },
    error: (e) => fail(e.message),
  });
  decoder.configure({ codec: 'opus', sampleRate: RATE, numberOfChannels: stream.channels, description: opusHead(stream.channels, stream.preSkip) });
  return {
    decode(data, end) {
      ends.push(end);
      decoder.decode(new EncodedAudioChunk({ type: 'key', timestamp: Math.round((end / RATE) * 1e6), data }));
    },
    queued: () => decoder.decodeQueueSize,
    close: () => decoder.state !== 'closed' && decoder.close(),
  };
}

/** The WASM decoder, for pages without WebCodecs. It keeps the pre-skip, which {@link place} trims as WebKit's. */
function wasm(Wasm: typeof OpusDecoder, stream: NonNullable<Stream>, out: Decoded): Decoder {
  const decoder = new Wasm({ channels: stream.channels });
  let ready = false;
  let closed = false;
  const waiting: [Uint8Array, number][] = [];
  const run = (data: Uint8Array, end: number) => {
    const decoded = decoder.decodeFrame(data);
    if (decoded.samplesDecoded) out(decoded.channelData, end);
  };
  void decoder.ready.then(() => {
    ready = true;
    if (!closed) for (const [data, end] of waiting.splice(0)) run(data, end);
  });
  return {
    decode: (data, end) => (ready ? run(data, end) : waiting.push([data, end])),
    queued: () => waiting.length,
    close() {
      closed = true;
      decoder.free();
    },
  };
}

export class BrowserListen {
  #link: HostLink | null = null;
  /** Playing along with this host, this much later; null while not. */
  #wanted: { host: string; offsetMs: number } | null = null;
  #paused = false;
  #status: ListenStatus = { type: 'joining' };
  #context: AudioContext | null = null;
  /** Hands the player (the worklet, or the main thread's) what to play. */
  #player: ((message: ToWorklet, transfer: Transferable[]) => void) | null = null;
  /** The WASM decoder, on pages without WebCodecs, once loaded. */
  #wasm: typeof OpusDecoder | null = null;
  #clock = new Clock();
  #output = new OutputClock();
  #now: ListenNow | null = null;
  #stream: Stream = null;
  #streamId = 0;
  /** Started at this song position and output frame; null until it is. */
  #started: { position: number; frame: number } | null = null;
  #told: FromWorklet | null = null;
  #decoder: Decoder | null = null;
  /** The next packet to decode. */
  #next = 0;
  #tick: ReturnType<typeof setInterval> | undefined;
  /** What `?dev-mute` last logged of how it goes. */
  #said = '';
  #pings: ReturnType<typeof setTimeout> | undefined;

  /** For `ListenAlong` (listenAlong.svelte.ts), as the app's commands. */
  invoke = async (cmd: string, args?: { command: PairingCommand } | { paused: boolean }): Promise<Listening | null> => {
    if (cmd === 'listen_along' && args && 'command' in args) {
      const command = args.command;
      if (command.type === 'listen_along') this.#start(command.ticket.engine_key, command.offset_ms);
      else if (command.type === 'stop_listening') this.#stop();
    } else if (cmd === 'pause_here' && args && 'paused' in args) {
      this.#paused = args.paused;
      this.#restart();
    }
    return this.#listening();
  };

  #listening(): Listening | null {
    if (!this.#wanted) return null;
    const status: ListenStatus = this.#paused ? { type: 'along', sync: 'paused_here' } : this.#status;
    return { host: this.#wanted.host, offset_ms: this.#wanted.offsetMs, status };
  }

  /** Called on a tap ("Play here too"): browsers start audio only then. */
  #start(host: string, offsetMs: number) {
    const again = this.#wanted?.host === host;
    this.#wanted = { host, offsetMs };
    if (!this.#context) {
      // 48 kHz where the browser lets it, as Opus decodes; WebKit may run at the device's rate anyway (#328).
      this.#context = new AudioContext({ sampleRate: RATE, latencyHint: 'playback' });
      // Its clock starts at 0: what the last one's said no longer holds.
      this.#output = new OutputClock();
      const context = this.#context;
      const gain = new GainNode(context, { gain: testing ? 0 : 1 });
      gain.connect(context.destination);
      const failed = (e: unknown) => (this.#status = { type: 'failed', problem: `can't play here: ${e}` });
      // Not a secure context: no AudioWorklet.
      if (!context.audioWorklet) this.#player = this.#mainThread(context, gain);
      else {
        void context.audioWorklet.addModule(workletUrl).then(() => {
          if (this.#context !== context) return;
          const node = new AudioWorkletNode(context, 'motif-listen', { numberOfInputs: 0, outputChannelCount: [2] });
          node.port.onmessage = ({ data }: MessageEvent<FromWorklet>) => (this.#told = data);
          node.connect(gain);
          this.#player = (message, transfer) => node.port.postMessage(message, transfer);
        }, failed);
      }
      if (typeof AudioDecoder === 'undefined' && !this.#wasm) {
        void import('opus-decoder').then((m) => (this.#wasm = m.OpusDecoder), failed);
      }
    }
    void this.#context.resume();
    this.#tick ??= setInterval(() => this.#follow(), TICK_MS);
    if (again) {
      // A new offset: in place at once.
      this.#restart();
      return;
    }
    this.#status = { type: 'joining' };
    this.#listen();
  }

  #stop() {
    if (this.#wanted && this.#link) void this.#link.ask((id) => ({ id, listen: false })).catch(() => {});
    this.#wanted = null;
    this.#paused = false;
    clearInterval(this.#tick);
    this.#tick = undefined;
    clearTimeout(this.#pings);
    this.#reset();
    void this.#context?.close();
    this.#context = null;
    this.#player = null;
  }

  /** Plays on the main thread, where there's no AudioWorklet (see {@link MAIN_THREAD_FRAMES}). */
  #mainThread(context: AudioContext, to: AudioNode) {
    const render = new Render(context.sampleRate);
    const node = context.createScriptProcessor(MAIN_THREAD_FRAMES, 0, 2);
    node.onaudioprocess = ({ outputBuffer, playbackTime }) => {
      const out = [outputBuffer.getChannelData(0), outputBuffer.getChannelData(1)];
      const frame = Math.round(playbackTime * context.sampleRate);
      render.render(out, frame);
      if (render.position !== null) this.#told = { frame: frame + out[0].length, position: render.position };
    };
    node.connect(to);
    return (message: ToWorklet) => handle(render, message);
  }

  /** The connection to the host is open: plays along over it if asked to. */
  attach(link: HostLink) {
    this.#link = link;
    if (this.#wanted) this.#listen();
  }

  /** The connection closed: the host forgot this guest listens. */
  detach() {
    this.#link = null;
    clearTimeout(this.#pings);
    this.#reset();
    this.#now = null;
  }

  /** Asks the host to say what plays, and its clock. */
  #listen() {
    const link = this.#link;
    if (!link) return;
    this.#clock = new Clock();
    this.#reset();
    link.ask((id) => ({ id, listen: true })).catch((e: Error) => (this.#status = { type: 'failed', problem: e.message }));
    clearTimeout(this.#pings);
    const ping = (left: number) => {
      link.post((id) => ({ id, clock: Math.round(now()) }));
      this.#pings = setTimeout(() => ping(left > 1 ? left - 1 : PINGS), left > 1 ? PING_GAP_MS : PINGS_EVERY_MS);
    };
    ping(FIRST_PINGS);
  }

  /** A message from the host: a clock answer or what plays. */
  heard(message: ServerMessage) {
    if (!this.#wanted) return;
    if (message.type === 'clock') this.#clock.add(message.clock, message.host_us, now());
    else if (message.type === 'event' && message.event.type === 'listen') {
      // A song that failed here: the next may not. (Seeks there are steered or started over by #follow.)
      if (this.#status.type === 'failed' && message.event.now?.entry !== this.#now?.entry) this.#status = { type: 'joining' };
      this.#now = message.event.now;
      this.#follow();
    }
  }

  /** Audio from the host. */
  audio(buffer: ArrayBuffer) {
    const message = parseAudio(buffer);
    const stream = this.#stream;
    if (!message || !stream || message.id !== stream.id) return;
    if (message.kind === 'start') {
      Object.assign(stream, { from: Math.round((message.fromMs * RATE) / 1000), preSkip: message.preSkip, channels: message.channels });
      return;
    }
    for (const { data, frames } of message.packets) {
      stream.frames += frames;
      stream.packets.push({ data, end: stream.from + stream.frames - stream.preSkip });
    }
  }

  /** Forgets the stream and what plays here. */
  #reset() {
    this.#stream = null;
    this.#started = null;
    this.#told = null;
    this.#post({ type: 'stop' });
    this.#closeDecoder();
  }

  /** Starts again where the host is (after a pause here, or a new offset). */
  #restart() {
    this.#started = null;
    this.#post({ type: 'stop' });
    this.#follow();
  }

  #post(message: ToWorklet, transfer: Transferable[] = []) {
    this.#player?.(message, transfer);
  }

  /** Follows the host: asks for its song, starts it in step, steers, decodes ahead. */
  #follow() {
    const context = this.#context;
    const playing = this.#now;
    const offset = this.#clock.offset();
    if (testing) {
      const said = `listen: ${JSON.stringify(this.#status)}, context ${context?.state}, player ${!!this.#player}, clock ${this.#clock.offset() !== null}`;
      if (said !== this.#said) console.info((this.#said = said));
    }
    if (!context || !this.#wanted || !this.#player) return;
    const stamp = context.getOutputTimestamp?.() ?? {};
    this.#output.add({
      contextS: context.currentTime,
      perfMs: performance.now(),
      stamp: { contextTime: stamp.contextTime ?? 0, performanceTime: stamp.performanceTime ?? 0 },
      baseS: context.baseLatency ?? 0,
      outputS: context.outputLatency ?? 0,
    });
    if (offset === null || this.#status.type === 'failed') return;
    if (!playing || !playing.playing || this.#paused) {
      // Nothing to be out of step with.
      if (this.#started) this.#restart();
      this.#status = { type: 'along', sync: 'in_sync' };
      return;
    }
    if (playing.file === null) {
      // As app guests say (listen.rs); the next song may be sent.
      this.#status = { type: 'failed', problem: "the host plays a song it can't send" };
      return;
    }
    const latency = latencyUs(this.#output.heardAfterS() ?? 0, this.#wanted.offsetMs);
    const stream = this.#stream;
    if (!stream || stream.entry !== playing.entry || stream.file !== playing.file) {
      this.#ask(playing, hostAt(playing, now(), offset));
      return;
    }
    if (!this.#started) {
      this.#begin(context, playing, offset, latency, stream);
      return;
    }
    const told = this.#told;
    if (told && told.frame > this.#started.frame) {
      const heard = this.#output.perfUs(told.frame / context.sampleRate);
      if (heard !== null) {
        const ahead = told.position - (hostAt(playing, heard + latency, offset) * RATE) / 1e6;
        const s = steer(ahead);
        if (s.seek) {
          this.#restart();
          return;
        }
        this.#post({ type: 'rate', rate: s.rate });
        this.#status = { type: 'along', sync: s.sync };
        if (testing) console.info(`listen: ${((ahead / RATE) * 1000).toFixed(2)} ms ahead, rate ${s.rate.toFixed(5)}, latency ${latency / 1000} ms, ${context.sampleRate} Hz`);
      }
    }
    this.#decode(stream, (told?.position ?? this.#started.position) + AHEAD);
  }

  /** Asks the host for its song from `fromUs` (the song plays from where the host is). */
  #ask(playing: ListenNow, fromUs: number) {
    const link = this.#link;
    if (!link || playing.file === null) return;
    this.#reset();
    const file = playing.file;
    const from_ms = Math.max(0, Math.floor(fromUs / 1000));
    this.#status = { type: 'along', sync: 'buffering' };
    void link
      .ask((id) => {
        this.#stream = { id, entry: playing.entry, file, from: from_ms * (RATE / 1000), preSkip: 0, channels: 2, packets: [], frames: 0 };
        this.#streamId = id;
        return { id, file, from_ms };
      })
      .catch((e: Error) => {
        if (this.#stream?.id === this.#streamId) this.#status = { type: 'failed', problem: e.message };
      });
  }

  /** Starts playing in step: the song position the host plays a moment from now, at the output frame heard then. */
  #begin(context: AudioContext, playing: ListenNow, offset: number, latency: number, stream: NonNullable<Stream>) {
    const heard = now() + Math.max(LEAD_US, latency + 100_000);
    const position = Math.round((hostAt(playing, heard, offset) * RATE) / 1e6);
    // Asked from too late (it was seeked back): ask again from here.
    if (position < stream.from) return this.#ask(playing, (position / RATE) * 1e6);
    // The WASM decoder still loading.
    if (typeof AudioDecoder === 'undefined' && !this.#wasm) return;
    const last = stream.packets.at(-1)?.end ?? stream.from;
    if (last < position + PREROLL) return;
    const at = this.#output.contextS(heard - latency);
    if (at === null) return;
    const frame = Math.round(at * context.sampleRate);
    if (testing) console.info(`listen: start at ${(position / RATE).toFixed(3)} s, frame ${frame}, now ${Math.round(context.currentTime * context.sampleRate)}`);
    this.#post({ type: 'stop' });
    this.#post({ type: 'seek', position, frame });
    this.#post({ type: 'rate', rate: 1 });
    this.#started = { position, frame };
    this.#told = null;
    this.#openDecoder(stream);
    this.#next = Math.max(0, stream.packets.findIndex((p) => p.end > position - PREROLL));
    this.#decode(stream, position + AHEAD);
  }

  #openDecoder(stream: NonNullable<Stream>) {
    this.#closeDecoder();
    const out: Decoded = (channels, end) => {
      if (this.#stream !== stream) return;
      const { start, skip } = place(end, channels[0].length, stream.from);
      const kept = skip ? channels.map((c) => c.slice(skip)) : channels;
      if (kept[0].length) this.#post({ type: 'chunk', start: start + skip, channels: kept }, kept.map((c) => c.buffer));
    };
    const fail = (problem: string) => {
      this.#status = { type: 'failed', problem: `can't decode the song: ${problem}` };
      this.#decoder = null;
    };
    this.#decoder = this.#wasm ? wasm(this.#wasm, stream, out) : webCodecs(stream, out, fail);
  }

  #closeDecoder() {
    this.#decoder?.close();
    this.#decoder = null;
  }

  /** Hands the decoder packets up to song position `until`. */
  #decode(stream: NonNullable<Stream>, until: number) {
    const decoder = this.#decoder;
    if (!decoder) return;
    while (this.#next < stream.packets.length && decoder.queued() < DECODING) {
      const packet = stream.packets[this.#next];
      if (packet.end - RATE / 50 > until) return;
      decoder.decode(packet.data, packet.end);
      this.#next++;
    }
  }
}

export const browserListen = new BrowserListen();
