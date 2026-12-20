<script lang="ts">
  import { openArtist } from '../../views.svelte';
  import type { Snippet } from 'svelte';
  import { tick, untrack } from 'svelte';
  import { groupConsecutive } from '../../albums';
  import { getApp, getViewState } from '../../context';
  import { demoLibrary, isDemo } from '../../demo';
  import { addFolder } from '../../folders';
  import { formatTime } from '../../format';
  import { gesture, mapped, swipeRow } from '../../gestures';
  import { hold, type LibraryAlbums, type Shown } from '../../library.svelte';
  import type { TrackRef } from '../../protocol/TrackRef';
  import type { Downloadable } from '../../protocol/Downloadable';
  import { navTarget, scrollInto, vimTarget } from '../../keynav';
  import { menu } from '../../contextMenu.svelte';
  import type { MenuItem } from '../../contextMenu.svelte';
  import { albumMenu, playTracks, queueTracks } from '../../menus';
  import { keyPicking } from '../../picking';
  import type { SortRule } from '../../protocol/SortRule';
  import type { ViewMode } from '../../viewOptions';
  import { inSelection, ordered, span, toggle, type ItemAt } from '../../selection';
  import { removeItems } from '../../streamed';
  import { sortLabel, viewSort } from '../../sort.svelte';
  import Icon from '../Icon.svelte';
  import DownloadMark from '../DownloadMark.svelte';
  import { albumMark } from '../../devices';
  import Artwork from '../player/Artwork.svelte';
  import { gridRows } from '../../gridRows';
  import Scrollbar from '../Scrollbar.svelte';
  import { scrollMemory } from '../../scrollMemory';
  
  let {
    cardSize,
    columns: layoutColumns,
    at,
    onopen,
    items = 'albums',
    sort: sortOverride,
    mode = 'grid',
    titles = true,
    artists = true,
    oncolumns,
    shownColumns = $bindable(),
    selecting = $bindable(false),
    header,
  }: {
    cardSize: number;
    columns?: number;
    /** Where the grid sits in its layout; its scroll position is remembered per layout. */
    at?: string;
    /** Opens an album's page on a plain click or Enter, instead of selecting it (the Albums view). */
    onopen?: (key: string, title: string, art?: string | null, artist?: string) => void;
    /** What the cards are: the library's albums, recently played albums, or the saved playlists. */
    items?: 'albums' | 'played' | 'playlists';
    /** The order instead of the view's (library albums only). */
    sort?: SortRule[];
    /** Cover grid, or one row per item: a name list, or a list with covers. */
    mode?: ViewMode;
    /** Grid only: titles and artists under the covers. */
    titles?: boolean;
    artists?: boolean;
    /** Takes the user's column choice (Ctrl+scroll) instead of remembering it per layout. */
    oncolumns?: (n: number | null) => void;
    /** The columns shown, for a view's options. */
    shownColumns?: number;
    /** Select mode (phones, started by a long press): taps pick cards, and the select bar acts on their songs. */
    selecting?: boolean;
    /** What scrolls above the cards (a category's head). */
    header?: Snippet;
  } = $props();
  /** What its cards open, for their cover and title to fly to the page (`lib/motion/stage.svelte.ts`). */
  const kind = $derived(items === 'playlists' ? 'playlist' : 'album');

  const { engine, library, settings, playlists, views, downloads } = getApp();
  const app = getApp();
  const goToArtist = (name: string) => openArtist(app, name);
  const view = getViewState();
  const memoryKey = $derived(at === undefined ? undefined : `${view.source}/${view.layoutId}/${at}`);

  interface Card {
    key: string;
    title: string;
    artist: string;
    tracks: number;
    duration_ms: number;
    year?: number | null;
    devices?: string[];
    here?: boolean;
    /** Some of its songs are streamed (#376). */
    streamed?: boolean;
    art?: string | null;
    /** For the placeholder artwork when there is no real artwork. */
    track?: TrackRef;
  }

  // Development's demo library, grouped into albums.
  const demoAlbums: Card[] = isDemo
    ? groupConsecutive(demoLibrary).map((g) => ({ ...g, tracks: g.count, track: demoLibrary[g.start] }))
    : [];
  const sort = $derived(sortOverride ?? viewSort(view));
  const search = $derived(view.browse.search.trim().toLowerCase());
  // Playlists are few and all here; the library's albums come a page at a time.
  const fixed = $derived.by((): Card[] | null => {
    if (items === 'playlists') {
      return playlists.list
        .filter((p) => p.name.toLowerCase().includes(search))
        .map((p) => ({ key: p.id, title: p.name, artist: `${p.tracks} songs`, tracks: p.tracks, duration_ms: p.duration_ms, art: p.art }));
    }
    return isDemo ? (items === 'played' ? [] : demoAlbums) : null;
  });
  $effect(() => {
    if (items === 'playlists') playlists.sync();
  });
  const shownList: Shown<LibraryAlbums> = {};
  const nextAlbums = $derived(
    fixed ? null : items === 'played' ? library.recentAlbums : library.albums(view.browse.search || null, sort),
  );
  const albums = $derived(nextAlbums && hold(nextAlbums, shownList));
  $effect(() => albums?.sync());
  const count = $derived(albums ? albums.total : fixed!.length);
  const card = (i: number): Card | undefined => (albums ? albums.get(i) : fixed![i]);

  function play(album: Card) {
    if (items === 'playlists') {
      playlists.play(album.key);
    } else if (album.track) {
      const start = demoLibrary.indexOf(album.track);
      engine.run({
        type: 'set_context',
        tracks: demoLibrary.slice(start, start + album.tracks),
        start: 0,
        kind: 'album',
        label: album.title,
      });
    } else {
      engine.query({ type: 'play_album', album: album.key, sort, filter: library.scope() }).catch((e: Error) => (engine.error = e.message));
    }
  }

  /** The tracks of these albums, album by album. */
  async function albumTracks(keys: string[]): Promise<TrackRef[]> {
    if (items === 'playlists') return (await Promise.all(keys.map((id) => playlists.entries(id)))).flat().map((e) => e.track.track);
    if (isDemo) {
      return keys.flatMap((key) => {
        const album = demoAlbums.find((a) => a.key === key);
        const start = album?.track ? demoLibrary.indexOf(album.track) : -1;
        return start < 0 ? [] : demoLibrary.slice(start, start + album!.tracks);
      });
    }
    const result = await engine.query({ type: 'album_tracks', albums: keys, sort, filter: library.scope() });
    return result.type === 'tracks' ? result.tracks.map((t) => t.track) : [];
  }

  // Picked cards live in shared browse state, like the track list's rows;
  // `focusAlbum` is the last clicked one.
  const picked = $derived(view.browse.pickedAlbums);
  const itemAt: ItemAt<string> = (i) => {
    const key = card(i)?.key;
    return key === undefined ? undefined : [key, key];
  };
  /** Where a Shift-click or Shift+arrow range starts. */
  let anchor = 0;
  function select(i: number) {
    view.browse.pickedAlbums = span(itemAt, i, i);
    view.browse.focusAlbum = card(i)?.key ?? null;
    anchor = i;
  }
  async function extend(i: number) {
    const from = anchor;
    await albums?.load(Math.min(from, i), Math.max(from, i));
    view.browse.pickedAlbums = span(itemAt, from, i);
    view.browse.focusAlbum = card(i)?.key ?? null;
  }
  async function selectAll() {
    await albums?.load(0, count - 1);
    view.browse.pickedAlbums = span(itemAt, 0, count - 1);
  }
  function clear() {
    view.browse.pickedAlbums = new Map();
    view.browse.focusAlbum = null;
  }
  /** A card as a member of the Downloaded group. */
  const memberOf = (key: string): Downloadable => (items === 'playlists' ? { kind: 'playlist', id: key } : { kind: 'album', album: key });
  /** The albums an action on `album` applies to: the selection, in grid order, if the album is part of it. */
  const keysFor = (album: Card) => (inSelection(picked, album.key) ? ordered(picked) : [album.key]);
  function playAll(album: Card) {
    if (!inSelection(picked, album.key)) return play(album);
    albumTracks(keysFor(album))
      .then((tracks) => playTracks(engine, tracks))
      .catch((e: Error) => (engine.error = e.message));
  }

  /** Plays every item, in order or shuffled: the engine's shuffle, its first track a random one. */
  export async function playEverything(shuffle = false) {
    try {
      await engine.send({ type: 'set_shuffle', on: shuffle });
      const from = (total: number) => (shuffle ? Math.floor(Math.random() * total) : 0);
      if (items === 'albums' && !isDemo) {
        const search = view.browse.search || null;
        const found = await engine.query({ type: 'tracks', search, sort, filter: library.scope(), offset: 0, limit: 0 });
        if (found.type === 'tracks' && found.total) await engine.query({ type: 'play', search, sort, filter: library.scope(), start: from(found.total) });
        return;
      }
      // shortcut: all playlists play as a snapshot of their tracks (one playlist at a time is followed live); recent albums are a snapshot by design.
      await albums?.load(0, count - 1);
      const keys = Array.from({ length: count }, (_, i) => card(i)?.key).filter((k) => k !== undefined);
      const tracks = await albumTracks(keys);
      if (tracks.length) engine.run({ type: 'set_context', tracks, start: from(tracks.length), kind: 'list', label: null });
    } catch (e) {
      engine.error = (e as Error).message;
    }
  }

  // As in the track list: a press inside a selection waits for the click,
  // so a right-click acts on all of it.
  function press(e: PointerEvent, i: number, album: Card) {
    if (selecting) return;
    gesture(
      e,
      mapped(settings.current.gestures, 'row'),
      { queue: () => queueAlbum(i, album), 'play-next': () => queueAlbum(i, album, true), select: () => startSelecting(i) },
      swipeRow(e.currentTarget as HTMLElement, 'queue'),
    );
    // A touch may be the start of a scroll: selecting on the way down would mark every card a scroll starts on (#208).
    if (e.pointerType !== 'mouse') return;
    if (e.button === 2) {
      if (!picked.has(album.key)) select(i);
    } else if (e.button !== 0) {
      return;
    } else if (e.shiftKey) {
      e.preventDefault();
      extend(i);
    } else if (e.ctrlKey || e.metaKey) {
      view.browse.pickedAlbums = toggle(picked, itemAt, i);
      view.browse.focusAlbum = album.key;
      anchor = i;
    } else if (!inSelection(picked, album.key)) select(i);
  }
  /** A long press: on phones, Select mode with this card picked; wider, the card is picked as a click picks it. */
  function startSelecting(i: number) {
    select(i);
    if (views.phone) selecting = true;
  }
  // Select mode's picks go when it ends; the select bar (`NowPlayingBar`) acts on their songs meanwhile.
  let wasSelecting = untrack(() => selecting);
  $effect(() => {
    const now = selecting;
    untrack(() => {
      if (wasSelecting && !now) clear();
      wasSelecting = now;
    });
  });
  $effect(() => {
    if (!selecting || !views.phone) return;
    views.picking = keyPicking(picked, count, albumTracks, {
      toggleAll: () => (picked.size === count ? clear() : selectAll()),
      members: () => ordered(picked).map(memberOf),
      done: () => (selecting = false),
    });
    return () => (views.picking = null);
  });
  /** Middle-click: queues the album, or the picked albums it is part of. */
  function queueAlbum(i: number, album: Card, next = false) {
    if (!inSelection(picked, album.key)) select(i);
    const keys = keysFor(album);
    queueTracks(engine, albumTracks(keys), next, keys.length > 1 ? `${keys.length} albums` : album.title || 'Unknown album');
  }
  function release(e: MouseEvent, i: number) {
    if (selecting) {
      view.browse.pickedAlbums = toggle(picked, itemAt, i);
      return;
    }
    if (e.shiftKey || e.ctrlKey || e.metaKey) return;
    const album = card(i);
    if (onopen && album) onopen(album.key, album.title, album.art, album.artist);
    else select(i);
  }

  /** Whether the albums a menu acts on (the picked ones holding `album`, else it) hold streamed songs. */
  const streamedIn = (album: Card) => (inSelection(picked, album.key) ? [...picked.values()].some((p) => card(p.index)?.streamed) : !!album.streamed);
  function menuFor(album: Card): MenuItem[] {
    const keys = keysFor(album);
    const download = downloads.items(keys.map(memberOf));
    if (items !== 'playlists') {
      const menu = albumMenu(engine, album, () => playAll(album), () => albumTracks(keys), keys.length, goToArtist);
      const at = menu.findIndex((item) => item.label.startsWith('Copy'));
      menu.splice(at < 0 ? menu.length : at, 0, ...download, ...removeItems(engine, () => albumTracks(keys), streamedIn(album)));
      return menu;
    }
    const label = keys.length > 1 ? `${keys.length} playlists` : album.title;
    const queue: MenuItem[] = engine.guest
      ? [{ label: engine.addLabel, run: () => queueTracks(engine, albumTracks(keys), false, label) }]
      : engine.can('queue')
      ? [
          { label: 'Queue next', run: () => queueTracks(engine, albumTracks(keys), true, label) },
          { label: 'Add to queue', run: () => queueTracks(engine, albumTracks(keys), false, label) },
        ]
      : [];
    const playlist = keys.length === 1 && playlists.list.find((p) => p.id === album.key);
    if (!playlist) return [...(engine.can('playback') ? [{ label: 'Play', run: () => playAll(album) }] : []), ...queue, ...download];
    const menu = playlists.menu(playlist);
    const at = menu.findIndex((item) => item.label === 'Rename…');
    menu.splice(at < 0 ? menu.length : at, 0, ...queue, ...download);
    return menu;
  }

  /** The playing track's album, keyed the way the library keys albums. */
  const playingKey = $derived.by(() => {
    const track = engine.current?.track;
    if (!track) return null;
    const artist = library.details(track)?.album_artist ?? track.artist ?? '';
    return `${artist}\u001f${track.album ?? ''}`;
  });

  // Only the rows of cards in view are in the DOM. Columns follow the CSS
  // grid's auto-fill rule; the card height is measured once rendered. The
  // list modes are a grid of one column without gaps.
  const grid = $derived(mode === 'grid');
  const GAP = $derived(grid ? 16 : 0);
  let width = $state(0);
  let viewHeight = $state(0);
  let scrollTop = $state(0);
  /** Where the cards start in the scroller, below the header. */
  let listTop = $state(0);
  /** How far the cards themselves are scrolled. */
  const rowsTop = $derived(Math.max(0, scrollTop - listTop));
  let cardHeight = $state(0);
  let list = $state<HTMLElement>();
  // `width` includes the 16px side padding.
  const fit = (card: number) => Math.max(1, Math.floor((width - 2 * GAP + GAP) / (card + GAP)));
  const MIN_CARD = 80;
  const maxColumns = $derived(fit(MIN_CARD));
  const autoColumns = $derived(fit(cardSize));

  // The user's choice (Ctrl+scroll) beats the layout's `columns`, which
  // beats the automatic count. Remembered per layout on this device.
  const colsKey = $derived(`album-columns.${view.layoutId}`);
  let chosen = $state<number>();
  $effect(() => {
    if (oncolumns) return;
    try {
      const n = Number(localStorage.getItem(colsKey));
      chosen = n >= 1 ? n : undefined;
    } catch {
      chosen = undefined;
    }
  });
  const wanted = $derived(chosen ?? layoutColumns);
  const columns = $derived(!grid ? 1 : wanted ? Math.min(wanted, maxColumns) : autoColumns);
  $effect(() => {
    shownColumns = columns;
  });
  function choose(n: number | undefined) {
    if (oncolumns) return oncolumns(n === undefined ? null : Math.max(1, Math.min(n, maxColumns)));
    chosen = n === undefined ? undefined : Math.max(1, Math.min(n, maxColumns));
    try {
      if (chosen === undefined) localStorage.removeItem(colsKey);
      else localStorage.setItem(colsKey, String(chosen));
    } catch {}
  }
  // Wheel up = bigger cards = fewer columns.
  function wheel(e: WheelEvent) {
    if (!e.ctrlKey || !grid) return;
    e.preventDefault();
    choose(columns + (e.deltaY > 0 ? 1 : -1));
  }
  $effect(() => {
    scroller?.addEventListener('wheel', wheel, { passive: false });
    return () => scroller?.removeEventListener('wheel', wheel);
  });
  const rowHeight = $derived((cardHeight || (grid ? cardSize + 48 : 48)) + GAP);
  const rowCount = $derived(Math.ceil(count / columns));
  const rows = $derived(gridRows(rowsTop, viewHeight, rowHeight, rowCount));
  const firstRow = $derived(rows.first);
  const lastRow = $derived(rows.last);
  const visible = $derived.by(() => {
    const indices = [];
    for (let i = firstRow * columns; i < Math.min(count, lastRow * columns); i++) indices.push(i);
    return indices;
  });

  // A new order or search starts at the top.
  let shownAlbums: object | null | undefined;
  $effect(() => {
    const next = albums;
    untrack(() => {
      if (shownAlbums && next !== shownAlbums && scroller) scroller.scrollTop = 0;
      shownAlbums = next;
    });
  });

  // Roving focus: one card is in the tab order. If it is virtualised away, the
  // first rendered card stands in so Tab still lands in the grid.
  let cursor = $state(0);
  const tabStop = $derived(visible.includes(cursor) ? cursor : (visible[0] ?? -1));

  let vimPending = '';
  async function onKey(e: KeyboardEvent, i: number, album: Card) {
    if (e.key === 'Enter') {
      e.preventDefault(); // the button's own Enter would only select
      if (onopen) onopen(album.key, album.title, album.art, album.artist);
      else playAll(album);
      return;
    }
    if (e.key === 'a' && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      selectAll();
      return;
    }
    if (e.key === 'Escape' && selecting) {
      e.stopPropagation(); // Select mode goes first, then the view
      selecting = false;
      return;
    }
    if (e.key === 'Escape' && picked.size > 1) {
      e.stopPropagation(); // the selection goes first, then the sheet or menu
      clear();
      return;
    }
    const page = Math.max(1, Math.floor((scroller?.clientHeight ?? viewHeight) / rowHeight));
    let to: number | null = null;
    let vimMove = false;
    if (settings.current.vimKeys) {
      const vim = vimTarget(e, vimPending, i, count, columns, page);
      vimPending = vim.pending;
      if (vim.handled) {
        e.preventDefault();
        if (vim.to === null) return; // a count or `g` waiting
        to = vim.to;
        vimMove = true;
      }
    }
    to ??= navTarget(e, i, count, columns, page);
    if (to === null || !scroller) return;
    e.preventDefault();
    if (e.shiftKey && !vimMove) extend(to);
    else anchor = to;
    cursor = to;
    viewHeight = scroller.clientHeight; // the bound value can lag a layout change
    const top = listTop + Math.floor(to / columns) * rowHeight + GAP;
    scroller.scrollTop = scrollInto(scroller.scrollTop, scroller.clientHeight, top - GAP, top + rowHeight - GAP);
    scrollTop = scroller.scrollTop;
    await tick();
    const card = () => list?.querySelector<HTMLElement>(`[data-index="${to}"]`);
    if (!card()) await new Promise(requestAnimationFrame);
    const el = card();
    if (!el) return;
    el.focus({ preventScroll: true });
    // The row height is an estimate until the artwork has loaded; correct by the real position.
    const c = el.getBoundingClientRect();
    const v = scroller.getBoundingClientRect();
    if (c.top < v.top) scroller.scrollTop -= v.top - c.top;
    else if (c.bottom > v.bottom) scroller.scrollTop += c.bottom - v.bottom;
  }

  // Cards inserted above the first visible row (a scan) must not push it away.
  let scroller = $state<HTMLElement>();
  let anchorOffset = 0;
  // On arrival (the layout appearing) the focused album's card comes into view,
  // else the grid's last position. Waits while the cards before it load.
  let arrived = false;
  $effect(() => {
    if (arrived || !scroller || !count) return;
    const focus = view.browse.focusAlbum;
    const found = focus ? indexOfAlbum(focus) : undefined;
    if (found === 'loading') return;
    arrived = true;
    untrack(() =>
      void measured().then(() => {
        if (!scroller) return;
        const saved = memoryKey ? scrollMemory.get(memoryKey) : undefined;
        if (found !== undefined) {
          cursor = found;
          scrollToCard(found);
        } else if (saved !== undefined) scroller.scrollTop = saved;
      }),
    );
  });

  /** Index of an album; 'loading' while the cards before it are still arriving. */
  function indexOfAlbum(key: string): number | 'loading' | undefined {
    for (let i = 0; i < count; i++) {
      const album = card(i);
      if (!album) return 'loading';
      if (album.key === key) return i;
    }
    return undefined;
  }

  /** Reads the width and card size off the drawn grid and lays it out again: columns and rows depend on them. */
  async function measured() {
    if (list) width = list.clientWidth;
    if (scroller) viewHeight = scroller.clientHeight;
    cardHeight = list?.querySelector('button.card')?.closest('li')?.offsetHeight ?? cardHeight;
    await tick();
  }

  /** Puts a card's row in the middle of the grid. */
  function scrollToCard(index: number) {
    if (!scroller) return;
    // Cards are measured once drawn; until then the estimate stands.
    const row = (list?.querySelector('button.card')?.closest('li')?.offsetHeight || cardHeight || cardSize + 48) + GAP;
    scroller.scrollTop = Math.max(0, listTop + Math.floor(index / columns) * row - (scroller.clientHeight - row) / 2);
  }
  $effect(() => {
    const top = rowsTop;
    untrack(() => {
      const row = Math.ceil(top / rowHeight);
      anchorOffset = top - row * rowHeight;
      albums?.setAnchor(row * columns);
      if (albums) albums.onShift = (index) => {
        if (scroller) scroller.scrollTop = listTop + Math.ceil(index / columns) * rowHeight + anchorOffset;
      };
    });
  });

  // The scrollbar snaps to rows and names the top row's sort value; albums
  // only know their artist, title and year.
  const snaps = $derived(Array.from({ length: rowCount }, (_, row) => listTop + row * rowHeight));
  function topLabel() {
    const key = sort[0]?.key;
    const album = card(Math.round(rowsTop / rowHeight) * columns);
    if (!album || !['album_artist', 'artist', 'album', 'year'].includes(key)) return undefined;
    return sortLabel(key, { album_artist: album.artist, artist: album.artist, album: album.title, year: album.year });
  }

  $effect(() => {
    void visible;
    void width;
    void mode;
    void titles;
    void artists;
    const frame = requestAnimationFrame(() => {
      // A row of a loaded card: while only placeholders show (scrolled far, rows still coming), the last
      // height stands, so the rows above don't move under the finger as cards arrive.
      const loaded = list?.querySelector('button.card')?.closest('li');
      if (loaded) cardHeight = loaded.offsetHeight;
      else if (!list?.querySelector('li')) cardHeight = 0;
      // In CSS pixels like scrollTop (the scroller is its offset parent); a rect would carry the root's zoom and any move.
      listTop = list?.offsetTop ?? 0;
    });
    return () => cancelAnimationFrame(frame);
  });
