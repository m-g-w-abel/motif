import type { TrackRef } from '../../protocol/TrackRef';

/** An image that has been decoded and is on screen, and the album it was for. */
export interface ShownArt {
  id: string;
  album: string;
}

/** Identifies an album by artist and title; `null` for tracks that have none (they never share an image). */
export function albumOf(track: TrackRef | null | undefined): string | null {
  return track?.album ? `${track.artist ?? ''}\0${track.album}` : null;
}

/**
 * The image to keep on screen for `track`: the one already shown while it is
 * from the same album, even if this track's own art is unknown or still
 * decoding (albums can have per-track art, so the id may still change), and
 * for any track while its art is still `waiting` (looked up or decoding), so a
 * cover is replaced by the next cover rather than a placeholder. An image that
 * is `id` itself always shows, album or not (album grid cards pass no track).
 */
export function keptArt(
  shown: ShownArt | null,
  track: TrackRef | null | undefined,
  id: string | null,
  waiting = false,
): string | null {
  if (!shown) return null;
  if (waiting || (id !== null && shown.id === id)) return shown.id;
  const album = albumOf(track);
  return album !== null && shown.album === album ? shown.id : null;
}

/**
 * Covers decoded so far this session, each at the sharpest size drawn: a
 * screen that mounts shows one at once (no blank frames while it decodes
 * again), and swaps to its own size once that has decoded.
 */
export class DecodedArt {
  readonly #best = new Map<string, { url: string; px: number }>();

  get(id: string) {
    return this.#best.get(id);
  }

  add(id: string, url: string, px: number) {
    const had = this.#best.get(id);
    if (!had || px >= had.px) this.#best.set(id, { url, px });
  }
}

export const decodedArt = new DecodedArt();

/** How long to wait before asking again for a cover that didn't come, time after time: a slow service takes 8 s and more. */
export const RETRY_AFTER_S = [1, 2, 4, 8, 16, 30];

/**
 * Whether the cover at `url`, which didn't load, can be had after all: asks a few times, while the engine says it may
 * come (503; 404 is a definite no) or doesn't answer. Each asking first waits for `seen`: the cover is on screen.
 * An image that fails doesn't say why, hence `fetch`.
 */
export async function comesLater(url: string, seen: () => Promise<unknown>, stop: AbortSignal): Promise<boolean> {
  for (const pause of RETRY_AFTER_S) {
    await new Promise((done) => setTimeout(done, pause * 1000));
    if (!stop.aborted) await seen();
    if (stop.aborted) return false;
    const status = await fetch(url, { signal: stop }).then(
      (r) => r.status,
      () => 503,
    );
    if (status !== 503) return status === 200;
  }
  return false;
}

/** Resolves once `node` is on screen, in a window that shows; never if `stop` comes first. */
export function onScreen(node: Element, stop: AbortSignal): Promise<void> {
  return new Promise((done) => {
    let inView = false;
    const check = () => {
      if (!inView || document.hidden) return;
      end();
      done();
    };
    const observer = new IntersectionObserver((entries) => {
      inView = entries[entries.length - 1].isIntersecting;
      check();
    });
    const end = () => {
      observer.disconnect();
      document.removeEventListener('visibilitychange', check);
    };
    observer.observe(node);
    document.addEventListener('visibilitychange', check);
    stop.addEventListener('abort', end, { once: true });
  });
}
