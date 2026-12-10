import { SvelteMap } from 'svelte/reactivity';
import { withToken, type EngineClient } from './engine.svelte';
import type { LibraryAlbum } from './protocol/LibraryAlbum';
import type { LibraryTrack } from './protocol/LibraryTrack';
import type { PlayedTrack } from './protocol/PlayedTrack';
import type { QueryResult } from './protocol/QueryResult';
import type { SortRule } from './protocol/SortRule';
import type { TrackFilter } from './protocol/TrackFilter';
import type { TrackGroup } from './protocol/TrackGroup';
import type { TrackImage } from './protocol/TrackImage';
import type { TrackRef } from './protocol/TrackRef';

/** Lists hold every track unless filtered. */
export const NO_FILTER: TrackFilter = { favourite: false, this_device: false };

/** Rows fetched per request. */
const PAGE = 200;
/** Fewest ms between refetches while the library keeps changing. */
const SYNC_INTERVAL = 1000;

/**
 * A paged view of a library list (tracks or albums). Rows are fetched in
 * pages as they are asked for, and everything is refetched when the library
 * changes, so even a huge library never crosses the wire at once.
 */
abstract class PagedList<T> {
  total = $state(0);
  /** Set once the first page (and the total) has arrived. */
  loaded = $state(false);
  /** Pages stay after a library change (stale) until their refetch lands. */
  #pages = new Map<number, { rows: T[]; revision: number }>();
  #loading = new Set<number>();
  #version = $state(0);
  #revision = -1;
  #synced = 0;
  #seeking = false;
  #timer: ReturnType<typeof setTimeout> | undefined;
  #anchor: { index: number; key: string | null } | null = null;
  /** Called with the anchor row's new index when rows were inserted or removed above it. */
  onShift?: (index: number) => void;

  constructor(
    protected engine: EngineClient,
    readonly search: string | null,
    readonly sort: SortRule[] = [],
    readonly filter: TrackFilter = NO_FILTER,
  ) {}

  /** What the rows depend on: a number that grows whenever they may change. */
  protected version(): number | undefined {
    return changes(this.engine);
  }

  /** Refetches if the library changed. Call from an `$effect`. */
  sync() {
    const revision = this.version();
    if (revision === undefined || revision === this.#revision || this.engine.status !== 'open') return;
    // A scan bumps the revision every few hundred files; don't refetch on each.
    const wait = this.#synced + SYNC_INTERVAL - Date.now();
    if (this.#revision >= 0 && wait > 0) {
      this.#timer ??= setTimeout(() => {
        this.#timer = undefined;
        this.sync();
      }, wait);
      return;
    }
    this.#pin();
    this.#synced = Date.now();
    this.#revision = revision;
    this.#load(0);
    this.refresh();
  }

  /** Remembers the first visible row so a shift of the rows above it can be reported. */
  setAnchor(index: number) {
    this.#anchor = { index, key: null };
    this.#pin();
  }

  /** Names the anchor row; its page may not have been loaded when the anchor was set. */
  #pin() {
    const a = this.#anchor;
    const row = a && this.#pages.get(Math.floor(a.index / PAGE))?.rows[a.index % PAGE];
    if (a && row) a.key ??= this.key(row);
  }

  /** Row `i`, or `undefined` while its page loads. */
  get(i: number): T | undefined {
    void this.#version;
    const page = Math.floor(i / PAGE);
    const cached = this.#pages.get(page);
    if (cached?.revision !== this.#revision) this.#load(page);
    return cached?.rows[i - page * PAGE];
  }

  /** Fetches rows `from` to `to` in one request where they aren't loaded yet, e.g. for Ctrl+A. */
  async load(from: number, to: number) {
    const first = Math.floor(from / PAGE);
    const last = Math.floor(to / PAGE);
    const fresh = (page: number) => this.#pages.get(page)?.revision === this.#revision;
    let start = first;
    while (start <= last && fresh(start)) start++;
    let end = last;
    while (end >= start && fresh(end)) end--;
    if (start > end) return;
    const revision = this.#revision;
    const { total, rows } = await this.fetch(start * PAGE, (end - start + 1) * PAGE);
    for (let page = start; page <= end; page++) {
      this.#pages.set(page, { rows: rows.slice((page - start) * PAGE, (page - start + 1) * PAGE), revision });
    }
    this.total = total;
    this.#version++;
  }

  #load(page: number) {
    if (this.#loading.has(page) || this.engine.status !== 'open') return;
    this.#loading.add(page);
    // Deferred: rows are asked for while rendering, which may not change state.
    queueMicrotask(() => {
      const revision = this.#revision;
      this.fetch(page * PAGE, PAGE)
        .then(async ({ total, rows }) => {
          const a = this.#anchor;
          // The anchor row left its page: find it before swapping, so the view doesn't show the wrong rows meanwhile.
          if (a?.key && page === Math.floor(a.index / PAGE) && !this.#seeking && !rows.some((r) => this.key(r) === a.key)) {
            this.total = total;
            await this.#seek(a, revision);
          }
          this.#pages.set(page, { rows, revision });
          this.total = total;
          this.loaded = true;
          this.#version++;
          this.#land(page, rows);
        })
        .catch((e: Error) => {
          console.warn('library page', e.message);
          // Cut off (the connection dropped as a guest changed networks): the next sync, as the connection
          // opens again, loads it anew. Otherwise an empty list asks for no rows and stays empty.
          this.#revision = -1;
        })
        .finally(() => this.#loading.delete(page));
    });
  }

  /** Moves the anchor if `rows` hold it at another index; true if they hold it. */
  #land(page: number, rows: T[]): boolean {
    const a = this.#anchor;
    const at = a?.key ? rows.findIndex((row) => this.key(row) === a.key) : -1;
    if (!a || at < 0) return false;
    if (page * PAGE + at !== a.index) {
      a.index = page * PAGE + at;
      this.onShift?.(a.index);
    }
    return true;
  }

  /** The anchor row left its page: look for it in nearby pages, nearest first. */
  async #seek(a: { index: number; key: string | null }, revision: number) {
    this.#seeking = true;
    const home = Math.floor(a.index / PAGE);
    const last = Math.ceil(this.total / PAGE) - 1;
    try {
      // shortcut: gives up after 10 pages each way; a bigger shift is left where it is.
      for (let k = 1; k <= 10 && this.#anchor === a && revision === this.#revision; k++) {
        for (const page of [home + k, home - k]) {
          if (page < 0 || page > last) continue;
          const { total, rows } = await this.fetch(page * PAGE, PAGE);
          this.#pages.set(page, { rows, revision });
          this.total = total;
          this.#version++;
          if (this.#land(page, rows)) return;
        }
      }
    } catch (e) {
      console.warn('library seek', (e as Error).message);
    } finally {
      this.#seeking = false;
    }
  }

  /** Identifies a row across refetches. */
  protected abstract key(row: T): string;
  protected abstract fetch(offset: number, limit: number): Promise<{ total: number; rows: T[] }>;
  /** Fetches anything else that goes with the list. */
  protected refresh() {}
}

