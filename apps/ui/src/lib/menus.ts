import { albumKey } from './albums';
import { trackTitle } from './format';
import type { ViewState } from './context';
import type { MenuItem } from './contextMenu.svelte';
import type { EngineClient } from './engine.svelte';
import type { Downloads } from './downloads.svelte';
import { addFolder } from './folders';
import type { ContextKind } from './protocol/ContextKind';
import type { QueueItem } from './protocol/QueueItem';
import type { TrackRef } from './protocol/TrackRef';
import { inSelection, ordered } from './selection';
import { launcherItems } from './launcher';
import { isAndroid } from './platform';
import type { LibraryClient } from './library.svelte';
import type { Playlists } from './playlists.svelte';
import type { RatingStyle } from './ratings';
import type { SongListData } from './sources.svelte';
import { sourcesItem } from './songSources';
import { addStreamed, pickedOnline, pickedStreams, removeItems, skippedNote, streamedFrom, streamedSong, type AlbumRow } from './streamed';
import { toasts } from './toast.svelte';

async function copy(text: string) {
  try {
    await navigator.clipboard.writeText(text);
    toasts.show('Copied');
  } catch {
    toasts.show('Could not copy', 'error');
  }
}

/** A file manager to show files in: the desktop app's, never Android's. */
const inDesktop = () => '__TAURI_INTERNALS__' in window && !isAndroid;

async function showInFolder(path: string) {
  const { invoke } = await import('@tauri-apps/api/core');
  await invoke('show_in_folder', { path }).catch((e: unknown) => toasts.show(String(e), 'error'));
}

/** Copy items for a track: title, "artist – title" and, for a local file, its path. */
function copyItems(track: TrackRef): MenuItem[] {
  const title = track.title ?? '';
  const items: MenuItem[] = [];
  if (title) items.push({ label: 'Copy title', run: () => copy(title) });
  if (title && track.artist) items.push({ label: 'Copy artist – title', run: () => copy(`${track.artist} – ${title}`) });
  if (track.source === 'local' && !streamedFrom(track)) items.push({ label: 'Copy path', run: () => copy(track.id) });
  return items;
}

/** Makes these tracks the context and plays the first. */
export function playTracks(engine: EngineClient, tracks: TrackRef[]) {
  if (tracks.length) engine.run({ type: 'set_context', tracks, start: 0, kind: 'list', label: null });
}

/**
 * Plays a list's `rows` from `start`, leaving out what nothing plays (from one of those, the next that plays) and
 * songs at another length; one of those plays alone, to hear it.
 */
export function playRowsFrom(engine: EngineClient, rows: AlbumRow[], start: number, kind: ContextKind, label: string) {
  if (rows[start]?.note) return playTracks(engine, [rows[start].track]);
  const plays = (r: AlbumRow) => !r.error && !r.note;
  const playing = rows.filter(plays);
  const from = rows.slice(start).find(plays);
  if (from) engine.run({ type: 'set_context', tracks: playing.map((r) => r.track), start: playing.indexOf(from), kind, label });
}

/**
 * Queues tracks next or at the end and says so; `tracks` may have to be
 * fetched first. `label` names them in the toast (an album), else the
 * track's title or the count. `skipped` as in `Picking`.
 */
export async function queueTracks(
  engine: EngineClient,
  tracks: TrackRef[] | Promise<TrackRef[]>,
  next = false,
  label?: string,
  skipped?: () => string[],
) {
  if (!engine.canAdd) return;
  try {
    const list = await tracks;
    if (!list.length) return;
    const what = (label ?? (list.length === 1 ? trackTitle(list[0]) : `${list.length} tracks`)) + skippedNote(skipped?.());
    if (engine.guest) {
      if (await engine.addToJam(list)) toasts.show(`${engine.jamRules?.options.approve_adds ? 'Sent to the host' : 'Added to the jam'}: ${what}`);
      return;
    }
    engine.run({ type: next ? 'enqueue_next' : 'enqueue', tracks: list });
    toasts.show(`${next ? 'Queued next' : 'Added to queue'}: ${what}`);
  } catch (e) {
    engine.error = (e as Error).message;
  }
}

