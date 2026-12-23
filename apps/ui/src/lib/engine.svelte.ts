import { untrack } from 'svelte';
import { COMMAND_SCOPES, queryScope } from './access';
import type { ClientMessage } from './protocol/ClientMessage';
import type { Command } from './protocol/Command';
import type { IntegrationChanges } from './protocol/IntegrationChanges';
import type { IntegrationSettings } from './protocol/IntegrationSettings';
import type { SourceChange } from './protocol/SourceChange';
import type { SourcesState } from './protocol/SourcesState';
import type { OnlineResults } from './protocol/OnlineResults';
import type { Ranking } from './protocol/Ranking';
import type { LibraryQuery } from './protocol/LibraryQuery';
import type { LibraryStatus } from './protocol/LibraryStatus';
import type { JamCommand } from './protocol/JamCommand';
import type { PairingCommand } from './protocol/PairingCommand';
import type { PairingState } from './protocol/PairingState';
import type { LinkedEngine } from './protocol/LinkedEngine';
import type { Scope } from './protocol/Scope';
import type { QueryResult } from './protocol/QueryResult';
import type { PlayerState } from './protocol/PlayerState';
import type { QueueItem } from './protocol/QueueItem';
import type { ServerMessage } from './protocol/ServerMessage';
import { addEngine, currentEngine, loadEngines, LOCAL_ID, parseAwayLink, removeEngine, routeAt, setName, setToken, switchTo, toHandOver, withControlled, type EngineList, type Route, type SavedEngine } from './engines';
import { toasts } from './toast.svelte';
import { gone, versionProblem, type Gone } from './jam';
import { listenAlong } from './listenAlong.svelte';
import { browserListen } from './listen/player';
import type { JamJoined } from './protocol/JamJoined';
import type { JamRules } from './protocol/JamRules';
import type { JamTicket } from './protocol/JamTicket';
import type { TrackRef } from './protocol/TrackRef';
import { leftOut, serveWorker, startWorker, WebLink, type Socket } from './weblink';

export type ConnectionStatus = 'connecting' | 'open' | 'closed';
/** How an open connection to another device's engine goes: the LAN, or the tunnel over the internet, directly or through a relay. */
export type Via = 'lan' | 'internet' | 'relayed';
export const VIA_LABELS: Record<Via, string> = { lan: 'LAN', internet: 'internet', relayed: 'relayed' };

/** Whether this is the app, whose engine can tunnel to linked engines away from home; browsers stay on the LAN. */
const canTunnel = () => '__TAURI_INTERNALS__' in window;

const PROTOCOL_VERSION = 9;
const MAX_BACKOFF_MS = 5000;
/** How long another device's engine may take to answer at one address: away from home, a LAN address can hang for a minute. */
const CONNECT_TIMEOUT_MS = 4000;
/** The tunnel may first have to find a way through, over a relay. */
const TUNNEL_TIMEOUT_MS = 15_000;
/** How long a jam guest waits for any answer before taking its connection as dead. */
const STALL_MS = 10_000;
/** How long a ping may take after the network changed; the host answers one in milliseconds. */
const PROBE_MS = 1000;
/** How long a jam guest waits for an answer before saying it's reconnecting. */
const QUIET_MS = 1000;

/** A jam guest's connection steps, for the log (Android: logcat's Tauri/Console), with the time. */
const trace = (what: string) => console.info(`jam guest ${new Date().toISOString().slice(11, 23)}: ${what}`);

/** Guest connections checking theirs when the network changes (`lost`: the one in use went away). */
const networkListeners = new Set<(lost: boolean) => void>();

/**
 * The Android app says when the phone's default network changes (Wi-Fi to mobile data and back): iroh is
 * told (Android doesn't tell native code), and guests check their connection.
 */
(globalThis as { motifNetworkChanged?: (lost?: boolean) => void }).motifNetworkChanged = (lost = false) => {
  if (canTunnel()) void import('@tauri-apps/api/core').then(({ invoke }) => invoke('network_changed')).catch(() => {});
  for (const listener of networkListeners) listener(lost);
};
/** How often the tunnel's route is checked: it changes when a relayed one gets through directly. */
const VIA_POLL_MS = 5000;

const ENGINES_KEY = 'engines';
/** Where the token lived before there was a list of engines. */
const LEGACY_TOKEN_KEY = 'pairing-token';
/** Set once this app has handed the tokens it saved to its engine, which keeps them from then on (#288). */
const HANDED_OVER_KEY = 'engines-handed-over';
/** The jam this window is a guest in; for this window's life only, like the token. */
const GUEST_KEY = 'jam-guest';

/** This app as a guest in someone's jam: its connection stands in for the engine in control until it leaves. Never saved as an engine, paired or linked. */
export interface JamGuest {
  ticket: JamTicket;
  token: string;
  /** This guest's id in the jam (`JamGuest.id`). */
  id: number;
  /** The name it joined under, to join again under. */
  name: string;
  /** The way to the host that answered first: a LAN address, or this app's iroh proxy (`tunnel`). */
  address: string;
  tunnel: boolean;
  /** What the host engine is called, once it says. */
  host: string | null;
}

/** How long a LAN address of a jam's host may take to answer; on the LAN it answers in milliseconds. */
const LAN_PROBE_MS = 2500;
/** iroh may first have to find a way through, over a relay. */
const TUNNEL_PROBE_MS = 20_000;

/** The static guest page's iroh link to the jam's host (#336), while it has one. */
let link: WebLink | null = null;
/** The hosted page's iroh link to this browser's own engine away from home (#337), while it has one. */
let remote: WebLink | null = null;

/**
 * The way to a jam's host that answers first, all tried at once: each of its LAN addresses, and in the app
 * the iroh proxy through this app's engine. Rejects when none answers. Any HTTP answer will do (`GET /jam`).
 * The static guest page (which carries the WASM client) dials over iroh instead, through the host's relay.
 */
