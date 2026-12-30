import type { ItunesImport } from './protocol/ItunesImport';
import type { ItunesMiss } from './protocol/ItunesMiss';
import type { AlbumRow } from './streamed';

const WHY: Record<ItunesMiss, string> = { not_found: 'Not found', unsure: 'Not sure which', cloud: 'Only in the cloud' };

const count = (n: number, one: string, many = `${one}s`) => `${n.toLocaleString()} ${n === 1 ? one : many}`;

/** What the file and the library have in common: "4,812 of 5,003 songs found · 14 playlists". */
export const foundText = (r: ItunesImport) => `${r.found.toLocaleString()} of ${count(r.songs, 'song')} found · ${count(r.playlists, 'playlist')}`;

/** Why the other songs weren't found: "120 not found · 3 not sure which · 68 only in the cloud"; empty if all were. */
export const missedText = (r: ItunesImport) =>
  (['not_found', 'unsure', 'cloud'] as const).flatMap((why) => (r[why] ? `${r[why].toLocaleString()} ${WHY[why].toLowerCase()}` : [])).join(' · ');

/** The songs not found, as rows of a song list: nothing plays them, and each says why. */
export const missedRows = (r: ItunesImport): AlbumRow[] =>
  r.missed.map(({ title, artist, album, why }, i) => ({
    track: { source: 'none', id: `itunes:${i}`, keys: { musicbrainz_recording: null, isrc: null, audio_hash: null }, title, artist, album, duration_ms: null },
    error: WHY[why],
  }));

/** Whether so few of the songs iTunes had files for were found that its music folder is likely not in the library. */
export const folderMissing = (r: ItunesImport) => r.not_found > r.found;
