import { contextMenu, type MenuItem } from './contextMenu.svelte';
import { elsewhere } from './devices';
import type { EngineClient } from './engine.svelte';
import { filesAllowed } from './folders';
import { NO_FILTER } from './library.svelte';
import type { Downloadable } from './protocol/Downloadable';
import type { LibraryTrack } from './protocol/LibraryTrack';
import type { Quality } from './protocol/Quality';
import type { StreamedSong } from './protocol/StreamedSong';
import type { TrackRef } from './protocol/TrackRef';
import { addedPaths, streamedFrom } from './streamed';
import { toasts } from './toast.svelte';

/** A member's identity, for comparing them. */
export const keyOf = (m: Downloadable) =>
  m.kind === 'playlist' ? `playlist:${m.id}` : m.kind === 'album' ? `album:${m.album}` : m.kind === 'artist' ? `artist:${m.name}` : `track:${m.path}`;

/** The qualities to download at, by name. */
export const QUALITIES: [Quality, string][] = [
  ['original', 'Original'],
  ['opus256', 'Opus 256 kbps'],
  ['opus192', 'Opus 192 kbps'],
  ['opus128', 'Opus 128 kbps'],
  ['opus96', 'Opus 96 kbps'],
];

/** A member's quality by name: null follows the setting. */
export const qualityLabel = (q: Quality | null) => QUALITIES.find(([id]) => id === q)?.[1] ?? 'Default';

/** How the Downloaded view names a member that isn't a playlist or a track (those are looked up). */
export function memberLabel(m: Downloadable): { title: string; line: string } {
  if (m.kind === 'album') {
    // The library keys albums as album artist, unit separator, title (`albumKey`).
    const [artist, title] = m.album.split('\u001f');
    return { title: title || 'Unknown album', line: artist ? `Album · ${artist}` : 'Album' };
  }
  if (m.kind === 'artist') return { title: m.name || 'Unknown artist', line: 'Artist' };
  if (m.kind === 'playlist') return { title: 'Playlist', line: 'Playlist' };
  // Its device was unlinked before the song got here.
  if (m.path.startsWith('remote:')) return { title: 'Unknown song', line: 'Song · its device is no longer linked' };
  return { title: m.path.split('/').at(-1) ?? m.path, line: 'Song' };
}

/** A member's songs here and in all, and how many more are left out as their source can't send them. */
export interface Progress {
  here: number;
  total: number;
  out?: number;
}

/** How many of a member's songs are on this device: a downloaded copy shadows the row it came from. `comes`: whether one that isn't can. */
export function progress(rows: { track: TrackRef }[], comes: (track: TrackRef) => boolean = () => true): Progress {
  const here = rows.filter((r) => !away(r)).length;
  const coming = rows.filter((r) => away(r) && comes(r.track)).length;
  return { here, total: here + coming, out: rows.length - here - coming || undefined };
}

/** Where a member stands: not in the group, downloading (`share` of its songs here, 0 to 1), or all here. */
export type MemberState = { kind: 'off' } | { kind: 'downloading'; share: number } | { kind: 'done' };

/** Whether a copy is of an online song, which it is known by. */
const ofOnline = (track: TrackRef) => !!track.keys?.audio_hash?.startsWith('stream:');

/**
 * The downloaded copies among `rows` that no linked engine holds any more (`linked`: their keys), which
 * taking them out deletes for good. Not those of online songs, whose sources only the engine can ask (`only_here`).
 */
export function onlyCopies(rows: LibraryTrack[], isCopy: (t: TrackRef) => boolean, linked: Set<string>): LibraryTrack[] {
  return rows.filter((r) => isCopy(r.track) && !ofOnline(r.track) && !r.devices.some((d) => linked.has(d)));
}

/** A song's album, as the library keys it. */
export const albumOf = (t: LibraryTrack) => `${t.album_artist ?? t.track.artist ?? ''}\u001f${t.track.album ?? ''}`;

/** What the engine calls a song: its library path, or for one of a source the path it has once added. */
const idOf = (track: Pick<TrackRef, 'source' | 'id'>) => (track.source === 'local' ? track.id : `stream:${track.source}:${track.id}`);

/** Whether a song isn't on this device: a linked engine's, or streamed. */
const away = ({ track }: { track: TrackRef }) => elsewhere({ track }) || streamedFrom(track) !== null;

