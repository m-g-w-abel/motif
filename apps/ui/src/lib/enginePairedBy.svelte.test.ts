import { beforeAll, beforeEach, expect, it, vi } from 'vitest';

class FakeSocket {
  static OPEN = 1;
  static last: FakeSocket | null = null;
  readyState = 1;
  onopen: (() => void) | null = null;
  onmessage: ((e: { data: string }) => void) | null = null;
  constructor() {
    FakeSocket.last = this;
  }
  send() {}
  close() {}
  linked(...linked: object[]) {
    this.onmessage?.({ data: JSON.stringify({ type: 'event', event: { type: 'pairing', state: { linked } } }) });
  }
}

/** What this app's engine holds tokens for. */
let controlled: object[] = [];
const invoke = vi.fn(async (command: string) => (command === 'controlled_engines' ? controlled : command === 'engine_url' ? 'ws://127.0.0.1:7700/ws' : null));
vi.mock('@tauri-apps/api/core', () => ({ invoke, Channel: class {} }));

const store = (): Storage => {
  const m = new Map<string, string>();
  return { getItem: (k) => m.get(k) ?? null, setItem: (k, v) => void m.set(k, v), removeItem: (k) => void m.delete(k) } as Storage;
};
const KEY = 'ab'.repeat(32);
const phone = { id: KEY, name: 'Phone', token: 'tok', addresses: ['192.168.1.9:7700'] };
const link = (reachable: boolean) => ({ key: KEY, name: 'Phone', reachable });
const reads = () => invoke.mock.calls.filter(([command]) => command === 'controlled_engines').length;

let mod: typeof import('./engine.svelte');

beforeAll(async () => {
  const location = { host: '', protocol: 'http:', search: '', hash: '' };
  Object.assign(globalThis, { window: globalThis, location, addEventListener: () => {}, removeEventListener: () => {}, sessionStorage: store(), localStorage: store(), WebSocket: FakeSocket, __TAURI_INTERNALS__: {} });
  mod = await import('./engine.svelte');
});

beforeEach(() => {
  FakeSocket.last = null;
});

it('lists a device that paired with this app while it runs, and drops it once unlinked', async () => {
  new mod.EngineClient();
  await vi.waitFor(() => expect(FakeSocket.last).not.toBeNull());
  const socket = FakeSocket.last!;
  const ids = () => mod.engines.list.engines.map((e) => e.id);
  socket.linked();
  await vi.waitFor(() => expect(reads()).toBeGreaterThan(0));
  expect(ids()).toEqual(['local']);

  controlled = [phone];
  socket.linked(link(false));
  await vi.waitFor(() => expect(ids()).toEqual(['local', KEY]));

  // Coming within reach changes nothing in the list, so it isn't read again.
  const before = reads();
  socket.linked(link(true));
  await new Promise((done) => setTimeout(done, 20));
  expect(reads()).toBe(before);

  controlled = [];
  socket.linked();
  await vi.waitFor(() => expect(ids()).toEqual(['local']));
});
