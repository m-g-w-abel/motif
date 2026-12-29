import type { LibraryAlbum } from './protocol/LibraryAlbum';
import type { LibraryTrack } from './protocol/LibraryTrack';
import type { OnlineRelease } from './protocol/OnlineRelease';
import type { OnlineSong } from './protocol/OnlineSong';
import type { ReleaseSection } from './protocol/ReleaseSection';
import type { TrackRef } from './protocol/TrackRef';
import { streamedSong, type AlbumRow } from './streamed';
import type { View } from './views.svelte';

/** How much of a release the library has, else whether a source plays it (#377). */
export type Mark =
  | { kind: 'owned'; album: LibraryAlbum }
  | { kind: 'partly'; album: LibraryAlbum; have: number; of: number }
  | { kind: 'streamable' }
  | { kind: 'nowhere' };

/**
 * The page a discography record opens: the library's album when you have all of it, else the album online (#378),
 * whose track list fills in the songs you lack; null when nothing knows it.
 */
export function recordView(release: OnlineRelease, mark: Mark, artist: string): View | null {
  if (mark.kind === 'owned') return { kind: 'album', key: mark.album.key, title: mark.album.title, art: mark.album.art, artist: mark.album.artist };
  if (mark.kind === 'nowhere' && !release.musicbrainz) return null;
  const art = mark.kind === 'partly' ? (mark.album.art ?? release.art) : release.art;
  return { kind: 'release', title: release.title, artist, musicbrainz: release.musicbrainz, art, on: release.on };
}

/** An album to pick on an artist's page: the library's `album`, then the songs it lacks, as sources stream `release`. */
export interface AlbumPick {
  key: string;
  title: string;
  album?: LibraryAlbum;
  release?: OnlineRelease;
}

export const albumCard = (album: LibraryAlbum): AlbumPick => ({ key: `album:${album.key}`, title: album.title, album });

/** A release as a pick: one the library has all of is that album, so it is one pick wherever it shows; null when nothing plays it. */
export function releaseCard(release: OnlineRelease, mark: Mark): AlbumPick | null {
  if (mark.kind === 'nowhere') return null;
  if (mark.kind === 'owned') return albumCard(mark.album);
  const key = `release:${release.musicbrainz ?? `${release.section}:${release.title}`}`;
  return { key, title: release.title, album: mark.kind === 'partly' ? mark.album : undefined, release };
}

/** The discography's sections, in order. */
export const SECTIONS: { section: ReleaseSection; label: string }[] = [
  { section: 'albums', label: 'Albums' },
  { section: 'singles', label: 'Singles & EPs' },
  { section: 'compilations', label: 'Compilations' },
  { section: 'live', label: 'Live' },
  { section: 'appears_on', label: 'Appears on' },
];

/** A section of an artist's page, each with a view of its own holding all of it. */
export type ArtistSection = 'mine' | 'popular' | ReleaseSection;
const SECTION_LABELS = new Map<string, string>([['mine', 'Your music'], ['popular', 'Popular songs'], ...SECTIONS.map((s) => [s.section, s.label] as const)]);
export const sectionLabel = (section: ArtistSection) => SECTION_LABELS.get(section)!;
export const isSection = (text: string | null): text is ArtistSection => text !== null && SECTION_LABELS.has(text);

/** How many popular songs an artist's page shows; their own view has the rest. */
export const POPULAR_SHOWN = 5;
/** How many covers a section of an artist's page shows: one whole row, or two where fewer than four fit (phones). */
export const coversShown = (columns: number) => (columns < 4 ? columns * 2 : columns);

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

/** The sections with releases to show, bootlegs, remixes and demos only with `all`, and how many those hide (in each, and in all). */
export function sectionsOf(releases: OnlineRelease[], all: boolean) {
  const shown = releases.filter((r) => all || !r.extra);
  const sections = SECTIONS.map((s) => {
    const own = shown.filter((r) => r.section === s.section);
    return { ...s, releases: own, hidden: releases.filter((r) => r.section === s.section).length - own.length };
  }).filter((s) => s.releases.length);
  return { sections, hidden: releases.length - shown.length };
}

const onlineTrack = (song: OnlineSong): TrackRef => ({
  source: song.plays[0].source,
  id: song.plays[0].id,
  keys: { musicbrainz_recording: song.musicbrainz, isrc: song.isrc, audio_hash: null },
  title: song.title,
  artist: song.artist,
  album: song.album,
  duration_ms: song.duration_ms,
  art: song.art ?? undefined,
});

/** Popular songs as rows: the library's own (`owned`, theirs) where it has one of that title, else streamed. */
export const popularRows = (songs: OnlineSong[], owned: LibraryTrack[]): AlbumRow[] =>
  songs.map((song, i) => {
    const mine = owned.find((t) => plain(t.track.title ?? '') === plain(song.title));
    // Keyed by place: two of them can be the same song of the library's.
    if (mine) return { track: mine.track, details: mine, item: `${i}` };
    const track = onlineTrack(song);
    return { track, streamed: streamedSong(track), item: `${i}` };
  });