export class LibraryTracks extends PagedList<LibraryTrack> {
  /** Album runs in list order, for headers and for finding an album. */
  groups = $state.raw<TrackGroup[]>([]);

  protected key(row: LibraryTrack) {
    return row.track.id;
  }

  protected async fetch(offset: number, limit: number) {
    const result = await this.engine.query({ type: 'tracks', search: this.search, sort: this.sort, filter: this.filter, offset, limit });
    if (result.type !== 'tracks') throw new Error(`unexpected ${result.type}`);
    return { total: result.total, rows: result.tracks };
  }

  protected refresh() {
    this.engine
      .query({ type: 'groups', search: this.search, sort: this.sort, filter: this.filter })
      .then((result: QueryResult) => {
        if (result.type === 'groups') this.groups = result.groups;
      })
      // Cut off with the first page (a dropped connection), which makes the next sync refetch both.
      .catch((e: Error) => console.warn('library groups', e.message));
  }
}

export class LibraryAlbums extends PagedList<LibraryAlbum> {
  protected key(row: LibraryAlbum) {
    return row.key;
  }

  protected async fetch(offset: number, limit: number) {
    const result = await this.engine.query({ type: 'albums', search: this.search, sort: this.sort, filter: this.filter, offset, limit });
    if (result.type !== 'albums') throw new Error(`unexpected ${result.type}`);
    return { total: result.total, rows: result.albums };
  }
}

/** Tracks that counted as played, newest first; a track played twice is two rows. */
export class RecentPlays extends PagedList<PlayedTrack> {
  protected version() {
    return playsVersion(this.engine);
  }

  protected key(row: PlayedTrack) {
    return `${row.track.track.id}@${row.played_at}`;
  }

  protected async fetch(offset: number, limit: number) {
    const result = await this.engine.query({ type: 'recently_played', offset, limit });
    if (result.type !== 'played') throw new Error(`unexpected ${result.type}`);
    return { total: result.total, rows: result.plays };
  }
}

/** The library's changes, and its marks (hearts, ratings), which rows show: counters only grow, so their sum changes whenever any does. */
function changes(engine: EngineClient) {
  const status = engine.library;
  return status ? status.revision + status.ratings : undefined;
}

/** As `changes`, with plays. */
function playsVersion(engine: EngineClient) {
  const status = engine.library;
  return status ? status.revision + status.ratings + status.plays : undefined;
}

