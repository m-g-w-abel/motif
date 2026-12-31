import { describe, expect, it, vi } from 'vitest';
import type { EngineClient } from './engine.svelte';
import { moveCommand, Playlists } from './playlists.svelte';
import type { Playlist } from './protocol/Playlist';
import type { StreamedSong } from './protocol/StreamedSong';
import type { TrackRef } from './protocol/TrackRef';
import { toasts } from './toast.svelte';

const NO_KEYS: TrackRef['keys'] = { musicbrainz_recording: null, isrc: null, audio_hash: null };

describe('playlists', () => {
  const items = ['a', 'b', 'c'];
  it('names a drag by the entry it lands before, so a repeat lands it in the same place', () => {
    expect(moveCommand(items, 0, 2)).toEqual({ item: 'a', before: null });
    expect(moveCommand(items, 2, 0)).toEqual({ item: 'c', before: 'a' });
    expect(moveCommand(items, 0, 1)).toEqual({ item: 'a', before: 'c' });
  });
});

describe('playlist choices', () => {
  const engine = () => ({ query: vi.fn(async () => ({ type: 'ok' })), can: () => true }) as unknown as EngineClient;
  const track = { source: 'local', id: '/a.flac', keys: NO_KEYS } as TrackRef;
  const list = [{ id: 'p1', name: 'Road' }] as Playlist[];

  it('offers a new playlist, then each playlist', () => {
    const playlists = new Playlists(engine());
    playlists.list = list;
    expect(playlists.choices({ tracks: () => [track] }).map((c) => c.label)).toEqual(['New playlist…', 'Road']);
  });

  it('runs `then` once a playlist is decided on, not when a new playlist is cancelled', async () => {
    const e = engine();
    const playlists = new Playlists(e);
    playlists.list = list;
    const then = vi.fn();
    const [make, road] = playlists.choices({ tracks: () => [track] }, then);
    make.run();
    playlists.answer(null);
    await vi.waitFor(() => expect(playlists.asking).toBeNull());
    await Promise.resolve();
    expect(then).not.toHaveBeenCalled();
    road.run();
    await vi.waitFor(() => expect(then).toHaveBeenCalledOnce());
    make.run();
    playlists.answer('Night');
    await vi.waitFor(() => expect(then).toHaveBeenCalledTimes(2));
    expect(e.query).toHaveBeenCalledWith(expect.objectContaining({ type: 'create_playlist', name: 'Night', paths: ['/a.flac'] }));
  });
});