/** This device's Downloaded group (#245), kept by its engine: what it keeps copies of from linked engines and online sources. */
export class Downloads {
  members = $state.raw<Downloadable[]>([]);
  /** Each member's download quality, by member; null follows the setting. */
  qualities = $state.raw(new Map<string, Quality | null>());
  #keys = $derived(new Set(this.members.map(keyOf)));
  /** Each member's songs here and in all, by member; worked out again as the library changes. */
  progress = $state.raw(new Map<string, Progress>());
  /** The members' songs still to come (their linked engines' or streamed rows), and the audio of those here. */
  #coming = $state.raw(new Set<string>());
  #here = $state.raw(new Set<string>());
  /** How far each song still coming has got, so its ring only goes forward (not reactive: read with the status). */
  #shown = new Map<string, number>();
  #synced = '';
  /** The syncs asked for and the latest shown: one still on its way when the library changes again is shown,
   * unless a later one already is, so counts keep up while songs land (#310). */
  #asked = 0;
  #shownSync = 0;
  private engine: EngineClient;
  /** Asks the user to confirm `action`, `detail` saying why; true to go ahead. */
  private confirm: (title: string, detail: string, action: string) => Promise<boolean>;

  constructor(engine: EngineClient, confirm: (title: string, detail: string, action: string) => Promise<boolean> = async () => true) {
    this.engine = engine;
    this.confirm = confirm;
  }

  /** How downloading is going: the folder, what's left and why the last one failed. */
  get status() {
    return this.engine.library?.downloads ?? null;
  }

