import { plain } from './artistPage';
import type { AlbumPageTrack } from './protocol/AlbumPageTrack';
import type { Edition } from './protocol/Edition';
import type { StreamedSong } from './protocol/StreamedSong';
import type { TrackRef } from './protocol/TrackRef';

/** A song on an album page online (#378): what plays it (the library's song, else a source's), and what Add would add. */
export interface PageRow {
  track: AlbumPageTrack;
  /** `owned`, the source's id, or `nowhere`. */
  mark: string;
  play: TrackRef | null;
  add: StreamedSong | null;
}

/** The page's `tracks`, each played by the library's `owned` song of its title (each used once), else its source. */
export function pageRows(tracks: AlbumPageTrack[], owned: TrackRef[]): PageRow[] {
  const left = [...owned];
  return tracks.map((track) => {
    const at = left.findIndex((t) => plain(t.title ?? '') === plain(track.title));
    if (at >= 0) return { track, mark: 'owned', play: left.splice(at, 1)[0], add: null };
    const add = track.plays;
    return { track, mark: add?.track.source ?? 'nowhere', play: add?.track ?? null, add };
  });
}

/** An edition as the switch lists it: "1999-05-01 · GB · CD · 12 songs · remaster". */
export const editionLabel = (e: Edition) =>
  [e.date, e.country, e.format, `${e.tracks} ${e.tracks === 1 ? 'song' : 'songs'}`, e.about].filter(Boolean).join(' · ');
