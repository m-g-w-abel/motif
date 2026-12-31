import { contextMenu, type MenuItem } from './contextMenu.svelte';
import type { EngineClient } from './engine.svelte';
import type { Picking } from './picking';
import type { LibraryQuery } from './protocol/LibraryQuery';
import type { OnlinePlaylist } from './protocol/OnlinePlaylist';
import type { Playlist } from './protocol/Playlist';
import type { PlaylistEntry } from './protocol/PlaylistEntry';
import type { StreamedSong } from './protocol/StreamedSong';
import type { TrackRef } from './protocol/TrackRef';
import { moveItem } from './reorder';
import { addedPaths, canAddStreamed, skippedNote, streamedSong } from './streamed';
import { toasts } from './toast.svelte';

/** Songs to put in a playlist, asked for once one is chosen; `adds`: the streamed of them, as Add to library takes them. */
export type Songs = Pick<Picking, 'tracks' | 'adds' | 'skipped'>;

/** An id for a playlist or an addition, made here so a retried command finds its earlier self. */
// crypto.randomUUID needs a secure context, which a phone browsing an engine over http isn't.
const newId = () => Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, '0')).join('');

/** A drag of entry `from` to index `to`, as the engine takes it: the entry and the one it now goes before. */
export function moveCommand(items: readonly string[], from: number, to: number): { item: string; before: string | null } {
  const next = moveItem(items, from, to);
  return { item: items[from], before: next[to + 1] ?? null };
}

/** Saved playlists, kept by the engine's library. */
export class Playlists {
  list = $state<Playlist[]>([]);
  /** What `PlaylistPrompt.svelte` is asking: a name (`value`), or to confirm `action` when `value` is null (`detail` saying why). */
  asking = $state<{ title: string; detail?: string; value: string | null; action: string; done: (answer: string | null) => void } | null>(null);
  #synced = '';
  private engine: EngineClient;

  constructor(engine: EngineClient) {
    this.engine = engine;
  }

  /** Changes whenever a playlist or the library does, for pages to refetch on. */
  get revision(): string {
    const status = this.engine.library;
    return status && this.engine.status === 'open' ? `${status.playlists}/${status.revision}` : '';
  }

  /** Refetches the list when a playlist or the library changes; call from an `$effect`. */
  sync() {
    const key = this.revision;
    if (!key || key === this.#synced) return;
    this.#synced = key;
    this.engine
      .query({ type: 'playlists' })
      .then((r) => r.type === 'playlists' && (this.list = r.playlists))
      .catch(() => {});
  }

  /** A playlist's entries in order. */
  async entries(id: string): Promise<PlaylistEntry[]> {
    const r = await this.engine.query({ type: 'playlist_tracks', id });
    return r.type === 'playlist_tracks' ? r.entries : [];
  }

  #ask(title: string, value: string | null, action: string, detail?: string): Promise<string | null> {
    this.asking?.done(null);
    return new Promise((done) => (this.asking = { title, detail, value, action, done }));
  }

  /** Asks to confirm `action` (`detail` saying why); the same dialog as a playlist's Delete. */
  async confirm(title: string, detail: string, action: string): Promise<boolean> {
    return (await this.#ask(title, null, action, detail)) !== null;
  }

  /** Asks for a name; `null` if cancelled or left empty. */
  askName(title: string, value = ''): Promise<string | null> {
    return this.#ask(title, value, 'Save').then((name) => name?.trim() || null);
  }

  /** The prompt's answer: the name, `''` to confirm, `null` to cancel. */
  answer(answer: string | null) {
    const asking = this.asking;
    this.asking = null;
    asking?.done(answer);
  }

  #run(query: LibraryQuery): Promise<boolean> {
    return this.engine.query(query).then(
      () => true,
      (e: Error) => {
        this.engine.error = e.message;
        return false;
      },
    );
  }

  /** Makes a playlist, of `songs` if given, once it is named; `then` as for {@link choices}. */
  async create(songs?: Songs, then?: () => void) {
    const name = await this.askName('New playlist');
    if (!name) return;
    const id = newId();
    if (songs) return this.#fill(name, songs, (paths) => ({ type: 'create_playlist', id, name, paths }), then);
    if (await this.#run({ type: 'create_playlist', id, name, paths: [] })) toasts.show(`Made ${name}`);
  }

  async add(playlist: Playlist, songs: Songs, then?: () => void) {
    const op = newId();
    await this.#fill(playlist.name, songs, (paths) => ({ type: 'add_to_playlist', id: playlist.id, op, paths }), then);
  }

  /** Puts `songs` in the playlist called `name` with `query`. Playlists hold the library's songs, so streamed ones join it first. */
  async #fill(name: string, songs: Songs, query: (paths: string[]) => LibraryQuery, then?: () => void) {
    try {
      const [tracks, adds] = [songs.tracks(), songs.adds?.() ?? []];
      then?.();
      if (tracks instanceof Promise || adds instanceof Promise) toasts.show(`Adding to ${name}…`);
      const [list, details] = await Promise.all([tracks, adds]);
      const { paths, streamed, left } = await this.#paths(list, details);
      if (!paths.length) return void toasts.show('No source has these songs, so they can’t go in a playlist');
      await this.engine.query(query(paths));
      const without = left ? `; ${left} ${left === 1 ? 'isn’t' : 'aren’t'} on any source` : '';
      toasts.show(`Added to ${name}${streamed ? ' and your library' : ''}${without}${skippedNote(songs.skipped?.())}`);
    } catch (e) {
      toasts.show(`Couldn’t add to ${name}: ${(e as Error).message}`, 'error');
    }
  }

