import { describe, expect, it, vi } from 'vitest';
import type { EngineClient } from './engine.svelte';
import { joinPicking, keyPicking, pickActions, runPick, type Picking } from './picking';
import type { StreamedSong } from './protocol/StreamedSong';
import type { TrackRef } from './protocol/TrackRef';
import { toggle, type ItemAt } from './selection';
import { toasts } from './toast.svelte';

const picking = (over: Partial<Picking> = {}): Picking => ({ count: 2, all: false, tracks: () => [], toggleAll: () => {}, done: () => {}, ...over });
const every = { playback: true, queue: true, playlist: true };

describe('pickActions', () => {
  it('puts Play, Add to queue and Add to playlist on the bar, the rest in its menu', () => {
    const { bar, more } = pickActions(picking({ remove: () => {} }), every);
    expect(bar.map((a) => a.id)).toEqual(['play', 'queue', 'playlist']);
    expect(more.map((a) => a.id)).toEqual(['next', 'all', 'delete']);
  });

  it('offers only what this device may do', () => {
    const { bar, more } = pickActions(picking(), { playback: false, queue: true, playlist: false });
    expect(bar.map((a) => a.id)).toEqual(['queue']);
    expect(more.map((a) => a.id)).toEqual(['next', 'all']);
  });

  it('lets a jam guest add to the jam, never next', () => {
    const { bar, more } = pickActions(picking(), { playback: false, queue: true, playlist: false, guest: true });
    expect(bar.map((a) => a.label)).toEqual(['Add to jam']);
    expect(more.map((a) => a.id)).toEqual(['all']);
  });

  it('shows every action even before anything is picked', () => {
    const { bar, more } = pickActions(picking({ count: 0, remove: () => {} }), every);
    expect([...bar, ...more].map((a) => a.id)).toEqual(['play', 'queue', 'playlist', 'next', 'all', 'delete']);
  });

  it('offers Add to library on the bar for picks that stream, where the library may be changed', () => {
    const p = picking({ adds: () => [] });
    expect(pickActions(p, every).bar.map((a) => a.id)).toEqual(['play', 'queue', 'add', 'playlist']);
    expect(pickActions(p, { ...every, playlist: false }).bar.map((a) => a.id)).toEqual(['play', 'queue']);
  });

  it('selects all, or none once everything is picked', () => {
    expect(pickActions(picking(), every).more.find((a) => a.id === 'all')?.label).toBe('Select all');
    expect(pickActions(picking({ all: true }), every).more.find((a) => a.id === 'all')?.label).toBe('Select none');
  });
});

describe('runPick', () => {
  const engine = { send: vi.fn(async () => {}), run: vi.fn(), can: () => true } as unknown as EngineClient;

  it('does nothing with nothing picked, except Select all', () => {
    const p = picking({ count: 0, toggleAll: vi.fn(), remove: vi.fn(), done: vi.fn() });
    for (const id of ['play', 'queue', 'next', 'delete'] as const) runPick(id, p, engine);
    expect(engine.send).not.toHaveBeenCalled();
    expect(engine.run).not.toHaveBeenCalled();
    expect(p.remove).not.toHaveBeenCalled();
    expect(p.done).not.toHaveBeenCalled();
    runPick('all', p, engine);
    expect(p.toggleAll).toHaveBeenCalledOnce();
  });

  it('leaves select mode after an action, but not after Select all', () => {
    const p = picking({ remove: vi.fn(), done: vi.fn() });
    runPick('all', p, engine);
    expect(p.done).not.toHaveBeenCalled();
    for (const id of ['play', 'queue', 'next', 'delete'] as const) runPick(id, p, engine);
    expect(p.remove).toHaveBeenCalledOnce();
    expect(p.done).toHaveBeenCalledTimes(4);
  });
});

describe('Add to library', () => {
  it('adds the picked songs once they have come, and leaves select mode', async () => {
    const query = vi.fn(async () => ({ type: 'ok' }));
    const song = { track: { source: 'yt', id: 'a', title: 'A' }, album_artist: null, track_no: null } as unknown as StreamedSong;
    const done = vi.fn();
    runPick('add', picking({ adds: async () => [song], done }), { query } as unknown as EngineClient);
    await vi.waitFor(() => expect(query).toHaveBeenCalledWith({ type: 'add_streamed', songs: [song] }));
    expect(done).toHaveBeenCalledOnce();
  });
});

