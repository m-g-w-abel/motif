import type { IconName } from './components/Icon.svelte';
import type { EngineClient } from './engine.svelte';
import { playTracks, queueTracks } from './menus';
import type { Downloadable } from './protocol/Downloadable';
import type { StreamedSong } from './protocol/StreamedSong';
import type { TrackRef } from './protocol/TrackRef';
import { ordered, type Selection } from './selection';
import { addPicked, streamedFrom, streamedSong } from './streamed';

/**
 * What select mode acts on, for the phone's select bar (`SelectBar.svelte`),
 * set by the list that is selecting: picked songs, or the songs of picked
 * albums or playlists (`keyPicking`), which may have to be fetched first.
 */
export interface Picking {
  count: number;
  /** Everything in the list is picked. */
  all: boolean;
  /** The picked songs, in list order. */
  tracks: () => TrackRef[] | Promise<TrackRef[]>;
  toggleAll: () => void;
  /** The picks as members of the Downloaded group, when they aren't songs (picked albums or playlists). */
  members?: () => Downloadable[];
  /** Add to library: the picks' songs the library lacks, which a source streams; absent when it has them all. */
  adds?: () => StreamedSong[] | Promise<StreamedSong[]>;
  /** The sources its streamed songs come from: some of them may save as files (`toSave`). */
  sources?: string[];
  /** The titles of picked albums no songs were found for online; known once `tracks` or `adds` have come. */
  skipped?: () => string[];
  /** Delete: takes the picks out of the list (a playlist's entries). */
  remove?: () => void;
  /** Leaves select mode, as every action but Select all does once it has run. */
  done: () => void;
}

export type PickAction = { id: 'play' | 'queue' | 'add' | 'playlist' | 'next' | 'all' | 'delete'; label: string };

/**
 * The select bar's actions: Play, Add to queue, Add to library (for songs that stream) and Add to playlist as icons
 * on the bar, the rest in its ⋮ menu, each only where this device may run it.
 * All of them show from the start, picks or not (`runPick`).
 */
/** `can.playlist`: may change the library. `can.queue`: may add songs, which a jam guest (`can.guest`) does only to the end of the jam's queue. */
export function pickActions(p: Picking, can: { playback: boolean; queue: boolean; playlist: boolean; guest?: boolean }) {
  const bar: (PickAction & { icon: IconName })[] = [];
  const more: (PickAction & { id: Exclude<PickAction['id'], 'playlist'> })[] = [];
  if (can.playback) bar.push({ id: 'play', label: 'Play', icon: 'play' });
  if (can.queue) bar.push({ id: 'queue', label: can.guest ? 'Add to jam' : 'Add to queue', icon: 'queue-add' });
  if (can.playlist && p.adds) bar.push({ id: 'add', label: 'Add to library', icon: 'plus' });
  if (can.playlist) bar.push({ id: 'playlist', label: 'Add to playlist…', icon: 'playlist-add' });
  if (can.queue && !can.guest) more.push({ id: 'next', label: 'Queue next' });
  more.push({ id: 'all', label: p.all ? 'Select none' : 'Select all' });
  if (p.remove) more.push({ id: 'delete', label: 'Delete' });
  return { bar, more };
}

/**
 * Runs one of `pickActions` on the picks, then leaves select mode; with none
 * picked, only Select all does anything. Add to playlist first asks which
 * (`Playlists.choices`), so it isn't one of these.
 */
export function runPick(id: Exclude<PickAction['id'], 'playlist'>, p: Picking, engine: EngineClient) {
  if (id === 'all') return p.toggleAll();
  if (!p.count) return;
  if (id === 'add') {
    if (p.adds) void addPicked(engine, p.adds(), p.skipped);
    return p.done();
  }
  const tracks = p.tracks();
  if (id === 'play')
    void Promise.resolve(tracks)
      .then((list) => playTracks(engine, list))
      .catch((e: Error) => (engine.error = e.message));
  else if (id === 'queue') void queueTracks(engine, tracks, false, undefined, p.skipped);
  else if (id === 'next') void queueTracks(engine, tracks, true, undefined, p.skipped);
  else p.remove?.();
  p.done();
}

/** The picks' songs that stream, to save as files: those the library lacks as `adds` has them, and those it has. */
export async function toSave(p: Picking): Promise<StreamedSong[]> {
  const songs = (await p.tracks()).filter((t) => streamedFrom(t) !== null);
  return [...((await p.adds?.()) ?? []), ...songs.map(streamedSong)];
}

/** Picked albums or playlists (by key) as the songs they hold: `songs` fetches those of the keys given, in that order. */
export function keyPicking(
  picked: Selection<string>,
  count: number,
  songs: (keys: string[]) => Promise<TrackRef[]>,
  rest: Pick<Picking, 'toggleAll' | 'done' | 'members' | 'sources'>,
): Picking {
  return { count: picked.size, all: !!count && picked.size === count, tracks: () => songs(ordered(picked)), ...rest };
}

/** Albums picked beside a list's songs, on a page that holds both (an artist's). */
export interface AlsoPicked {
  count: number;
  /** How many there are to pick. */
  total: number;
  tracks: () => Promise<TrackRef[]>;
  adds?: Picking['adds'];
  sources?: Picking['sources'];
  skipped?: Picking['skipped'];
  /** Picks all of them, or none. */
  pickAll: (on: boolean) => void;
}

/** The picked of a list's `total` songs and the albums picked beside them, as one: the songs first, none twice. */
export function joinPicking(songs: Picking, total: number, also: AlsoPicked): Picking {
  const all = total + also.total > 0 && (songs.all || !total) && also.count === also.total;
  const adds = [songs.adds, also.adds].filter((f) => f !== undefined);
  return {
    ...songs,
    count: songs.count + also.count,
    all,
    tracks: async () => {
      const list = [...(await songs.tracks()), ...(also.count ? await also.tracks() : [])];
      return [...new Map(list.map((t) => [`${t.source}\n${t.id}`, t])).values()];
    },
    adds: adds.length ? async () => (await Promise.all(adds.map((f) => f()))).flat() : undefined,
    sources: [...(songs.sources ?? []), ...(also.sources ?? [])],
    skipped: also.skipped,
    toggleAll: () => {
      if (total && songs.all === all) songs.toggleAll();
      also.pickAll(!all);
    },
  };
}
