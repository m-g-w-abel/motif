import type { Station } from './protocol/Station';
import type { StreamedSong } from './protocol/StreamedSong';
import type { TrackRef } from './protocol/TrackRef';

/** The source that plays stations (`crates/sources/src/radio.rs`). */
export const RADIO = 'radio';

/** The song a station is: it plays through its source, and added to the library it is a favourite. */
export function stationTrack(station: Station): TrackRef {
  return {
    source: RADIO,
    id: station.id,
    keys: { musicbrainz_recording: null, isrc: null, audio_hash: null },
    title: station.name,
    artist: station.country || 'Internet radio',
    album: null,
    duration_ms: null,
    ...(station.art ? { art: station.art } : {}),
  };
}

/** A favourite station as the library keeps it: a song without a file, synced to linked engines. */
export const favouriteOf = (station: Station): StreamedSong => ({ track: stationTrack(station), album_artist: null, track_no: null });

/** The library path of a favourite station, for taking it out. */
export const favouritePath = (station: Station) => `stream:${RADIO}:${station.id}`;

/** A station's second line: where it is from and how it sounds, as far as the directory said. */
export function stationLine(station: Station): string {
  const sound = [station.codec, station.kbps ? `${station.kbps} kbps` : ''].filter(Boolean).join(' ');
  const tags = station.tags.split(',').slice(0, 3).join(', ');
  return [station.country, sound, tags].filter(Boolean).join(' · ');
}
