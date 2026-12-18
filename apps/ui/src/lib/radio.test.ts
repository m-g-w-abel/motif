import { describe, expect, it } from 'vitest';
import { favouritePath, favouriteOf, stationLine, stationTrack } from './radio';
import type { Station } from './protocol/Station';

const station: Station = { id: 'abc-1', name: 'NTS Radio 1', country: 'United Kingdom', tags: 'dj sets,eclectic,freeform,community', codec: 'MP3', kbps: 256, art: 'k1' };

describe('stations', () => {
  it('play as songs of the radio source, by their directory id, with no length', () => {
    const track = stationTrack(station);
    expect([track.source, track.id, track.title, track.artist, track.duration_ms]).toEqual(['radio', 'abc-1', 'NTS Radio 1', 'United Kingdom', null]);
    // The station's own picture, until what it plays has one.
    expect(track.art).toBe('k1');
    expect(stationTrack({ ...station, art: null }).art).toBeUndefined();
    // A song needs an artist to be known by in the library.
    expect(stationTrack({ ...station, country: '' }).artist).toBe('Internet radio');
  });

  it('are favourited as the library keeps streamed songs, and taken out by that path', () => {
    expect(favouriteOf(station).track).toEqual(stationTrack(station));
    expect(favouritePath(station)).toBe('stream:radio:abc-1');
  });

  it('say what they are in one line, leaving out what the directory did not say', () => {
    expect(stationLine(station)).toBe('United Kingdom · MP3 256 kbps · dj sets, eclectic, freeform');
    expect(stationLine({ ...station, tags: '', codec: '', kbps: 0 })).toBe('United Kingdom');
  });
});