/** Play, if this device may: `play` runs it. */
function playItem(engine: EngineClient, play: () => void): MenuItem[] {
  return engine.can('playback') ? [{ label: 'Play', run: play }] : [];
}

function queueItems(engine: EngineClient, tracks: TrackRef[]): MenuItem[] {
  // Guests' songs go round-robin: there is no next.
  if (engine.guest) return [{ label: 'Add to jam', run: () => queueTracks(engine, tracks) }];
  if (!engine.can('queue')) return [];
  return [
    { label: 'Queue next', run: () => queueTracks(engine, tracks, true) },
    { label: 'Add to queue', run: () => queueTracks(engine, tracks) },
  ];
}

/**
 * What the Hearts or Stars setting leaves in a menu for library tracks (`marks`: what the row shows, if known):
 * Love or Unlove, or Clear rating for a rated song (stars are set where they are drawn). None where the engine can't write the library.
 */
export function markItems(
  engine: EngineClient,
  library: LibraryClient,
  style: RatingStyle,
  tracks: TrackRef[],
  marks?: { favourite: boolean; rating: number | null },
): MenuItem[] {
  if (!engine.can('library') || !tracks.some((t) => t.source === 'local')) return [];
  if (style === 'hearts') {
    const on = marks?.favourite ?? false;
    return [{ label: on ? 'Unlove' : 'Love', run: () => library.setFavourite(tracks, !on) }];
  }
  if (tracks.length > 1 || marks?.rating == null) return [];
  return [{ label: 'Clear rating', run: () => library.setRating(tracks, null) }];
}

/** Go to artist, where `open` can and the artist is known (#377). */
const artistItem = (open: ((name: string) => void) | undefined, artist: string | null | undefined): MenuItem[] =>
  open && artist ? [{ label: 'Go to artist', run: () => open(artist) }] : [];

/**
 * The menu of row `i` in a track list; of the whole selection when the row is part of one.
 * `openAlbum` goes to the album's page; without it Go to album shows the album in the layout.
 */
export function trackMenu(
  engine: EngineClient,
  library: LibraryClient,
  style: RatingStyle,
  playlists: Playlists,
  downloads: Downloads,
  data: SongListData,
  view: ViewState,
  i: number,
  openAlbum?: (key: string, title: string) => void,
  openArtist?: (name: string) => void,
): MenuItem[] {
  const track = data.track(i);
  if (!track) return [];
  if (inSelection(view.browse.picked, data.key(i))) {
    const tracks = ordered(view.browse.picked);
    return [
      ...playItem(engine, () => playTracks(engine, tracks)),
      ...queueItems(engine, tracks),
      ...playlists.addItems(tracks, pickedStreams(data.streamed, view.browse.picked)),
      ...downloads.songItems(tracks),
      ...downloads.saves.items(pickedOnline(data.streamed, view.browse.picked)),
      ...markItems(engine, library, style, tracks),
      ...removeItems(engine, tracks),
    ];
  }
  // A song its album lacks, which a source streams (#376): not the library's till added.
  const online = data.streamed?.(i);
  if (online) {
    const add = engine.can('library') ? [{ label: 'Add to library', run: () => addStreamed(engine, [online]) }] : [];
    return [...playItem(engine, () => data.play(i)), ...queueItems(engine, [track]), ...add, ...downloads.saves.items([online]), ...playlists.addItems([track], [online]), ...copyItems(track)];
  }
  // A song nothing plays (an album page online's): only its name to copy.
  if (data.error?.(i) && !data.details?.(i)) return copyItems(track);
  const streamed = streamedFrom(track) !== null;
  const items: MenuItem[] = [
    ...playItem(engine, () => data.play(i)),
    ...queueItems(engine, [track]),
    ...playlists.addItems([track]),
    // Streamed songs have no file to copy.
    ...(streamed ? downloads.saves.items([streamedSong(track)]) : downloads.songItems([track])),
    ...markItems(engine, library, style, [track], data.details?.(i)),
  ];
  items.push(...removeItems(engine, [track]));
  if (track.album) {
    const artist = data.details?.(i)?.album_artist ?? track.artist ?? '';
    const key = albumKey({ ...track, artist });
    items.push({ label: 'Go to album', run: () => (openAlbum ? openAlbum(key, track.album!) : (view.browse.focusAlbum = key)) });
  }
  items.push(...artistItem(openArtist, track.artist));
  if (track.source === 'local' && !streamed && inDesktop()) items.push({ label: 'Show in folder', run: () => showInFolder(track.id) });
  const sources = sourcesItem(engine, track);
  if (sources) items.push(sources);
  return [...items, ...copyItems(track)];
}

