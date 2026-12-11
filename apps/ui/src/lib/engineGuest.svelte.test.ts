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
  // A guest of a jam on the LAN, in a browser.
  const session = store();
  const ticket = { engine_key: 'k', secret: 's', direct: [], relay: null, lan: ['10.0.0.2:7700'] };
  session.setItem('jam-guest', JSON.stringify({ ticket, token: 't', id: 1, name: 'Ann', host: 'Desk', address: '10.0.0.2:7700', tunnel: false }));
  Object.assign(globalThis, { window: globalThis, addEventListener: () => {}, removeEventListener: () => {}, sessionStorage: session, localStorage: store(), WebSocket: FakeSocket, CloseEvent: class { constructor(readonly type: string, init: { code: number }) { Object.assign(this, init); } } });
  ({ EngineClient } = await import('./engine.svelte'));
});

afterEach(() => vi.useRealTimers());

/** A connected guest client and its socket. */
async function connected() {
  vi.useFakeTimers();
  FakeSocket.all = [];
  const client = new EngineClient();
  await vi.advanceTimersByTimeAsync(0);
  const socket = FakeSocket.all.at(-1)!;
  socket.open();
  socket.push({ type: 'hello', protocol_version: 9, engine_version: '', engine_name: 'Desk', now_ms: Date.now() });
  return { client, socket };
}

describe('a jam guest watching its connection', () => {
  it('keeps a connection that answers, and says it is answering', async () => {
    const { client, socket } = await connected();
    expect(client.guest).toBe(true);
    for (let i = 0; i < 3; i++) {
      const asked = client.query({ type: 'status' });
      const { id } = socket.sent.at(-1)!;
      await vi.advanceTimersByTimeAsync(200);
      socket.push({ type: 'query_result', id, error: null, result: { type: 'done' } });
      await asked;
    }
    await vi.advanceTimersByTimeAsync(15_000);
    expect(client.answering).toBe(true);
    expect(socket.readyState).toBe(FakeSocket.OPEN);
    expect(FakeSocket.all).toHaveLength(1);
  });

  it('says it is reconnecting after a second without an answer, and drops the socket after ten', async () => {
    const { client, socket } = await connected();
    client.query({ type: 'status' }).catch(() => {});
    await vi.advanceTimersByTimeAsync(1_100);
    expect(client.answering).toBe(false);
    expect(socket.readyState).toBe(FakeSocket.OPEN);
    await vi.advanceTimersByTimeAsync(9_000);
    expect(socket.readyState).toBe(FakeSocket.CLOSED);
  });

  it('keeps a socket whose answer is still coming in, however slowly (#352)', async () => {
    // A page of songs is one big message: through a slow relay it takes longer than the watch allows.
    const { client, socket } = await connected();
    const asked = client.query({ type: 'status' });
    const { id } = socket.sent.at(-1)!;
    for (let i = 0; i < 40; i++) {
      await vi.advanceTimersByTimeAsync(500);
      socket.onprogress?.();
    }
    expect(client.answering).toBe(true);
    expect(socket.readyState).toBe(FakeSocket.OPEN);
    socket.push({ type: 'query_result', id, error: null, result: { type: 'done' } });
    await expect(asked).resolves.toEqual({ type: 'done' });
    expect(FakeSocket.all).toHaveLength(1);
  });
});
