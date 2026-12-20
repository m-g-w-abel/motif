import { describe, expect, it } from 'vitest';
import { markOf, popularMark, recordView, sectionsOf } from './artistPage';
import type { LibraryAlbum } from './protocol/LibraryAlbum';
import type { OnlineRelease } from './protocol/OnlineRelease';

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

  it('marks a popular song owned when the library has a song of that title', () => {
    expect(popularMark({ title: 'Lithium' }, [{ title: 'lithium' }])).toBe('owned');
    expect(popularMark({ title: 'Lithium' }, [{ title: 'Polly' }])).toBe('streamable');
  });
});

describe('recordView', () => {
  const owned = album('Bleach', 13);
  it('opens an album you have all of in the library', () => {
    expect(recordView(release('Bleach'), { kind: 'owned', album: owned }, 'Nirvana')).toEqual({ kind: 'album', key: owned.key, title: 'Bleach', art: null, artist: 'Nirvana' });
  });
  it('opens an album you have part of online, so its whole track list shows', () => {
    const r = release('Bleach', { musicbrainz: 'mb1', art: 'online' });
    expect(recordView(r, { kind: 'partly', album: { ...owned, art: 'mine' }, have: 3, of: 13 }, 'Nirvana')).toEqual({ kind: 'release', title: 'Bleach', artist: 'Nirvana', musicbrainz: 'mb1', art: 'mine' });
  });
  it('opens a streamable album online, and one nothing knows not at all', () => {
    expect(recordView(release('In Utero', { art: 'a' }), { kind: 'streamable' }, 'Nirvana')).toMatchObject({ kind: 'release', title: 'In Utero', art: 'a' });
    expect(recordView(release('Demo'), { kind: 'nowhere' }, 'Nirvana')).toBeNull();
    expect(recordView(release('Demo', { musicbrainz: 'mb2' }), { kind: 'nowhere' }, 'Nirvana')).toMatchObject({ kind: 'release', musicbrainz: 'mb2' });
  });
});
