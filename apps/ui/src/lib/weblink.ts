/**
 * The guest page on a static host (GitHub Pages, #336) reaches the jam's host over iroh, in WASM
 * (`crates/weblink`, built into the page's `weblink/` by `scripts/build-web.sh`): each bi stream carries
 * plain HTTP, as the tunnel does, so the same `/ws`, `/jam` and artwork work. This speaks HTTP/1.0 and
 * WebSocket over the streams; covers go through `public/link-worker.js`, as `<img src>` can't use a stream.
 */
import type { Away } from './protocol/Away';
import type { JamTicket } from './protocol/JamTicket';

/** `crates/weblink`'s exports. */
interface Stream {
  write(data: Uint8Array): Promise<void>;
  read(): Promise<Uint8Array | undefined>;
  close(): void;
}
interface Link {
  open(): Promise<Stream>;
  closed(): string | undefined;
  close(): Promise<void>;
}
interface Module {
  default(): Promise<unknown>;
  Link: { dial(key: string, relay: string, secret: string, identity: string): Promise<Link>; remote(key: string, relay: string, identity: string): Promise<Link> };
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();

const IDENTITY_KEY = 'motif.jam-identity';

/**
 * This browser's iroh secret (hex), made on first use and kept, so the host knows it again: Block holds, and
 * it is one known guest. Clearing site data makes a new one.
 */
export function guestIdentity(storage: Pick<Storage, 'getItem' | 'setItem'>): string {
  const saved = storage.getItem(IDENTITY_KEY);
  if (saved && /^[0-9a-f]{64}$/.test(saved)) return saved;
  const made = Array.from(crypto.getRandomValues(new Uint8Array(32)), (b) => b.toString(16).padStart(2, '0')).join('');
  storage.setItem(IDENTITY_KEY, made);
  return made;
}

/** An HTTP/1.0 request's head: the host answers once, then closes the stream, which ends the body. */
export function requestHead(method: string, path: string, headers: Record<string, string>, length: number): Uint8Array {
  const lines = [`${method} ${path} HTTP/1.0`, 'Host: motif', ...Object.entries(headers).map(([k, v]) => `${k}: ${v}`)];
  if (length) lines.push(`Content-Length: ${length}`);
  return encoder.encode(`${lines.join('\r\n')}\r\n\r\n`);
}

/** An answer's status and headers, and the bytes they take; null until all of them came. */
export function parseHead(bytes: Uint8Array): { status: number; headers: Headers; length: number } | null {
  let end = -1;
  for (let i = 0; i + 3 < bytes.length; i++) {
    if (bytes[i] === 13 && bytes[i + 1] === 10 && bytes[i + 2] === 13 && bytes[i + 3] === 10) {
      end = i;
      break;
    }
  }
  if (end < 0) return null;
  const [status, ...lines] = decoder.decode(bytes.subarray(0, end)).split('\r\n');
  const headers = new Headers();
  for (const line of lines) {
    const at = line.indexOf(':');
    if (at > 0) headers.append(line.slice(0, at).trim(), line.slice(at + 1).trim());
  }
  return { status: Number(status.split(' ')[1]), headers, length: end + 4 };
}

const join = (a: Uint8Array, b: Uint8Array) => {
  const all = new Uint8Array(a.length + b.length);
  all.set(a);
  all.set(b, a.length);
  return all;
};

/** A WebSocket frame as a client sends it: final, masked with `mask`. */
export function encodeFrame(opcode: number, payload: Uint8Array, mask: Uint8Array): Uint8Array {
  const n = payload.length;
  const size = n < 126 ? 2 : n < 65536 ? 4 : 10;
  const frame = new Uint8Array(size + 4 + n);
  frame[0] = 0x80 | opcode;
  if (n < 126) frame[1] = 0x80 | n;
  else if (n < 65536) {
    frame[1] = 0x80 | 126;
    new DataView(frame.buffer).setUint16(2, n);
  } else {
    frame[1] = 0x80 | 127;
    new DataView(frame.buffer).setBigUint64(2, BigInt(n));
  }
  frame.set(mask, size);
  for (let i = 0; i < n; i++) frame[size + 4 + i] = payload[i] ^ mask[i & 3];
  return frame;
}

export type Incoming = { kind: 'text'; data: string } | { kind: 'binary'; data: ArrayBuffer } | { kind: 'ping'; data: Uint8Array } | { kind: 'close'; code: number };

/** Reads the host's WebSocket frames from a stream's bytes, however they are split, into whole messages. */
export class FrameReader {
  #buffer = new Uint8Array(0);
  #parts: Uint8Array[] = [];
  #opcode = 0;