describe('adding streamed songs to a playlist', () => {
  const local = (id: string) => ({ source: 'local', id, keys: NO_KEYS }) as TrackRef;
  const online = (id: string) => ({ source: 'yt', id, title: id, keys: NO_KEYS }) as TrackRef;
  const list = [{ id: 'p1', name: 'Road' }] as Playlist[];
  /** An engine that has `held` in the library, and what it was asked. */
  function setup(held: Record<string, string> = {}, over: (q: { type: string }) => unknown = () => null) {
    const query = vi.fn(async (q: { type: string; songs?: StreamedSong[] }) => {
      const other = over(q);
      if (other instanceof Error) throw other;
      if (other) return other;
      return q.type === 'add_streamed' ? { type: 'added', paths: q.songs!.map((s) => held[s.track.id] ?? `stream:yt:${s.track.id}`) } : { type: 'done' };
    });
    const playlists = new Playlists({ query, can: () => true } as unknown as EngineClient);
    playlists.list = list;
    const show = vi.spyOn(toasts, 'show');
    show.mockClear();
    return { playlists, query, show, said: () => show.mock.calls.map((c) => c[0]) };
  }

  it('adds them to the library first, then all of them in the picked order', async () => {
    const { playlists, query, said } = setup({ b: '/b.flac' });
    const details = { track: online('a'), album_artist: 'Band', track_no: 3 } as StreamedSong;
    const tracks = [online('a'), local('/x.flac'), online('b')];
    playlists.choices({ tracks: () => tracks, adds: () => [details] })[1].run();
    await vi.waitFor(() => expect(said()).toEqual(['Added to Road and your library']));
    expect(query.mock.calls.map(([q]) => q)).toEqual([
      { type: 'add_streamed', songs: [details, { track: online('b'), album_artist: null, track_no: null }] },
      { type: 'add_to_playlist', id: 'p1', op: expect.any(String), paths: ['stream:yt:a', '/x.flac', '/b.flac'] },
    ]);
  });

  it('asks nothing of the engine or the sources when naming a new playlist is cancelled', async () => {
    const { playlists, query } = setup();
    const tracks = vi.fn(async () => [online('a')]);
    const then = vi.fn();
    const making = playlists.create({ tracks }, then);
    playlists.answer(null);
    await making;
    expect(tracks).not.toHaveBeenCalled();
    expect(then).not.toHaveBeenCalled();
    expect(query).not.toHaveBeenCalled();
  });

  it('says it is adding while albums are looked up, and leaves select mode so a second tap adds nothing twice', async () => {
    const { playlists, said } = setup();
    let found = (_: TrackRef[]) => {};
    const then = vi.fn();
    playlists.choices({ tracks: () => new Promise((done) => (found = done)) }, then)[1].run();
    expect(said()).toEqual(['Adding to Road…']);
    expect(then).toHaveBeenCalledOnce();
    found([online('a')]);
    await vi.waitFor(() => expect(said()).toContain('Added to Road and your library'));
  });

  it('says why it failed, and puts nothing in the playlist then', async () => {
    const { playlists, query, said } = setup({}, (q) => (q.type === 'add_streamed' ? new Error('no room') : null));
    await playlists.add(list[0], { tracks: () => [online('a'), local('/x.flac')] });
    expect(said()).toEqual(['Couldn’t add to Road: no room']);
    expect(query).toHaveBeenCalledTimes(1);
    const looked = setup();
    await looked.playlists.add(list[0], { tracks: async () => Promise.reject(new Error('No source plays these albums now')) });
    expect(looked.said()).toContain('Couldn’t add to Road: No source plays these albums now');
    // An older engine doesn't say where the songs are.
    const old = setup({}, () => ({ type: 'done' }));
    await old.playlists.add(list[0], { tracks: () => [online('a')] });
    expect(old.said()[0]).toMatch(/^Couldn’t add to Road: .*needs an update/);
  });

  it('says so when nothing can be added, and how many were left out', async () => {
    const nowhere = { source: 'none', id: 'nowhere:1' } as TrackRef;
    const { playlists, query, said } = setup();
    await playlists.add(list[0], { tracks: () => [nowhere] });
    expect(said()).toEqual(['No source has these songs, so they can’t go in a playlist']);
    expect(query).not.toHaveBeenCalled();
    await playlists.add(list[0], { tracks: () => [nowhere, local('/x.flac')] });
    expect(said()).toContain('Added to Road; 1 isn’t on any source');
  });

  it('puts a song that is on both a single and its album in once', async () => {
    const keyed = (id: string, keys: Partial<TrackRef['keys']>) => ({ ...local(id), title: 'Song', keys: { ...NO_KEYS, ...keys } }) as TrackRef;
    // The library knows both of the streamed ones as one song.
    const { playlists, query, said } = setup({ single: '/song.flac', album: '/song.flac' });
    const paths = () => query.mock.calls.map(([q]) => q as { type: string; paths?: string[] }).filter((q) => q.type === 'add_to_playlist').at(-1)!.paths;
    await playlists.add(list[0], { tracks: () => [online('single'), local('/x.flac'), online('album')] });
    expect(paths()).toEqual(['/song.flac', '/x.flac']);
    // One left out as a repeat isn't said to be on no source.
    expect(said()).toEqual(['Added to Road and your library']);
    // Two files of one recording, by any of its keys.
    for (const key of ['musicbrainz_recording', 'isrc', 'audio_hash'] as const) {
      await playlists.add(list[0], { tracks: () => [keyed('/single.flac', { [key]: 'k' }), keyed('/album.flac', { [key]: 'k' })] });
      expect(paths()).toEqual(['/single.flac']);
    }
    // The same title alone isn't the same song: a live version, a second "Intro".
    await playlists.add(list[0], { tracks: () => [keyed('/a.flac', { isrc: 'a' }), keyed('/live.flac', { isrc: 'b' }), keyed('/c.flac', {}), keyed('/d.flac', {})] });
    expect(paths()).toEqual(['/a.flac', '/live.flac', '/c.flac', '/d.flac']);
  });

  it('puts a song in again when it is added again', async () => {
    const { playlists, query } = setup();
    for (let i = 0; i < 2; i++) await playlists.add(list[0], { tracks: () => [local('/x.flac')] });
    expect(query.mock.calls.map(([q]) => q)).toEqual(Array(2).fill(expect.objectContaining({ type: 'add_to_playlist', paths: ['/x.flac'] })));
  });

  it('says which albums nothing was found for', async () => {
    const { playlists, said } = setup();
    await playlists.add(list[0], { tracks: () => [local('/x.flac')], skipped: () => ['Lost'] });
    expect(said()).toEqual(['Added to Road; nothing found online for “Lost”']);
  });

  it('is offered for songs the library has or can add, where it may be changed', () => {
    const { playlists } = setup();
    expect(playlists.canAdd([online('a')])).toBe(true);
    expect(playlists.canAdd([{ source: 'none', id: 'nowhere:1' } as TrackRef])).toBe(false);
    expect(new Playlists({ can: () => false } as unknown as EngineClient).canAdd([online('a')])).toBe(false);
  });
});

