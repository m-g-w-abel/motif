import type { MenuItem } from './contextMenu.svelte';
import type { EngineClient } from './engine.svelte';
import { trackTitle } from './format';
import type { LibraryTrack } from './protocol/LibraryTrack';
import type { OnlinePlaylist } from './protocol/OnlinePlaylist';
import type { StreamedSong } from './protocol/StreamedSong';
import type { TrackRef } from './protocol/TrackRef';
import type { Selection } from './selection';
import { toasts } from './toast.svelte';

/** The source a library song streams from (#376): its row is `stream:<source>:<id>`; null for any other song. */
export function streamedFrom(track: Pick<TrackRef, 'id'>): string | null {
  return track.id.startsWith('stream:') ? track.id.split(':')[1] : null;
}

/** Remove from library: the streamed songs of `tracks` go, here and on linked engines (#376); files stay, and it says how many. */
export async function removeStreamed(engine: EngineClient, tracks: TrackRef[] | Promise<TrackRef[]>) {
  try {
    const list = await tracks;
    const paths = list.filter((t) => streamedFrom(t) !== null).map((t) => t.id);
    if (!paths.length) return;
    await engine.query({ type: 'remove_streamed', paths });
    const kept = list.length - paths.length;
    const songs = paths.length === 1 ? 'song' : 'songs';
    toasts.show(kept ? `Removed ${paths.length} streamed ${songs}; ${kept} ${kept === 1 ? 'file stays' : 'files stay'} in your library.` : `Removed from your library: ${paths.length} ${songs}`);
  } catch (e) {
    engine.error = (e as Error).message;
  }
}

/** Remove from library, offered when some of `tracks` are streamed (`some` says so of songs still to fetch). */
export const removeItems = (engine: EngineClient, tracks: TrackRef[] | (() => Promise<TrackRef[]>), some = Array.isArray(tracks) && tracks.some((t) => streamedFrom(t) !== null)): MenuItem[] =>
  some && engine.can('library') ? [{ label: 'Remove from library', run: () => removeStreamed(engine, typeof tracks === 'function' ? tracks() : tracks) }] : [];

/** A song a source streams, as the library adds it. */
export const streamedSong = (track: TrackRef): StreamedSong => ({ track, album_artist: null, track_no: null });

/** Whether `track` isn't the library's but can be added: a source streams it (`none`: an album online's song nothing plays). */
export const canAddStreamed = (track: TrackRef) => track.source !== 'local' && track.source !== 'none';

/** The `picked` songs of a list that stream, as the library adds them. */
export const pickedStreams = (streamed: ((index: number) => StreamedSong | undefined) | undefined, picked: Selection<TrackRef>) =>
  [...picked.values()].flatMap(({ index }) => streamed?.(index) ?? []);

/** Adds `songs` to the library, where it lacks them; the library's path of each. */
export async function addedPaths(engine: EngineClient, songs: StreamedSong[]): Promise<string[]> {
  const r = await engine.query({ type: 'add_streamed', songs });
  if (r.type !== 'added') throw new Error('the songs are in your library now, but this engine needs an update to put them in a playlist');
  return r.paths;
}

/** "3 min 10 s longer": how `got`'s length differs from `want`'s; a source needn't say its songs'. */
function lengthOff(want: number | null, got: number | null): string {
  if (want === null || got === null) return 'its length isn’t known';
  const seconds = Math.max(1, Math.round(Math.abs(got - want) / 1000));
  const [min, s] = [Math.floor(seconds / 60), seconds % 60];
  return `${[min && `${min} min`, s && `${s} s`].filter(Boolean).join(' ')} ${got < want ? 'shorter' : 'longer'}`;
}

/** The version a playlist's `i`th song can be chosen at, by its place there: a search again may find another. */
const versionKey = (i: number, other: TrackRef) => `${i}\n${other.source}\n${other.id}`;

/** That version of `track`, named as the playlist has it. */
const versionOf = (track: TrackRef, { source, id, duration_ms, art }: TrackRef): TrackRef => ({ ...track, source, id, duration_ms, art });

/** `playlist` with the versions of another length in `used` (by the keys {@link playlistRows} gives) as songs of it. */
export const withUsed = (playlist: OnlinePlaylist, used: ReadonlySet<string>): OnlinePlaylist => ({
  ...playlist,
  songs: playlist.songs.map((song, i) =>
    song.other_length && used.has(versionKey(i, song.other_length)) ? { ...song, track: versionOf(song.track, song.other_length), left_out: null, other_length: undefined } : song,
  ),
});

/**
 * A playlist by link (#389) as a list's rows: a song nothing plays says why, and is no source's to add; nor is one the
 * library has. One found only at another length is that version, to listen to; `use` hears its key when it is chosen
 * or let go, and `used` holds the chosen ones'.
 */
export const playlistRows = (playlist: OnlinePlaylist, use?: (key: string) => void, used: ReadonlySet<string> = new Set()): AlbumRow[] =>
  playlist.songs.map(({ track, left_out, other_length: other }, i) => {
    const item = `${i}`;
    if (left_out && other) {
      const key = versionKey(i, other);
      const chosen = used.has(key);
      const named = plain(other.title) === plain(track.title) ? '' : `: “${other.title}”`;
      const version = versionOf(track, other);
      const note = `Found, but ${lengthOff(track.duration_ms, other.duration_ms)}${named}`;
      return { track: version, item, streamed: chosen ? streamedSong(version) : undefined, offer: { note, chosen, toggle: use && (() => use(key)) } };
    }
    if (left_out) return { track: { ...track, source: 'none', id: `nowhere:${i}` }, item, error: left_out };
    return { track, item, streamed: canAddStreamed(track) ? streamedSong(track) : undefined };
  });