  push(bytes: Uint8Array): Incoming[] {
    this.#buffer = join(this.#buffer, bytes);
    const out: Incoming[] = [];
    for (;;) {
      const b = this.#buffer;
      if (b.length < 2) break;
      const view = new DataView(b.buffer, b.byteOffset, b.length);
      let n = b[1] & 0x7f;
      let at = 2;
      if (n === 126) {
        if (b.length < 4) break;
        n = view.getUint16(2);
        at = 4;
      } else if (n === 127) {
        if (b.length < 10) break;
        n = Number(view.getBigUint64(2));
        at = 10;
      }
      const masked = (b[1] & 0x80) !== 0;
      if (b.length < at + (masked ? 4 : 0) + n) break;
      const mask = masked ? b.slice(at, at + 4) : null;
      if (mask) at += 4;
      const payload = b.slice(at, at + n);
      if (mask) for (let i = 0; i < n; i++) payload[i] ^= mask[i & 3];
      this.#buffer = b.subarray(at + n);
      const fin = (b[0] & 0x80) !== 0;
      const opcode = b[0] & 0x0f;
      if (opcode === 8) out.push({ kind: 'close', code: n >= 2 ? (payload[0] << 8) | payload[1] : 1005 });
      else if (opcode === 9) out.push({ kind: 'ping', data: payload });
      else if (opcode === 10) continue;
      else {
        if (opcode !== 0) this.#opcode = opcode;
        this.#parts.push(payload);
        if (!fin) continue;
        const whole = this.#parts.reduce(join);
        this.#parts = [];
        out.push(this.#opcode === 1 ? { kind: 'text', data: decoder.decode(whole) } : { kind: 'binary', data: whole.buffer as ArrayBuffer });
      }
    }
    return out;
  }
}

/** Reads `stream` to its end, after `first`. */
async function readAll(stream: Stream, first: Uint8Array): Promise<Uint8Array> {
  let all = first;
  for (let chunk = await stream.read(); chunk; chunk = await stream.read()) all = join(all, chunk);
  return all;
}

/**
 * What the engine client uses of a WebSocket, which {@link LinkSocket} also is.
 * shortcut: no `addEventListener`, only the `on…` handlers engine.svelte.ts sets.
 */
export interface Socket {
  readonly readyState: number;
  binaryType: BinaryType;
  onopen: ((e: Event) => void) | null;
  onmessage: ((e: MessageEvent) => void) | null;
  onclose: ((e: CloseEvent) => void) | null;
  /** Called as bytes come, before a message is whole; a browser's own WebSocket never calls it. */
  onprogress?: (() => void) | null;
  send(data: string): void;
  close(): void;
}

/** A WebSocket to the host over one stream. */
class LinkSocket implements Socket {
  readyState: number = WebSocket.CONNECTING;
  binaryType: BinaryType = 'arraybuffer';
  onopen: ((e: Event) => void) | null = null;
  onmessage: ((e: MessageEvent) => void) | null = null;
  onclose: ((e: CloseEvent) => void) | null = null;
  onprogress: (() => void) | null = null;
  #stream: Stream | null = null;
  /** Writes go one at a time, in order. */
  #writing = Promise.resolve();

  constructor(link: Link, path: string) {
    void this.#run(link, path);
  }

  #write(opcode: number, payload: Uint8Array) {
    const stream = this.#stream;
    if (!stream) return;
    const frame = encodeFrame(opcode, payload, crypto.getRandomValues(new Uint8Array(4)));
    this.#writing = this.#writing.then(() => stream.write(frame)).catch(() => this.#end(1006));
  }

  send(data: string) {
    if (this.readyState === WebSocket.OPEN) this.#write(1, encoder.encode(data));
  }