describe('joinPicking', () => {
  const song = (id: string) => ({ source: 'local', id }) as TrackRef;
  const streamed = (id: string) => ({ track: song(id) }) as StreamedSong;
  const songs = (over: Partial<Picking> = {}) => picking({ count: 1, tracks: () => [song('s')], ...over });

  it('counts both, and is all only when both are', () => {
    const also = { count: 2, total: 2, tracks: async () => [], pickAll: () => {} };
    expect(joinPicking(songs({ all: true }), 1, also)).toMatchObject({ count: 3, all: true });
    expect(joinPicking(songs(), 5, also)).toMatchObject({ count: 3, all: false });
    // A page without songs: its albums are all of it.
    expect(joinPicking(songs({ count: 0 }), 0, also)).toMatchObject({ count: 2, all: true });
  });

  it('hands over the songs, then the albums’, each once', async () => {
    const also = { count: 1, total: 2, tracks: async () => [song('s'), song('a')], pickAll: () => {} };
    expect((await joinPicking(songs(), 5, also).tracks()).map((t) => t.id)).toEqual(['s', 'a']);
  });

  it('adds what streams of either, and offers nothing when neither does', async () => {
    const also = { count: 1, total: 2, tracks: async () => [], pickAll: () => {} };
    expect(joinPicking(songs(), 5, also).adds).toBeUndefined();
    const both = joinPicking(songs({ adds: () => [streamed('s')] }), 5, { ...also, adds: async () => [streamed('a')] });
    expect((await both.adds!()).map((s) => s.track.id)).toEqual(['s', 'a']);
  });

  it('says which of the albums were skipped, whatever is done with the picks', async () => {
    const show = vi.spyOn(toasts, 'show');
    const also = { count: 2, total: 2, tracks: async () => [song('a'), song('b')], adds: async () => [streamed('a'), streamed('b')], skipped: () => ['Lost'], pickAll: () => {} };
    const p = joinPicking(songs({ count: 0, tracks: () => [] }), 0, also);
    const engine = { run: vi.fn(), query: vi.fn(async () => ({ type: 'ok' })), can: () => true, canAdd: true } as unknown as EngineClient;
    runPick('queue', p, engine);
    await vi.waitFor(() => expect(show.mock.lastCall![0]).toBe('Added to queue: 2 tracks; nothing found online for “Lost”'));
    runPick('next', p, engine);
    await vi.waitFor(() => expect(show.mock.lastCall![0]).toBe('Queued next: 2 tracks; nothing found online for “Lost”'));
    runPick('add', p, engine);
    await vi.waitFor(() => expect(show.mock.lastCall![0]).toBe('In your library: 2 songs; nothing found online for “Lost”'));
  });

  it('Select all picks both, and none only when everything is picked', () => {
    const toggleAll = vi.fn();
    const pickAll = vi.fn();
    const also = { count: 0, total: 2, tracks: async () => [], pickAll };
    // The songs are all picked already: only the albums change.
    joinPicking(songs({ all: true, toggleAll }), 1, also).toggleAll();
    expect(toggleAll).not.toHaveBeenCalled();
    expect(pickAll).toHaveBeenLastCalledWith(true);
    joinPicking(songs({ all: true, toggleAll }), 1, { ...also, count: 2 }).toggleAll();
    expect(toggleAll).toHaveBeenCalledOnce();
    expect(pickAll).toHaveBeenLastCalledWith(false);
  });
});

describe('keyPicking', () => {
  const keys = ['a', 'b', 'c', 'd'];
  const at: ItemAt<string> = (i) => [keys[i], keys[i]];
  const song = (id: string) => ({ source: 'local', id }) as TrackRef;

  it('hands over the songs of the picked albums or playlists, pick after pick in list order', async () => {
    const picked = toggle(toggle(toggle(new Map(), at, 3), at, 0), at, 2);
    const songs = vi.fn(async (ks: string[]) => ks.flatMap((k) => [song(`${k}1`), song(`${k}2`)]));
    const p = keyPicking(picked, keys.length, songs, { toggleAll: () => {}, done: () => {} });
    expect(p.count).toBe(3);
    expect(p.all).toBe(false);
    expect((await p.tracks()).map((t) => t.id)).toEqual(['a1', 'a2', 'c1', 'c2', 'd1', 'd2']);
    expect(songs).toHaveBeenCalledWith(['a', 'c', 'd']);
  });

  it('runs an action once the songs have come', async () => {
    const engine = { run: vi.fn(), can: () => true } as unknown as EngineClient;
    const done = vi.fn();
    const p = keyPicking(toggle(new Map(), at, 1), keys.length, async () => [song('b1')], { toggleAll: () => {}, done });
    runPick('play', p, engine);
    await vi.waitFor(() => expect(engine.run).toHaveBeenCalledWith(expect.objectContaining({ type: 'set_context', tracks: [song('b1')] })));
    expect(done).toHaveBeenCalledOnce();
  });
});
