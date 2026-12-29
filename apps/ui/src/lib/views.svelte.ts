import { MediaQuery } from 'svelte/reactivity';
import type { IconName } from './components/Icon.svelte';
import { isSection, sectionLabel, type ArtistSection } from './artistPage';
import type { Picking } from './picking';
import type { RatingStyle } from './ratings';
import type { JamTicket } from './protocol/JamTicket';
import type { SourceRef } from './protocol/SourceRef';
import { scrollKey, scrollMemory } from './scrollMemory';

/**
 * What the music area shows. All Songs (`songs`) is the library view that
 * desktop layouts arrange; the others show one widget each.
 */
export type View =
  | { kind: 'home' }
  | { kind: 'songs' }
  | { kind: 'albums' }
  | { kind: 'playlists' }
  | { kind: 'played' }
  | { kind: 'added' }
  | { kind: 'favourites' }
  | { kind: 'downloaded' }
  | { kind: 'radio' }
  | { kind: 'album'; key: string; title: string; art?: string | null; artist?: string }
  | { kind: 'playlist'; id: string; name: string }
  | { kind: 'artist'; name: string }
  /** All of one section of an artist's page. */
  | { kind: 'artist-section'; name: string; section: ArtistSection }
  /** An album online (#378): `musicbrainz` its release group, if known, `on` where sources are known to have it. */
  | { kind: 'release'; title: string; artist: string; musicbrainz?: string | null; art?: string | null; on?: SourceRef[] }
  | { kind: 'search' };

export type Category = Extract<View['kind'], 'songs' | 'albums' | 'playlists' | 'played' | 'added' | 'favourites' | 'downloaded' | 'radio'>;

/** The Library home's entries, in order, each with its round icon's colour. */
export const CATEGORIES: { kind: Category; label: string; icon: IconName; colour: string }[] = [
  { kind: 'songs', label: 'All Songs', icon: 'music', colour: '#6f8fd8' },
  { kind: 'albums', label: 'Albums', icon: 'grid', colour: '#5a55b8' },
  { kind: 'playlists', label: 'Playlists', icon: 'list', colour: '#7a4638' },
  { kind: 'played', label: 'Recently Played', icon: 'play', colour: '#3f3d8a' },
  { kind: 'added', label: 'Recently Added', icon: 'plus', colour: '#4e6043' },
  { kind: 'favourites', label: 'Favourites', icon: 'heart', colour: '#a8405a' },
  { kind: 'downloaded', label: 'Downloaded', icon: 'cloud-done', colour: '#2f7a78' },
  { kind: 'radio', label: 'Radio', icon: 'radio', colour: '#b0642c' },
];

/**
 * The Library home's entries for the Hearts or Stars setting: Favourites are loved songs, so Stars hides them.
 * A jam guest doesn't get the host's listening history, downloads or radio search.
 */
export const categoriesFor = (style: RatingStyle, guest = false) =>
  CATEGORIES.filter((c) => (c.kind !== 'favourites' || style === 'hearts') && !(guest && (c.kind === 'played' || c.kind === 'downloaded' || c.kind === 'radio')));

const HOME: View = { kind: 'home' };

export function viewTitle(view: View): string {
  if (view.kind === 'home') return 'Library';
  if (view.kind === 'search') return 'Search';
  if (view.kind === 'album') return view.title || 'Unknown album';
  if (view.kind === 'playlist') return view.name;
  if (view.kind === 'artist') return view.name || 'Unknown artist';
  if (view.kind === 'artist-section') return `${view.name || 'Unknown artist'} · ${sectionLabel(view.section)}`;
  if (view.kind === 'release') return view.title || 'Unknown album';
  return CATEGORIES.find((c) => c.kind === view.kind)!.label;
}

/** An album online's key in its shared elements' names (`cover:release:<key>`): its release group, else artist and title. */
export const releaseKey = (r: { musicbrainz?: string | null; artist: string; title: string }) => r.musicbrainz || `${r.artist}\u001f${r.title}`;