  /**
   * The library paths of `tracks`, in order, once the `streamed` of them are in it; those nothing plays are `left` out, and
   * so is a song that comes again (a single and the album it is on): the same path, or a recording key in common. A shared
   * title isn't enough: it may be a live version.
   */
  async #paths(tracks: TrackRef[], adds: StreamedSong[]) {
    const key = (t: TrackRef) => `${t.source}\n${t.id}`;
    const details = new Map(adds.map((s) => [key(s.track), s]));
    const lacking = tracks.filter(canAddStreamed);
    const added = lacking.length ? await addedPaths(this.engine, lacking.map((t) => details.get(key(t)) ?? streamedSong(t))) : [];
    const seen = new Set<string>();
    let left = 0;
    const paths = tracks.flatMap((t) => {
      const path = t.source === 'local' ? t.id : canAddStreamed(t) ? added[lacking.indexOf(t)] : null;
      if (path === null) return (left++, []);
      const ids = [path, ...Object.entries(t.keys).flatMap(([kind, id]) => (id ? `${kind}:${id}` : []))];
      const again = ids.some((id) => seen.has(id));
      ids.forEach((id) => seen.add(id));
      return again ? [] : path;
    });
    return { paths, streamed: lacking.length, left };
  }

  /** Makes a playlist of a source's (#389), or gives the one made before what is new there; `open` shows it. */
  async importOnline({ source, id, name, songs }: OnlinePlaylist, open: (id: string, name: string) => void) {
    try {
      const tracks = songs.filter((s) => !s.left_out).map((s) => ({ ...s.track, listed_as: s.listed_as }));
      const r = await this.engine.query({ type: 'import_playlist', source, id, name, songs: tracks });
      if (r.type !== 'playlist_imported') return;
      const gained = `${r.added} ${r.made ? '' : 'new '}${r.added === 1 ? 'song' : 'songs'}`;
      const said = r.made ? `Made ${r.name}: ${gained}` : r.added ? `Added ${gained} to ${r.name}` : `Nothing new for ${r.name}`;
      toasts.show(said, 'info', { label: 'Open', run: () => open(r.id, r.name) });
    } catch (e) {
      toasts.show(`Couldn’t add ${name}: ${(e as Error).message}`, 'error');
    }
  }

  async rename(playlist: Playlist) {
    const name = await this.askName('Rename playlist', playlist.name);
    if (name) void this.#run({ type: 'rename_playlist', id: playlist.id, name });
  }

  /** Deletes after asking; `onDelete` runs once it is decided (e.g. leaves the playlist's page). */
  async delete(playlist: Playlist, onDelete?: () => void) {
    if ((await this.#ask(`Delete ${playlist.name}?`, null, 'Delete')) === null) return;
    onDelete?.();
    void this.#run({ type: 'delete_playlist', id: playlist.id });
  }

  play(id: string, start = 0) {
    void this.#run({ type: 'play_playlist', id, start });
  }

  remove(id: string, items: string[]) {
    void this.#run({ type: 'remove_from_playlist', id, items });
  }

  /** Moves entry `from` of `items` (the playlist's entries, in order) to `to`; resolves once the engine has, or has refused. */
  move(id: string, items: string[], from: number, to: number) {
    return this.#run({ type: 'move_playlist_item', id, ...moveCommand(items, from, to) });
  }

  /** Whether this device may add `tracks` to a playlist: it may edit them, and the library has or can add some track. */
  canAdd(tracks: TrackRef[]): boolean {
    return this.engine.can('library') && tracks.some((t) => t.source === 'local' || canAddStreamed(t));
  }

  /** Where `songs` can go: a new playlist, then each one. `then` runs once one is decided on and the songs are read, so select mode can end. */
  choices(songs: Songs, then?: () => void): MenuItem[] {
    return [{ label: 'New playlist…', run: () => void this.create(songs, then) }, ...this.list.map((p) => ({ label: p.name, run: () => void this.add(p, songs, then) }))];
  }

  /** Opens the menu of playlists to add `songs` to, at `x`, `y`. */
  pick(songs: Songs, x: number, y: number, origin: HTMLElement | null) {
    contextMenu.show(this.choices(songs), x, y, origin);
  }

  /** "Add to playlist…", opening a menu of playlists; nothing unless {@link canAdd}. `adds` as in {@link Songs}. */
  addItems(tracks: TrackRef[], adds: StreamedSong[] = []): MenuItem[] {
    if (!this.canAdd(tracks)) return [];
    const songs = { tracks: () => tracks, adds: () => adds };
    const choose = () => this.pick(songs, contextMenu.x, contextMenu.y, document.activeElement as HTMLElement | null);
    return [{ label: 'Add to playlist…', run: choose }];
  }

  /** The ⋮ menu of a playlist; `onDelete` as for `delete`. */
  menu(playlist: Playlist, onDelete?: () => void): MenuItem[] {
    const items: MenuItem[] = [];
    if (this.engine.can('playback') && playlist.tracks) items.push({ label: 'Play', run: () => this.play(playlist.id) });
    if (this.engine.can('library')) {
      items.push({ label: 'Rename…', run: () => this.rename(playlist) }, { label: 'Delete', run: () => this.delete(playlist, onDelete) });
    }
    return items;
  }
}
