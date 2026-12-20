import { plain } from './artistPage';
import type { AlbumPageTrack } from './protocol/AlbumPageTrack';
import type { Edition } from './protocol/Edition';
import type { LibraryTrack } from './protocol/LibraryTrack';
import { streamedFrom, type AlbumRow } from './streamed';

/**
 * An album page online's `tracks` (#378) as an album page's rows: each played by the library's `owned` song of its
 * title (each used once), else as its source streams it, else marked as playing nowhere.
 */
export function releaseRows(tracks: AlbumPageTrack[], owned: LibraryTrack[], album: string): AlbumRow[] {
  const left = [...owned];
  return tracks.map((t, i) => {
    const at = left.findIndex((d) => plain(d.track.title ?? '') === plain(t.title));
    if (at >= 0) {
      const details = left.splice(at, 1)[0];
      return { track: details.track, details, no: t.no };
    }
    if (t.plays) return { track: t.plays.track, streamed: t.plays, no: t.no };
    const track = { source: 'none', id: `nowhere:${i + 1}`, keys: { musicbrainz_recording: t.musicbrainz, isrc: null, audio_hash: null }, title: t.title, artist: t.artist, album, duration_ms: t.duration_ms };
    return { track, error: 'Nowhere to play', no: t.no };
  });
}

/** Remove from library on an album online: the library's songs of it that a source streams (files stay). */
export const releaseRemovable = (rows: AlbumRow[]) => rows.flatMap((r) => (r.details && streamedFrom(r.track) ? [r.track.id] : []));

/** An edition as the switch lists it: "1999-05-01 · GB · CD · 12 songs · remaster". */
export const editionLabel = (e: Edition) =>
  [e.date, e.country, e.format, `${e.tracks} ${e.tracks === 1 ? 'song' : 'songs'}`, e.about].filter(Boolean).join(' · ');

/** What Add says when it left songs out that no source has (they wait for a Want list); null when none. */
export const addedNote = (added: number, nowhere: number) =>
  nowhere ? `Added ${added} of ${added + nowhere}; ${nowhere} ${nowhere === 1 ? 'isn’t' : 'aren’t'} on any source.` : null;