  close() {
    if (this.readyState === WebSocket.OPEN) this.#write(8, new Uint8Array([0x03, 0xe8]));
    this.#end(1000);
  }

  #end(code: number) {
    if (this.readyState === WebSocket.CLOSED) return;
    this.readyState = WebSocket.CLOSED;
    const stream = this.#stream;
    // After what is still being written, the close frame included.
    void this.#writing.finally(() => stream?.close());
    this.onclose?.(new CloseEvent('close', { code }));
  }

  async #run(link: Link, path: string) {
    try {
      const stream = await link.open();
      this.#stream = stream;
      if (this.readyState === WebSocket.CLOSED) return stream.close();
      const key = btoa(String.fromCharCode(...crypto.getRandomValues(new Uint8Array(16))));
      const head = [`GET ${path} HTTP/1.1`, 'Host: motif', 'Upgrade: websocket', 'Connection: Upgrade', `Sec-WebSocket-Key: ${key}`, 'Sec-WebSocket-Version: 13'];
      await stream.write(encoder.encode(`${head.join('\r\n')}\r\n\r\n`));
      let bytes = new Uint8Array(0);
      let answer: ReturnType<typeof parseHead> = null;
      while (!answer) {
        const chunk = await stream.read();
        if (!chunk) return this.#end(1006);
        bytes = join(bytes, chunk);
        answer = parseHead(bytes);
      }
      if (answer.status !== 101) return this.#end(1006);
      if (this.readyState === WebSocket.CLOSED) return;
      this.readyState = WebSocket.OPEN;
      this.onopen?.(new Event('open'));
      const reader = new FrameReader();
      let chunk: Uint8Array | undefined = bytes.subarray(answer.length);
      while (chunk) {
        for (const message of reader.push(chunk)) {
          if (this.readyState !== WebSocket.OPEN) return;
          if (message.kind === 'ping') this.#write(10, message.data);
          else if (message.kind === 'close') return this.#end(message.code);
          else this.onmessage?.(new MessageEvent('message', { data: message.data }));
        }
        chunk = await stream.read();
        if (chunk && this.readyState === WebSocket.OPEN) this.onprogress?.();
      }
      this.#end(1006);
    } catch {
      this.#end(1006);
    }
  }
}

/**
 * Whether `error` (a dial's, or why the link closed) is the jam's host shutting this page out: its gate refusing
 * a key with no jam to let it into (`net`'s "not linked"), or the host closing it as no longer in the jam
 * (`jam.rs`, `ended` and a wrong secret). Anything else is the way there failing, which is worth another try.
 */
export function leftOut(error: string): boolean {
  return /closed by peer: (not linked \(code 1\)|(not in the jam|wrong secret) \(code 4\))/.test(error);
}

/** The page's connection to the jam's host, once {@link dial}led. */
export class WebLink {
  #link: Link;

  private constructor(link: Link) {
    this.#link = link;
  }

  /** Whether this page can dial over iroh: the static guest page, which carries the WASM client. */
  static async available(): Promise<boolean> {
    try {
      const response = await fetch(new URL('weblink/weblink.js', document.baseURI), { method: 'HEAD' });
      // Not the host's page (or the dev server's), which answers anything with the app.
      return response.ok && !!response.headers.get('content-type')?.includes('javascript');
    } catch {
      return false;
    }
  }

