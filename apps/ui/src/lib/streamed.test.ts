import { describe, expect, it, vi } from 'vitest';
import type { EngineClient } from './engine.svelte';
import type { OnlinePlaylistSong } from './protocol/OnlinePlaylistSong';
import type { StreamedSong } from './protocol/StreamedSong';
import type { TrackRef } from './protocol/TrackRef';
import { addStreamed, leftOut, missingTracks, playlistRows, withUsed, removeItems, streamedFrom, withMissing } from './streamed';
import { toasts } from './toast.svelte';

const online = (id: string, title: string, track_no: number): StreamedSong => ({
  track: { source: 'youtube', id, keys: { musicbrainz_recording: null, isrc: null, audio_hash: null }, title, artist: 'Band', album: 'Hits', duration_ms: null },
  album_artist: 'Band',
  track_no,
});
const owned = (title: string, track_no: number | null, disc_no: number | null = null) => ({
  track: { source: 'local', id: `/m/${title}.flac`, title } as TrackRef,
  details: { track_no, disc_no } as never,
});

describe('a playlist by link', () => {
  const song = (id: string, left_out: string | null = null): OnlinePlaylistSong => ({ track: online(id, id, 1).track, left_out });
  const playlist = (songs: OnlinePlaylistSong[], hidden = 0) => ({ source: 'youtube', id: 'PL1', name: 'Trip', songs, hidden, looking: 0 });

  it('lists its songs in order, each a row of its own, those it can’t play saying why', () => {
    const rows = playlistRows(playlist([song('a'), song('b', 'Gone'), song('a')]));
    expect(rows.map((r) => [r.track.title, r.streamed?.track.id, r.error])).toEqual([
      ['a', 'a', undefined],
      ['b', undefined, 'Gone'],
      ['a', 'a', undefined],
    ]);
    expect(new Set(rows.map((r) => r.item)).size).toBe(3);
    // No source's, so nothing offers to add it.
    expect(rows[1].track.source).toBe('none');
  });

  it('offers no adding of a song the library has', () => {
    const [row] = playlistRows(playlist([{ track: { ...online('/m/a.flac', 'A', 1).track, source: 'local' }, left_out: null }]));
    expect(row.track.id).toBe('/m/a.flac');
    expect(row.streamed).toBeUndefined();
  });

  describe('with songs found only at another length', () => {
    const named = (id: string, title: string, duration_ms: number | null) => ({ ...online(id, title, 1).track, duration_ms });
    const wanted = { ...named('11', 'Dancing', 245_298), source: 'apple-music' };
    const offered = (other = named('v1', 'Dancing', 240_000)) => ({ track: wanted, left_out: 'Found only at another length', other_length: other, listed_as: '11' });
    const note = (title: string, ms: number | null) => playlistRows(playlist([offered(named('v1', title, ms))]))[0].offer!.note;

    it('says how far off the length is, and which way', () => {
      expect(note('Dancing', 240_000)).toBe('Found, but 5 s shorter');
      expect(note('dancing', 254_400)).toBe('Found, but 9 s longer');
      expect(note('Dancing', 425_298)).toBe('Found, but 3 min longer');
      expect(note('Dancing', 435_298)).toBe('Found, but 3 min 10 s longer');
      expect(note('Dancing', null)).toBe('Found, but its length isn’t known');
    });

    it('names a version whose title isn’t the song’s', () => {
      expect(note('Dancing (Live)', 425_298)).toBe('Found, but 3 min longer: “Dancing (Live)”');
    });

    it('lists the version to listen to, but not among the playlist’s songs until it is used', () => {
      const use = vi.fn();
      const songs = playlist([song('a'), offered(), song('b')]);
      const [, row] = playlistRows(songs, use);
      expect(row).toMatchObject({ track: { source: 'youtube', id: 'v1', duration_ms: 240_000 }, offer: { chosen: false } });
      expect(row.error).toBeUndefined();
      expect(row.streamed).toBeUndefined();
      expect(leftOut(songs)).toBe('1 was found only at another length and is left out unless you use it');
      row.offer!.toggle!();
      const key = use.mock.calls[0][0];

      const used = withUsed(songs, new Set([key]));
      expect(used.songs.map((s) => [s.track.source, s.track.id, s.left_out, s.listed_as])).toEqual([
        ['youtube', 'a', null, undefined],
        ['youtube', 'v1', null, '11'],
        ['youtube', 'b', null, undefined],
      ]);
      // Named as the playlist has it, its length its own.
      expect(used.songs[1].track).toMatchObject({ title: 'Dancing', album: 'Hits', duration_ms: 240_000 });
      expect(leftOut(used)).toBeNull();
      const chosen = playlistRows(songs, use, new Set([key]))[1];
      expect(chosen).toMatchObject({ offer: { chosen: true, note: 'Found, but 5 s shorter' }, streamed: { track: { id: 'v1' } } });
      chosen.offer!.toggle!();
      expect(use).toHaveBeenLastCalledWith(key);
    });

    it('keeps the choice as more songs come, but only of that version in that place', () => {
      const use = vi.fn();
      playlistRows(playlist([offered()]), use)[0].offer!.toggle!();
      const used = new Set<string>([use.mock.calls[0][0]]);
      const later = withUsed(playlist([offered(), song('b'), offered()]), used);
      expect(later.songs.map((s) => !s.left_out)).toEqual([true, true, false]);
      expect(withUsed(playlist([offered(named('v2', 'Dancing', 200_000))]), used).songs[0].left_out).toBeTruthy();
    });

    it('offers no choosing where nothing can be added', () => {
      expect(playlistRows(playlist([offered()]))[0].offer!.toggle).toBeUndefined();
    });
  });

  it('says what is left out, and nothing when nothing is', () => {
    expect(leftOut(playlist([song('a')]))).toBeNull();
    expect(leftOut(playlist([song('a'), song('b', 'Gone')]))).toBe('1 can’t play and is left out (greyed below)');
    expect(leftOut(playlist([song('b', 'Gone'), song('c', 'Gone')], 14))).toBe(
      '2 can’t play and are left out (greyed below); 14 more are private or deleted, and not named',
    );
  });
});

