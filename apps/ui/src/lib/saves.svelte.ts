import type { MenuItem } from './contextMenu.svelte';
import type { EngineClient } from './engine.svelte';
import { filesAllowed } from './folders';
import { trackTitle } from './format';
import type { Saving } from './protocol/Saving';
import type { StreamedSong } from './protocol/StreamedSong';
import type { TrackRef } from './protocol/TrackRef';
import { streamedFrom } from './streamed';
import { toasts } from './toast.svelte';

/** The source a song streams from, in the library or not; null for a file. */
const sourceOf = (track: TrackRef) => (track.source === 'local' ? streamedFrom(track) : track.source);
/** A streamed song as the engine lists it being saved. */
const pathOf = (track: TrackRef) => (track.source === 'local' ? track.id : `stream:${track.source}:${track.id}`);

/** The sources the streamed ones of `tracks` come from. */
export const sourcesOf = (tracks: TrackRef[]) => [...new Set(tracks.flatMap((t) => sourceOf(t) ?? []))];

/** Online songs being saved as files of the library's: by its engine, in the background. */
export class Saves {
  /** Those waiting or being fetched, and those that failed. */
  list = $state.raw<Saving[]>([]);
  #waiting = $derived(new Set(this.list.filter((s) => !s.error).map((s) => s.path)));
  /** The failures told of; null till the first list, whose failures are old. */
  #told: Set<string> | null = null;
  #synced = -1;
  private engine: EngineClient;

  constructor(engine: EngineClient) {
    this.engine = engine;
  }

  /** How it is going, from an engine that can save. */
  get status() {
    return this.engine.library?.saves ?? null;
  }

  /** Refetches the list when it changes, and tells of songs that failed since; call from an `$effect`. */
  sync() {
    const revision = this.status?.revision;
    if (revision === undefined || this.engine.status !== 'open' || revision === this.#synced) return;
    this.#synced = revision;
    this.engine
      .query({ type: 'saves' })
      .then((r) => {
        if (r.type !== 'saves' || revision !== this.#synced) return;
        this.list = r.saves;
        const failed = r.saves.filter((s) => s.error);
        const news = failed.filter((s) => this.#told && !this.#told.has(s.path));
        this.#told = new Set(failed.map((s) => s.path));
        if (!news.length) return;
        const what = news.length === 1 ? trackTitle(news[0].song.track) : `${news.length} songs`;
        toasts.show(`Couldn’t save ${what}: ${news[0].error}`, 'error');
      })
      .catch(() => (this.#synced = -1));
  }

  /** How much of `track` is here, 0 to 1, while its file is fetched; else null. */
  share(track: TrackRef): number | null {
    const fetching = this.status?.fetching.find((f) => f.source === pathOf(track));
    return fetching ? fetching.percent / 100 : null;
  }

  #can(source: string | null) {
    return !!this.engine.sources?.sources.some((s) => s.id === source && s.enabled && s.saves);
  }

  /**
   * Save as file, or Cancel saving once all of `songs` wait for it; none where no song's source can save. Albums'
   * songs may have to be fetched first: `from` then says which sources they stream from.
   */
  items(songs: StreamedSong[] | (() => StreamedSong[] | Promise<StreamedSong[]>), from?: string[]): MenuItem[] {
    if (!this.engine.can('library')) return [];
    if (typeof songs === 'function') {
      return from?.some((s) => this.#can(s)) ? [{ label: 'Save as files', run: () => void this.save(songs) }] : [];
    }
    const able = songs.filter((s) => this.#can(sourceOf(s.track)));
    if (!able.length) return [];
    const paths = able.map((s) => pathOf(s.track));
    if (paths.every((p) => this.#waiting.has(p))) return [{ label: 'Cancel saving', run: () => this.cancel(paths) }];
    return [{ label: able.length === 1 ? 'Save as file' : 'Save as files', run: () => void this.save(() => able) }];
  }

  /** Saves those of `songs` whose source can, and says where they go. */
  async save(songs: () => StreamedSong[] | Promise<StreamedSong[]>) {
    if (!filesAllowed(this.engine, 'save music. Allow it, then save again.')) return;
    try {
      const able = (await songs()).filter((s) => this.#can(sourceOf(s.track)));
      if (!able.length) {
        toasts.show('None of these songs can be saved as files');
        return;
      }
      const r = await this.engine.query({ type: 'save_as_files', songs: able });
      if (r.type !== 'saving') return;
      if (!r.songs) {
        toasts.show(able.length === 1 ? 'Already here as a file' : 'Already here as files');
        return;
      }
      const net = this.engine.pairing?.net;
      const waits = net?.metered && !net.downloads_on_metered ? ' once on Wi-Fi' : '';
      const what = able.length === 1 ? trackTitle(able[0].track) : `${r.songs} ${r.songs === 1 ? 'song' : 'songs'}`;
      toasts.show(`Saving ${what} in ${r.folder}${waits}`, 'info', { label: 'Cancel', run: () => this.cancel(able.map((s) => pathOf(s.track))) });
    } catch (e) {
      toasts.show(`Couldn’t save: ${(e as Error).message}`, 'error');
    }
  }

  /** Tries those that failed again. */
  retry() {
    return this.save(() => this.list.filter((s) => s.error).map((s) => s.song));
  }

  /** Stops saving the songs at `paths`, or forgets that they failed. */
  cancel(paths: string[]) {
    this.engine.query({ type: 'cancel_saves', paths }).catch((e: Error) => (this.engine.error = e.message));
  }
}
