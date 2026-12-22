import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';

/** A WebSocket the test drives: what the client sent, and messages pushed to it. */
class FakeSocket {
  static OPEN = 1;
  static CLOSED = 3;
  static all: FakeSocket[] = [];
  readyState = 0;
  sent: Record<string, unknown>[] = [];
  onopen: (() => void) | null = null;
  onmessage: ((e: { data: string }) => void) | null = null;
  onclose: ((e: { code: number }) => void) | null = null;
  onerror: (() => void) | null = null;
  constructor(readonly url: string) {
    FakeSocket.all.push(this);
  }
  send(data: string) {
    this.sent.push(JSON.parse(data));
  }
  close() {
    this.readyState = FakeSocket.CLOSED;
    this.onclose?.({ code: 1000 });
  }
  open() {
    this.readyState = FakeSocket.OPEN;
    this.onopen?.();
  }
  push(message: object) {
    this.onmessage?.({ data: JSON.stringify(message) });
  }
}

const invoke = vi.fn(async (command: string): Promise<string | null> => (command === 'tunnel' ? '127.0.0.1:4000' : command === 'engine_url' ? 'ws://127.0.0.1:7700/ws' : null));
vi.mock('@tauri-apps/api/core', () => ({ invoke, Channel: class {} }));

const store = (): Storage => {
  const m = new Map<string, string>();
  return { getItem: (k) => m.get(k) ?? null, setItem: (k, v) => void m.set(k, v), removeItem: (k) => void m.delete(k) } as Storage;
};
const location = { host: '', protocol: 'http:', search: '', hash: '' };
const KEY = 'ab'.repeat(32);

let mod: typeof import('./engine.svelte');

beforeAll(async () => {
  Object.assign(globalThis, { window: globalThis, location, addEventListener: () => {}, removeEventListener: () => {}, sessionStorage: store(), localStorage: store(), WebSocket: FakeSocket });
  mod = await import('./engine.svelte');
});

beforeEach(() => {
  FakeSocket.all = [];
  delete (globalThis as Record<string, unknown>).__TAURI_INTERNALS__;
  mod.engines.update((list) => ({ ...list, current: 'local' }));
});