</script>

<!-- Busy until its first cards arrive: a screen sliding in waits for them (`lib/motion/stage.svelte.ts`). -->
<section class="album-grid" aria-busy={albums ? !albums.loaded : false}>
  <!-- Esc does the same from the keyboard. -->
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div
    class="scroll"
    bind:this={scroller}
    bind:clientHeight={viewHeight}
    onclick={(e) => {
      if (!(e.target as Element).closest('.card')) clear();
    }}
    onscroll={(e) => {
      scrollTop = (e.currentTarget as HTMLElement).scrollTop;
      if (memoryKey && arrived) scrollMemory.set(memoryKey, scrollTop);
    }}
  >
    {@render header?.()}
    <ul
      class:rows={!grid}
      class:covers={mode === 'covers'}
      bind:this={list}
      bind:clientWidth={width}
      style:--card="{cardSize}px"
      style:grid-template-columns="repeat({columns}, minmax(0, 1fr))"
      style:padding-top="{GAP + firstRow * rowHeight}px"
      style:padding-bottom="{GAP + (rowCount - lastRow) * rowHeight}px"
      style:gap="{GAP}px"
    >
      {#each visible as i (card(i)?.key ?? `#${i}`)}
        {@const album = card(i)}
        {@const cloud = album && albumMark(album, engine.linked, engine.sources?.servers)}
        <li>
          {#if album}
            <button
              class="card"
              data-index={i}
              tabindex={i === tabStop ? 0 : -1}
              onfocus={() => (cursor = i)}
              onkeydown={(e) => onKey(e, i, album)}
              use:menu={() => menuFor(album)}
              class:playing={album.key === playingKey}
              class:away={cloud?.away}
              class:focused={picked.has(album.key) || album.key === view.browse.focusAlbum}
              aria-pressed={picked.has(album.key)}
              title={items === 'playlists'
                ? `${album.title} · ${album.artist} · ${formatTime(album.duration_ms)}`
                : `${album.title} — ${album.artist} · ${album.tracks} tracks · ${formatTime(album.duration_ms)}`}
              onpointerdown={(e) => press(e, i, album)}
              onclick={(e) => release(e, i)}
              onauxclick={(e) => e.button === 1 && queueAlbum(i, album)}
              ondblclick={() => selecting || play(album)}
            >
              {#if mode !== 'list'}
                <span class="cover" data-move={`cover:${kind}:${album.key}`}>
                  <Artwork track={album.track} art={album.art} title={album.title} size={grid ? undefined : 40} />
                </span>
              {/if}
              <!-- Albums show only the cloud mark; playlists have none, so they keep the download mark. -->
              {#if items === 'playlists' && downloads.has(memberOf(album.key))}
                <span class="downloaded" title="Downloaded" aria-label="Downloaded"><DownloadMark member={memberOf(album.key)} size={14} /></span>
              {:else if cloud}
                <span class="cloud" title={cloud.title} aria-label={cloud.title}><Icon name="cloud" size={14} /></span>
              {/if}
              {#if selecting}
                <span class="check" class:on={picked.has(album.key)} aria-hidden="true">
                  {#if picked.has(album.key)}<Icon name="check" size={14} />{/if}
                </span>
              {/if}
              {#if grid}
                {#if titles}<span class="title" data-move={`title:${kind}:${album.key}`}>{album.title || 'Unknown album'}</span>{/if}
                {#if artists}<span class="artist" data-move={`artist:${kind}:${album.key}`}>{album.artist || 'Unknown artist'}</span>{/if}
              {:else}
                <span class="text">
                  <span class="title" data-move={`title:${kind}:${album.key}`}>{album.title || 'Unknown album'}</span>
                  <span class="artist" data-move={`artist:${kind}:${album.key}`}>{album.artist || 'Unknown artist'}</span>
                </span>
              {/if}
            </button>
          {:else}
            <!-- Built as a card is, with empty lines, so it is exactly as tall: the rows are measured from cards. -->
            <div class="card loading" aria-hidden="true">
              {#if mode !== 'list'}<span class="cover"><Artwork track={undefined} art={null} size={grid ? undefined : 40} /></span>{/if}
              {#if grid}
                {#if titles}<span class="title">&nbsp;</span>{/if}
                {#if artists}<span class="artist">&nbsp;</span>{/if}
              {:else}
                <span class="text"><span class="title">&nbsp;</span><span class="artist">&nbsp;</span></span>
              {/if}
            </div>
          {/if}
        </li>
      {/each}
    </ul>
    {#if count === 0 && albums?.loaded !== false}
      <div class="empty">
        <p>
          {items === 'playlists'
            ? search ? 'No playlists found.' : 'No playlists yet.'
            : items === 'played'
              ? 'Nothing played yet.'
              : library.status?.roots.length ? 'No albums found.' : 'No music folders yet.'}
        </p>
        {#if items === 'albums' && !library.status?.roots.length && engine.can('library')}
          <button class="button primary" onclick={() => addFolder(engine)}>Add folder…</button>
        {/if}
      </div>
    {/if}
  </div>
  <Scrollbar target={scroller} {snaps} label={topLabel} />
  {#if picked.size > 1 && !selecting}<div class="count">{picked.size} selected</div>{/if}
</section>

<style>
  .album-grid {
    position: relative;
    display: flex;
    flex-direction: column;
    height: 100%;
    background: var(--bg);
  }

  .scroll {
    position: relative;
    flex: 1;
    min-height: 0;
    overflow-y: auto;
  }

  ul {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(var(--card), 100%), 1fr));
    gap: 16px;
    margin: 0;
    padding: 0 16px;
    list-style: none;
  }

  .card {
    display: flex;
    flex-direction: column;
    width: 100%;
    padding: 0;
    border: 0;
    background: none;
    text-align: left;
    cursor: pointer;
    position: relative;
  }

  /* Select mode: a check in the cover's corner, or at a row's end. */
  .check {
    position: absolute;
    top: 6px;
    right: 6px;
    display: grid;
    place-items: center;
    width: 22px;
    height: 22px;
    border: 1px solid var(--text-muted);
    border-radius: 50%;
    background: var(--bg);
    color: var(--accent-contrast);
  }

  /* In the Downloaded group: a mark in the cover's other corner, or before a row's end. */
  .away > :not(.cloud) {
    opacity: 0.45;
  }

  .downloaded,
  .cloud {
    position: absolute;
    top: 6px;
    left: 6px;
    display: grid;
    place-items: center;
    width: 22px;
    height: 22px;
    border-radius: 50%;
    background: var(--bg);
    color: var(--text);
  }

  .rows .downloaded,
  .rows .cloud {
    position: static;
    margin-left: auto;
    background: none;
    color: var(--text-muted);
    flex: none;
  }

  .rows .downloaded:has(+ .check),
  .rows .cloud:has(+ .check) {
    margin-right: 28px;
  }

  .check.on {
    border-color: var(--accent);
    background: var(--accent);
  }

  .rows .check {
    top: 50%;
    right: var(--space-3);
    margin-top: -11px;
  }

  /* Hover, focus and playing show on the cover, as an outline (not a blurred
     box-shadow: those are slow to repaint when WebKitGTK draws on the CPU). */
  .cover {
    display: block;
    flex: none;
    border-radius: var(--radius-sm);
    outline: 2px solid transparent;
    outline-offset: 1px;
  }

  .card :global(.art) {
    width: 100%;
    border-radius: var(--radius-sm);
  }

  .rows {
    padding: 0;
  }

  .rows .card {
    flex-direction: row;
    align-items: center;
    gap: var(--space-3);
    height: 48px;
    padding: 0 var(--space-3);
    border-radius: 0;
    outline: 2px solid transparent;
    outline-offset: -2px;
  }

  .covers .card {
    height: 56px;
  }

  .rows .card :global(.art) {
    width: 40px;
    border-radius: var(--radius-sm);
    flex: none;
  }

  .rows .card:hover {
    background: var(--hover);
  }

  .text {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }

  .rows .title,
  .rows .artist {
    padding: 0;
  }

  .rows .title {
    margin: 0;
  }


  .card:hover .cover,
  .rows .card:hover {
    outline-color: var(--border);
  }

  .card.focused .cover,
  .rows .card.focused {
    outline-color: var(--text-muted);
  }

  .card.playing .cover,
  .rows .card.playing {
    outline-color: var(--accent);
  }

  .card:focus-visible {
    outline: none;
  }

  .card:focus-visible .cover,
  .rows .card:focus-visible {
    outline: 2px solid var(--text);
  }

  .title,
  .artist {
    padding: 0 var(--space-2);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .title {
    margin-top: var(--space-2);
    font-weight: 500;
  }

  .artist {
    margin-top: var(--space-2);
    font-size: 0.88em;
    color: var(--text-muted);
  }

  .title + .artist {
    margin-top: 0;
  }

  .count {
    position: absolute;
    bottom: var(--space-3);
    left: 50%;
    transform: translateX(-50%);
    padding: var(--space-1) var(--space-3);
    border: 1px solid var(--border);
    border-radius: 999px;
    background: var(--surface);
    font-size: 0.88em;
    pointer-events: none;
  }

  .loading {
    cursor: default;
  }

  .empty {
    padding: var(--space-6) var(--space-4);
    text-align: center;
    color: var(--text-muted);
  }
</style>
