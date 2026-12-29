import { describe, expect, it } from 'vitest';
import { scrollKey, scrollMemory } from './scrollMemory';
import { categoriesFor, devViews, parseViewLink, viewLink, Views, viewTitle, type View } from './views.svelte';

const album = { kind: 'album', key: 'a1', title: 'Amnesiac' } as const;

describe('views', () => {
  it("know which of the phone bar's roots they are under: Library or Search", () => {
    const views = new Views();
    expect(views.root).toBe('library');
    views.open({ kind: 'albums' });
    views.open(album);
    expect(views.root).toBe('library');
    views.show({ kind: 'search' });
    views.open(album);
    expect(views.root).toBe('search');
    views.show({ kind: 'home' });
    expect(views.root).toBe('library');
  });

  it("close the phone bar's menu when going to another view", () => {
    const views = new Views();
    views.menu = 'engines';
    views.show({ kind: 'search' });
    expect(views.menu).toBeNull();
  });

  it('close the sort menu and the ⋮ sheet when going to another view', () => {
    const views = new Views();
    views.open({ kind: 'albums' });
    for (const go of [() => views.open(album), () => views.back(), () => views.show({ kind: 'playlists' })]) {
      views.sorting = true;
      views.options = true;
      go();
      expect([views.sorting, views.options]).toEqual([false, false]);
    }
  });

  it('leave select mode when going to another view', () => {
    const views = new Views();
    views.open({ kind: 'albums' });
    for (const go of [() => views.open(album), () => views.back(), () => views.show({ kind: 'playlists' })]) {
      views.selecting = true;
      go();
      expect(views.selecting).toBe(false);
    }
  });

  it('start at the Library home, with nothing to go back to', () => {
    const views = new Views();
    expect(views.top).toEqual({ kind: 'home' });
    expect(views.parent).toBeNull();
    expect(views.back()).toBe(false);
  });

  it('go back down the stack: home → Albums → an album', () => {
    const views = new Views();
    views.open({ kind: 'albums' });
    views.open(album);
    expect(views.parent).toEqual({ kind: 'albums' });
    expect(views.back()).toBe(true);
    expect(views.top).toEqual({ kind: 'albums' });
    expect(views.back()).toBe(true);
    expect(views.top).toEqual({ kind: 'home' });
  });

  it('opening the view already on top twice adds it once (double taps, retries)', () => {
    const views = new Views();
    views.open(album);
    views.open({ ...album });
    views.back();
    expect(views.top).toEqual({ kind: 'home' });
  });

  it('a playlist opens once however often it is asked, and is told apart from others by id', () => {
    const views = new Views();
    views.open({ kind: 'playlists' });
    views.open({ kind: 'playlist', id: 'p1', name: 'Road' });
    views.open({ kind: 'playlist', id: 'p1', name: 'Road trip' });
    expect(views.parent).toEqual({ kind: 'playlists' });
    views.open({ kind: 'playlist', id: 'p2', name: 'Road' });
    expect(views.parent).toEqual({ kind: 'playlist', id: 'p1', name: 'Road' });
    expect(viewTitle(views.top)).toBe('Road');
  });

  it('show starts again from a category, as picking one in the desktop panel does', () => {
    const views = new Views();
    views.open({ kind: 'albums' });
    views.open(album);
    views.show({ kind: 'playlists' });
    expect(views.stack).toEqual([{ kind: 'home' }, { kind: 'playlists' }]);
    views.show({ kind: 'home' });
    expect(views.stack).toEqual([{ kind: 'home' }]);
  });

  it('a view at the bottom of the stack still goes back to the Library home', () => {
    const views = new Views();
    views.stack = [{ kind: 'search' }];
    expect(views.parent).toEqual({ kind: 'home' });
    expect(views.back()).toBe(true);
    expect(views.stack).toEqual([{ kind: 'home' }]);
  });

  it('are named for their back buttons', () => {
    expect(viewTitle({ kind: 'home' })).toBe('Library');
    expect(viewTitle({ kind: 'songs' })).toBe('All Songs');
    expect(viewTitle(album)).toBe('Amnesiac');
    expect(viewTitle({ kind: 'album', key: 'x', title: '' })).toBe('Unknown album');
  });
});

describe('categoriesFor', () => {
  it("leaves out the host's history, downloads and radio search for a jam guest", () => {
    const kinds = (guest: boolean) => categoriesFor('hearts', guest).map((c) => c.kind);
    expect(kinds(false)).toEqual(['songs', 'albums', 'playlists', 'played', 'added', 'favourites', 'downloaded', 'radio']);
    expect(kinds(true)).toEqual(['songs', 'albums', 'playlists', 'added', 'favourites']);
  });
});

describe('dev-view', () => {
  it('opens a category or an album above the Library home', () => {
    expect(devViews('albums')).toEqual([{ kind: 'home' }, { kind: 'albums' }]);
    expect(devViews('album:a1')).toEqual([{ kind: 'home' }, { kind: 'albums' }, { kind: 'album', key: 'a1', title: 'a1' }]);
    expect(devViews('search')).toEqual([{ kind: 'home' }, { kind: 'search' }]);
    expect(devViews('playlist:p1')).toEqual([{ kind: 'home' }, { kind: 'playlists' }, { kind: 'playlist', id: 'p1', name: 'p1' }]);
    expect(devViews('release:Band|Hits')).toEqual([{ kind: 'home' }, { kind: 'release', artist: 'Band', title: 'Hits' }]);
  });

  it('ignores names it does not know', () => {
    expect(devViews('nope')).toBeNull();
    expect(devViews('album:')).toBeNull();
    expect(devViews('playlist:')).toBeNull();
    expect(devViews('release:Band')).toBeNull();
  });
});

