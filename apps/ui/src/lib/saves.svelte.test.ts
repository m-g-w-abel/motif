import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { EngineClient } from './engine.svelte';
import type { LibraryQuery } from './protocol/LibraryQuery';
import type { Saving } from './protocol/Saving';
import type { TrackRef } from './protocol/TrackRef';
import { Saves } from './saves.svelte';
import { streamedSong } from './streamed';
import { toasts } from './toast.svelte';

const track = (source: string, id: string) => ({ source, id, title: id, artist: 'Band' }) as TrackRef;
/** The same song once in the library. */
const added = track('local', 'stream:archive:bh/01');
const online = streamedSong(track('archive', 'bh/02'));

function engine(over: { can?: boolean; enabled?: boolean; list?: Saving[]; songs?: number } = {}) {
  const sent: LibraryQuery[] = [];
  const source = (id: string, saves: boolean) => ({ id, name: id, enabled: over.enabled ?? true, saves });
  const e = {
    status: 'open',
    library: { saves: { waiting: 0, failed: 0, fetching: [], error: null, revision: 1 } },
    sources: { sources: [source('archive', true), source('youtube', false)] },
    can: () => over.can ?? true,
    query: vi.fn(async (q: LibraryQuery) => {
      sent.push(q);
      if (q.type === 'saves') return { type: 'saves', saves: over.list ?? [] };
      return q.type === 'save_as_files' ? { type: 'saving', songs: over.songs ?? q.songs.length, folder: '/music' } : { type: 'done' };
    }),
  } as unknown as EngineClient;
  return { e, sent };
}
const labels = (items: { label: string }[]) => items.map((i) => i.label);
const saving = (song: TrackRef, error: string | null = null): Saving => ({ path: `stream:${song.source}:${song.id}`, song: streamedSong(song), error });

beforeEach(() => (toasts.items = []));

describe('Save as file', () => {
  it('is offered for songs of a source that can save, in the library or not', () => {
    const saves = new Saves(engine().e);
    expect(labels(saves.items([online]))).toEqual(['Save as file']);
    expect(labels(saves.items([streamedSong(added)]))).toEqual(['Save as file']);
    expect(labels(saves.items([online, streamedSong(added)]))).toEqual(['Save as files']);
    expect(saves.items([streamedSong(track('youtube', 'x')), streamedSong(track('local', '/a.flac'))])).toEqual([]);
    expect(labels(saves.items(async () => [online], ['youtube', 'archive']))).toEqual(['Save as files']);
    expect(saves.items(async () => [online], ['youtube'])).toEqual([]);
  });

  it('is hidden where the library may not be changed and while the source is off', () => {
    expect(new Saves(engine({ can: false }).e).items([online])).toEqual([]);
    expect(new Saves(engine({ enabled: false }).e).items([online])).toEqual([]);
  });

  it('sends only the songs that can be saved, and says where they go', async () => {
    const { e, sent } = engine();
    new Saves(e).items(async () => [online, streamedSong(track('youtube', 'x')), streamedSong(added)], ['archive'])[0].run();
    await vi.waitFor(() => expect(toasts.items).toHaveLength(1));
    expect(sent).toEqual([{ type: 'save_as_files', songs: [online, streamedSong(added)] }]);
    expect(toasts.items[0].message).toBe('Saving 2 songs in /music');
    toasts.items[0].action!.run();
    expect(sent.at(-1)).toEqual({ type: 'cancel_saves', paths: ['stream:archive:bh/02', 'stream:archive:bh/01'] });
  });

  it('says so when files here hold them all', async () => {
    new Saves(engine({ songs: 0 }).e).items([online])[0].run();
    await vi.waitFor(() => expect(toasts.items[0]?.message).toBe('Already here as a file'));
  });

  it('is Cancel saving while the song waits, and offered again once it failed', async () => {
    const list = [saving(online.track)];
    const { e, sent } = engine({ list });
    const saves = new Saves(e);
    saves.sync();
    await vi.waitFor(() => expect(labels(saves.items([online]))).toEqual(['Cancel saving']));
    saves.items([online])[0].run();
    expect(sent.at(-1)).toEqual({ type: 'cancel_saves', paths: ['stream:archive:bh/02'] });
    list[0] = saving(online.track, 'the disk is full');
    e.library = { ...e.library!, saves: { ...e.library!.saves, revision: 2 } };
    saves.sync();
    await vi.waitFor(() => expect(labels(saves.items([online]))).toEqual(['Save as file']));
  });

  it('tells once of a song that failed since, not of those that had before', async () => {
    const list = [saving(track('archive', 'old'), 'gone')];
    const { e } = engine({ list });
    const saves = new Saves(e);
    const change = (revision: number) => {
      e.library = { ...e.library!, saves: { ...e.library!.saves, revision } };
      saves.sync();
      return vi.waitFor(() => expect(saves.list).toHaveLength(list.length));
    };
    await change(2);
    list.push(saving(online.track, 'the disk is full'));
    await change(3);
    await change(4);
    expect(toasts.items.map((t) => t.message)).toEqual(['Couldn’t save bh/02: the disk is full']);
  });
});