async function reach(ticket: JamTicket): Promise<{ address: string; tunnel: boolean }> {
  if (!canTunnel() && (link || (await WebLink.available()))) {
    if (!link || link.closed) {
      link?.close();
      link = null;
      link = await WebLink.dial(ticket);
    }
    return { address: 'iroh', tunnel: true };
  }
  // No CORS needed: an opaque answer still says the host is there.
  const probe = (address: string, ms: number) => fetch(`http://${address}/jam`, { mode: 'no-cors', cache: 'no-store', signal: AbortSignal.timeout(ms) });
  const ways = ticket.lan.map(async (address) => (await probe(address, LAN_PROBE_MS), { address, tunnel: false }));
  if (canTunnel()) {
    ways.push(
      (async () => {
        const { invoke } = await import('@tauri-apps/api/core');
        const address = await invoke<string>('jam_tunnel', { ticket });
        await probe(address, TUNNEL_PROBE_MS);
        return { address, tunnel: true };
      })(),
    );
  }
  return Promise.any(ways);
}

/** The id the jam's connection goes under while it is in control. */
export const JAM_ID = 'jam';

function loadGuest(): JamGuest | null {
  try {
    return JSON.parse(sessionStorage.getItem(GUEST_KEY) ?? 'null');
  } catch {
    return null;
  }
}

/** The engines this device can control, and which one is in control; switching remounts the app (see `Root.svelte`). */
class Engines {
  list = $state.raw<EngineList>(Engines.#load());
  /** The jam this app is a guest in, which is in control while there is one. */
  guest = $state.raw<JamGuest | null>(typeof sessionStorage === 'undefined' ? null : loadGuest());
  current = $derived<SavedEngine>(
    this.guest ? { id: JAM_ID, name: this.guest.host ?? 'the host', addresses: this.guest.ticket.lan, token: this.guest.token } : currentEngine(this.list),
  );
  /** What the app starts over on: switching engines, joining or leaving a jam. */
  key = $derived(this.guest ? `${JAM_ID}:${this.guest.ticket.secret}` : this.list.current);

  #setGuest(guest: JamGuest | null) {
    this.guest = guest;
    try {
      if (guest) sessionStorage.setItem(GUEST_KEY, JSON.stringify(guest));
      else sessionStorage.removeItem(GUEST_KEY);
    } catch {
      // Lasts until reload.
    }
  }

  /**
   * Joins the jam in `ticket` as `name`: on each of the host's LAN addresses in turn, then in the app over
   * iroh through this app's engine; a browser joins its page's host. Resolves to the reason it failed, if it did.
   */
  async join(ticket: JamTicket, name: string, token: string | null = null): Promise<string | null> {
    const body = { secret: ticket.secret, name, token };
    let way: { address: string; tunnel: boolean };
    const since = Date.now();
    try {
      way = await reach(ticket);
    } catch (e) {
      // The static page's host refused the dial: no jam to let it into. Else it redials for ever (#352).
      return leftOut(String(e)) ? 'the jam ended' : "can't reach the host";
    }
    trace(`found the way in ${Date.now() - since} ms: ${way.tunnel ? 'iroh' : way.address}`);
    try {
      let joined: JamJoined;
      if (canTunnel()) {
        const { invoke } = await import('@tauri-apps/api/core');
        joined = await invoke<JamJoined>('join_jam', { address: way.address, ...body });
      } else if (link && way.tunnel) {
        const response = await link.fetch('/jam', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: new TextEncoder().encode(JSON.stringify(body)) });
        if (!response.ok) return (await response.text()) || response.statusText;
        joined = (await response.json()) as JamJoined;
      } else {
        // The host's own page, or the dev server's proxy: the host sends no CORS headers for other pages.
        const response = await fetch('/jam', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
        if (!response.ok) return (await response.text()) || response.statusText;
        joined = (await response.json()) as JamJoined;
      }
      const host = this.guest?.ticket.secret === ticket.secret ? this.guest.host : null;
      const guest = { ticket, token: joined.token, id: joined.guest, name, host, ...way };
      this.#setGuest(guest);
      // Playing along joins in this guest's place, which may be new.
      const along = listenAlong.state;
      if (along?.host === ticket.engine_key) void listenAlong.start(guest, along.offset_ms).catch(() => {});
      return null;
    } catch (e) {
      if (leftOut(String(e)) || leftOut(link?.closed ?? '')) return 'the jam ended';
      return String(e).startsWith("can't reach") ? String(e) : `can't reach the host: ${e}`;
    }
  }

  /**
   * Joins the jam again, finding the way anew: the host lets a guest go with its last connection (a reload,
   * a dropped network), and keeps its place for a retry while it is still in. Resolves to why it can't: the
   * host is out of reach, or it refused (the jam ended, or it blocked this device).
   */
  async rejoin(): Promise<'kicked' | 'ended' | 'unreachable' | null> {
    const guest = this.guest;
    if (!guest) return 'ended';
    const why = await this.join(guest.ticket, guest.name, guest.token);
    if (!why) return null;
    if (why.startsWith("can't reach")) return 'unreachable';
    return why.includes('blocked') ? 'kicked' : 'ended';
  }

  /** Leaves the jam: its connection closes as the app starts over on the engine in control before. */
  leave() {
    this.#setGuest(null);
    if (canTunnel()) void import('@tauri-apps/api/core').then(({ invoke }) => invoke('leave_jam')).catch(() => {});
    else if (listenAlong.state) void listenAlong.stop();
    link?.close();
    link = null;
  }

  /** The host let this guest go: shown until it leaves, but a reload starts on the engine in control before. */
  letGo() {
    try {
      sessionStorage.removeItem(GUEST_KEY);
    } catch {
      // Nothing was kept.
    }
  }

