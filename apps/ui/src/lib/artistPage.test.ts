import { describe, expect, it } from 'vitest';
import { albumCard, coversShown, markOf, popularRows, recordView, releaseCard, sectionsOf } from './artistPage';
import type { LibraryAlbum } from './protocol/LibraryAlbum';
import type { LibraryTrack } from './protocol/LibraryTrack';
import type { OnlineRelease } from './protocol/OnlineRelease';
import type { OnlineSong } from './protocol/OnlineSong';

const release = (title: string, more: Partial<OnlineRelease> = {}): OnlineRelease => ({
  title,
  section: 'albums',
  extra: false,
  year: null,
  tracks: null,
  musicbrainz: null,
  art: null,
  on: [],
  ...more,
});
const album = (title: string, tracks: number): LibraryAlbum => ({
  key: `Nirvana\u0000${title}`,
  title,
  artist: 'Nirvana',
  year: null,
  tracks,
  duration_ms: 0,
  art: null,
  devices: [],
  here: true,
  streamed: false,
  sources: [],
});
const on = [{ source: 'yt', name: 'YouTube Music', id: 'x' }];

describe('an artist page', () => {
  it('marks each release owned, partly owned, streamable or nowhere to play', () => {
    const library = [album('Nevermind (Remastered)', 12), album('In Utero', 3)];
    expect(markOf(release('Nevermind', { tracks: 12 }), library)).toMatchObject({ kind: 'owned', album: library[0] });
    expect(markOf(release('In Utero', { tracks: 12, on }), library)).toEqual({ kind: 'partly', album: library[1], have: 3, of: 12 });
    expect(markOf(release('In utero!', { tracks: null }), library).kind).toBe('owned');
    expect(markOf(release('Bleach', { on }), library)).toEqual({ kind: 'streamable' });
    expect(markOf(release('Incesticide'), library)).toEqual({ kind: 'nowhere' });
  });

  it('lists the releases by section, extras only with Show all, and says how many are hidden', () => {
    const releases = [
      release('Nevermind'),
      release('Teen Spirit', { section: 'singles' }),
      release('Boot', { section: 'live', extra: true }),
      release('Unplugged', { section: 'live' }),
      release('Hits', { section: 'appears_on' }),
    ];
    const shown = sectionsOf(releases, false);
    expect(shown.sections.map((s) => [s.label, s.releases.map((r) => r.title)])).toEqual([
      ['Albums', ['Nevermind']],
      ['Singles & EPs', ['Teen Spirit']],
      ['Live', ['Unplugged']],
      ['Appears on', ['Hits']],
    ]);
    expect(shown.hidden).toBe(1);
    const all = sectionsOf(releases, true);
    expect(all.sections.find((s) => s.section === 'live')?.releases.map((r) => r.title)).toEqual(['Boot', 'Unplugged']);
    expect(all.hidden).toBe(0);
  });

  it('says of each section how many extras it hides', () => {
    const releases = [release('Unplugged', { section: 'live' }), release('Boot', { section: 'live', extra: true }), release('Nevermind')];
    expect(sectionsOf(releases, false).sections.map((s) => [s.section, s.hidden])).toEqual([['albums', 0], ['live', 1]]);
    expect(sectionsOf(releases, true).sections.map((s) => [s.section, s.hidden])).toEqual([['albums', 0], ['live', 0]]);
  });

  it('shows one whole row of covers, or two where fewer than four fit', () => {
    expect([1, 2, 3, 4, 9].map(coversShown)).toEqual([2, 4, 6, 4, 9]);
  });

  it("lists popular songs as the library's own where it has the title, else streamed", () => {
    const song = (title: string, id: string): OnlineSong => ({
      title, artist: 'Nirvana', album: null, duration_ms: 1000, musicbrainz: null, isrc: null, plays: [{ source: 'yt', name: 'YouTube Music', id }], art: 'pic',
    });
    const mine = { track: { source: 'local', id: '/l.flac', title: 'lithium' }, favourite: true } as LibraryTrack;
    const rows = popularRows([song('Lithium', 'a'), song('Polly', 'b'), song('Lithium (Live)', 'c')], [mine]);
    expect(rows[0]).toMatchObject({ track: mine.track, details: mine });
    expect(rows[0].streamed).toBeUndefined();
    expect(rows[1]).toMatchObject({ track: { source: 'yt', id: 'b', title: 'Polly', art: 'pic' }, streamed: { track: { id: 'b' } } });
    expect(rows[1].details).toBeUndefined();
    // Two of them can be the same song of the library's: the list still needs a key for each.
    expect(rows[2].track).toBe(mine.track);
    expect(new Set(rows.map((r) => r.item)).size).toBe(3);
  });
});

describe('cards to pick', () => {
  const mine = album('Bleach', 5);
  it('are the library’s album alone when owned, so it is one pick wherever it shows', () => {
    expect(releaseCard(release('Bleach'), { kind: 'owned', album: mine })).toEqual(albumCard(mine));
  });
  it('stream the songs an album lacks, or all of one the library has none of', () => {
    const r = release('Bleach', { musicbrainz: 'mb', on });
    expect(releaseCard(r, { kind: 'partly', album: mine, have: 5, of: 13 })).toMatchObject({ album: mine, release: r });
    const streams = releaseCard(r, { kind: 'streamable' });
    expect(streams).toMatchObject({ release: r });
    expect(streams?.album).toBeUndefined();
  });
  it('leave out what nothing plays', () => {
    expect(releaseCard(release('Demo'), { kind: 'nowhere' })).toBeNull();
  });
  it('differ for two releases of one title', () => {
    const [a, b] = [release('Live', { on }), release('Live', { on, section: 'live' })].map((r) => releaseCard(r, { kind: 'streamable' })!.key);
    expect(a).not.toBe(b);
  });
});

describe('recordView', () => {
  const owned = album('Bleach', 13);
  it('opens an album you have all of in the library', () => {
    expect(recordView(release('Bleach'), { kind: 'owned', album: owned }, 'Nirvana')).toEqual({ kind: 'album', key: owned.key, title: 'Bleach', art: null, artist: 'Nirvana' });
  });
  it('opens an album you have part of online, so its whole track list shows', () => {
    const r = release('Bleach', { musicbrainz: 'mb1', art: 'online', on });
    expect(recordView(r, { kind: 'partly', album: { ...owned, art: 'mine' }, have: 3, of: 13 }, 'Nirvana')).toEqual({ kind: 'release', title: 'Bleach', artist: 'Nirvana', musicbrainz: 'mb1', art: 'mine', on });
  });
  it('opens a streamable album online, and one nothing knows not at all', () => {
    expect(recordView(release('In Utero', { art: 'a' }), { kind: 'streamable' }, 'Nirvana')).toMatchObject({ kind: 'release', title: 'In Utero', art: 'a' });
    expect(recordView(release('Demo'), { kind: 'nowhere' }, 'Nirvana')).toBeNull();
    expect(recordView(release('Demo', { musicbrainz: 'mb2' }), { kind: 'nowhere' }, 'Nirvana')).toMatchObject({ kind: 'release', musicbrainz: 'mb2' });
  });
});
