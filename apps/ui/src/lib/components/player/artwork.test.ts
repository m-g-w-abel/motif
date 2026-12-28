import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { TrackRef } from '../../protocol/TrackRef';
import { albumOf, comesLater, DecodedArt, keptArt, RETRY_AFTER_S } from './artwork';

const track = (artist: string | null, album: string | null) => ({ artist, album }) as TrackRef;
const shown = { id: 'a1', album: albumOf(track('Machine Girl', 'Gemini'))! };

describe('keptArt', () => {
  it('keeps the image for another track of the same album', () => {
    expect(keptArt(shown, track('Machine Girl', 'Gemini'), null)).toBe('a1');
  });
  it('keeps any image while the next art is still on its way', () => {
    expect(keptArt(shown, track('Other', 'Album'), 'b1', true)).toBe('a1');
    expect(keptArt(shown, track('Other', 'Album'), null, true)).toBe('a1');
    expect(keptArt(shown, track('A', null), null, true)).toBe('a1');
    expect(keptArt(null, track('Other', 'Album'), 'b1', true)).toBeNull();
  });
  it('drops it for another album, even by the same artist, once its art is known', () => {
    expect(keptArt(shown, track('Machine Girl', 'WLFGRL'), 'b1')).toBeNull();
    expect(keptArt(shown, track('Other', 'Gemini'), null)).toBeNull();
  });
  it('never keeps an image across tracks without an album', () => {
    expect(keptArt({ id: 'x', album: '' }, track('A', null), 'y')).toBeNull();
    expect(keptArt(null, track('A', 'B'), 'a1')).toBeNull();
    expect(keptArt(shown, undefined, null)).toBeNull();
  });
  it('shows its own image without a track or album', () => {
    expect(keptArt(shown, undefined, 'a1')).toBe('a1');
    expect(keptArt({ id: 'x', album: '' }, track('A', null), 'x')).toBe('x');
  });
});

describe('DecodedArt', () => {
  it('knows the sharpest drawing of each cover decoded so far, to draw it at once on the next screen', () => {
    const art = new DecodedArt();
    expect(art.get('a')).toBeUndefined();
    art.add('a', '/art/a?s=128', 128);
    art.add('a', '/art/a?s=512', 512);
    art.add('a', '/art/a?s=256', 256);
    expect(art.get('a')).toEqual({ url: '/art/a?s=512', px: 512 });
    expect(art.get('b')).toBeUndefined();
  });
});

describe('comesLater', () => {
  const answers = (...statuses: (number | null)[]) => {
    const asked = vi.fn(async () => {
      const status = statuses.length > 1 ? statuses.shift()! : statuses[0];
      if (status === null) throw new TypeError('no connection');
      return { status };
    });
    vi.stubGlobal('fetch', asked);
    return asked;
  };
  const visible = async () => {};
  const whole = RETRY_AFTER_S.reduce((sum, s) => sum + s, 0) * 1000;
  beforeEach(() => void vi.useFakeTimers());
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it('asks again with growing pauses until the cover is there', async () => {
    const asked = answers(503, null, 200);
    const got = comesLater('/art/a', visible, new AbortController().signal);
    await vi.advanceTimersByTimeAsync(1000);
    expect(asked).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1900);
    expect(asked).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(100 + 4000);
    expect(asked).toHaveBeenCalledTimes(3);
    expect(await got).toBe(true);
  });

  it('takes no for an answer', async () => {
    const asked = answers(404);
    const got = comesLater('/art/a', visible, new AbortController().signal);
    await vi.advanceTimersByTimeAsync(whole);
    expect(await got).toBe(false);
    expect(asked).toHaveBeenCalledTimes(1);
  });

  it('gives up after a few times', async () => {
    const asked = answers(503);
    const got = comesLater('/art/a', visible, new AbortController().signal);
    await vi.advanceTimersByTimeAsync(whole * 10);
    expect(await got).toBe(false);
    expect(asked).toHaveBeenCalledTimes(RETRY_AFTER_S.length);
  });

  it('asks nothing while the cover is off screen, or once it is gone', async () => {
    const asked = answers(503);
    let show = () => {};
    const stop = new AbortController();
    const got = comesLater('/art/a', () => new Promise<void>((done) => (show = done)), stop.signal);
    await vi.advanceTimersByTimeAsync(whole);
    expect(asked).not.toHaveBeenCalled();
    show();
    await vi.advanceTimersByTimeAsync(0);
    expect(asked).toHaveBeenCalledTimes(1);
    stop.abort();
    await vi.advanceTimersByTimeAsync(whole);
    expect(await got).toBe(false);
    expect(asked).toHaveBeenCalledTimes(1);
  });
});