function same(a: View, b: View): boolean {
  if (a.kind === 'album') return b.kind === 'album' && a.key === b.key;
  if (a.kind === 'playlist') return b.kind === 'playlist' && a.id === b.id;
  if (a.kind === 'artist') return b.kind === 'artist' && a.name === b.name;
  if (a.kind === 'artist-section') return b.kind === 'artist-section' && a.name === b.name && a.section === b.section;
  if (a.kind === 'release') return b.kind === 'release' && releaseKey(a) === releaseKey(b);
  return a.kind === b.kind;
}

/** The stack of views, the top one showing; back pops it. */
export class Views {
  stack = $state.raw<View[]>([HOME]);
  /** The top view's ⋮ sheet is open; any move to another view closes it. */
  options = $state(false);
  /** The top view's sort menu is open (as `options`); kept here so system back closes it first. */
  sorting = $state(false);
  /** The top view is selecting songs (as `options`); kept here so system back leaves select mode first. */
  selecting = $state(false);
  /** What that selection acts on, for the phone's select bar in the player bar's place. */
  picking = $state.raw<Picking | null>(null);
  // No window under unit tests.
  #narrow = typeof window === 'undefined' ? { current: false } : new MediaQuery('(max-width: 700px)');
  /** Phone width: views fill the music area and the Library home is one of them, not the left panel. */
  get phone() {
    return this.#narrow.current;
  }
  top: View = $derived(this.stack.at(-1)!);
  /** The phone bar's button the views are under (highlighted there). */
  root: 'library' | 'search' = $derived(this.stack[1]?.kind === 'search' ? 'search' : 'library');
  /** The phone bar's menu sheet: its main list, the engine switcher in its place, the select bar's ⋮, or its Add to playlist. */
  menu = $state<'main' | 'engines' | 'select' | 'playlist' | null>(null);
  /** The menu is one of the select bar's, which go with it. */
  get pickMenu() {
    return this.menu === 'select' || this.menu === 'playlist';
  }
  /** The jam dialog is open (from the left panel, the phone menu or the player bar's mark). */
  jam = $state(false);
  /** A jam to join, from a link or QR: the jam dialog asks for a name first. */
  jamTicket = $state.raw<JamTicket | null>(null);

  /** Opens the jam dialog to join the jam in `ticket`. */
  joinJam(ticket: JamTicket) {
    this.jamTicket = ticket;
    this.jam = true;
  }
  /** The changelog dialog is open (from the phone menu or the left panel). */
  changelog = $state(false);
  /** Where back goes; the Library home is under every view, even when it isn't on the stack. */
  parent: View | null = $derived(this.stack.at(-2) ?? (this.top.kind === 'home' ? null : HOME));

  /** The views back popped, the next forward last; a view opened afresh clears them. */
  #ahead = $state.raw<View[]>([]);
  get canForward() {
    return this.#ahead.length > 0;
  }

  /** Opens `view` above the current one; safe to repeat. */
  open(view: View) {
    if (!same(view, this.top)) {
      // An artist opened afresh starts at the top; back finds it where it was left.
      if (view.kind === 'artist' || view.kind === 'artist-section') scrollMemory.delete(scrollKey(view));
      this.stack = [...this.stack, view];
      this.#ahead = [];
    }
    this.options = this.sorting = this.selecting = false;
  }

  /** Starts again from the Library home with `view` above it (and an album's or playlist's category between). */
  show(view: View) {
    this.menu = null;
    this.stack = stackOf(view);
    this.#ahead = [];
    this.options = this.sorting = this.selecting = false;
  }

  /** Goes back a view. False when already at the Library home. */
  back(): boolean {
    if (!this.parent) return false;
    this.#ahead = [...this.#ahead, this.top];
    this.stack = this.stack.length > 1 ? this.stack.slice(0, -1) : [HOME];
    this.options = this.sorting = this.selecting = false;
    return true;
  }

  /** Goes forward to the view back last left. False when there is none. */
  forward(): boolean {
    const next = this.#ahead.at(-1);
    if (!next) return false;
    this.stack = [...this.stack, next];
    this.#ahead = this.#ahead.slice(0, -1);
    this.options = this.sorting = this.selecting = false;
    return true;
  }
}