/** The menu of an entry under Up next: one in the queue (`queued`) or coming from the context. */
export function queueMenu(engine: EngineClient, downloads: Downloads, item: QueueItem, queued: boolean, openArtist?: (name: string) => void): MenuItem[] {
  const { track } = item;
  const items = playItem(engine, () => engine.run({ type: 'play_item', item_id: item.id }));
  if (queued && engine.can('queue')) items.push({ label: 'Remove from queue', run: () => engine.run({ type: 'remove_item', item_id: item.id }) });
  else if (engine.owns(item.id)) items.push({ label: 'Remove my song', run: () => void engine.jam({ type: 'remove_own', item_id: item.id }) });
  else if (!engine.guest) items.push(...queueItems(engine, [track]));
  items.push(...downloads.saves.items([streamedSong(track)]));
  items.push(...artistItem(openArtist, track.artist));
  if (track.source === 'local' && !streamedFrom(track) && inDesktop()) items.push({ label: 'Show in folder', run: () => showInFolder(track.id) });
  const sources = sourcesItem(engine, track);
  if (sources) items.push(sources);
  return [...items, ...copyItems(track)];
}

/**
 * The menu of an album card, or of `count` picked albums. `tracks` fetches
 * the tracks the menu acts on, `streamed` says some of them are streamed, and
 * `download` is the albums' items from `Downloads` and its `saves`.
 */
export function albumMenu(
  engine: EngineClient,
  album: { title: string; artist: string; streamed?: boolean },
  play: () => void,
  tracks: () => Promise<TrackRef[]>,
  count = 1,
  openArtist?: (name: string) => void,
  download: MenuItem[] = [],
): MenuItem[] {
  const label = count > 1 ? `${count} albums` : album.title || 'Unknown album';
  const items: MenuItem[] = [...playItem(engine, play)];
  if (engine.guest) items.push({ label: 'Add to jam', run: () => queueTracks(engine, tracks(), false, label) });
  else if (engine.can('queue')) {
    items.push(
      { label: 'Queue next', run: () => queueTracks(engine, tracks(), true, label) },
      { label: 'Add to queue', run: () => queueTracks(engine, tracks(), false, label) },
    );
  }
  if (count === 1) items.push(...artistItem(openArtist, album.artist));
  items.push(...download, ...removeItems(engine, tracks, album.streamed));
  if (count > 1) return items;
  if (album.title) items.push({ label: 'Copy album title', run: () => copy(album.title) });
  if (album.title && album.artist) items.push({ label: 'Copy artist – album', run: () => copy(`${album.artist} – ${album.title}`) });
  return items;
}

/** The Library home's ⋮ menu. */
export function libraryMenu(engine: EngineClient): MenuItem[] {
  const rescan = () => engine.query({ type: 'rescan' }).catch((e: Error) => (engine.error = e.message));
  return [
    { label: 'Add folder…', run: () => void addFolder(engine) },
    { label: 'Rescan library', run: () => void rescan() },
    ...launcherItems({ kind: 'home' }),
  ];
}