/** Albums with a track that counted as played, the latest play first. */
export class RecentAlbums extends PagedList<LibraryAlbum> {
  protected version() {
    return playsVersion(this.engine);
  }

  protected key(row: LibraryAlbum) {
    return row.key;
  }

  protected async fetch(offset: number, limit: number) {
    const result = await this.engine.query({ type: 'recently_played_albums', offset, limit });
    if (result.type !== 'albums') throw new Error(`unexpected ${result.type}`);
    return { total: result.total, rows: result.albums };
  }
}

/**
 * Shared library state for the UI: list views (cached per search and order, so
 * switching layouts reuses fetched pages) and details looked up per track.
 */
export class LibraryClient {
  #tracks = new Map<string, LibraryTracks>();
  #albums = new Map<string, LibraryAlbums>();
  /** Path → library details, or `null` if the file isn't in the library. */
  #details = new SvelteMap<string, LibraryTrack | null>();
  #wanted = new Set<string>();
  /** Path → seek bar waveform, or `null` if there is none (not in the library, can't be decoded). */
  #waveforms = new SvelteMap<string, number[] | null>();
  #decoding = new Set<string>();
  #revision = -1;
  #refreshed = 0;
  private engine: EngineClient;
  readonly recentPlays: RecentPlays;
  readonly recentAlbums: RecentAlbums;

  /** Whether lists hold only this device's songs (the setting). */
  #thisDevice: () => boolean;

  constructor(engine: EngineClient, thisDevice: () => boolean = () => false) {
    this.engine = engine;
    this.#thisDevice = thisDevice;
    this.recentPlays = new RecentPlays(engine, null);
    this.recentAlbums = new RecentAlbums(engine, null);
  }

  get status() {
    return this.engine.library;
  }

