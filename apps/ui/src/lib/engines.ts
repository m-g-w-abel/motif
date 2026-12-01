/**
 * The engines this device can control, one at a time. In the app, its own
 * engine keeps them (pairing is mutual) and this list mirrors it; a browser
 * has no engine and keeps the list in its storage.
 */
export interface SavedEngine {
  /** The engine key from pairing (`Paired.engine_key`); {@link LOCAL_ID} for this device's own. */
  id: string;
  name: string;
  /** `host:port`, tried in turn, then the tunnel; this device's own engine (embedded, or the page's host) has none. */
  addresses: string[];
  /** This device's token for that engine; `null` where it needs none (loopback). */
  token: string | null;
}

export interface EngineList {
  engines: SavedEngine[];
  /** The id of the engine in control. */
  current: string;
}

/** This device's own engine. An entry like the others, so it can be listed elsewhere later under its key. */
export const LOCAL_ID = 'local';

const local = (token: string | null): SavedEngine => ({ id: LOCAL_ID, name: 'This device', addresses: [], token });

const isEngine = (e: unknown): e is SavedEngine => {
  const x = e as SavedEngine;
  return typeof x?.id === 'string' && typeof x.name === 'string' && Array.isArray(x.addresses) && (x.token === null || typeof x.token === 'string');
};

/** The saved list (`raw`, JSON), or a fresh one holding the token from before there was a list. */
export function loadEngines(raw: string | null, legacyToken: string | null): EngineList {
  let saved: Partial<EngineList> = {};
  try {
    saved = JSON.parse(raw ?? '{}') ?? {};
  } catch {
    // A fresh list.
  }
  const engines = Array.isArray(saved.engines) ? saved.engines.filter(isEngine) : [];
  if (!engines.some((e) => e.id === LOCAL_ID)) engines.unshift(local(raw ? null : legacyToken));
  const current = engines.some((e) => e.id === saved.current) ? saved.current! : LOCAL_ID;
  return { engines, current };
}

export const currentEngine = (list: EngineList): SavedEngine => list.engines.find((e) => e.id === list.current)!;

/** Adds `engine`, or replaces the entry with its id (pairing again gives a new token). */
export function addEngine(list: EngineList, engine: SavedEngine): EngineList {
  if (!list.engines.some((e) => e.id === engine.id)) return { ...list, engines: [...list.engines, engine] };
  return { ...list, engines: list.engines.map((e) => (e.id === engine.id ? engine : e)) };
}

export function setToken(list: EngineList, id: string, token: string | null): EngineList {
  return { ...list, engines: list.engines.map((e) => (e.id === id ? { ...e, token } : e)) };
}

/** Names an engine by what it calls itself (`Hello.engine_name`), which wins over whatever it was saved under; the same list if nothing changed. */
export function setName(list: EngineList, id: string, name: string): EngineList {
  if (!list.engines.some((e) => e.id === id && e.name !== name)) return list;
  return { ...list, engines: list.engines.map((e) => (e.id === id ? { ...e, name } : e)) };
}

export function switchTo(list: EngineList, id: string): EngineList {
  return list.engines.some((e) => e.id === id) ? { ...list, current: id } : list;
}

/** Forgets an engine; this device's own stays. */
export function removeEngine(list: EngineList, id: string): EngineList {
  if (id === LOCAL_ID) return list;
  return { engines: list.engines.filter((e) => e.id !== id), current: list.current === id ? LOCAL_ID : list.current };
}

/** The list with the engines this app's engine keeps (`controlled`) in place of the others; this device's own entry stays. */
export function withControlled(list: EngineList, controlled: SavedEngine[]): EngineList {
  const engines = [list.engines.find((e) => e.id === LOCAL_ID)!, ...controlled];
  return { engines, current: engines.some((e) => e.id === list.current) ? list.current : LOCAL_ID };
}

/** An ed25519 engine key (hex), the only id this app's engine keeps; `?dev-engine` entries are named by their address. */
const isEngineKey = (id: string) => /^[0-9a-f]{64}$/i.test(id);

/** The tokens this app saved itself (before its engine kept them) that its engine lacks and would take. */
export const toHandOver = (list: EngineList, controlled: SavedEngine[]): SavedEngine[] =>
  list.engines.filter((e) => isEngineKey(e.id) && e.token !== null && !controlled.some((c) => c.id === e.id));

/** Where a connection goes: this device's own engine, an address on the LAN, or the tunnel over iroh (through this app's engine). */
export type Route = { kind: 'own' } | { kind: 'lan'; address: string } | { kind: 'tunnel' };

/** Where to connect on the `attempt`th try: each LAN address in turn, then the tunnel where this app has an engine to `tunnel` through. */
export function routeAt(engine: SavedEngine, attempt: number, tunnel: boolean): Route {
  const { addresses } = engine;
  const routes = addresses.length + (tunnel ? 1 : 0);
  if (engine.id === LOCAL_ID || !routes) return { kind: 'own' };
  const at = attempt % routes;
  return at < addresses.length ? { kind: 'lan', address: addresses[at] } : { kind: 'tunnel' };
}