/** Opens artist `name`'s page (#377), out of the now-playing sheet if it is open. */
export function openArtist(app: { views: Views; sheet: { collapse(): void } }, name: string) {
  app.sheet.collapse();
  app.views.open({ kind: 'artist', name });
}

/** The stack a view opens afresh with: the Library home, then the view's category. */
function stackOf(view: View): View[] {
  if (view.kind === 'home') return [HOME];
  if (view.kind === 'album') return [HOME, { kind: 'albums' }, view];
  if (view.kind === 'playlist') return [HOME, { kind: 'playlists' }, view];
  return [HOME, view];
}

/**
 * The stack `?dev-view=` opens: a category (`albums`), `search`, `album:<key>`, `playlist:<id>`, `artist:<name>`,
 * `artist-section:<section>|<name>` or `release:<artist>|<title>` (an album online).
 */
export function devViews(param: string): View[] | null {
  if (param.startsWith('release:')) {
    const [artist, title] = param.slice('release:'.length).split('|');
    return artist && title ? stackOf({ kind: 'release', artist, title }) : null;
  }
  if (param.startsWith('artist-section:')) {
    const [section, ...rest] = param.slice('artist-section:'.length).split('|');
    const name = rest.join('|');
    return name && isSection(section) ? stackOf({ kind: 'artist-section', name, section }) : null;
  }
  if (param.startsWith('artist:')) {
    const name = param.slice('artist:'.length);
    return name ? stackOf({ kind: 'artist', name }) : null;
  }
  if (param.startsWith('album:')) {
    const key = param.slice('album:'.length);
    return key ? stackOf({ kind: 'album', key, title: key }) : null;
  }
  if (param.startsWith('playlist:')) {
    const id = param.slice('playlist:'.length);
    return id ? stackOf({ kind: 'playlist', id, name: id }) : null;
  }
  const kind = param === 'search' ? 'search' : CATEGORIES.find((c) => c.kind === param)?.kind;
  return kind ? stackOf({ kind }) : null;
}

/** The link a launcher shortcut opens `view` with (`MainActivity.kt`), e.g. `motif://view/album?key=…&title=…`. */
export function viewLink(view: View): string {
  const params: Record<string, string> =
    view.kind === 'album'
      ? { key: view.key, title: view.title }
      : view.kind === 'release'
        ? { artist: view.artist, title: view.title, ...(view.musicbrainz && { musicbrainz: view.musicbrainz }), ...(view.on?.length && { on: view.on.map((at) => `${at.source}:${at.id}`).join(' ') }) }
        : view.kind === 'artist-section'
        ? { name: view.name, section: view.section }
        : view.kind === 'playlist' || view.kind === 'artist'
        ? { ...(view.kind === 'playlist' && { id: view.id }), name: view.name }
        : {};
  const query = new URLSearchParams(params).toString();
  return `motif://view/${view.kind}${query ? `?${query}` : ''}`;
}

/** The view a `viewLink` opens, or null if `text` is another link. */
export function parseViewLink(text: string): View | null {
  if (!text.startsWith('motif://view/')) return null;
  const url = new URL(text);
  const kind = url.pathname.slice(1);
  const get = (name: string) => url.searchParams.get(name);
  const key = get('key');
  const id = get('id');
  if (kind === 'album') return key ? { kind, key, title: get('title') ?? '' } : null;
  if (kind === 'playlist') return id ? { kind, id, name: get('name') ?? '' } : null;
  if (kind === 'artist') return get('name') ? { kind, name: get('name')! } : null;
  if (kind === 'artist-section') {
    const [name, section] = [get('name'), get('section')];
    return name && isSection(section) ? { kind, name, section } : null;
  }
  if (kind === 'release') {
    const [artist, title, musicbrainz] = [get('artist'), get('title'), get('musicbrainz')];
    // Each `source:id`; an id may have colons itself (a page's address).
    const on = get('on')?.split(' ').map((at) => ({ source: at.split(':')[0], id: at.slice(at.indexOf(':') + 1) }));
    return artist && title ? { kind, artist, title, ...(musicbrainz && { musicbrainz }), ...(on && { on }) } : null;
  }
  if (kind === 'home') return HOME;
  return devViews(kind)?.at(-1) ?? null;
}