const connected = async () => {
  const client = new mod.EngineClient();
  await vi.waitFor(() => expect(FakeSocket.all).toHaveLength(1));
  const socket = FakeSocket.all[0];
  socket.open();
  return { client, socket };
};
/** The app, in control of another device at its address on the LAN. */
const appOnLan = () => {
  (globalThis as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  mod.engines.update((list) => ({ current: KEY, engines: [...list.engines.filter((e) => e.id === 'local'), { id: KEY, name: 'Desk', token: 'tok', addresses: ['192.168.1.5:7700'] }] }));
  return connected();
};
const LOGIN = 'a-login';
const holdsLogin = (socket: FakeSocket) => JSON.stringify(socket.sent).includes(LOGIN);

describe('logins', () => {
  const sends: [string, (client: InstanceType<typeof mod.EngineClient>) => unknown][] = [
    ["a source's", (c) => c.setSource({ source: 'yt', sign_in: LOGIN })],
    ["a media server's", (c) => c.setSource({ source: 'server', add_server: { url: 'nas', user: 'me', password: LOGIN } })],
    ["a scrobbler's", (c) => c.setIntegrations({ listenbrainz: { sign_in: LOGIN } } as never)],
    ["MPD's", (c) => c.pair({ type: 'set_mpd_password', password: LOGIN })],
  ];

  it.each(sends)('go through the tunnel, never over the LAN in clear: %s', async (_, send) => {
    const { client, socket } = await appOnLan();
    expect(socket.url).toContain('ws://192.168.1.5:7700/ws');
    send(client);
    await vi.waitFor(() => expect(FakeSocket.all).toHaveLength(2));
    const tunnel = FakeSocket.all[1];
    expect(tunnel.url).toBe('ws://127.0.0.1:4000/ws?token=tok');
    tunnel.open();
    expect(holdsLogin(tunnel)).toBe(true);
    expect(holdsLogin(socket)).toBe(false);
    tunnel.push({ type: 'hello' });
    tunnel.push({ type: 'response', id: tunnel.sent[0].id, error: 'wrong password' });
    await vi.waitFor(() => expect(client.error).toBe('wrong password'));
    expect(tunnel.readyState).toBe(FakeSocket.CLOSED);
  });

  it("say so when the tunnel doesn't open, and stay unsent", async () => {
    const { client, socket } = await appOnLan();
    client.setSource({ source: 'yt', sign_in: LOGIN });
    await vi.waitFor(() => expect(FakeSocket.all).toHaveLength(2));
    FakeSocket.all[1].close();
    await vi.waitFor(() => expect(client.error).toMatch(/encrypted/));
    expect(holdsLogin(socket)).toBe(false);
  });

  it.each(sends)('are refused in a browser on the LAN, which has no tunnel: %s', async (_, send) => {
    location.host = '192.168.1.5:7700';
    const { client, socket } = await connected();
    send(client);
    await vi.waitFor(() => expect(client.error).toMatch(/encrypted/));
    expect(holdsLogin(socket)).toBe(false);
  });

  it('go straight to an engine on this device', async () => {
    location.host = 'localhost:7700';
    const { client, socket } = await connected();
    client.setSource({ source: 'yt', sign_in: LOGIN });
    expect(holdsLogin(socket)).toBe(true);
  });

  it('go straight to a page served encrypted', async () => {
    location.host = 'desk.example.org';
    location.protocol = 'https:';
    const { client, socket } = await connected();
    location.protocol = 'http:';
    client.setSource({ source: 'yt', sign_in: LOGIN });
    expect(holdsLogin(socket)).toBe(true);
  });

  it('are not in signing out, switching a source or signing in through a browser, which go over the LAN', async () => {
    location.host = '192.168.1.5:7700';
    const { client, socket } = await connected();
    client.setSource({ source: 'yt', sign_in: '' });
    client.setSource({ source: 'yt', enabled: false });
    client.setSource({ source: 'yt', sign_in: 'browser:firefox' });
    client.setIntegrations({ lastfm: { sign_in: 'browser' } } as never);
    expect(socket.sent).toHaveLength(4);
    expect(client.error).toBeNull();
  });

  /** A login on its way: the tunnel's socket. */
  const sending = async (client: InstanceType<typeof mod.EngineClient>) => {
    client.setSource({ source: 'server', add_server: { url: 'nas', user: 'me', password: LOGIN } });
    await vi.waitFor(() => expect(FakeSocket.all).toHaveLength(2));
    return FakeSocket.all[1];
  };

  it('wait as long as the device takes to answer, for their own answer', async () => {
    const { client } = await appOnLan();
    vi.useFakeTimers();
    const tunnel = await sending(client);
    tunnel.open();
    await vi.advanceTimersByTimeAsync(60_000);
    vi.useRealTimers();
    tunnel.push({ type: 'response', id: 9999, error: 'not this one' });
    await new Promise((r) => setTimeout(r));
    expect(client.error).toBeNull();
    expect(tunnel.readyState).toBe(FakeSocket.OPEN);
    tunnel.push({ type: 'response', id: tunnel.sent[0].id, error: null });
    await vi.waitFor(() => expect(tunnel.readyState).toBe(FakeSocket.CLOSED));
    expect(client.error).toBeNull();
  });

  it('give up on a tunnel that never opens', async () => {
    const { client } = await appOnLan();
    vi.useFakeTimers();
    client.setSource({ source: 'yt', sign_in: LOGIN });
    await vi.advanceTimersByTimeAsync(20_000);
    vi.useRealTimers();
    expect(client.error).toMatch(/encrypted/);
  });

  it('say why there is no tunnel, and never take one in clear', async () => {
    const { client, socket } = await appOnLan();
    invoke.mockRejectedValueOnce('not linked');
    client.setSource({ source: 'yt', sign_in: LOGIN });
    await vi.waitFor(() => expect(client.error).toBe('not linked'));
    client.error = null;
    invoke.mockResolvedValueOnce('192.168.1.9:7700');
    client.setSource({ source: 'yt', sign_in: LOGIN });
    await vi.waitFor(() => expect(client.error).toMatch(/encrypted/));
    expect(FakeSocket.all).toEqual([socket]);
  });
});