describe('streamed songs', () => {
  it('are library rows at stream:<source>:<id>', () => {
    expect(streamedFrom({ id: 'stream:youtube:abc:def' })).toBe('youtube');
    expect(streamedFrom({ id: '/music/a.flac' })).toBeNull();
    expect(streamedFrom({ id: 'remote:k:1' })).toBeNull();
  });

  it('missing from an album are the online songs whose titles none of its rows has', () => {
    const album = [online('1', 'One', 1), online('2', 'Two (Remastered)', 2), online('3', 'Three!', 3)];
    const missing = missingTracks(album, [{ title: 'one' } as TrackRef, { title: 'Three' } as TrackRef]);
    expect(missing.map((s) => s.track.id)).toEqual(['2']);
  });

  it('fill an album in track order, or after it where it has several discs', () => {
    const album = [online('1', 'One', 1), online('2', 'Two', 2), online('3', 'Three', 3), online('4', 'Four', 4)];
    // A song added without its number (from search) takes the album's.
    const rows = [owned('Three', null), owned('One', 1)];
    const merged = withMissing(rows, album);
    expect(merged.map((r) => r.track.title)).toEqual(['One', 'Two', 'Three', 'Four']);
    expect(merged[1].streamed?.track_no).toBe(2);
    expect(merged[2].streamed).toBeUndefined();
    const discs = [owned('One', 1, 1), owned('Other', 1, 2)];
    expect(withMissing(discs, [online('2', 'Two', 2)]).map((r) => r.track.title)).toEqual(['One', 'Other', 'Two']);
  });

  it('added say so, and one song offers its album, which adds what the library lacks', async () => {
    const show = vi.spyOn(toasts, 'show');
    const query = vi.fn(async (q: { type: string }) => (q.type === 'album_online' ? { type: 'album_online', songs: [online('1', 'One', 1), online('2', 'Two', 2)] } : { type: 'done' }));
    const engine = { query } as unknown as EngineClient;
    await addStreamed(engine, [online('1', 'One', 1)]);
    expect(query).toHaveBeenCalledWith({ type: 'add_streamed', songs: [online('1', 'One', 1)] });
    const [message, , action] = show.mock.lastCall!;
    // True whether or not the library had it already.
    expect(message).toBe('In your library: One');
    expect(action?.label).toBe('Add album');
    await action!.run();
    expect(query).toHaveBeenCalledWith({ type: 'album_online', artist: 'Band', title: 'Hits' });
    // The engine leaves out songs it has.
    expect(query).toHaveBeenLastCalledWith({ type: 'add_streamed', songs: [online('1', 'One', 1), online('2', 'Two', 2)] });
    // Several songs (an album's) offer nothing more.
    await addStreamed(engine, [online('1', 'One', 1), online('2', 'Two', 2)]);
    expect(show.mock.lastCall![2]).toBeUndefined();
  });

  it('removed are only the streamed ones, saying how many files stayed', async () => {
    const show = vi.spyOn(toasts, 'show');
    const query = vi.fn(async () => ({ type: 'done' }));
    const engine = { query, can: () => true } as unknown as EngineClient;
    const song = (id: string) => ({ id }) as TrackRef;
    // Nothing streamed: nothing to offer.
    expect(removeItems(engine, [song('/m/a.flac')])).toEqual([]);
    const [item] = removeItems(engine, [song('stream:youtube:1'), song('/m/a.flac'), song('stream:youtube:2'), song('/m/b.flac')]);
    expect(item.label).toBe('Remove from library');
    await item.run();
    expect(query).toHaveBeenCalledWith({ type: 'remove_streamed', paths: ['stream:youtube:1', 'stream:youtube:2'] });
    expect(show.mock.lastCall![0]).toBe('Removed 2 streamed songs; 2 files stay in your library.');
    const [one] = removeItems(engine, [song('stream:youtube:1')]);
    await one.run();
    expect(show.mock.lastCall![0]).toBe('Removed from your library: 1 song');
    // Only where this device may change the library.
    expect(removeItems({ query, can: () => false } as unknown as EngineClient, [song('stream:youtube:1')])).toEqual([]);
  });
});