describe('launcher links', () => {
  it('reopen the view', () => {
    const album = { kind: 'album', key: 'Radiohead\u0000Amnesiac & more?', title: 'Amnesiac & more?' } as const;
    const playlist = { kind: 'playlist', id: 'p/1', name: 'Gym #2' } as const;
    const release: View = { kind: 'release', artist: 'Band & co', title: 'Hits?', musicbrainz: 'rg-1', on: [{ source: 'yt', id: 'al-1' }, { source: 'links', id: 'https://a.test/x?y=1&z' }] };
    for (const view of [album, playlist, release, { kind: 'release', artist: 'A', title: 'B' } as const, { kind: 'played' }, { kind: 'search' }, { kind: 'home' }] as const) {
      expect(parseViewLink(viewLink(view))).toEqual(view);
    }
  });

  it('open an album or a playlist above its category', () => {
    const views = new Views();
    const album = { kind: 'album', key: 'k', title: 't' } as const;
    views.show(album);
    expect(views.stack).toEqual([{ kind: 'home' }, { kind: 'albums' }, album]);
    views.show({ kind: 'playlist', id: 'p', name: 'n' });
    expect(views.stack.map((v) => v.kind)).toEqual(['home', 'playlists', 'playlist']);
  });

  it('leave out what the view only shows', () => {
    expect(viewLink({ kind: 'album', key: 'k', title: 't', art: 'abc' })).toBe(viewLink({ kind: 'album', key: 'k', title: 't' }));
  });

  it('are not pairing links, nor anything else', () => {
    expect(parseViewLink('motif://192.168.1.5:7700/pair?code=C&id=k')).toBeNull();
    expect(parseViewLink('motif://view/nope')).toBeNull();
    expect(parseViewLink('motif://view/album?title=t')).toBeNull();
    expect(parseViewLink('motif://view/playlist?name=p')).toBeNull();
    expect(parseViewLink('not a link')).toBeNull();
  });

  it('go forward to what back left, step by step, and nowhere when nothing was left', () => {
    const views = new Views();
    expect(views.forward()).toBe(false);
    views.show({ kind: 'album', key: 'a1', title: 'Amnesiac' });
    views.back();
    views.back();
    expect(views.top).toEqual({ kind: 'home' });
    expect(views.forward()).toBe(true);
    expect(views.top).toEqual({ kind: 'albums' });
    expect(views.forward()).toBe(true);
    expect(views.top).toEqual(album);
    expect(views.forward()).toBe(false);
    expect(views.stack.map((v) => v.kind)).toEqual(['home', 'albums', 'album']);
  });

  it('forget what back left when another view is opened or shown, but not when the same one is opened again', () => {
    const views = new Views();
    views.open({ kind: 'albums' });
    views.back();
    views.open({ kind: 'home' });
    expect(views.canForward).toBe(true);
    views.open({ kind: 'playlists' });
    expect(views.canForward).toBe(false);
    views.back();
    expect(views.canForward).toBe(true);
    views.show({ kind: 'search' });
    expect(views.canForward).toBe(false);
  });
});

describe('the artist view', () => {
  const artist = { kind: 'artist', name: 'Nirvana' } as const;

  it('is titled by its name, opens once per artist and from a link or ?dev-view=', () => {
    expect(viewTitle(artist)).toBe('Nirvana');
    const views = new Views();
    views.open(artist);
    views.open({ kind: 'artist', name: 'Nirvana' });
    expect(views.stack.length).toBe(2);
    views.open({ kind: 'artist', name: 'Hole' });
    expect(views.stack.length).toBe(3);
    expect(devViews('artist:Nirvana')?.at(-1)).toEqual(artist);
    expect(parseViewLink(viewLink(artist))).toEqual(artist);
  });
});

describe("an artist page's section", () => {
  const section = { kind: 'artist-section', name: 'AC|DC', section: 'singles' } as const;

  it('is titled by artist and section, and opens above its page, once per section', () => {
    expect(viewTitle(section)).toBe('AC|DC · Singles & EPs');
    expect(viewTitle({ ...section, section: 'mine' })).toBe('AC|DC · Your music');
    const views = new Views();
    views.open({ kind: 'artist', name: 'AC|DC' });
    views.open(section);
    views.open({ ...section });
    expect(views.stack.length).toBe(3);
    views.open({ ...section, section: 'popular' });
    views.open({ ...section, section: 'popular', name: 'Hole' });
    expect(views.stack.length).toBe(5);
    views.back();
    views.back();
    views.back();
    expect(views.top).toEqual({ kind: 'artist', name: 'AC|DC' });
  });

  it('opens from a link or ?dev-view=, but not with an unknown section', () => {
    expect(devViews('artist-section:singles|AC|DC')?.at(-1)).toEqual(section);
    expect(devViews('artist-section:nope|Hole')).toBeNull();
    expect(devViews('artist-section:singles')).toBeNull();
    expect(parseViewLink(viewLink(section))).toEqual(section);
    expect(parseViewLink('motif://view/artist-section?name=Hole&section=nope')).toBeNull();
  });

  it('starts at its top when opened afresh, as its artist does, and where it was left on back', () => {
    const views = new Views();
    const artist = { kind: 'artist', name: 'Hole' } as const;
    scrollMemory.set(scrollKey(artist), 500);
    views.open(artist);
    expect(scrollMemory.has(scrollKey(artist))).toBe(false);
    scrollMemory.set(scrollKey(artist), 300);
    views.open(section);
    views.back();
    expect(scrollMemory.get(scrollKey(artist))).toBe(300);
  });
});