  /** Names the jam's host by what it calls itself. */
  nameHost(host: string) {
    if (this.guest && this.guest.host !== host) this.#setGuest({ ...this.guest, host });
  }

  static #load(): EngineList {
    let list: EngineList;
    try {
      list = loadEngines(localStorage.getItem(ENGINES_KEY), localStorage.getItem(LEGACY_TOKEN_KEY));
    } catch {
      list = loadEngines(null, null);
    }
    // The hosted page opened from a paired browser's away link (#337): kept, and in control.
    const away = typeof location === 'undefined' ? null : parseAwayLink(location.href);
    if (!away) return list;
    history.replaceState(null, '', `${location.pathname}${location.search}`);
    list = switchTo(addEngine(list, away), away.id);
    try {
      localStorage.setItem(ENGINES_KEY, JSON.stringify(list));
    } catch {
      // Lasts until reload.
    }
    return list;
  }

  update(change: (list: EngineList) => EngineList) {
    this.list = change(this.list);
    try {
      localStorage.setItem(ENGINES_KEY, JSON.stringify(this.list));
      localStorage.removeItem(LEGACY_TOKEN_KEY);
    } catch {
      // Lasts until reload.
    }
  }

  /** Forgets engine `id` (its key), and this app's engine unlinks from it: it learns when it next calls. */
  async forget(id: string) {
    this.update((list) => removeEngine(list, id));
    if (!('__TAURI_INTERNALS__' in window)) return;
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke('unlink_engine', { key: id });
      await this.sync();
    } catch (e) {
      // The headless engine serves this app: nothing here was linked.
      console.warn("can't unlink the engines:", e);
    }
  }

  /** Adds a newly paired engine: this app's engine keeps it (and links to it), else (a browser) this device's storage. */
  async keep(engine: SavedEngine) {
    if ('__TAURI_INTERNALS__' in window) {
      try {
        const { invoke } = await import('@tauri-apps/api/core');
        await invoke('keep_engine', { key: engine.id, name: engine.name, addresses: engine.addresses, token: engine.token });
        await this.sync();
        return;
      } catch (e) {
        // The headless engine serves this app: kept here, as in a browser.
        console.warn("can't hand the token to this app's engine:", e);
      }
    }
    this.update((list) => addEngine(list, engine));
  }

  /**
   * Mirrors the engines this app's engine keeps. The first time, hands it the tokens this app saved itself
   * before; a token stays here until its engine has it. Safe to repeat. Browsers keep their own list.
   */
  async sync() {
    // No window under the unit tests.
    if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return;
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      const controlled = () => invoke<SavedEngine[]>('controlled_engines');
      let kept = await controlled();
      /** Tokens its engine didn't take this time: listed still, and handed over again on the next start. */
      const failed: SavedEngine[] = [];
      if (!localStorage.getItem(HANDED_OVER_KEY)) {
        for (const e of toHandOver(this.list, kept)) {
          try {
            await invoke('keep_engine', { key: e.id, name: e.name, addresses: e.addresses, token: e.token });
          } catch (err) {
            console.warn(`can't hand ${e.name} to this app's engine:`, err);
            failed.push(e);
          }
        }
        kept = await controlled();
        if (!failed.length) localStorage.setItem(HANDED_OVER_KEY, '1');
      }
      this.update((list) => withControlled(list, [...kept, ...failed]));
    } catch (e) {
      // The headless engine serves this app: it keeps its own list.
      console.warn("can't read the engines this app's engine keeps:", e);
    }
  }
}

export const engines = new Engines();
void engines.sync();

/** This device's token from pairing (`POST /pair`) with the page's host; loopback pages need none. */
export function saveToken(token: string | null) {
  engines.update((list) => setToken(list, LOCAL_ID, token));
}

/** `url` with the current engine's token, for requests that can't send headers (`<img src>`, WebSocket). */
export function withToken(url: string): string {
  const token = engines.current.token;
  return token ? `${url}${url.includes('?') ? '&' : '?'}token=${encodeURIComponent(token)}` : url;
}

/** Whether what goes to `url` can be read on the network: neither encrypted nor staying on this device (as the tunnel's loopback proxy does). */
function inClear(url: string): boolean {
  const { protocol, hostname } = new URL(url);
  return protocol === 'ws:' && !/^(127\.\d+\.\d+\.\d+|\[::1\]|(.+\.)?localhost)$/.test(hostname);
}

/** Whether a `sign_in` is a login: signing out sends an empty one, and signing in through a browser only says so, or which one. */
const isLogin = (signIn: string | null | undefined) => !!signIn && !/^browser(:[a-z]+)?$/.test(signIn);

/** The engines linked to `pairing`'s, by key and name, to tell when they change. */
const linkedTo = (pairing: PairingState | null) => JSON.stringify(pairing?.linked.map((e) => [e.key, e.name]));

/** Whether `message` holds a password, token or cookies to sign in with. */
function holdsLogin(message: ClientMessage): boolean {
  if ('set_source' in message) return isLogin(message.set_source.sign_in) || !!message.set_source.add_server;
  if ('changes' in message) return Object.values(message.changes).some((c) => !!c && typeof c === 'object' && 'sign_in' in c && isLogin(c.sign_in));
  return 'pairing' in message && message.pairing.type === 'set_mpd_password' && !!message.pairing.password;
}

/** This device's own engine: the embedded one under Tauri, else the page's host. */
async function ownEngineUrl(): Promise<string> {
  if ('__TAURI_INTERNALS__' in window) {
    const { invoke } = await import('@tauri-apps/api/core');
    return invoke<string>('engine_url');
  }
  const scheme = location.protocol === 'https:' ? 'wss' : 'ws';
  return `${scheme}://${location.host}/ws`;
}

/**
 * A live connection to an engine. Reconnects on its own; state is reactive.
 */
