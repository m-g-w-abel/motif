<script lang="ts">
  import { openArtist } from '../../views.svelte';
  import { tick, untrack } from 'svelte';
  import { MediaQuery } from 'svelte/reactivity';
  import { getApp, getViewState } from '../../context';
  import { isDemo } from '../../demo';
  import { addFolder } from '../../folders';
  import { formatTime, trackFormat, trackTitle } from '../../format';
  import { COLUMNS, type Column } from '../../layout/model';
  import type { SortKey } from '../../protocol/SortKey';
  import type { TrackGroup } from '../../protocol/TrackGroup';
  import { nextOneOff, sortLabel, viewSort } from '../../sort.svelte';
  import type { LibraryTracks, Shown } from '../../library.svelte';
  import { trackListData, type ListSource } from '../../sources.svelte';
  import { deviceMark } from '../../devices';
  import { navTarget, scrollInto, vimTarget } from '../../keynav';
  import { scrollMemory } from '../../scrollMemory';
  import { menu, type MenuItem } from '../../contextMenu.svelte';
  import { gesture, mapped, swipeRow } from '../../gestures';
  import { playTracks, queueTracks, trackMenu } from '../../menus';
  import Stars from '../Stars.svelte';
  import type { TrackRef } from '../../protocol/TrackRef';
  import { inSelection, ordered, span, toggle, type ItemAt } from '../../selection';
  import { DEFAULT_WIDTHS, fitColumns, flexReserve, indexWidth, visibleRange } from '../../table';
  import Icon from '../Icon.svelte';
  import Ring from '../Ring.svelte';
  import Scrollbar from '../Scrollbar.svelte';

  let {
    source,
    albumBreaks = false,
    headers = true,
    columns,
    maxWidth,
    at,
    oncolumns,
  }: {
    /** Defaults to whatever the music area is showing. */
    source?: ListSource;
    albumBreaks?: boolean;
    headers?: boolean;
    columns: Column[];
    /** Centres the list at this width on wide screens. */
    maxWidth?: number;
    /** Where the list sits in its layout; its scroll position is remembered per layout. */
    at?: string;
    /** Saves a new choice or order of columns; without it the header has no picker. */
    oncolumns?: (columns: Column[]) => void;
  } = $props();

  const { engine, library, settings, playlists, downloads } = getApp();
  const app = getApp();
  const goToArtist = (name: string) => openArtist(app, name);
  const view = getViewState();
  const memoryKey = $derived(at === undefined ? undefined : `${view.source}/${view.layoutId}/${at}`);

  const kind = $derived(source ?? view.source);
  const browsing = $derived(kind === 'library');
  const shownList: Shown<LibraryTracks> = {};
  const data = $derived(
    trackListData(engine, library, kind, browsing ? view.browse.search || null : null, browsing ? viewSort(view) : [], shownList),
  );
  $effect(() => data.sync?.());
  const groups = $derived(albumBreaks ? data.groups : null);
  const currentKey = $derived(data.currentKey);

  // Phones drop secondary columns rather than squeezing everything.
  const narrow = new MediaQuery('(max-width: 700px)');
  // Grouped lists already name the artist in each album header.
  const secondary: Column[] = ['artist', 'album', 'format'];
  const shown = $derived(narrow.current ? columns.filter((c) => !secondary.includes(c)) : columns);

  /** The column that absorbs leftover width; the others have fixed widths. */
  const flexColumn = $derived<Column>(shown.includes('title') ? 'title' : shown[shown.length - 1]);

  const labels: Record<Column, string> = {
    index: '#',
    title: 'Title',
    artist: 'Artist',
    album: 'Album',
    format: 'Format',
    rating: 'Rating',
    duration: 'Time',
  };

  // Header clicks sort the library by that column for now; the saved rules
  // (the toolbar's sort menu) stay as they are. The demo library doesn't sort.
  const sortKeys: Partial<Record<Column, SortKey>> = $derived({
    title: 'title',
    artist: 'artist',
    album: 'album',
    format: 'format',
    rating: settings.current.ratings === 'hearts' ? 'favourite' : 'rating',
    duration: 'duration',
  });
  const sortable = (column: Column) => (browsing && !isDemo ? sortKeys[column] : undefined);
  function sortState(column: Column): 'ascending' | 'descending' | undefined {
    const oneOff = view.browse.oneOff;
    if (!oneOff || oneOff.key !== sortable(column)) return undefined;
    return oneOff.descending ? 'descending' : 'ascending';
  }

  // Column widths are a per-device preference, remembered per view and list.
  // The key keeps the `table` of when that was a style, so saved widths survive.
  const widthsKey = $derived(`columns.${view.layoutId}.table.${columns.join(',')}`);
  let widths = $state<Partial<Record<Column, number>>>({});
  $effect(() => {
    try {
      widths = JSON.parse(localStorage.getItem(widthsKey) ?? '{}');
    } catch {
      widths = {};
    }
  });

  /** Widths actually applied: narrow panels shrink columns to fit. */
  let tableWidth = $state(0);
  const reserve = $derived(flexReserve(tableWidth));
  const applied = $derived(fitColumns(widths, shown, flexColumn, tableWidth, reserve + (data.remove ? 28 : 0), indexWidth(data.count)));

  function saveWidths() {
    try {
      localStorage.setItem(widthsKey, JSON.stringify(widths));
    } catch {
      // Widths just won't persist.
    }
  }

  /**
   * Drags the boundary between column `index` and the next so it follows the
   * pointer. Only the two neighbours change: one grows as the other shrinks.
   * The flexible column has no stored width, so next to it only the fixed
   * neighbour changes and the flexible one absorbs the difference.
   */
  function startResize(e: PointerEvent, index: number) {
    e.preventDefault();
    const handle = e.currentTarget as HTMLElement;
    const left = shown[index];
    const right = shown[index + 1];
    const startX = e.clientX;
    // Start from what's on screen: if columns were shrunk to fit, adopting
    // those widths makes the boundary track the pointer exactly.
    widths = { ...widths, ...applied };
    const startLeft = widths[left] ?? DEFAULT_WIDTHS[left];
    const startRight = widths[right] ?? DEFAULT_WIDTHS[right];
    const min = 36;
    // How far the boundary may move without squashing a fixed neighbour.
    // The flexible column can give up space only down to its reserve.
    const flexCell = handle.closest('tr')?.querySelector<HTMLElement>(`th.${flexColumn}`);
    const flexRoom = Math.max(0, (flexCell?.offsetWidth ?? 0) - reserve);
    const lo = left === flexColumn ? -flexRoom : (left === 'index' ? indexWidth(data.count) : min) - startLeft;
    const hi = right === flexColumn ? flexRoom : startRight - (right === 'index' ? indexWidth(data.count) : min);
    handle.setPointerCapture(e.pointerId);
    const move = (ev: PointerEvent) => {
      const dx = Math.round(Math.min(hi, Math.max(lo, ev.clientX - startX)));
      const next = { ...widths };
      if (left !== flexColumn) next[left] = startLeft + dx;
      if (right !== flexColumn) next[right] = startRight - dx;
      widths = next;
    };
    const end = () => {
      handle.removeEventListener('pointermove', move);
      saveWidths();
    };
    handle.addEventListener('pointermove', move);
    handle.addEventListener('pointerup', end, { once: true });
    handle.addEventListener('pointercancel', end, { once: true });
  }

  /** Right-click on the header: every column with a tick for the shown ones; the last one can't be hidden. */
  const columnMenu = (): MenuItem[] =>
    oncolumns
      ? COLUMNS.map((c) => ({
          label: labels[c],
          checked: columns.includes(c),
          run: () => {
            if (!columns.includes(c)) oncolumns([...columns, c]);
            // A narrow window hides some columns: keep one of the visible ones too.
            else if (columns.length > 1 && (shown.length > 1 || !shown.includes(c))) oncolumns(columns.filter((x) => x !== c));
          },
        }))
      : [];

  /** The column being dragged and the one it will take the place of. */
  let reorder = $state<{ from: Column; to: Column } | null>(null);

  /** Drag a title sideways to move its column; a plain click still sorts. */
  function startReorder(e: PointerEvent, column: Column) {
    if (!oncolumns || e.button !== 0 || (e.target as Element).closest('.resize') || columns.length < 2) return;
    const row = (e.currentTarget as HTMLElement).parentElement!;
    const startX = e.clientX;
    let dragging = false;
    const move = (ev: PointerEvent) => {
      if (!dragging && Math.abs(ev.clientX - startX) < 6) return;
      dragging = true;
      const over = [...row.querySelectorAll<HTMLElement>('th[data-column]')].find((th) => {
        const box = th.getBoundingClientRect();
        return ev.clientX >= box.left && ev.clientX < box.right;
      });
      reorder = { from: column, to: (over?.dataset.column as Column) ?? column };
    };
    const end = (ev: PointerEvent) => {
      removeEventListener('pointermove', move);
      removeEventListener('pointerup', end);
      removeEventListener('pointercancel', end);
      const drop = reorder;
      reorder = null;
      if (!dragging) return;
      // The click that ends a drag must not sort.
      const swallow = (c: Event) => c.stopPropagation();
      addEventListener('click', swallow, { capture: true, once: true });
      setTimeout(() => removeEventListener('click', swallow, true));
      if (ev.type === 'pointerup' && drop && drop.to !== drop.from) {
        const next = columns.filter((c) => c !== drop.from);
        const at = columns.indexOf(drop.to);
        // Lands after a later column and before an earlier one.
        next.splice(at, 0, drop.from);
        oncolumns!(next);
      }
    };
    addEventListener('pointermove', move);
    addEventListener('pointerup', end);
    addEventListener('pointercancel', end);
  }

  /** Resets both columns next to a boundary to their default widths. */
  function resetWidth(index: number) {
    const pair = [shown[index], shown[index + 1]];
    widths = Object.fromEntries(Object.entries(widths).filter(([c]) => !pair.includes(c as Column)));
    saveWidths();
  }

  // Selection lives in shared browse state so it survives layout switches.
  const picked = $derived(view.browse.picked);
  const itemAt: ItemAt<TrackRef> = (i) => {
    const track = data.track(i);
    return track && [data.key(i), track];
  };
  /** Where a Shift-click or Shift+arrow range starts. */
  let anchor = 0;
  /** Makes row `index` the last clicked one, which the info pane shows. */
  function touch(index: number) {
    view.browse.selected = data.key(index);
    view.browse.selectedTrack = data.track(index) ?? null;
  }
  // A track picked after an album was focused makes the track the selection.
  function select(index: number) {
    view.browse.focusAlbum = null;
    view.browse.pickedAlbums = new Map();
    view.browse.picked = span(itemAt, index, index);
    anchor = index;
    touch(index);
  }
  /** Shift-click or Shift+arrow: the rows from the anchor to `index`. */
  async function extend(index: number) {
    const from = anchor;
    await data.load?.(Math.min(from, index), Math.max(from, index));
    view.browse.picked = span(itemAt, from, index);
    touch(index);
  }
  async function selectAll() {
    await data.load?.(0, data.count - 1);
    view.browse.picked = span(itemAt, 0, data.count - 1);
  }
  function clear() {
    view.browse.picked = new Map();
    view.browse.selected = null;
    view.browse.selectedTrack = null;
  }
  /** The tracks an action on row `i` applies to: the selection if the row is part of it. */
  const tracksAt = (i: number) => (inSelection(picked, data.key(i)) ? ordered(picked) : [data.track(i)].filter((t) => t !== undefined));

  // A press selects; a press inside a selection waits for the click, so a
  // right-click (or later a drag) acts on all of it. Focus that follows a
  // press must not select again.
  let pressing = false;
  function press(e: PointerEvent, i: number) {
    pressing = true;
    gesture(
      e,
      mapped(settings.current.gestures, 'row'),
      { queue: () => queueRow(i), 'play-next': () => queueRow(i, true) },
      swipeRow(e.currentTarget as HTMLElement, 'queue'),
    );
    const key = data.key(i);
    if (e.button === 2) {
      if (!picked.has(key)) select(i);
    } else if (e.button !== 0) {
      return;
    } else if (e.shiftKey) {
      e.preventDefault(); // no text selection
      extend(i);
    } else if (e.ctrlKey || e.metaKey) {
      view.browse.picked = toggle(picked, itemAt, i);
      anchor = i;
      touch(i);
    } else if (!inSelection(picked, key)) select(i);
  }
  /** Middle-click: queues the row, or the selection it is part of. (A long press only picks it, as the press does.) */
  function queueRow(i: number, next = false) {
    if (!inSelection(picked, data.key(i))) select(i);
    queueTracks(engine, tracksAt(i), next);
  }
  function release(e: MouseEvent, i: number) {
    if (!e.shiftKey && !e.ctrlKey && !e.metaKey) select(i);
  }
  let scroller = $state<HTMLElement>();

  /** In grouped lists, where the album containing track `index` starts. */
  function groupStart(index: number): number {
    if (!groups?.length) return 0;
    let lo = 0;
    let hi = groups.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (groups[mid].start <= index) lo = mid;
      else hi = mid - 1;
    }
    return groups[lo].start <= index ? groups[lo].start : 0;
  }

  // Only the rows in view are in the DOM, so long libraries stay fast. Row
  // heights come from the CSS (density) and are measured once rendered.
  type Row = { group: TrackGroup } | { index: number };
  let rowHeight = $state(26);
  let groupHeight = $state(32);
  let scrollTop = $state(0);
  let viewHeight = $state(0);
  let tbody = $state<HTMLElement>();
  const rows = $derived.by(() => {
    const list: Row[] = [];
    const tops: number[] = [];
    let y = 0;
    const push = (row: Row, height: number) => {
      list.push(row);
      tops.push(y);
      y += height;
    };
    // Groups arrive separately from rows, so tolerate them not matching yet.
    const count = data.count;
    let next = 0;
    for (const group of groups ?? []) {
      if (group.start < next || group.start >= count) continue;
      for (; next < group.start; next++) push({ index: next }, rowHeight);
      push({ group }, groupHeight);
      for (; next < Math.min(group.start + group.count, count); next++) push({ index: next }, rowHeight);
    }
    for (; next < count; next++) push({ index: next }, rowHeight);
    return { list, tops, height: y };
  });
  const OVERSCAN = 400;
  const range = $derived(visibleRange(rows.tops, scrollTop - OVERSCAN, scrollTop + viewHeight + OVERSCAN));
  const visible = $derived(rows.list.slice(range[0], range[1]));
  const padTop = $derived(rows.tops[range[0]] ?? 0);
  const padBottom = $derived(rows.height - (rows.tops[range[1]] ?? rows.height));
  // A new order or search starts at the top.
  let order: object | undefined;
  $effect(() => {
    const next = data.order;
    untrack(() => {
      if (order && next !== order && scroller) scroller.scrollTop = 0;
      order = next;
    });
  });
  // Rows inserted above the first visible one (a scan) must not push it away.
  // Re-pinned on scroll only: a refetch changes `rows` before the shift is reported.
  let anchorOffset = 0;
  $effect(() => {
    const top = scrollTop;
    untrack(() => {
      let at = range[0];
      while (at < rows.list.length && !('index' in rows.list[at] && rows.tops[at] >= top)) at++;
      if (at >= rows.list.length) return;
      anchorOffset = top - rows.tops[at];
      data.anchor?.((rows.list[at] as { index: number }).index, async (index) => {
        await tick();
        const to = rows.list.findIndex((row) => 'index' in row && row.index === index);
        if (to >= 0 && scroller) scroller.scrollTop = rows.tops[to] + anchorOffset;
      });
    });
  });
  // The scrollbar snaps to where albums start and names the top sort value.
  const snaps = $derived.by(() => {
    const starts = new Set(data.groups.map((g) => g.start));
    return rows.tops.filter((_, r) => {
      const row = rows.list[r];
      return 'group' in row || (!groups && starts.has(row.index));
    });
  });
  function topLabel() {
    const key = viewSort(view)[0]?.key;
    let at = visibleRange(rows.tops, scrollTop, scrollTop)[0];
    if (rows.list[at] && 'group' in rows.list[at]) at++;
    const row = rows.list[at];
    if (!key || !row || !('index' in row)) return undefined;
    const track = data.track(row.index);
    return track && sortLabel(key, { ...track, ...data.details?.(row.index) });
  }
  const rowKey = (row: Row) => ('group' in row ? `\0group${row.group.start}` : data.key(row.index));

  $effect(() => {
    void visible;
    void settings.current.density;
    void settings.current.scale;
    // After the frame, once the density's CSS has applied everywhere.
    const frame = requestAnimationFrame(() => {
      const track = tbody?.querySelector<HTMLElement>('tr.track');
      const group = tbody?.querySelector<HTMLElement>('tr.group');
      if (track) rowHeight = track.offsetHeight;
      if (group) groupHeight = group.offsetHeight;
    });
    return () => cancelAnimationFrame(frame);
  });

  // Scrolls the list to the focused album (an album picked in a grid). Only the
  // focus sets this; list updates (e.g. a track change) must not move the user.
  let pendingAlbum = $state<string | null>(null);
  $effect(() => {
    pendingAlbum = view.browse.focusAlbum;
  });
  // The first run (the layout appearing) also brings the selected track into
  // view, or the list's last position when nothing is selected.
  let arrived = false;
  $effect(() => {
    const key = pendingAlbum;
    const index = data.groups.find((g) => g.key === key)?.start ?? -1;
    // The library can load after mount, so wait until it has the rows.
    if (!scroller || !data.count || !data.groups.length) return;
    if (index >= 0) {
      untrack(() => void measured().then(() => scrollToAlbum(index)));
      arrived = true;
      return;
    }
    if (arrived) return;
    const row = selectedRow();
    if (row === 'loading') return;
    arrived = true;
    untrack(() =>
      void measured().then(() => {
        if (!scroller) return;
        const saved = memoryKey ? scrollMemory.get(memoryKey) : undefined;
        if (row !== undefined) scrollToRow(row);
        else if (saved !== undefined) scroller.scrollTop = saved;
      }),
    );
  });

  /** Reads the row heights off the drawn rows and lays them out again, so positions use the real heights. */
  async function measured() {
    const track = tbody?.querySelector<HTMLElement>('tr.track');
    const group = tbody?.querySelector<HTMLElement>('tr.group');
    if (track) rowHeight = track.offsetHeight;
    if (group) groupHeight = group.offsetHeight;
    await tick();
  }

  function scrollToAlbum(index: number) {
    if (!scroller) return;
    pendingAlbum = null;
    // Grouped lists scroll to the album header just above its first track.
    const at = rows.list.findIndex((row) => 'index' in row && row.index === index);
    // Scroll this list only; scrollIntoView would also scroll every
    // scrollable ancestor, moving the whole window.
    scroller.scrollTop = rows.tops[albumBreaks ? at - 1 : at];
    if (data.track(index)) {
      view.browse.picked = span(itemAt, index, index);
      anchor = index;
      touch(index);
    }
  }

  /** Index of the selected track; 'loading' while the pages before it are still arriving. */
  function selectedRow(): number | 'loading' | undefined {
    const key = view.browse.selected;
    if (!key) return undefined;
    // shortcut: pages up to the selected track load one by one; a server lookup of a track's position would fetch just one.
    for (let i = 0; i < data.count; i++) {
      if (!data.track(i)) return 'loading';
      if (data.key(i) === key) return i;
    }
    return undefined;
  }

  /** Puts a track's row in the middle of the body, below the column header. */
  function scrollToRow(index: number) {
    if (!scroller) return;
    const at = rows.list.findIndex((row) => 'index' in row && row.index === index);
    const head = scroller.querySelector('thead')?.offsetHeight ?? 0;
    scroller.scrollTop = Math.max(0, rows.tops[at] - (scroller.clientHeight - head - rowHeight) / 2);
  }

  function cell(column: Column, index: number): string {
    const t = data.track(index);
    if (!t) return '';
    switch (column) {
      case 'index':
        // Lists with album breaks number tracks within each album.
        return String(index - groupStart(index) + 1);
      case 'title':
        return trackTitle(t);
      case 'artist':
        return t.artist ?? '';
      case 'album':
        return t.album ?? '';
      case 'format':
        return trackFormat(t);
      case 'rating':
        return ''; // drawn in the cell
      case 'duration':
        return t.duration_ms ? formatTime(t.duration_ms) : '';
    }
  }

  // Roving focus: one row is in the tab order. If it is virtualised away, the
  // first rendered row stands in so Tab still lands in the list.
  let cursor = $state(0);
  const tabStop = $derived.by(() => {
    const tracks = visible.filter((r): r is { index: number } => 'index' in r);
    return tracks.some((r) => r.index === cursor) ? cursor : (tracks[0]?.index ?? -1);
  });

  async function moveTo(index: number) {
    const at = rows.list.findIndex((row) => 'index' in row && row.index === index);
    if (at < 0 || !scroller) return;
    cursor = index;
    viewHeight = scroller.clientHeight; // the bound value can lag a layout change
    // The sticky column header covers the top of the scroller; a grouped
    // list also shows its album header above the first track.
    const head = scroller.querySelector('thead')?.offsetHeight ?? 0;
    const top = rows.tops[at] - ('group' in (rows.list[at - 1] ?? {}) ? groupHeight : 0);
    scroller.scrollTop = scrollInto(scroller.scrollTop, scroller.clientHeight - head, top, rows.tops[at] + rowHeight);
    scrollTop = scroller.scrollTop;
    await tick();
    const row = () => scroller?.querySelector<HTMLElement>(`tr.track[data-index="${index}"]`);
    if (!row()) await new Promise(requestAnimationFrame); // the range follows the scroll event
    row()?.focus({ preventScroll: true });
  }

  let vimPending = '';
  function onKey(e: KeyboardEvent, index: number) {
    if (e.target !== e.currentTarget) return; // keys on the remove button
    const page = Math.max(1, Math.floor((scroller?.clientHeight ?? viewHeight) / rowHeight) - 1);
    if (settings.current.vimKeys) {
      const vim = vimTarget(e, vimPending, index, data.count, 1, page);
      vimPending = vim.pending;
      if (vim.handled) {
        e.preventDefault();
        if (vim.to !== null) {
          select(vim.to);
          moveTo(vim.to);
        }
        return;
      }
    }
    const to = navTarget(e, index, data.count, 1, page);
    if (to !== null) {
      e.preventDefault();
      if (e.shiftKey) extend(to);
      else select(to);
      moveTo(to);
    }
    if (e.key === 'Enter') {
      if (inSelection(picked, data.key(index))) playTracks(engine, ordered(picked));
      else data.play(index);
    }
    if ((e.key === 'Delete' || e.key === 'Backspace') && data.remove) data.remove(index);
    if (e.key === 'a' && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      selectAll();
    }
    if (e.key === 'Escape' && picked.size > 1) {
      e.stopPropagation(); // the selection goes first, then the sheet or menu
      clear();
    }
  }

  const columnCount = $derived(shown.length + (data.remove ? 1 : 0));
