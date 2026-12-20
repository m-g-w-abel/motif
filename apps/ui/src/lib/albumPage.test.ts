import { describe, expect, it } from 'vitest';
import { editionLabel, pageRows } from './albumPage';
import type { AlbumPageTrack } from './protocol/AlbumPageTrack';
import type { TrackRef } from './protocol/TrackRef';

const ref = (id: string, title: string, source = 'yt'): TrackRef => ({ source, id, keys: { musicbrainz_recording: null, isrc: null, audio_hash: null }, title, artist: 'Band', album: 'Hits', duration_ms: null });
const track = (no: number, title: string, plays: string | null): AlbumPageTrack => ({
  title,
  artist: 'Band',
  duration_ms: null,
  disc: 1,
  no,
  musicbrainz: null,
  plays: plays ? { track: ref(plays, title), album_artist: 'Band', track_no: no } : null,
});

describe('an album page online', () => {
  it('plays each song from the library, else its source, else nothing, and adds only what the library lacks', () => {
    const tracks = [track(1, 'One', 'y1'), track(2, 'Two (Live)', 'y2'), track(3, 'Three', null), track(4, 'Four', null)];
    const mine = ref('/music/two.flac', 'Two', 'local');
    const rows = pageRows(tracks, [mine, ref('/music/four.flac', 'four!', 'local')]);
    expect(rows.map((r) => [r.mark, r.play?.id ?? null])).toEqual([
      ['yt', 'y1'],
      ['owned', '/music/two.flac'],
      ['nowhere', null],
      ['owned', '/music/four.flac'],
    ]);
    expect(rows.filter((r) => r.add).map((r) => r.add?.track.id)).toEqual(['y1']);
  });

  it('uses each library song once', () => {
    const rows = pageRows([track(1, 'Intro', 'y1'), track(2, 'Intro', 'y2')], [ref('/a.flac', 'Intro', 'local')]);
    expect(rows.map((r) => r.play?.id)).toEqual(['/a.flac', 'y2']);
  });

  it('labels an edition by when, where, what and how many songs', () => {
    expect(editionLabel({ id: 'r', title: 'Hits', date: '1999-05-01', country: 'GB', format: '2×CD', tracks: 3, about: 'deluxe' })).toBe(
      '1999-05-01 · GB · 2×CD · 3 songs · deluxe',
    );
    expect(editionLabel({ id: 'r', title: 'Hits', date: '', country: null, format: 'Digital Media', tracks: 1, about: null })).toBe('Digital Media · 1 song');
  });
});
