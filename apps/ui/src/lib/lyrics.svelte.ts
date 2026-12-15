import type { EngineClient } from './engine.svelte';
import type { Lyrics } from './protocol/Lyrics';
import type { LyricsLine } from './protocol/LyricsLine';
import type { TrackRef } from './protocol/TrackRef';

/**
 * The synced line showing at `ms` into the track with the lines moved
 * `offsetMs` later: the last one started, or -1 before the first.
 */
export function lineAt(lines: LyricsLine[], ms: number, offsetMs: number): number {
  let lo = 0;
  let hi = lines.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if ((lines[mid].time_ms ?? 0) + offsetMs <= ms) lo = mid + 1;
    else hi = mid;
  }
  return lo - 1;
}

/** When the line after `index` starts, with the offset, or `null` after the last. */
export function nextStart(lines: LyricsLine[], index: number, offsetMs: number): number | null {
  const next = lines[index + 1]?.time_ms;
  return next == null ? null : next + offsetMs;
}

const KEY = 'lyrics-offsets';

/** Per-track lyrics offsets in ms (positive is later), kept on this device until saved to a sidecar. */
class Offsets {
  #all = $state<Record<string, number>>({});

  constructor() {
    try {
      this.#all = JSON.parse(localStorage.getItem(KEY) ?? '{}');
    } catch {
      // None.
    }
  }

  get(track: string): number {
    return this.#all[track] ?? 0;
  }

  set(track: string, ms: number) {
    if (ms) this.#all[track] = ms;
    else delete this.#all[track];
    try {
      localStorage.setItem(KEY, JSON.stringify(this.#all));
    } catch {
      // Applies until reload.
    }
  }
}

export const lyricsOffsets = new Offsets();

/** The last lookup, shared so a layout's widget and the sheet's ask once per track. */
let last: { path: string; lyrics: Promise<Lyrics | null> } | undefined;

/**
 * What a track's lyrics and offset are kept under: a library track's path, or for a song a source streams the
 * path it would have in the library (#376); null for one with none to find (a jam's, the demo's).
 */
export function lyricsKey(track: TrackRef): string | null {
  if (track.source === 'local') return track.id;
  return track.source === 'jam' ? null : `stream:${track.source}:${track.id}`;
}

/** The lyrics of `track`, kept under `path` (its `lyricsKey`); `fresh` asks again (after a save). */
export function fetchLyrics(engine: EngineClient, track: TrackRef, path: string, fresh = false): Promise<Lyrics | null> {
  if (fresh || last?.path !== path) {
    const query = track.source === 'local' ? ({ type: 'lyrics', path } as const) : ({ type: 'streamed_lyrics', track } as const);
    const lyrics = engine.query(query).then((r) => (r.type === 'lyrics' ? r.lyrics : null));
    // A failed lookup is asked again next time.
    lyrics.catch(() => last?.lyrics === lyrics && (last = undefined));
    last = { path, lyrics };
  }
  return last.lyrics;
}