export class EngineClient {
  status = $state<ConnectionStatus>('connecting');
  /** How the open connection goes; `null` for this device's own engine, or while not open. */
  via = $state<Via | null>(null);
  player = $state<PlayerState | null>(null);
  /** Tracks added to play before the context resumes. Raw (not deeply reactive): only ever replaced. */
  queue = $state.raw<QueueItem[]>([]);
  /** The context's entries from `offset` (all of a small one, a window of a big one). */
  context = $state.raw<{ offset: number; items: QueueItem[] }>({ offset: 0, items: [] });
  /** `null` until the engine reports it; engines without a library never do. */
  library = $state<LibraryStatus | null>(null);
  /** The host's integration settings; `null` until it sends them. */
  integrations = $state<IntegrationSettings | null>(null);
  /** The host's streaming sources (Settings → Sources). */
  sources = $state.raw<SourcesState | null>(null);
  /** What this connection's online search found so far; `null` while none runs. */
  online = $state.raw<OnlineResults | null>(null);
  #onlineSearch: string | null = null;
  /** What this connection may do; `null` until the engine says, when everything shows. */
  scopes = $state.raw<Scope[] | null>(null);
  /** Paired devices and pairing in progress; only Full clients get it. */
  pairing = $state.raw<PairingState | null>(null);
  /** The engine refused this device: never paired, or its token was revoked. */
  unpaired = $state(false);
  /** In a jam as a guest: the host's name, who else is in, and the rules (`pending` holds only this guest's adds). */
  jamView = $state.raw<{ host: string; guests: string[]; rules: JamRules; listen_along: boolean; linked: LinkedEngine[] } | null>(null);
  /** The engine's linked engines, which hold its songs that are elsewhere, and whether they can be reached; null if unknown. */
  linked = $derived(this.pairing?.linked ?? this.jamView?.linked ?? null);
  /** Why the host let this guest go; it doesn't try again. */
  gone = $state<Gone | null>(null);
  /** This connection is a guest in a jam, not a device in control. */
  readonly guest = !!engines.guest;
  /**
   * A guest's connection answers: false once something it sent has gone a second without anything at all
   * coming back (a network change, a dead socket), until something does. Open isn't enough to be back.
   */
  answering = $state(true);
  /** Where the engine serves HTTP (artwork), e.g. `http://127.0.0.1:7700`. */
  httpBase = $state('');
  /** Engine clock minus ours, so snapshot times (`sampled_at_ms`) can be read on our clock. */
  clockOffset = $state(0);
  error = $state<string | null>(null);

  /** The entry that is playing or paused, if any. */
  current: QueueItem | null = $derived(this.player?.current ?? null);

  #socket: Socket | null = null;
  #nextId = 1;
  #pending = new Map<number, { resolve: () => void; reject: (e: Error) => void }>();
  #queries = new Map<number, { resolve: (r: QueryResult) => void; reject: (e: Error) => void }>();
  #backoff = 250;
  /** Connection attempts so far, to try each of the engine's addresses in turn. */
  #attempts = 0;
  #closed = false;
  /** Visualisers listening for spectrum bands; the engine sends them only while there are any. */
  #bands = new Set<(bands: number[]) => void>();

  constructor() {
    void this.#connect();
    if (this.guest) this.#followNetwork();
  }

  /** Undoes {@link #followNetwork}. */
  #unfollowNetwork = () => {};

