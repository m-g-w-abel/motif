import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';

/** A WebSocket the test drives: what the client sent, and messages pushed to it. */
class FakeSocket {
  static OPEN = 1;
  static CONNECTING = 0;
  static CLOSING = 2;
  static CLOSED = 3;
  static all: FakeSocket[] = [];
  readyState = FakeSocket.CONNECTING;
  sent: { id: number }[] = [];
  onopen: (() => void) | null = null;
  onmessage: ((e: { data: string }) => void) | null = null;
  onclose: ((e: { code: number }) => void) | null = null;
  onprogress: (() => void) | null = null;
  constructor(readonly url: string) {
    FakeSocket.all.push(this);
  }
  send(data: string) {
    this.sent.push(JSON.parse(data));
  }
  close() {
    this.readyState = FakeSocket.CLOSED;
  }
  open() {
    this.readyState = FakeSocket.OPEN;
    this.onopen?.();
  }
  push(message: object) {
    this.onmessage?.({ data: JSON.stringify(message) });
  }
}

const store = (): Storage => {
  const m = new Map<string, string>();
  return { getItem: (k) => m.get(k) ?? null, setItem: (k, v) => void m.set(k, v), removeItem: (k) => void m.delete(k) } as Storage;
};

let EngineClient: typeof import('./engine.svelte').EngineClient;

beforeAll(async () => {
  Object.assign(globalThis, { window: globalThis, location: { host: 'localhost:5173', protocol: 'http:', search: '', hash: '' }, addEventListener: () => {}, removeEventListener: () => {}, sessionStorage: store(), localStorage: store(), WebSocket: FakeSocket, CloseEvent: class { constructor(readonly type: string, init: { code: number }) { Object.assign(this, init); } } });
  ({ EngineClient } = await import('./engine.svelte'));
});

afterEach(() => vi.useRealTimers());

const hello = { type: 'hello', protocol_version: 9, engine_version: '', engine_name: 'Desk', now_ms: 0 };
const searches = (socket: FakeSocket) => socket.sent.filter((m) => 'search_online' in m);

describe('searching online', () => {
  it('asks again for the last search once the connection is back', async () => {
    vi.useFakeTimers();
    FakeSocket.all = [];
    const client = new EngineClient();
    await vi.advanceTimersByTimeAsync(0);
    const first = FakeSocket.all.at(-1)!;
    first.open();
    first.push(hello);
    client.searchOnline('bad apple');
    expect(searches(first)).toEqual([expect.objectContaining({ search_online: 'bad apple' })]);

    first.readyState = FakeSocket.CLOSED;
    first.onclose?.({ code: 1006 });
    await vi.advanceTimersByTimeAsync(10_000);
    const again = FakeSocket.all.at(-1)!;
    expect(again).not.toBe(first);
    again.open();
    again.push(hello);
    expect(searches(again)).toEqual([expect.objectContaining({ search_online: 'bad apple' })]);
    again.push({ type: 'event', event: { type: 'online', results: { search: 'bad apple', songs: [], albums: [], artists: [], musicbrainz: { type: 'done' }, failed: [], done: true } } });
    expect(client.online?.done).toBe(true);

    // Stopped, it stays stopped across a reconnect.
    client.searchOnline(null);
    again.readyState = FakeSocket.CLOSED;
    again.onclose?.({ code: 1006 });
    await vi.advanceTimersByTimeAsync(10_000);
    const third = FakeSocket.all.at(-1)!;
    third.open();
    third.push(hello);
    expect(searches(third)).toEqual([]);
  });
});
