import { describe, expect, it } from 'vitest';
import { folderMissing, foundText, missedRows, missedText } from './itunes';
import type { ItunesImport } from './protocol/ItunesImport';

const report = (part: Partial<ItunesImport>): ItunesImport => ({ songs: 0, found: 0, not_found: 0, unsure: 0, cloud: 0, playlists: 0, missed: [], smart: [], folder: null, ...part });

describe('an iTunes import', () => {
  it('says what was found, and why the rest was not', () => {
    const r = report({ songs: 8, found: 4, not_found: 3, cloud: 1, playlists: 1 });
    expect(foundText(r)).toBe('4 of 8 songs found · 1 playlist');
    expect(missedText(r)).toBe('3 not found · 1 only in the cloud');
    expect(missedText(report({ songs: 1, found: 1 }))).toBe('');
  });

  it('lists the missed songs as ones nothing plays, each with its reason', () => {
    const song = { title: 'One', artist: 'Band', album: 'Alpha' };
    const rows = missedRows(report({ missed: [{ ...song, why: 'unsure' }, { ...song, why: 'cloud' }] }));
    expect(rows.map((r) => [r.track.source, r.track.title, r.error])).toEqual([
      ['none', 'One', 'Not sure which'],
      ['none', 'One', 'Only in the cloud'],
    ]);
    // The same song twice still makes two rows.
    expect(rows[0].track.id).not.toBe(rows[1].track.id);
  });

  it('suggests the music folder only when most songs with a file are missing', () => {
    expect(folderMissing(report({ found: 1, not_found: 5 }))).toBe(true);
    expect(folderMissing(report({ found: 5, not_found: 1, cloud: 90 }))).toBe(false);
  });
});
