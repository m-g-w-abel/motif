import type { LibraryAlbum } from './protocol/LibraryAlbum';
import type { OnlineRelease } from './protocol/OnlineRelease';
import type { ReleaseSection } from './protocol/ReleaseSection';

/** How much of a release the library has, else whether a source plays it (#377). */
export type Mark =
  | { kind: 'owned'; album: LibraryAlbum }
  | { kind: 'partly'; album: LibraryAlbum; have: number; of: number }
  | { kind: 'streamable' }
  | { kind: 'nowhere' };

/** The discography's sections, in order. */
export const SECTIONS: { section: ReleaseSection; label: string }[] = [
  { section: 'albums', label: 'Albums' },
  { section: 'singles', label: 'Singles & EPs' },
  { section: 'compilations', label: 'Compilations' },
  { section: 'live', label: 'Live' },
  { section: 'appears_on', label: 'Appears on' },
];

/** A title as releases and albums are matched by: letters and digits, brackets ("(Remastered)") dropped. */
export const plain = (title: string) =>
  title
    .replace(/[([【「（].*?[)\]】」）]/gu, '')
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]/gu, '');

/** What the library's `albums` of the artist hold of `release`. */
export function markOf(release: OnlineRelease, albums: LibraryAlbum[]): Mark {
  const album = albums.find((a) => plain(a.title) === plain(release.title));
  if (album) return release.tracks && album.tracks < release.tracks ? { kind: 'partly', album, have: album.tracks, of: release.tracks } : { kind: 'owned', album };
  return release.on.length ? { kind: 'streamable' } : { kind: 'nowhere' };
}

/** The sections with releases to show, bootlegs, remixes and demos only with `all`, and how many those hide. */
export function sectionsOf(releases: OnlineRelease[], all: boolean) {
  const shown = releases.filter((r) => all || !r.extra);
  const sections = SECTIONS.map((s) => ({ ...s, releases: shown.filter((r) => r.section === s.section) })).filter((s) => s.releases.length);
  return { sections, hidden: releases.length - shown.length };
}

/** A popular song is owned when the library's songs of the artist have one of its title. */
export const popularMark = (song: { title: string }, owned: { title: string | null }[]): 'owned' | 'streamable' =>
  owned.some((t) => plain(t.title ?? '') === plain(song.title)) ? 'owned' : 'streamable';