  static async #module(): Promise<Module> {
    const url = new URL('weblink/weblink.js', document.baseURI).href;
    const module = (await import(/* @vite-ignore */ url)) as Module;
    await module.default();
    return module;
  }

  /** Dials the host in `ticket` through its relay. */
  static async dial(ticket: JamTicket): Promise<WebLink> {
    if (!ticket.relay) throw new Error('the host is not on a relay');
    const module = await WebLink.#module();
    return new WebLink(await module.Link.dial(ticket.engine_key, ticket.relay, ticket.secret, guestIdentity(localStorage)));
  }

  /** Dials this browser's own engine from away (#337), as the paired browser it is, through its relay. */
  static async remote(away: Away): Promise<WebLink> {
    const module = await WebLink.#module();
    return new WebLink(await module.Link.remote(away.engine_key, away.relay, away.secret));
  }

  /** Why the connection closed, or undefined while open. */
  get closed(): string | undefined {
    return this.#link.closed();
  }

  close() {
    void this.#link.close().catch(() => {});
  }

  /** An HTTP request to the host, on a stream of its own. */
  async fetch(path: string, init: { method?: string; headers?: Record<string, string>; body?: Uint8Array } = {}): Promise<Response> {
    const stream = await this.#link.open();
    try {
      const body = init.body ?? new Uint8Array(0);
      await stream.write(join(requestHead(init.method ?? 'GET', path, init.headers ?? {}, body.length), body));
      const all = await readAll(stream, new Uint8Array(0));
      const head = parseHead(all);
      if (!head) throw new Error('the host closed the stream without answering');
      const content = all.slice(head.length);
      return new Response(head.status === 204 || head.status === 304 ? null : content, { status: head.status, headers: head.headers });
    } finally {
      stream.close();
    }
  }

  /** A WebSocket to `path` (with its query) over a stream. */
  socket(path: string): Socket {
    return new LinkSocket(this.#link, path);
  }
}

/** `f`, but at most `n` calls running at once; the rest wait their turn, in order. */
export function limited<T>(f: (path: string) => Promise<T>, n: number): (path: string) => Promise<T> {
  let running = 0;
  const queue: (() => void)[] = [];
  return async (path) => {
    if (running >= n) await new Promise<void>((go) => queue.push(go));
    running++;
    try {
      return await f(path);
    } finally {
      running--;
      queue.shift()?.();
    }
  };
}

/**
 * Covers (and fetches) over the link at once: a grid asks for dozens together, which through the relay
 * (~1 Mbit/s for the host's whole upload) held up `/ws` and the audio, and got the host rate-limited.
 */
const IN_FLIGHT = 4;

/** The page's one answerer of the service worker: a second would fetch everything twice. */
let answering: ((e: MessageEvent) => void) | null = null;

/**
 * Answers the service worker's requests for paths under {@link HTTP_BASE} (covers in `<img src>`, and
 * fetches) with `fetch` (over the link there is then), a few at a time, until the returned function stops it.
 */
export function serveWorker(fetch: (path: string) => Promise<Response>): () => void {
  const take = limited(async (path) => {
    const response = await fetch(path);
    return { status: response.status, headers: [...response.headers], body: await response.arrayBuffer() };
  }, IN_FLIGHT);
  const answer = async (e: MessageEvent) => {
    const { path, port } = (e.data ?? {}) as { path?: string; port?: MessagePort };
    if (typeof path !== 'string' || !port) return;
    try {
      const got = await take(path);
      port.postMessage(got, [got.body]);
    } catch (err) {
      port.postMessage({ error: String(err) });
    }
  };
  if (answering) navigator.serviceWorker?.removeEventListener('message', answering);
  answering = answer;
  navigator.serviceWorker?.addEventListener('message', answer);
  return () => {
    navigator.serviceWorker?.removeEventListener('message', answer);
    if (answering === answer) answering = null;
  };
}

/** Where the page asks for the host's HTTP (artwork): the service worker takes it over the link. */
export const HTTP_BASE = 'link';

/**
 * Starts the service worker that hands requests under {@link HTTP_BASE} to the page; resolves to the base
 * URL once it controls the page, or null where there are no service workers (covers then don't show).
 */
export async function startWorker(): Promise<string | null> {
  if (!('serviceWorker' in navigator)) return null;
  try {
    await navigator.serviceWorker.register(new URL('link-worker.js', document.baseURI));
    await navigator.serviceWorker.ready;
    if (!navigator.serviceWorker.controller) {
      // The first visit: the worker claims the page as it starts. A forced reload stays uncontrolled.
      const claimed = new Promise((resolve) => navigator.serviceWorker.addEventListener('controllerchange', resolve, { once: true }));
      await Promise.race([claimed, new Promise((resolve) => setTimeout(resolve, 3000))]);
    }
    return navigator.serviceWorker.controller ? new URL(HTTP_BASE, document.baseURI).href : null;
  } catch (e) {
    console.warn("covers won't show: no service worker", e);
    return null;
  }
}