  /**
   * A guest redials as soon as the device changes networks (Wi-Fi to mobile data): its socket may sit on
   * the old one until TCP gives up, and its way to the host (LAN or iroh) may have changed.
   */
  #followNetwork() {
    // The browser's own signals: `online`, and a change of connection (it also says when only the speed
    // estimate changes, so a check costs a ping and drops nothing that still answers). The Android app
    // also says when the phone's default network changes (`motifNetworkChanged`, MainActivity.kt).
    const changed = () => this.#checkLink(false);
    const connection = (navigator as { connection?: EventTarget }).connection;
    window.addEventListener('online', changed);
    connection?.addEventListener('change', changed);
    const told = (lost: boolean) => this.#checkLink(lost);
    networkListeners.add(told);
    this.#unfollowNetwork = () => {
      window.removeEventListener('online', changed);
      connection?.removeEventListener('change', changed);
      networkListeners.delete(told);
    };
  }

  /**
   * The network may have changed: a socket that doesn't answer a ping within {@link PROBE_MS} is dropped and
   * redialled, and a redial that was waiting goes now. `lost`: the network in use went away, which takes a
   * LAN socket with it at once (an iroh one moves to the new network by itself).
   */
  #checkLink(lost: boolean) {
    trace(`network changed${lost ? ' (lost)' : ''}, socket ${this.#socket?.readyState ?? 'none'}`);
    this.#backoff = 250;
    const socket = this.#socket;
    if (socket?.readyState !== WebSocket.OPEN) {
      if (this.#retryTimer !== undefined) {
        clearTimeout(this.#retryTimer);
        this.#retryTimer = undefined;
        void this.#connect();
      }
      return;
    }
    if (lost && !engines.guest?.tunnel) return this.#drop(socket);
    const timer = setTimeout(() => this.#drop(socket), PROBE_MS);
    this.query({ type: 'status' }).then(
      () => clearTimeout(timer),
      () => clearTimeout(timer),
    );
  }

  /** Handles `socket` as closed now and redials: its close event may itself take minutes (a dead network). */
  #drop(socket: Socket) {
    if (socket !== this.#socket || socket.readyState !== WebSocket.OPEN) return;
    trace('no answer from the host: redialling');
    const closed = socket.onclose;
    socket.onclose = null;
    socket.onmessage = null;
    socket.close();
    closed?.call(socket, new CloseEvent('close', { code: 1006 }));
  }

  /** Sends a command; resolves once the engine accepts it. */
  send(command: Command): Promise<void> {
    const socket = this.#socket;
    if (!socket || socket.readyState !== WebSocket.OPEN) {
      return Promise.reject(new Error('not connected to the engine'));
    }
    // Controls are hidden where the scope is missing; gestures (double-click to play) are only ignored.
    // A jam guest's play, pause and next go through where the host allows them; the host refuses the rest.
    const guestMay = this.guest && !!this.jamRules?.options.guest_transport;
    if (!this.can(COMMAND_SCOPES[command.type]) && !guestMay) return Promise.resolve();
    this.#noteClear(command.type);
    const id = this.#nextId++;
    const message: ClientMessage = { id, command };
    socket.send(JSON.stringify(message));
    this.#awaiting();
    return new Promise((resolve, reject) => this.#pending.set(id, { resolve, reject }));
  }

  /** Changes the host's integration settings given in `changes`; shows failures in the UI. */
  setIntegrations(changes: IntegrationChanges): void {
    this.#setting((id) => ({ id, changes }));
  }

  /** Turns a host's source on or off, or signs it in or out; shows failures in the UI. */
  setSource(change: SourceChange): void {
    this.#setting((id) => ({ id, set_source: change }));
  }

  /** Searches online for `text`, replacing the last search, or with `null` stops it. */
  searchOnline(text: string | null): void {
    if (text === this.#onlineSearch) return;
    this.#onlineSearch = text;
    this.online = null;
    this.#setting((id) => ({ id, search_online: text }));
  }

  /** Sets the order songs play from and the mobile-data cap, sent whole; shows failures in the UI. */
  setRanking(ranking: Ranking): void {
    this.#setting((id) => ({ id, ranking }));
  }

  #setting(message: (id: number) => ClientMessage): void {
    this.#request(message).catch((e: Error) => (this.error = e.message));
  }

  /** Whether this connection may do what needs `scope`. */
  can(scope: Scope): boolean {
    return this.scopes?.includes(scope) ?? true;
  }

  /** Whether this connection may add songs: to the queue, or as a guest to the jam. */
  get canAdd(): boolean {
    return this.guest || this.can('queue');
  }

  /** What adding songs is called here. */
  get addLabel(): string {
    return this.guest ? 'Add to jam' : 'Add to queue';
  }

  /** The jam's rules, host or guest; `null` without a jam. */
  get jamRules(): JamRules | null {
    return this.pairing?.jam.session?.rules ?? this.jamView?.rules ?? null;
  }

  /** Whether this guest added queue entry `id` itself. */
  owns(id: number): boolean {
    return this.guest && !!this.jamRules?.added.some((a) => a.item === id && a.guest === engines.guest?.id);
  }

  /** A guest adds songs to the jam; resolves to whether the host took them (or holds them for approval). */
  addToJam(tracks: TrackRef[]): Promise<boolean> {
    // A new id for every add; a retry of the same message is a no-op on the host.
    return this.jam({ type: 'add', client_id: Math.floor(Math.random() * Number.MAX_SAFE_INTEGER), tracks });
  }

  /** Sends a pairing command; resolves to whether the engine carried it out. */
  pair(pairing: PairingCommand): Promise<boolean> {
    return this.#ask((id) => ({ id, pairing }));
  }

  /** Sends a jam command (options, approvals); resolves to whether the engine carried it out. */
  jam(jam: JamCommand): Promise<boolean> {
    return this.#ask((id) => ({ id, jam }));
  }

  /** Sends a message; failures show in the UI. */
  #ask(build: (id: number) => ClientMessage): Promise<boolean> {
    if (this.#socket?.readyState !== WebSocket.OPEN) {
      this.error = 'not connected to the engine';
      return Promise.resolve(false);
    }
    return this.#request(build).then(
      () => true,
      (e: Error) => {
        this.error = e.message;
        return false;
      },
    );
  }

  /** Sends a message; resolves once answered, rejects with the engine's refusal. */
  #request(build: (id: number) => ClientMessage): Promise<void> {
    const socket = this.#socket;
    if (!socket || socket.readyState !== WebSocket.OPEN) return Promise.reject(new Error('not connected to the engine'));
    const id = this.#nextId++;
    const message = build(id);
    if (this.#inClear && holdsLogin(message)) return this.#sendEncrypted(message);
    socket.send(JSON.stringify(message));
    this.#awaiting();
    return new Promise<void>((resolve, reject) => this.#pending.set(id, { resolve, reject }));
  }

  /** Whether the connection in use can be read on the network ({@link inClear}). */
  #inClear = false;

  /** Sends one message over the tunnel, which is encrypted, while the rest goes over the LAN; settles as {@link #request} does. */
  async #sendEncrypted(message: ClientMessage): Promise<void> {
    const refusal = "not sent: the connection isn't encrypted. Sign in from the Motif app, or on that device itself";
    if (!canTunnel()) throw new Error(refusal);
    // Tauri rejects with plain strings.
    const url = await this.#url({ kind: 'tunnel' }).catch((e: unknown) => Promise.reject(e instanceof Error ? e : new Error(String(e))));
    if (inClear(url)) throw new Error(refusal);
    const socket = new WebSocket(withToken(url));
    const timeout = setTimeout(() => socket.close(), TUNNEL_TIMEOUT_MS);
    try {
      await new Promise<void>((resolve, reject) => {
        socket.onopen = () => {
          // Signing in to a slow server can take the device longer.
          clearTimeout(timeout);
          socket.send(JSON.stringify(message));
        };
        socket.onmessage = (e) => {
          const answer = JSON.parse(e.data as string) as ServerMessage;
          if (answer.type !== 'response' || answer.id !== message.id) return;
          if (answer.error === null) resolve();
          else reject(new Error(answer.error));
        };
        socket.onclose = () => reject(new Error('no answer over the encrypted connection to that device: try again'));
      });
    } finally {
      clearTimeout(timeout);
      socket.close();
    }
  }

  /** Asks the library a question. */
  query(query: LibraryQuery): Promise<QueryResult> {
    const socket = this.#socket;
    if (!socket || socket.readyState !== WebSocket.OPEN) {
      return Promise.reject(new Error('not connected to the engine'));
    }
    const scope = queryScope(query);
    if (scope && !this.can(scope)) return Promise.resolve({ type: 'done' });
    this.#noteClear(query.type);
    const id = this.#nextId++;
    const message: ClientMessage = { id, query };
    socket.send(JSON.stringify(message));
    this.#awaiting();
    return new Promise((resolve, reject) => this.#queries.set(id, { resolve, reject }));
  }

  /**
   * Calls `listener` with each spectrum frame (32 bands, 0–255, about 30 a
   * second while playing). Returns the unsubscribe function; the engine stops
   * analysing once nobody listens.
   */
  onBands(listener: (bands: number[]) => void): () => void {
    this.#bands.add(listener);
    if (this.#bands.size === 1) this.#subscribe(true);
    return () => {
      if (this.#bands.delete(listener) && this.#bands.size === 0) this.#subscribe(false);
    };
  }

  /** Not awaited: a lost reply only means the connection dropped, and reconnecting subscribes again. */
  #subscribe(bands: boolean) {
    if (this.#socket?.readyState !== WebSocket.OPEN) return;
    const message: ClientMessage = { id: this.#nextId++, bands };
    this.#socket.send(JSON.stringify(message));
  }

  /** Like {@link send}, but shows failures in the UI instead of throwing. */
  run(command: Command): void {
    this.send(command).catch((e: Error) => (this.error = e.message));
  }

  /** Playing from a list sets a new context, which clears the queue: say so when that drops tracks. */
  #noteClear(type: string) {
    // Untracked: an effect that sends commands mustn't rerun when the queue changes.
    const n = untrack(() => this.queue.length);
    if (n && (type === 'set_context' || type === 'play' || type === 'play_album')) {
      toasts.show(`Queue cleared (${n} ${n === 1 ? 'track' : 'tracks'})`);
    }
  }

  /** Whether {@link #link} ran for this connection's engine. */
  #linked = false;

  /**
   * Links this app's engine with the other engine in control, which lets it
   * sync: each records the other's key. Sent on connecting, for pairings from
   * before links too; repeating it is harmless. Browsers have no engine.
   */
  async #link() {
    const { id, name, addresses } = engines.current;
    if (this.#linked || id === LOCAL_ID || !('__TAURI_INTERNALS__' in window)) return;
    this.#linked = true;
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      // The other engine learns this one's key first: dialled before, it
      // would refuse an engine it doesn't know, which unlinks it here.
      const key = await invoke<string>('own_engine_key');
      if (await this.pair({ type: 'set_engine_key', key })) {
        // Pairing is mutual: the other engine gets the token to control this app's.
        const token = await invoke<string | null>('link_engine', { key: id, name, addresses });
        if (token) await this.pair({ type: 'set_engine_key', key, token });
      }
    } catch (e) {
      // The headless engine serves this app: nothing here to link.
      console.warn("can't link the engines:", e);
    }
  }

  close() {
    this.#closed = true;
    // Its link is to this engine only.
    remote?.close();
    remote = null;
    this.#unserve?.();
    this.#unfollowNetwork();
    this.#socket?.close();
  }

  /** The WebSocket URL for `route`; the tunnel's is a loopback proxy this app's engine runs. */
  async #url(route: Route): Promise<string> {
    if (route.kind === 'own') return ownEngineUrl();
    if (route.kind === 'lan') return `ws://${route.address}/ws`;
    const { invoke } = await import('@tauri-apps/api/core');
    const guest = engines.guest;
    if (guest) return `ws://${guest.address}/ws`;
    return `ws://${await invoke<string>('tunnel', { key: engines.current.id })}/ws`;
  }

  /** Shows the tunnel's route now and every {@link VIA_POLL_MS} while open. */
  #followTunnel(): () => void {
    const check = async () => {
      try {
        const { invoke } = await import('@tauri-apps/api/core');
        const reach = await invoke<string>('tunnel_reach', { key: engines.current.id });
        if (this.via) this.via = reach === 'relayed' ? 'relayed' : 'internet';
      } catch {
        // Shown as before until the next check.
      }
    };
    this.via = 'internet';
    void check();
    const timer = setInterval(() => void check(), VIA_POLL_MS);
    return () => clearInterval(timer);
  }

  async #connect() {
    // Stays `closed` while reconnecting, so a lost engine reads as lost.
    // The static guest page after a reload: its link went with the page.
    const relink = !!engines.guest?.tunnel && !canTunnel() && !link;
    if (this.guest && (this.#attempts > 0 || relink)) {
      // A dropped guest joins again, in its own place while the host still has it.
      // shortcut: the host lets a guest go with its last connection, so after a real drop the new token is a new guest and songs added before no longer count as its own; keep a guest's place for a while on the host if that matters.
      const since = Date.now();
      const why = await engines.rejoin();
      trace(`rejoined in ${Date.now() - since} ms: ${why ?? `ok via ${engines.guest?.tunnel ? 'iroh' : engines.guest?.address}`}`);
      if (this.#closed) return;
      if (why === 'unreachable') return this.#retry();
      if (why) {
        this.gone = why;
        engines.letGo();
        return;
      }
    }
    let socket: Socket;
    const guest = engines.guest;
    // A guest goes the way its join found; a lost one joins again first, which finds the way anew.
    const route: Route = guest ? (guest.tunnel ? { kind: 'tunnel' } : { kind: 'lan', address: guest.address }) : routeAt(engines.current, this.#attempts, canTunnel());
    this.#attempts++;
    this.#inClear = false;
    try {
      if (guest?.tunnel && link) {
        // The static guest page: over its iroh link; covers through its service worker.
        this.#unserve ??= serveWorker((path) => (link ? link.fetch(path) : Promise.reject(new Error('not in the jam'))));
        this.httpBase = (await startWorker()) ?? '';
        socket = link.socket(withToken('/ws'));
      } else if (route.kind === 'tunnel' && !canTunnel()) {
        // A paired browser away from home, on the hosted page: over its own iroh link.
        const away = engines.current.away;
        if (!away) throw new Error('no way to this engine from here');
        if (!remote || remote.closed) {
          remote?.close();
          remote = null;
          remote = await WebLink.remote(away);
        }
        this.#unserve ??= serveWorker((path) => (remote ? remote.fetch(path) : Promise.reject(new Error('not connected'))));
        this.httpBase = (await startWorker()) ?? '';
        socket = remote.socket(withToken('/ws'));
      } else {
        const url = await this.#url(route);
        this.#inClear = inClear(url);
        this.httpBase = url.replace(/^ws/, 'http').replace(/\/ws$/, '');
        socket = new WebSocket(withToken(url));
      }
    } catch (e) {
      // A guest's connection notice says it's trying again; this would only repeat it.
      if (!this.guest) this.error = String(e);
      this.#retry();
      return;
    }
    this.#socket = socket;
    let opened = false;
    let stopFollowing = () => {};
    // The engine's own (loopback) answers at once.
    const wait = { own: undefined, lan: CONNECT_TIMEOUT_MS, tunnel: TUNNEL_TIMEOUT_MS }[route.kind];
    const timeout = wait ? setTimeout(() => socket.close(), wait) : undefined;

    const dialled = Date.now();
    socket.onopen = () => {
      if (this.guest) trace(`open via ${route.kind} in ${Date.now() - dialled} ms`);
      opened = true;
      clearTimeout(timeout);
      this.status = 'open';
      if (route.kind === 'lan') this.via = 'lan';
      // Browsers have no UDP: the static page's link always goes through the relay.
      if (route.kind === 'tunnel' && !canTunnel() && (link || remote)) this.via = 'relayed';
      // shortcut: a jam guest's tunnel always shows as the internet; ask the proxy how it goes if relayed guests need telling apart.
      else if (route.kind === 'tunnel' && this.guest) this.via = 'internet';
      else if (route.kind === 'tunnel') stopFollowing = this.#followTunnel();
      this.error = null;
      this.#backoff = 250;
      if (this.#bands.size) this.#subscribe(true);
      // A browser guest plays along over this connection (listen/player.ts); the app's engine does on its own.
      if (this.guest && !canTunnel()) {
        browserListen.attach({
          ask: (build) => this.#request(build),
          post: (build) => socket.send(JSON.stringify(build(this.#nextId++))),
        });
      }
    };
    socket.onprogress = () => this.#progress();
    socket.binaryType = 'arraybuffer';
    socket.onmessage = (e) => (typeof e.data === 'string' ? this.#handle(JSON.parse(e.data) as ServerMessage) : browserListen.audio(e.data));
    socket.onclose = (e) => {
      if (this.guest) trace(`closed (${e.code}) after ${opened ? 'opening' : `${Date.now() - dialled} ms, never open`}`);
      clearTimeout(timeout);
      clearTimeout(this.#stall);
      this.#stall = undefined;
      clearTimeout(this.#quiet);
      this.#quiet = undefined;
      stopFollowing();
      if (opened && this.guest && !canTunnel()) browserListen.detach();
      this.via = null;
      this.status = 'closed';
      for (const { reject } of [...this.#pending.values(), ...this.#queries.values()]) {
        reject(new Error('connection closed'));
      }
      this.#pending.clear();
      this.#queries.clear();
      const why = this.guest ? gone(e.code, canTunnel()) : null;
      if (why) {
        this.gone = why;
        engines.letGo();
        return;
      }
      // A refused WebSocket says nothing about why: ask over HTTP whether it was the token (a guest joins again).
      if (!opened && !this.guest) void this.#checkPaired();
      else this.#retry();
    };
  }

  async #checkPaired() {
    try {
      const response = await fetch(withToken(`${this.httpBase}/art/probe`), { signal: AbortSignal.timeout(CONNECT_TIMEOUT_MS) });
      if (response.status === 401) {
        this.status = 'closed';
        this.unpaired = true;
        return;
      }
    } catch {
      // Unreachable: try again as usual.
    }
    this.#retry();
  }

  /** Stops answering the service worker over the link. */
  #unserve: (() => void) | undefined;

  /** The redial waiting for its backoff, if one is. */
  #retryTimer: ReturnType<typeof setTimeout> | undefined;

  #retry() {
    if (this.#closed) return;
    this.#retryTimer = setTimeout(() => {
      this.#retryTimer = undefined;
      void this.#connect();
    }, this.#backoff);
    this.#backoff = Math.min(this.#backoff * 2, MAX_BACKOFF_MS);
  }

  /** Pending while a guest waits for an answer: fires if nothing at all comes back in time. */
  #stall: ReturnType<typeof setTimeout> | undefined;

  /**
   * A guest sent something that wants an answer: if nothing at all arrives for {@link STALL_MS}, its socket is
   * taken as dead and dropped, which redials. After a switch from Wi-Fi to mobile data the old socket can
   * stay open, unanswered, until TCP gives up minutes later: it looked connected, and lists stayed empty.
   */
  #awaiting() {
    if (!this.guest) return;
    this.#quiet ??= setTimeout(() => {
      this.#quiet = undefined;
      this.answering = false;
      trace('not answering');
    }, QUIET_MS);
    if (this.#stall) return;
    const socket = this.#socket;
    this.#stall = setTimeout(() => {
      this.#stall = undefined;
      if (socket) this.#drop(socket);
    }, STALL_MS);
  }

  /** Pending while a guest waits for an answer: marks it not answering if nothing comes in {@link QUIET_MS}. */
  #quiet: ReturnType<typeof setTimeout> | undefined;

  /** Anything arriving shows the connection works; the watch starts over for what is still waiting. */
  #heard() {
    clearTimeout(this.#quiet);
    this.#quiet = undefined;
    clearTimeout(this.#stall);
    this.#stall = undefined;
    if (!this.answering) trace('answering again');
    this.answering = true;
  }

  /** Part of a message came: a big answer through a slow relay takes longer than the watch allows (#352). */
  #progress() {
    this.#heard();
    if (this.#pending.size || this.#queries.size) this.#awaiting();
  }

  #handle(message: ServerMessage) {
    this.#heard();
    this.#dispatch(message);
    // After the message is handled: an answer leaves its request's place, which mustn't count as waiting
    // (it did, so every answer re-armed the watch, which then dropped a working connection).
    if (this.#pending.size || this.#queries.size) this.#awaiting();
  }

  #dispatch(message: ServerMessage) {
    switch (message.type) {
      case 'hello':
        // shortcut: ignores network latency (ms on a LAN), measure round trips when listen-along needs tighter sync (phase 7).
        this.clockOffset = message.now_ms - Date.now();
        // Engines from before #237 send no name.
        if (this.guest) engines.nameHost(message.engine_name);
        else if (message.engine_name && engines.current.id !== LOCAL_ID) {
          engines.update((list) => setName(list, list.current, message.engine_name));
        }
        this.error = versionProblem(message.protocol_version, PROTOCOL_VERSION, message.engine_name || engines.current.name) ?? this.error;
        // The engine forgot the online search with the old connection: ask again.
        if (this.#onlineSearch !== null) {
          const search = this.#onlineSearch;
          this.online = null;
          this.#setting((id) => ({ id, search_online: search }));
        }
        break;
      case 'clock':
        browserListen.heard(message);
        break;
      case 'response': {
        const pending = this.#pending.get(message.id);
        this.#pending.delete(message.id);
        if (message.error === null) pending?.resolve();
        else if (pending) pending.reject(new Error(message.error));
        else this.error = message.error;
        break;
      }
      case 'query_result': {
        const pending = this.#queries.get(message.id);
        this.#queries.delete(message.id);
        if (message.result) pending?.resolve(message.result);
        else pending?.reject(new Error(message.error ?? 'query failed'));
        break;
      }
      case 'event':
        if (message.event.type === 'state') {
          this.player = message.event.state;
        } else if (message.event.type === 'queue') {
          this.queue = message.event.items;
        } else if (message.event.type === 'context') {
          this.context = { offset: message.event.offset, items: message.event.items };
        } else if (message.event.type === 'library') {
          this.library = message.event.status;
        } else if (message.event.type === 'integrations') {
          this.integrations = message.event.settings;
        } else if (message.event.type === 'sources') {
          this.sources = message.event.state;
        } else if (message.event.type === 'online') {
          // A stopped or replaced search's last results may still be on the way.
          if (message.event.results.search === this.#onlineSearch) this.online = message.event.results;
        } else if (message.event.type === 'access') {
          this.scopes = message.event.scopes;
          if (this.scopes.includes('sync')) void this.#link();
        } else if (message.event.type === 'pairing') {
          const before = linkedTo(this.pairing);
          this.pairing = message.event.state;
          // A device that paired with (or unlinked from) this app's engine by itself: listed without a restart.
          if (engines.current.id === LOCAL_ID && !engines.guest && linkedTo(this.pairing) !== before) void engines.sync();
        } else if (message.event.type === 'jam') {
          const { host, guests, rules, listen_along, linked } = message.event;
          this.jamView = { host, guests, rules, listen_along, linked };
        } else if (message.event.type === 'listen') {
          browserListen.heard(message);
        } else if (message.event.type === 'bands') {
          for (const listener of this.#bands) listener(message.event.bands);
        }
        break;
    }
  }
}

/**
 * Playback position extrapolated between engine snapshots, so the UI shows
 * progress without the engine streaming updates. It ticks once per second of
 * playback (enough for time labels); progress bars step a pixel at a time in
 * between on their own (see Slider's `running`), so nothing runs every frame.
 */
export class PlaybackPosition {
  /** Our wall clock (`Date.now()`) at the last tick. */
  #now = $state(Date.now());
  private engine: EngineClient;

  constructor(engine: EngineClient) {
    this.engine = engine;
  }

  get ms(): number {
    return this.at(this.#now);
  }

  /** Whether the position moves: playing, and the song (or where it was sought to) is heard. */
  get running(): boolean {
    const player = this.engine.player;
    return player?.status === 'playing' && !player.loading;
  }

  /** The position at wall clock time `now`, for timers that need it to the millisecond, not the second. */
  at(now: number): number {
    const player = this.engine.player;
    if (!player) return 0;
    if (!this.running) return player.position_ms;
    // Snapshots are taken when something changes, so one can be old: a client
    // that connects mid-track gets the one from when the track started.
    const position = player.position_ms + Math.max(0, now + this.engine.clockOffset - player.sampled_at_ms);
    return Math.min(position, this.engine.current?.track.duration_ms ?? Infinity);
  }

  /** Call from an `$effect`; ticks on each whole second of playback while playing. */
  track(): (() => void) | undefined {
    if (!this.running) return;
    let timer: ReturnType<typeof setTimeout>;
    const tick = () => {
      const now = Date.now();
      this.#now = now;
      // Not `this.ms`: reading `#now` here makes the calling effect rerun on
      // its own write, which loops for as long as the clock moves on between
      // runs (a phone at 70% of a core, Svelte's update limit hit each tick).
      timer = setTimeout(tick, 1000 - (this.at(now) % 1000));
    };
    tick();
    return () => clearTimeout(timer);
  }
}