describe('importing a playlist by link', () => {
  const track = (id: string) => ({ source: 'youtube', id, title: id }) as TrackRef;
  const found = { source: 'youtube', id: 'PL1', name: 'Trip', hidden: 0, looking: 0, songs: [{ track: track('a'), left_out: null }, { track: track('b'), left_out: 'Gone' }] };
  const setup = (answer: object | Error) => {
    const query = vi.fn(async () => {
      if (answer instanceof Error) throw answer;
      return { type: 'playlist_imported', id: 'here', name: 'Mine now', ...answer };
    });
    return { query, playlists: new Playlists({ query } as unknown as EngineClient) };
  };
  const said = () => toasts.items.at(-1)!;

  it('sends the songs that can play, in order, and opens what was made', async () => {
    const { query, playlists } = setup({ made: true, added: 1 });
    const open = vi.fn();
    await playlists.importOnline(found, open);
    expect(query).toHaveBeenCalledWith({ type: 'import_playlist', source: 'youtube', id: 'PL1', name: 'Trip', songs: [track('a')] });
    expect(said().message).toBe('Made Mine now: 1 song');
    said().action!.run();
    expect(open).toHaveBeenCalledWith('here', 'Mine now');
  });

  it('sends the id a song has there where something else plays it', async () => {
    const { query, playlists } = setup({ made: true, added: 1 });
    await playlists.importOnline({ ...found, source: 'apple-music', songs: [{ track: track('a'), left_out: null, listed_as: '11' }] }, vi.fn());
    expect(query).toHaveBeenCalledWith(expect.objectContaining({ songs: [{ ...track('a'), listed_as: '11' }] }));
  });

  it('says what one imported before gained', async () => {
    await setup({ made: false, added: 3 }).playlists.importOnline(found, vi.fn());
    expect(said().message).toBe('Added 3 new songs to Mine now');
    await setup({ made: false, added: 0 }).playlists.importOnline(found, vi.fn());
    expect(said().message).toBe('Nothing new for Mine now');
  });

  it('says why it failed', async () => {
    await setup(new Error('offline')).playlists.importOnline(found, vi.fn());
    expect(said()).toMatchObject({ kind: 'error', message: 'Couldn’t add Trip: offline' });
  });
});