</script>

<section class="tracklist" class:breaks={albumBreaks} style:--max-width={maxWidth ? `${maxWidth}px` : undefined}>
  {#if data.count === 0}
    <div class="empty">
      <p>{data.empty.message}</p>
      {#if data.empty.hint}<p class="hint">{data.empty.hint}</p>{/if}
      {#if data.empty.addFolder && engine.can('library')}
        <button class="button primary" onclick={() => addFolder(engine)}>Add folder…</button>
      {/if}
    </div>
  {:else}
    <!-- Esc does the same from the keyboard. -->
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
    <div
      class="scroll"
      bind:this={scroller}
      onclick={(e) => {
        if (!(e.target as Element).closest('tr.track, thead')) clear();
      }}
      bind:clientWidth={tableWidth}
      bind:clientHeight={viewHeight}
      onscroll={() => {
        scrollTop = scroller?.scrollTop ?? 0;
        if (memoryKey && arrived) scrollMemory.set(memoryKey, scrollTop);
      }}
    >
      <table aria-label={data.title} style:max-width="var(--max-width, none)">
        <colgroup>
          {#each shown as column (column)}
            <col style:width={column === flexColumn ? undefined : `${applied[column]}px`} />
          {/each}
          {#if data.remove}<col style:width="28px" />{/if}
        </colgroup>
        {#if headers}
          <thead>
            <tr use:menu={columnMenu}>
              {#each shown as column, i (column)}
                <th
                  class={column}
                  class:dragged={reorder?.from === column}
                  class:drop-target={reorder && reorder.to === column && reorder.from !== column}
                  data-column={column}
                  scope="col"
                  aria-sort={sortState(column)}
                  onpointerdown={(e) => startReorder(e, column)}
                >
                  {#if sortable(column)}
                    <button
                      class="label sort"
                      title="Sort by {labels[column]}; click again to reverse, then to go back to the saved order"
                      onclick={() => (view.browse.oneOff = nextOneOff(view.browse.oneOff, sortable(column)!))}
                    >
                      {labels[column]}{#if sortState(column)}{sortState(column) === 'ascending' ? ' ▲' : ' ▼'}{/if}
                    </button>
                  {:else}
                    <span class="label">{labels[column]}</span>
                  {/if}
                  {#if i < shown.length - 1}
                    <!-- svelte-ignore a11y_no_static_element_interactions -->
                    <span
                      class="resize"
                      title="Drag to resize, double-click to reset"
                      onpointerdown={(e) => startResize(e, i)}
                      ondblclick={() => resetWidth(i)}
                    ></span>
                  {/if}
                </th>
              {/each}
              {#if data.remove}<th></th>{/if}
            </tr>
          </thead>
        {/if}
        <tbody bind:this={tbody}>
          {#if padTop}
            <tr class="spacer" aria-hidden="true"><td colspan={columnCount} style:height="{padTop}px"></td></tr>
          {/if}
          {#each visible as row (rowKey(row))}
            {#if 'group' in row}
              <tr class="group">
                <td colspan={columnCount}>
                  <span class="group-title">{row.group.artist || 'Unknown artist'} – {row.group.title || 'Unknown album'}</span>
                  <span class="group-length">[{formatTime(row.group.duration_ms)}]</span>
                </td>
              </tr>
            {:else}
              {@const i = row.index}
              {@const track = data.track(i)}
              {@const key = data.key(i)}
              {@const error = data.error?.(i)}
              {@const details = data.details?.(i)}
              {@const mark = deviceMark(details, engine.linked, engine.sources?.sources, engine.sources?.servers)}
              {@const song = track ? downloads.song(track) : null}
              <tr
                class="track"
                class:alt={i % 2 === 1}
                class:current={key === currentKey}
                class:unplayable={!!error}
                class:away={mark?.away}
                class:selected={picked.has(key)}
                tabindex={i === tabStop ? 0 : -1}
                data-index={i}
                onfocus={() => {
                  cursor = i;
                  // Tabbing in selects the row; a click or arrow key already has.
                  if (!pressing && !picked.has(key)) select(i);
                  pressing = false;
                }}
                aria-selected={picked.has(key)}
                onpointerdown={(e) => press(e, i)}
                onclick={(e) => release(e, i)}
                onauxclick={(e) => e.button === 1 && queueRow(i)}
                ondblclick={() => data.play(i)}
                onkeydown={(e) => e.target === e.currentTarget && onKey(e, i)}
                use:menu={() => trackMenu(engine, library, settings.current.ratings, playlists, downloads, data, view, i, undefined, goToArtist)}
              >
                {#each shown as column (column)}
                  <td class={column}>
                    {#if column === 'index' && key === currentKey}
                      <Icon name={engine.player?.status === 'playing' ? 'play' : 'pause'} size={10} />
                    {:else if column === 'rating'}
                      {#if settings.current.ratings === 'hearts'}
                        {#if details?.favourite}<span class="loved" aria-label="Loved"><Icon name="heart" size={13} solid /></span>{/if}
                      {:else if track && engine.can('library')}
                        <Stars rating={details?.rating ?? null} size={13} tabbable={false} set={(rating) => library.setRating([track], rating)} />
                      {/if}
                    {:else}
                      {cell(column, i)}
                      {#if column === 'title' && song?.kind === 'downloading'}<span class="device" title="Downloading" aria-label="Downloading"><Ring share={song.share} size={12} /></span>{:else if column === 'title' && mark && !song}<span class="device" title={mark.title} aria-label={mark.title}><Icon name="cloud" size={12} /></span>{/if}
                      {#if column === 'title' && error}<span class="reason">{error}</span>{/if}
                    {/if}
                  </td>
                {/each}
                {#if data.remove}
                  <td class="remove-cell">
                    <button
                      class="remove"
                      tabindex={i === tabStop ? 0 : -1}
                      aria-label="Remove {track ? trackTitle(track) : 'track'}"
                      onclick={(e) => {
                        e.stopPropagation();
                        data.remove?.(i);
                      }}
                    >
                      <Icon name="close" size={12} />
                    </button>
                  </td>
                {/if}
              </tr>
            {/if}
          {/each}
          {#if padBottom}
            <tr class="spacer" aria-hidden="true"><td colspan={columnCount} style:height="{padBottom}px"></td></tr>
          {/if}
        </tbody>
      </table>
    </div>
    <Scrollbar target={scroller} snaps={browsing ? snaps : undefined} label={browsing ? topLabel : undefined} />
    {#if picked.size > 1}<div class="count">{picked.size} selected</div>{/if}
  {/if}
</section>

<style>
  .tracklist {
    position: relative;
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--bg);
  }

  .scroll {
    flex: 1;
    min-height: 0;
    overflow: auto;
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

  table {
    width: 100%;
    margin: 0 auto;
    table-layout: fixed;
    border-collapse: collapse;
    user-select: none;
  }

  th,
  td {
    height: var(--row-height);
    padding: 0 var(--space-2);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    text-align: left;
    font-weight: inherit;
  }

  th:first-child,
  td:first-child {
    padding-left: var(--space-3);
  }

  thead th {
    position: sticky;
    top: 0;
    z-index: 1;
    height: 24px;
    background: var(--bg);
    box-shadow: inset 0 -1px 0 var(--border);
    font-size: 11px;
    color: var(--text-muted);
  }

  th.dragged {
    opacity: 0.5;
  }

  th.drop-target {
    box-shadow: inset 2px 0 var(--accent);
  }

  .label {
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .sort {
    width: 100%;
    padding: 0;
    border: 0;
    background: none;
    color: inherit;
    font: inherit;
    text-align: inherit;
    white-space: nowrap;
    cursor: pointer;
  }

  .sort:hover {
    color: var(--text);
  }

  .resize {
    position: absolute;
    top: 4px;
    right: 0;
    bottom: 4px;
    width: 7px;
    border-right: 1px solid var(--border);
    cursor: col-resize;
    touch-action: none;
  }

  .resize:hover {
    border-right-color: var(--accent);
  }

  /* :where keeps the stripe below hover and selected */
  :where(.tracklist:not(.breaks)) tbody tr.alt {
    background: color-mix(in srgb, var(--surface) 45%, transparent);
  }

  tbody tr.track:hover {
    background: var(--hover);
  }

  tbody tr.selected,
  tbody tr.selected:hover {
    background: var(--selected);
  }

  tr:focus-visible {
    outline: 2px solid var(--text);
    outline-offset: -2px;
  }

  tr.current td {
    color: var(--accent);
  }

  tr.current .title {
    font-weight: 600;
  }

  tr.unplayable td {
    color: var(--text-muted);
  }

  .reason {
    margin-left: var(--space-2);
    font-size: 0.88em;
    color: var(--danger);
  }

  .index,
  .duration {
    text-align: right;
    font-variant-numeric: tabular-nums;
    color: var(--text-muted);
  }

  th.index .label,
  th.duration .label {
    padding-right: 6px;
  }

  .loved {
    display: inline-flex;
    color: var(--accent);
  }

  /* On linked devices, none reachable now. */
  tr.away td {
    opacity: 0.45;
  }

  .device {
    display: inline-flex;
    margin-left: var(--space-1);
    vertical-align: -1px;
    color: var(--text-muted);
  }

  .format {
    font-size: 10px;
    font-weight: 600;
    letter-spacing: 0.04em;
    color: var(--text-muted);
  }

  .artist,
  .album {
    color: var(--text-muted);
  }

  /* Grouped: album headers right-aligned above their tracks. */
  tr.group td {
    height: calc(var(--row-height) + 6px);
    padding-top: 6px;
    padding-right: var(--space-3);
    border-bottom: 1px solid var(--border);
    text-align: right;
    font-size: 0.92em;
    color: var(--text-muted);
  }

  .group-length {
    margin-left: var(--space-2);
    font-variant-numeric: tabular-nums;
  }

  .remove-cell,
  .spacer td {
    padding: 0;
  }

  .remove {
    display: grid;
    place-items: center;
    width: 22px;
    height: 22px;
    padding: 0;
    border: 0;
    border-radius: var(--radius-sm);
    background: none;
    color: var(--text-muted);
    cursor: pointer;
    opacity: 0;
  }

  tr:hover .remove,
  tr.selected .remove,
  .remove:focus-visible {
    opacity: 1;
  }

  .remove:hover {
    color: var(--danger);
  }

  .empty {
    padding: var(--space-6) var(--space-4);
    text-align: center;
    color: var(--text-muted);
  }

  .empty p {
    margin: 0 0 var(--space-1);
  }

  .empty .button {
    margin-top: var(--space-3);
  }

  .hint {
    font-size: 0.92em;
  }

  @media (hover: none) {
    .remove {
      opacity: 1;
    }
  }
</style>
