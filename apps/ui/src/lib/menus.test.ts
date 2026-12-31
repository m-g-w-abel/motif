import { describe, expect, it, vi } from 'vitest';
import type { EngineClient } from './engine.svelte';
import type { LibraryClient } from './library.svelte';
import { albumMenu, markItems, playRowsFrom } from './menus';
import type { TrackRef } from './protocol/TrackRef';

const track = { source: 'local', id: '/a.flac' } as TrackRef;
const engine = (library = true) => ({ can: () => library }) as unknown as EngineClient;
const library = () => ({ setFavourite: vi.fn(), setRating: vi.fn() });
const labels = (items: { label: string }[]) => items.map((i) => i.label);

describe('markItems', () => {
  it('loves and unloves in hearts mode', () => {
    const lib = library();
    const [love] = markItems(engine(), lib as unknown as LibraryClient, 'hearts', [track], { favourite: false, rating: 6 });
    expect(love.label).toBe('Love');
    love.run();
    expect(lib.setFavourite).toHaveBeenCalledWith([track], true);
    const [unlove] = markItems(engine(), lib as unknown as LibraryClient, 'hearts', [track], { favourite: true, rating: null });
    expect(unlove.label).toBe('Unlove');
  });

  it('only clears a rating in stars mode, and only when there is one', () => {
    const lib = library();
    expect(markItems(engine(), lib as unknown as LibraryClient, 'stars', [track], { favourite: true, rating: null })).toEqual([]);
    const items = markItems(engine(), lib as unknown as LibraryClient, 'stars', [track], { favourite: false, rating: 8 });
    expect(labels(items)).toEqual(['Clear rating']);
    items[0].run();
    expect(lib.setRating).toHaveBeenCalledWith([track], null);
  });

  it('offers nothing without library access or local tracks', () => {
    const other = { source: 'other', id: 'x' } as TrackRef;
    expect(markItems(engine(false), library() as unknown as LibraryClient, 'hearts', [track])).toEqual([]);
    expect(markItems(engine(), library() as unknown as LibraryClient, 'hearts', [other])).toEqual([]);
  });
});

describe('playRowsFrom', () => {
  it('leaves out a version not chosen, but plays it alone when pressed', () => {
    const run = vi.fn();
    const row = (id: string, chosen?: boolean) => ({ track: { source: 'youtube', id } as TrackRef, offer: chosen === undefined ? undefined : { note: '', chosen } });
    const rows = [row('a'), row('b', false), row('c', true)];
    const played = (start: number) => {
      playRowsFrom({ run } as unknown as EngineClient, rows, start, 'list', 'Trip');
      const { tracks, start: at } = run.mock.lastCall![0];
      return [tracks.map((t: TrackRef) => t.id), at];
    };
    expect(played(0)).toEqual([['a', 'c'], 0]);
    expect(played(2)).toEqual([['a', 'c'], 1]);
    expect(played(1)).toEqual([['b'], 0]);
  });
});

describe('albumMenu', () => {
  it('goes to the artist where it can, and only for one album with an artist', () => {
    const open = vi.fn();
    const items = albumMenu(engine(false), { title: 'Nevermind', artist: 'Nirvana' }, () => {}, async () => [], 1, open);
    items.find((i) => i.label === 'Go to artist')!.run();
    expect(open).toHaveBeenCalledWith('Nirvana');
    expect(labels(albumMenu(engine(false), { title: 'X', artist: '' }, () => {}, async () => [], 1, open))).not.toContain('Go to artist');
    expect(labels(albumMenu(engine(false), { title: 'X', artist: 'Y' }, () => {}, async () => []))).not.toContain('Go to artist');
  });

  it('removes the streamed songs of an album or of several, where there are some and this device may', async () => {
    const query = vi.fn(async () => ({ type: 'done' }));
    const remote = (library: boolean, guest = false) => ({ query, guest, can: (scope: string) => !guest && (scope !== 'library' || library) }) as unknown as EngineClient;
    const songs = async () => [{ id: 'stream:youtube:1' }, { id: '/m/a.flac' }] as TrackRef[];
    const menu = (e: EngineClient, streamed: boolean | undefined, count = 1) => albumMenu(e, { title: 'X', artist: 'Y', streamed }, () => {}, songs, count);
    for (const count of [1, 2]) {
      query.mockClear();
      const item = menu(remote(true), true, count).find((i) => i.label === 'Remove from library');
      await item!.run();
      expect(query).toHaveBeenCalledWith({ type: 'remove_streamed', paths: ['stream:youtube:1'] });
    }
    for (const items of [menu(remote(true), false), menu(remote(true), undefined), menu(remote(false), true), menu(remote(false, true), true)]) {
      expect(labels(items)).not.toContain('Remove from library');
    }
  });

  it('has the downloads before Remove from library, and both before copying', () => {
    const download = [{ label: 'Download', run: () => {} }];
    const items = albumMenu(engine(), { title: 'X', artist: '', streamed: true }, () => {}, async () => [], 1, undefined, download);
    expect(labels(items).slice(-3)).toEqual(['Download', 'Remove from library', 'Copy album title']);
  });
});
