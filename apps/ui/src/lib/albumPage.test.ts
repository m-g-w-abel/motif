import { describe, expect, it } from 'vitest';
import { addedNote, editionLabel, releaseRemovable, releaseRows } from './albumPage';
import type { AlbumPageTrack } from './protocol/AlbumPageTrack';
import type { LibraryTrack } from './protocol/LibraryTrack';
import type { TrackRef } from './protocol/TrackRef';

const ref = (id: string, title: string, source = 'yt'): TrackRef => ({ source, id, keys: { musicbrainz_recording: null, isrc: null, audio_hash: null }, title, artist: 'Band', album: 'Hits', duration_ms: null });
const mine = (path: string, title: string) => ({ id: 1, track: ref(path, title, 'local'), track_no: 9 }) as LibraryTrack;
const track = (no: number, title: string, plays: string | null): AlbumPageTrack => ({
  title,
  artist: 'Band',
  duration_ms: 1000,
  disc: 1,
  no,
  musicbrainz: null,
  plays: plays ? { track: ref(plays, title), album_artist: 'Band', track_no: no } : null,
});

describe('an album page online', () => {
  it('plays each song from the library, else its source, else says nothing plays it', () => {
    const tracks = [track(1, 'One', 'y1'), track(2, 'Two (Live)', 'y2'), track(3, 'Three', null), track(4, 'Four', null)];
    const rows = releaseRows(tracks, [mine('/music/two.flac', 'Two'), mine('/music/four.flac', 'four!')], 'Hits');
    expect(rows.map((r) => [r.track.id, r.details?.track.id ?? null, r.streamed?.track.id ?? null, r.error ?? null, r.no])).toEqual([
      ['y1', null, 'y1', null, 1],
      ['/music/two.flac', '/music/two.flac', null, null, 2],
      ['nowhere:3', null, null, 'Nowhere to play', 3],
      ['/music/four.flac', '/music/four.flac', null, null, 4],
    ]);
    // A row nothing plays still shows its song as MusicBrainz names it.
    expect(rows[2].track).toMatchObject({ title: 'Three', artist: 'Band', album: 'Hits', duration_ms: 1000 });
    // Keys stay apart, whatever plays them.
    expect(new Set(rows.map((r) => r.track.id)).size).toBe(4);
  });

  it('removes from the library only the songs it streams, not your files', () => {
    const tracks = [track(1, 'One', 'y1'), track(2, 'Two', 'y2'), track(3, 'Three', null)];
    const rows = releaseRows(tracks, [mine('stream:yt:y1', 'One'), mine('/music/two.flac', 'Two')], 'Hits');
    expect(releaseRemovable(rows)).toEqual(['stream:yt:y1']);
    expect(releaseRemovable(releaseRows(tracks, [], 'Hits'))).toEqual([]);
  });

  it('uses each library song once', () => {
    const rows = releaseRows([track(1, 'Intro', 'y1'), track(2, 'Intro', 'y2')], [mine('/a.flac', 'Intro')], 'Hits');
    expect(rows.map((r) => r.track.id)).toEqual(['/a.flac', 'y2']);
  });

  it('labels an edition by when, where, what and how many songs', () => {
    expect(editionLabel({ id: 'r', title: 'Hits', date: '1999-05-01', country: 'GB', format: '2×CD', tracks: 3, about: 'deluxe' })).toBe(
      '1999-05-01 · GB · 2×CD · 3 songs · deluxe',
    );
    expect(editionLabel({ id: 'r', title: 'Hits', date: '', country: null, format: 'Digital Media', tracks: 1, about: null })).toBe('Digital Media · 1 song');
  });

  it('says what Add left out because no source has it', () => {
    expect(addedNote(10, 3)).toBe('Added 10 of 13; 3 aren’t on any source.');
    expect(addedNote(1, 1)).toBe('Added 1 of 2; 1 isn’t on any source.');
    expect(addedNote(13, 0)).toBeNull();
  });
});