  /** `filter`, limited to this device's songs while the setting says so; every list query takes it. */
  scope(filter: TrackFilter = NO_FILTER): TrackFilter {
    return { ...filter, this_device: this.#thisDevice() };
  }

  tracks(search: string | null, sort: SortRule[] = [], filter: TrackFilter = NO_FILTER): LibraryTracks {
    const scoped = this.scope(filter);
    return cached(this.#tracks, search, sort, () => new LibraryTracks(this.engine, search, sort, scoped), scoped);
  }

  albums(search: string | null, sort: SortRule[] = []): LibraryAlbums {
    const scoped = this.scope();
    return cached(this.#albums, search, sort, () => new LibraryAlbums(this.engine, search, sort, scoped), scoped);
  }

  /** Library details for a queued or playing track; `undefined` while being looked up. */
  details(track: TrackRef | undefined): LibraryTrack | null | undefined {
    // `jam`: the song a jam host plays, played along with; its engine has the host's details.
    if (track?.source !== 'local' && track?.source !== 'jam') return null;
    // Details can change with the library (e.g. new artwork).
    const revision = changes(this.engine) ?? -1;
    if (revision !== this.#revision && Date.now() - this.#refreshed >= SYNC_INTERVAL) {
      this.#revision = revision;
      this.#refreshed = Date.now();
      // Keep what's known (stale) and look it all up again.
      for (const path of this.#details.keys()) this.#wanted.add(path);
      if (this.#wanted.size) queueMicrotask(() => this.#lookup());
    }
    const known = this.#details.get(track.id);
    // Asked again once connected (read here, so callers rerun then): a reconnecting guest's new song
    // looked up while the connection was down stayed without its cover until the library changed.
    if (known === undefined && (this.engine.status !== 'open' || !this.engine.library)) return null;
    if (known === undefined && !this.#wanted.has(track.id)) {
      this.#wanted.add(track.id);
      // Batch everything asked for in one render into one lookup.
      if (this.#wanted.size === 1) queueMicrotask(() => this.#lookup());
    }
    return known;
  }

  /** Marks (or unmarks) library tracks as favourites; shown at once, then sent. Safe to repeat. */
  setFavourite(tracks: TrackRef[], favourite: boolean) {
    this.#mark(tracks, { favourite }, (paths) => ({ type: 'set_favourite', paths, favourite }));
  }

  /** Rates library tracks in half stars (1 to 10), or clears the rating with `null`. */
  setRating(tracks: TrackRef[], rating: number | null) {
    this.#mark(tracks, { rating }, (paths) => ({ type: 'set_rating', paths, rating }));
  }

  #mark(tracks: TrackRef[], patch: Partial<LibraryTrack>, query: (paths: string[]) => Parameters<EngineClient['query']>[0]) {
    const paths = tracks.filter((t) => t.source === 'local').map((t) => t.id);
    if (!paths.length) return;
    for (const path of paths) {
      const known = this.#details.get(path);
      if (known) this.#details.set(path, { ...known, ...patch });
    }
    this.engine.query(query(paths)).catch((e: Error) => (this.engine.error = e.message));
  }

  #lookup() {
    const paths = [...this.#wanted];
    this.#wanted.clear();
    if (!paths.length) return;
    // Not connected after all: nothing is known, and they are asked for again once it is.
    if (this.engine.status !== 'open' || !this.engine.library) return;
    this.engine
      .query({ type: 'lookup', paths })
      .then((result) => {
        const found = new Map(result.type === 'tracks' ? result.tracks.map((t) => [t.track.id, t]) : []);
        for (const path of paths) this.#details.set(path, found.get(path) ?? null);
      })
      // Cut off (the connection dropped): asked for again on the next render.
      .catch(() => {});
  }

  /**
   * The seek bar waveform of a library track; `undefined` until it arrives. The engine decodes a track the first
   * time (a fraction of a second, about two for an hour-long file), so call {@link prefetchWaveforms} for what plays next.
   */
  waveform(track: TrackRef | undefined): number[] | null | undefined {
    if (track?.source !== 'local' || !this.engine.library) return null;
    // Deferred: this is asked for while rendering, which may not change state.
    if (!this.#waveforms.has(track.id) && !this.#decoding.has(track.id)) queueMicrotask(() => this.prefetchWaveforms([track]));
    return this.#waveforms.get(track.id);
  }

  /** Has the engine make (or recall) these tracks' waveforms, one at a time, so they show at once when played. */
  async prefetchWaveforms(tracks: TrackRef[]) {
    for (const { source, id } of tracks) {
      if (source !== 'local' || this.#waveforms.has(id) || this.#decoding.has(id) || this.engine.status !== 'open') {
        continue;
      }
      this.#decoding.add(id);
      const levels = await this.engine
        .query({ type: 'waveform', path: id })
        .then((r) => (r.type === 'waveform' ? r.levels : null))
        .catch(() => null);
      this.#decoding.delete(id);
      // Lost connection: ask again later rather than remember there is none.
      if (levels === null && this.engine.status !== 'open') continue;
      // A handful is plenty: the playing track and the next few.
      if (this.#waveforms.size >= 20) this.#waveforms.delete(this.#waveforms.keys().next().value!);
      this.#waveforms.set(id, levels);
    }
  }

  /** URL of artwork `art` sharp at `size` pixels on this screen, or exactly `size` image pixels if `exact`. */
  artUrl(art: string, size: number, exact = false): string {
    // Through a relay (~1 Mbit/s for the host's whole upload) covers come at CSS pixels, at most 512: a phone's
    // grid at its pixel ratio asked for 1024-pixel covers of ~460 kB each, which held up the audio (#336).
    const relayed = this.engine.via === 'relayed';
    const wanted = size * (relayed ? 1 : (globalThis.devicePixelRatio ?? 1));
    // Whole steps keep the server's thumbnail cache small; past them the original, except on phones.
    const phone = globalThis.matchMedia?.('(max-width: 700px)').matches;
    const step = ART_STEPS.find((s) => wanted <= s) ?? (relayed ? 512 : phone ? 1024 : null);
    const pixels = exact ? size : step;
    return withToken(`${this.engine.httpBase}/art/${art}${pixels ? `?size=${pixels}` : ''}`);
  }

  /** All images of the track at `path` (cover, back, booklet…), its own art first. */
  async images(path: string): Promise<TrackImage[]> {
    if (!this.engine.httpBase) return [];
    const response = await fetch(withToken(`${this.engine.httpBase}/images?track=${encodeURIComponent(path)}`));
    return response.ok ? response.json() : [];
  }
}

/**
 * Image pixels the player bar asks for at any pixel ratio: the engine makes this size for all artwork after a
 * scan (`library::BAR_ART_SIZE`), so the bar's cover shows at once. Sharp at 48px up to a ratio of about 2.7.
 */
export const BAR_ART_SIZE = 128;

/** Thumbnail sizes the engine is asked for, in image pixels. */
const ART_STEPS = [64, 128, 256, 512, 1024];

function cached<T>(map: Map<string, T>, search: string | null, sort: SortRule[], make: () => T, filter?: TrackFilter): T {
  const key = JSON.stringify([search ?? '', sort, filter ?? null]);
  let value = map.get(key);
  if (!value) {
    // Keep a handful of searches and orders; the oldest go first.
    if (map.size > 8) map.delete(map.keys().next().value!);
    value = make();
    map.set(key, value);
  }
  return value;
}

/** What a caller last showed. */
export interface Shown<T> {
  list?: T;
}

/** `next` once its first page is in; until then what was shown stays, so a new order doesn't blank the view. */
export function hold<T extends PagedList<unknown>>(next: T, shown: Shown<T>): T {
  if (!next.loaded && shown.list) {
    next.sync(); // start the fetch; `loaded` flipping re-runs whoever asked
    return shown.list;
  }
  return (shown.list = next);
}