  /** Refetches the members when the library, or what can be downloaded, changes; call from an `$effect`. */
  sync() {
    const status = this.engine.library;
    const sources = this.engine.sources?.sources.filter((s) => s.enabled && s.downloads).map((s) => s.id);
    const key = status && this.engine.status === 'open' ? [status.revision, status.playlists, sources, status.downloads.unavailable].join('/') : '';
    if (!key || key === this.#synced) return;
    this.#synced = key;
    const n = ++this.#asked;
    this.engine
      .query({ type: 'downloaded' })
      .then(async (r) => {
        if (r.type !== 'downloaded' || n < this.#shownSync) return;
        const members = r.members.map((m) => m.member);
        this.members = members;
        this.qualities = new Map(r.members.map((m) => [keyOf(m.member), m.quality]));
        // Songs taken out of their member are no longer its.
        const out = new Set(r.excluded ?? []);
        const songsOf = (m: Downloadable) => this.tracksOf(m).then((rows) => rows.filter((row) => !out.has(row.track.id)));
        const songs = await Promise.all(members.map((m) => songsOf(m).catch(() => undefined)));
        if (n < this.#shownSync) return;
        this.#shownSync = n;
        this.progress = new Map(members.flatMap((m, i) => (songs[i] ? [[keyOf(m), progress(songs[i], this.#comes)]] : [])));
        const all = songs.flatMap((s) => s ?? []);
        this.#coming = new Set(all.filter((r) => away(r) && this.#comes(r.track)).map((r) => r.track.id));
        for (const id of this.#shown.keys()) if (!this.#coming.has(id)) this.#shown.delete(id);
        this.#here = new Set(all.flatMap((r) => (!away(r) && r.track.keys?.audio_hash ? [r.track.keys.audio_hash] : [])));
      })
      .catch(() => {});
  }

  /** Whether a song that isn't here can come: a linked engine's, or one its source can send. */
  #comes = (track: TrackRef) => {
    const from = streamedFrom(track);
    return !from || (this.can([from]) && !this.status?.unavailable?.includes(track.id));
  };

  /** How far `member` is: off, downloading or done (done too while its songs are still being counted). */
  state(member: Downloadable): MemberState {
    if (!this.has(member)) return { kind: 'off' };
    const p = this.progress.get(keyOf(member));
    return p && p.here < p.total ? { kind: 'downloading', share: p.here / p.total } : { kind: 'done' };
  }

  /**
   * A song's own download: how much of it is here while it waits its turn or comes, `here` once it is
   * (the row it came from too, as a playlist lists), null when no member takes it in.
   */
  song(track: TrackRef): { kind: 'downloading'; share: number } | { kind: 'here' } | null {
    const id = idOf(track);
    const fetching = this.status?.fetching?.find((f) => f.source === id);
    const shown = this.#shown.get(id) ?? 0;
    if (fetching) {
      const share = Math.max(shown, fetching.percent / 100);
      this.#shown.set(id, share);
      return { kind: 'downloading', share };
    }
    const hash = track.keys?.audio_hash;
    if (this.isCopy(track) || (hash && this.#here.has(hash)) || this.#here.has(id)) return { kind: 'here' };
    // Saved and waiting to be scanned in, or failed and waiting to resume: it holds where it got to.
    return this.#coming.has(id) ? { kind: 'downloading', share: shown } : null;
  }

  async #songs(albums: string[]): Promise<LibraryTrack[]> {
    if (!albums.length) return [];
    const r = await this.engine.query({ type: 'album_tracks', albums, sort: [], filter: NO_FILTER });
    return r.type === 'tracks' ? r.tracks : [];
  }

  /**
   * A member's songs, each as the library plays it: a downloaded copy where there is one. A playlist's entries
   * and a looked-up song are the rows it came from even once a copy shadows them; their albums list the one that wins.
   */
  async tracksOf(m: Downloadable): Promise<LibraryTrack[]> {
    if (m.kind === 'album') return this.#songs([m.album]);
    if (m.kind === 'artist') {
      // shortcut: an artist's first 500 albums; page them if a collector has more.
      const r = await this.engine.query({ type: 'albums', search: null, artist: m.name, sort: [], filter: NO_FILTER, offset: 0, limit: 500 });
      return this.#songs(r.type === 'albums' ? r.albums.map((a) => a.key) : []);
    }
    const r = await this.engine.query(m.kind === 'playlist' ? { type: 'playlist_tracks', id: m.id } : { type: 'lookup', paths: [m.path] });
    const tracks = r.type === 'playlist_tracks' ? r.entries.map((e) => e.track) : r.type === 'tracks' ? r.tracks : [];
    const winners = await this.#songs([...new Set(tracks.map(albumOf))]);
    // An online song's copy is known by its path; the file may have brought a track number it lacked.
    const same = (a: LibraryTrack, b: LibraryTrack) => a.track.keys?.audio_hash === b.track.id || (albumOf(a) === albumOf(b) && a.track.title === b.track.title && a.track_no === b.track_no);
    return tracks.map((t) => winners.find((w) => same(w, t)) ?? t);
  }

  /** Takes `members` out, first asking when that deletes the only copy of some song (no linked engine or source has it). */
  async remove(members: Downloadable[]) {
    const linked = new Set((this.engine.pairing?.devices ?? []).flatMap((d) => (d.public_key ? [d.public_key] : [])));
    const rows = (await Promise.all(members.map((m) => this.tracksOf(m).catch(() => [])))).flat();
    const online = rows.filter((r) => this.isCopy(r.track) && ofOnline(r.track)).map((r) => r.track.id);
    let only = onlyCopies(rows, (t) => this.isCopy(t), linked).length;
    if (online.length) {
      // Its sources are asked, which can take a while.
      const slow = setTimeout(() => toasts.show('Checking that these songs can still be had online…'), 1000);
      try {
        const r = await this.engine.query({ type: 'only_here', paths: [...new Set(online)] });
        if (r.type === 'only_here') only += r.paths.length;
      } catch (e) {
        this.engine.error = (e as Error).message;
        return;
      } finally {
        clearTimeout(slow);
      }
    }
    if (only) {
      const songs = only === 1 ? 'One song is' : `${only} songs are`;
      const go = await this.confirm('Remove download?', `${songs} only on this device: no linked device or online source has them any more. Removing the download deletes them.`, 'Remove');
      if (!go) return;
    }
    this.set(members, false);
    toasts.show('Removed from Downloaded');
  }

  has(member: Downloadable): boolean {
    return this.#keys.has(keyOf(member));
  }

  /**
   * Adds or takes out each of `members`; shows at once, the engine following. Added at `quality` (null: the
   * setting), or, left out, those in already keep theirs.
   */
  set(members: Downloadable[], downloaded: boolean, quality?: Quality | null) {
    if (downloaded && quality === undefined) members = members.filter((m) => !this.has(m));
    const keys = new Set(members.map(keyOf));
    this.members = [...this.members.filter((m) => !keys.has(keyOf(m))), ...(downloaded ? members : [])];
    const qualities = new Map(this.qualities);
    for (const key of keys) (downloaded ? qualities.set(key, quality ?? null) : qualities.delete(key));
    this.qualities = qualities;
    for (const member of members) {
      this.engine.query({ type: 'set_downloaded', member, downloaded, quality: quality ?? null }).catch((e: Error) => (this.engine.error = e.message));
    }
  }

  /** The quality `member` downloads at (null: the setting), undefined while it isn't in. */
  quality(member: Downloadable): Quality | null | undefined {
    return this.has(member) ? (this.qualities.get(keyOf(member)) ?? null) : undefined;
  }

  /** The qualities to download `members` at, Default (the setting) first, the one they all share ticked. */
  qualityItems(members: Downloadable[], join?: () => Promise<Downloadable[]>): MenuItem[] {
    const shared = new Set(members.map((m) => this.quality(m)));
    const now = shared.size === 1 ? [...shared][0] : undefined;
    const setting = this.engine.pairing?.net.quality.download;
    const choices: [Quality | null, string][] = [[null, setting ? `Default (${qualityLabel(setting)})` : 'Default'], ...QUALITIES];
    return choices.map(([q, label]) => ({
      label,
      checked: now === q,
      run: () => void this.#add(members, `Downloading at ${label}`, q, join),
    }));
  }

  /** A library file that is a downloaded copy: it sits in the download folder. */
  isCopy(track: Pick<TrackRef, 'source' | 'id'>): boolean {
    const folder = this.status?.folder.replace(/[\\/]+$/, '');
    return !!folder && track.source === 'local' && track.id.startsWith(folder) && /^[\\/]/.test(track.id.slice(folder.length));
  }

  /** Whether songs of `sources` can be downloaded: one is on and lets them be; left out, of any source there is. */
  can(sources?: (string | null)[]): boolean {
    return !!this.engine.sources?.sources.some((s) => s.enabled && s.downloads && (sources?.includes(s.id) ?? true));
  }

  /** Those of `tracks` Remove from library can take: a downloaded song stays until its download goes. */
  removable = (tracks: TrackRef[]) => tracks.filter((t) => this.song(t)?.kind !== 'here');

  /**
   * [`items`] for songs: Remove download once each is here as a download, from whichever member. `online`: those
   * the library lacks, as sources stream them, which join it first. Songs whose source lets nobody download them are left out.
   */
  songItems(tracks: TrackRef[], online: StreamedSong[] = []): MenuItem[] {
    const mine = tracks.filter((t) => t.source === 'local' && (!streamedFrom(t) || this.can([streamedFrom(t)]) || this.song(t)));
    const adds = online.filter(({ track }) => this.can([track.source]) || this.song(track));
    const all = [...mine, ...adds.map((s) => s.track)];
    const members = all.map((t): Downloadable => ({ kind: 'track', path: idOf(t) }));
    const here = all.every((t, i) => this.has(members[i]) || this.song(t)?.kind === 'here');
    const from = [...mine.map(streamedFrom), ...adds.map((s) => s.track.source)];
    const join = async () => {
      // One the library has as a file of its own needs no download.
      const paths = (await addedPaths(this.engine, adds)).filter((p) => /^(stream|remote):/.test(p));
      return [...members.slice(0, mine.length), ...paths.map((path): Downloadable => ({ kind: 'track', path }))];
    };
    return this.items(members, from, adds.length ? join : undefined, here);
  }

  /** [`items`] for the album `key`; the songs it lacks, as sources stream them, join the library first, as `adds.key`'s. */
  albumItems(key: string, from: string[], adds?: { key: string; songs: () => Promise<StreamedSong[]> }): MenuItem[] {
    const join = async () => {
      const songs = (await adds?.songs()) ?? [];
      if (songs.length) await addedPaths(this.engine, songs);
      return [...new Set([key, ...(adds && songs.length ? [adds.key] : [])])].map((album): Downloadable => ({ kind: 'album', album }));
    };
    return this.items([{ kind: 'album', album: key }], from, adds && join);
  }

  /** Adds `members` at `quality` (as [`set`]), or those `join` gives once it has put them in the library, and says so. */
  async #add(members: Downloadable[], said: string, quality?: Quality | null, join?: () => Promise<Downloadable[]>) {
    if (!filesAllowed(this.engine, 'download music. Allow it, then download again.')) return;
    if (join) {
      try {
        members = await join();
      } catch (e) {
        toasts.show(`Couldn’t download: ${(e as Error).message}`, 'error');
        return;
      }
    }
    this.set(members, true, quality);
    toasts.show(members.length ? said : 'Already here as a file');
  }

  /**
   * Download, or Remove download once all of `members` are in. Only where this device may change the library, and
   * only with something to download from: a linked engine, or a source that allows it among those `from` which their
   * songs stream, where known (or for what is in already). `join` puts online ones in the library first.
   */
  items(members: Downloadable[], from?: (string | null)[], join?: () => Promise<Downloadable[]>, all = members.every((m) => this.has(m))): MenuItem[] {
    if (!members.length || !this.engine.can('library')) return [];
    const linked = this.engine.pairing ? this.engine.pairing.net.links.length > 0 : true;
    if (!all && !linked && !this.can(from) && !members.some((m) => this.has(m))) return [];
    const items = this.qualityItems(members, join);
    return [
      all
        ? { label: 'Remove download', run: () => void this.remove(members) }
        : { label: 'Download', run: () => void this.#add(members, 'Added to Downloaded', undefined, join) },
      { label: 'Download quality…', items, run: () => contextMenu.show(items, contextMenu.x, contextMenu.y, document.activeElement as HTMLElement | null, true) },
    ];
  }
}