/** What an import of `playlist` leaves out, in words; null when nothing. */
export function leftOut(playlist: OnlinePlaylist): string | null {
  const out = playlist.songs.filter((s) => s.left_out);
  const other = out.filter((s) => s.other_length).length;
  const grey = out.length - other;
  const parts = [
    grey && `${grey} can’t play and ${grey === 1 ? 'is' : 'are'} left out (greyed below)`,
    other && `${other} ${other === 1 ? 'was' : 'were'} found only at another length and ${other === 1 ? 'is' : 'are'} left out unless you use ${other === 1 ? 'it' : 'them'}`,
    playlist.hidden && `${playlist.hidden} more ${playlist.hidden === 1 ? 'is' : 'are'} private or deleted, and not named`,
  ].filter(Boolean);
  return parts.join('; ') || null;
}

// shortcut: lowercase letters and digits only, so "Three!" is "Three"; a version in brackets ("(Remastered)") still differs.
const plain = (title: string | null | undefined) => (title ?? '').toLowerCase().replace(/[^\p{L}\p{N}]/gu, '');

/** The songs of an album online whose titles none of the library's `owned` songs has. */
export function missingTracks(online: StreamedSong[], owned: Pick<TrackRef, 'title'>[]): StreamedSong[] {
  const have = new Set(owned.map((t) => plain(t.title)));
  return online.filter((s) => !have.has(plain(s.track.title)));
}

/** A version of a song to choose: how it differs, and what chooses it or lets it go, where that may be done. */
export interface Offer {
  note: string;
  chosen: boolean;
  toggle?: () => void;
}

/** An album page's row: a library song, or a `streamed` one it lacks. */
export interface AlbumRow {
  track: TrackRef;
  details?: LibraryTrack;
  item?: string;
  streamed?: StreamedSong;
  /** Its track number, where `details` has none (an album page online's). */
  no?: number;
  /** Why it can't play (nothing has the song). */
  error?: string;
  /** It is the song at another length, which the list leaves out until it is chosen. */
  offer?: Offer;
}

/**
 * The album's `rows` with the songs of it `online` (as a source streams it) that they lack, in track order; a row
 * without a number takes its song's there. With several discs, whose numbers the source's flat list doesn't have,
 * the missing songs come after.
 */
export function withMissing(rows: AlbumRow[], online: StreamedSong[]): AlbumRow[] {
  const all = [...rows, ...missingTracks(online, rows.map((r) => r.track)).map((streamed) => ({ track: streamed.track, streamed }))];
  if (rows.some((r) => (r.details?.disc_no ?? 1) > 1)) return all;
  const numbers = new Map(online.map((s) => [plain(s.track.title), s.track_no]));
  const no = (r: AlbumRow) => r.streamed?.track_no ?? r.details?.track_no ?? numbers.get(plain(r.track.title)) ?? Infinity;
  return all.sort((a, b) => no(a) - no(b));
}

/**
 * Adds `songs` to the library and says they are in it (the engine leaves out songs it has, so "added" could be
 * wrong), or `said` instead; a single song offers its album as well. False if there was nothing to add or adding failed.
 */
export async function addStreamed(engine: EngineClient, songs: StreamedSong[], said: string | null = null): Promise<boolean> {
  if (!songs.length) return false;
  try {
    await engine.query({ type: 'add_streamed', songs });
  } catch (e) {
    toasts.show(`Couldn’t add: ${(e as Error).message}`, 'error');
    return false;
  }
  if (said) {
    toasts.show(said);
    return true;
  }
  const one = songs.length === 1 ? songs[0].track : null;
  const artist = one && (songs[0].album_artist ?? one.artist);
  const what = one ? trackTitle(one) : `${songs.length} songs`;
  if (!one?.album || !artist) {
    toasts.show(`In your library: ${what}`);
    return true;
  }
  const album = one.album;
  toasts.show(`In your library: ${what}`, 'info', { label: 'Add album', run: () => addAlbum(engine, artist, album) });
  return true;
}

/** Adds picked songs to the library; those of albums are looked up first, which can take a while. */
export async function addPicked(engine: EngineClient, songs: StreamedSong[] | Promise<StreamedSong[]>) {
  if (songs instanceof Promise) toasts.show('Adding to your library…');
  try {
    const list = await songs;
    if (list.length) await addStreamed(engine, list);
    else toasts.show('No source has these songs');
  } catch (e) {
    toasts.show(`Couldn’t add: ${(e as Error).message}`, 'error');
  }
}

/** Adds album `title` by `artist` as a source streams it; the engine leaves out songs the library has. */
export async function addAlbum(engine: EngineClient, artist: string, title: string) {
  try {
    const found = await engine.query({ type: 'album_online', artist, title });
    const songs = found.type === 'album_online' ? found.songs : [];
    if (!songs.length) {
      toasts.show(`No source has “${title}”`);
      return;
    }
    await engine.query({ type: 'add_streamed', songs });
    toasts.show(`In your library: ${title}`);
  } catch (e) {
    toasts.show(`Couldn’t add “${title}”: ${(e as Error).message}`, 'error');
  }
}
