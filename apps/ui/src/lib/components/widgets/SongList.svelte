<script lang="ts" module>
  /** The row whose cover last flew to an album's page, per list, so it flies back there. */
  const wentFrom = new Map<string, { index: number; name: string }>();
</script>

<script lang="ts">
  import { openArtist } from '../../views.svelte';
  import { surface } from '../../motion/surface';
  import { tick, untrack, type Snippet } from 'svelte';
  import { getApp, getViewState } from '../../context';
  import { addFolder } from '../../folders';
  import { trackTitle } from '../../format';
  import { gesture, mapped, swipeRow } from '../../gestures';
  import { navTarget, scrollInto } from '../../keynav';
  import { menu, runItem } from '../../contextMenu.svelte';
  import { playTracks, queueTracks, trackMenu } from '../../menus';
  import { starsLabel, starsOf } from '../../ratings';
  import { joinPicking, type AlsoPicked, type Picking } from '../../picking';
  import { addPicked, pickedStreams } from '../../streamed';
  import type { StreamedSong } from '../../protocol/StreamedSong';
  import type { TrackRef } from '../../protocol/TrackRef';
  import { keyTarget, landed } from '../../reorder';
  import { RowDrag } from '../../rowDrag.svelte';
  import { ordered, span, toggle, type ItemAt } from '../../selection';
  import { deviceMark } from '../../devices';
  import { songInfo, songNumber } from '../../songs';
  import { scrollMemory } from '../../scrollMemory';
  import type { SongListData } from '../../sources.svelte';
  import type { ViewMode } from '../../viewOptions';
  import DragGrip from '../DragGrip.svelte';
  import Icon from '../Icon.svelte';
  import Ring from '../Ring.svelte';
  import Artwork from '../player/Artwork.svelte';
  import Scrollbar from '../Scrollbar.svelte';

  // A song view's songs (All Songs, the recents, an album or playlist page): a
  // numbered list, a list with covers, or a cover grid. Only the rows in view
  // are drawn. A press plays from that song; Select mode picks songs instead.
  let {
    data,
    mode = 'list',
    columns: wanted,
    titles = true,
    artists = true,
    inAlbum = false,
    cardSize = 150,
    selecting = $bindable(false),
    shownColumns = $bindable(),
    header,
    footer,
    also,
    openAlbum,
    onremove,
    onmove,
    memory,
  }: {
    data: SongListData;
    mode?: ViewMode;
    /** Grid columns; fits as many as the width allows if absent. */
    columns?: number;
    titles?: boolean;
    artists?: boolean;
    /** An album's page: rows show track numbers and "disc · length · format", not the artist. */
    inAlbum?: boolean;
    cardSize?: number;
    /** Select mode: presses pick songs, and a bar acts on them. */
    selecting?: boolean;
    /** The columns the grid shows now, for the view's options. */
    shownColumns?: number;
    /** Scrolls with the songs, above them (an album page's cover and toolbar). */
    header?: Snippet;
    /** Scrolls with the songs, below them: the songs are then one part of a page (an artist's), which may have none. */
    footer?: Snippet;
    /** Albums on that page, picked in the same Select mode. */
    also?: AlsoPicked;
    openAlbum?: (key: string, title: string) => void;
    /** Select mode's Delete: takes the picked rows' keys out of the list (a playlist's entries). */
    onremove?: (keys: string[]) => void;
    /** Select mode's grips, but in a grid: moves row `from` to `to`, in `data` at once (a playlist's entries). */
    onmove?: (from: number, to: number) => void;
    /** Where to keep its scroll position (and the row a cover flew from), for coming back to it. */
    memory?: string;
  } = $props();

  const { engine, library, settings, playlists, views, downloads } = getApp();
  const app = getApp();
  const goToArtist = (name: string) => openArtist(app, name);
  /** The mark of a song the album lacks, streamed from its source. */
  const onlineMark = ({ track }: StreamedSong) => {
    // A jam guest isn't told the host's sources: the search result names it.
    const name =
      engine.sources?.sources.find((s) => s.id === track.source)?.name ??
      engine.online?.songs.flatMap((s) => s.plays).find((p) => p.source === track.source)?.name ??
      track.source;
    return { title: engine.guest ? `Streams from ${name} on the host` : `Not in your library: streams from ${name}`, away: false };
  };
  const view = getViewState();
  $effect(() => data.sync?.());

  const grid = $derived(mode === 'grid');
  const GAP = $derived(grid ? 16 : 0);
  let width = $state(0);
  let viewHeight = $state(0);
  let scrollTop = $state(0);
  let cardHeight = $state(0);
  /** Where the songs start in the scroller, below the header. */
  let listTop = $state(0);
  let headerHeight = $state(0);
  let scroller = $state<HTMLElement>();
  let list = $state<HTMLElement>();

  const fit = (card: number) => Math.max(1, Math.floor((width - GAP) / (card + GAP)));
  const columns = $derived(!grid ? 1 : wanted ? Math.min(wanted, fit(80)) : fit(cardSize));
  $effect(() => {
    shownColumns = columns;
  });
  const rowHeight = $derived((cardHeight || (grid ? cardSize + 48 : 52)) + GAP);
  const count = $derived(data.count);
  const rowCount = $derived(Math.ceil(count / columns));
  // Kept within the list: above and below it there may be a header and footer taller than the view.
  const firstRow = $derived(Math.min(rowCount, Math.max(0, Math.floor((scrollTop - listTop) / rowHeight) - 2)));
  const lastRow = $derived(Math.max(firstRow, Math.min(rowCount, Math.ceil((scrollTop - listTop + viewHeight) / rowHeight) + 2)));
  const drag = new RowDrag({
    list: () => list,
    count: () => count,
    key: (i) => data.key(i),
    row: (i) => list?.children[visible.indexOf(i)] as HTMLElement | undefined,
    mids: () => {
      const height = rowHeight;
      return (i) => (i + 0.5) * height;
    },
    move,
  });
  /** The dragged row, once out of view. */
  const apart = $derived(drag.lifted !== null && drag.lifted < count && (drag.lifted < firstRow || drag.lifted >= lastRow) ? drag.lifted : null);
  const visible = $derived.by(() => {
    const indices = [];
    for (let i = firstRow * columns; i < Math.min(count, lastRow * columns); i++) indices.push(i);
    // A dragged row stays drawn when the list scrolls on: removed, it would leave the finger.
    if (apart !== null) indices[apart < firstRow ? 'unshift' : 'push'](apart);
    return indices;
  });

  // A new order or search starts at the top.
  let order: object | undefined;
  $effect(() => {
    const next = data.order;
    untrack(() => {
      if (order && next !== order && scroller) scroller.scrollTop = 0;
      order = next;
    });
  });

  $effect(() => {
    void visible;
    void width;
    void mode;
    void titles;
    void artists;
    void settings.current.density;
    void headerHeight;
    const frame = requestAnimationFrame(() => {
      // Scrolled out of view, no row is drawn: the last measure stands, or the page would change height.
      cardHeight = list?.querySelector('li')?.offsetHeight ?? cardHeight;
      // In CSS pixels like scrollTop (the scroller is its offset parent); a rect would carry the root's zoom and any move.
      listTop = list?.offsetTop ?? 0;
    });
    return () => cancelAnimationFrame(frame);
  });

  // Picked songs live in the view's browse state, as in the track list.
  const picked = $derived(view.browse.picked);
  const itemAt: ItemAt<TrackRef> = (i) => {
    const track = data.track(i);
    return track && [data.key(i), track];
  };
  $effect(() => {
    if (!selecting) untrack(() => view.browse.picked.size && (view.browse.picked = new Map()));
  });
  const movable = $derived(selecting && !grid && !!onmove);
  $effect(() => () => drag.destroy());
  $effect.pre(() => {
    if (drag.lifted !== null && (!movable || drag.stale())) untrack(() => drag.cancel());
  });
  // Rows drawn as the list scrolls under a drag make way too.
  $effect(() => {
    void visible;
    drag.place();
  });
  function move(from: number, to: number) {
    onmove?.(from, to);
    // Picks act in list order, by the row each was picked at.
    view.browse.picked = new Map([...picked].map(([key, p]) => [key, { ...p, index: landed(p.index, from, to) }]));
  }
  async function selectAll() {
    await data.load?.(0, count - 1);
    view.browse.picked = span(itemAt, 0, count - 1);
  }
  const chosen = () => ordered(picked);
  const toggleAll = () => (picked.size === count ? (view.browse.picked = new Map()) : selectAll());
  /** The picked songs that stream, for Add to library. */
  const streams = $derived(pickedStreams(data.streamed, picked));
  const picking = $derived.by(() => {
    const own: Picking = {
      count: picked.size,
      all: !!count && picked.size === count,
      tracks: chosen,
      toggleAll,
      adds: streams.length ? () => streams : undefined,
      remove: onremove && remove,
      done: () => (selecting = false),
    };
    return also ? joinPicking(own, count, also) : own;
  });
  /** Runs `act` on the picked songs, once albums' have come. */
  const withPicked = (act: (tracks: TrackRef[]) => void) =>
    void Promise.resolve(picking.tracks())
      .then(act)
      .catch((e: Error) => (engine.error = e.message));
  // Phones: select mode's bar takes the player bar's place (`NowPlayingBar`) and acts on these.
  $effect(() => {
    if (!selecting || !views.phone) return;
    views.picking = picking;
    return () => (views.picking = null);
  });

  function press(e: PointerEvent, i: number) {
    if (selecting) return;
    const queue = (next = false) => {
      const track = data.track(i);
      if (track) queueTracks(engine, [track], next);
    };
    // A long press starts Select mode with this song picked.
    const pick = () => {
      selecting = true;
      view.browse.picked = toggle(new Map(), itemAt, i);
    };
    gesture(e, mapped(settings.current.gestures, 'row'), { queue: () => queue(), 'play-next': () => queue(true), select: pick }, swipeRow(e.currentTarget as HTMLElement, 'queue'));
  }
  /** Go to album: the row's cover flies to the album's page (`lib/motion`), and back to it. */
  function goToAlbum(i: number, key: string, title: string) {
    const name = `cover:album:${key}`;
    list?.querySelector<HTMLElement>(`[data-index="${i}"] .art`)?.setAttribute('data-move', name);
    if (memory) wentFrom.set(memory, { index: i, name });
    openAlbum?.(key, title);
  }
  // Back on this list: that row's cover is where the album page's flies to.
  $effect(() => {
    void visible;
    const from = memory && wentFrom.get(memory);
    if (from) list?.querySelector<HTMLElement>(`[data-index="${from.index}"] .art`)?.setAttribute('data-move', from.name);
  });

  // Back where it was left (`scrollMemory`), once the songs are counted.
  let arrived = false;
  $effect(() => {
    if (arrived || !scroller || (!count && !footer)) return;
    arrived = true;
    const saved = memory ? scrollMemory.get(memory) : undefined;
    if (saved !== undefined) void tick().then(() => scroller && (scroller.scrollTop = scrollTop = saved));
  });
  function activate(i: number) {
    if (selecting) view.browse.picked = toggle(picked, itemAt, i);
    else if (engine.can('playback')) data.play(i);
  }

  /** Plays every song, in order or shuffled: the engine's shuffle, its first song a random one. */
  export async function playEverything(shuffle = false) {
    if (!count) return;
    try {
      await engine.send({ type: 'set_shuffle', on: shuffle });
      await data.play(shuffle ? Math.floor(Math.random() * count) : 0);
    } catch (e) {
      engine.error = (e as Error).message;
    }
  }

  // Roving focus: one row is in the tab order, the first drawn one standing in when it scrolls away.
  let cursor = $state(0);
  const tabStop = $derived(visible.includes(cursor) ? cursor : (visible[0] ?? -1));
  async function onKey(e: KeyboardEvent, i: number) {
    if (e.key === 'Escape' && selecting) {
      e.stopPropagation(); // Select mode goes first, then the view
      selecting = false;
      return;
    }
    const page = Math.max(1, Math.floor(viewHeight / rowHeight));
    const moves = movable ? keyTarget(e, i, count) : null;
    const to = moves ?? navTarget(e, i, count, columns, page);
    if (to === null || !scroller) return;
    e.preventDefault();
    const onGrip = moves !== null && !!(e.target as Element).closest('.handle');
    if (moves !== null) drag.step(i, moves);
    cursor = to;
    const top = listTop + Math.floor(to / columns) * rowHeight;
    scroller.scrollTop = scrollInto(scroller.scrollTop, scroller.clientHeight, top, top + rowHeight);
    scrollTop = scroller.scrollTop;
    await tick();
    const row = () => {
      const song = list?.querySelector<HTMLElement>(`[data-index="${to}"]`);
      return onGrip ? song?.parentElement?.querySelector<HTMLElement>('.handle') : song;
    };
    if (!row()) await new Promise(requestAnimationFrame);
    row()?.focus({ preventScroll: true });
  }

  function remove() {
    onremove?.([...picked.keys()]);
    view.browse.picked = new Map();
  }

  function addToPlaylist(e: MouseEvent) {
    const box = (e.currentTarget as HTMLElement).getBoundingClientRect();
    playlists.pick(picking, box.left, box.top - 8, e.currentTarget as HTMLElement);
  }
</script>

<!-- Busy until its first rows arrive: a screen sliding in waits for them (`lib/motion/stage.svelte.ts`). -->
<section class="song-list" class:selecting aria-busy={data.loaded === false}>
  <div
    class="scroll"
    bind:this={scroller}
    bind:clientHeight={viewHeight}
    onscroll={(e) => {
      scrollTop = (e.currentTarget as HTMLElement).scrollTop;
      if (memory && arrived) scrollMemory.set(memory, scrollTop);
    }}
  >
    <div bind:clientHeight={headerHeight}>{@render header?.()}</div>
    <ul
      class:rows={!grid}
      class:covers={mode === 'covers'}
      aria-label={data.title}
      bind:this={list}
      bind:clientWidth={width}
      style:--card="{cardSize}px"
      style:grid-template-columns="repeat({columns}, minmax(0, 1fr))"
      style:padding-top="{GAP + firstRow * rowHeight}px"
      style:padding-bottom="{GAP + (rowCount - lastRow) * rowHeight}px"
      style:gap="{GAP}px"
    >
      {#each visible as i (data.key(i))}
        {@const track = data.track(i)}
        {@const details = data.details?.(i)}
        {@const key = data.key(i)}
        {@const error = data.error?.(i)}
        <!-- A song of the album the library lacks (#376), streamed: marked with its source. -->
        {@const online = data.streamed?.(i)}
        {@const offer = data.offer?.(i)}
        {@const mark = online ? onlineMark(online) : deviceMark(details, engine.linked, engine.sources?.sources, engine.sources?.servers)}
        {@const song = track ? downloads.song(track) : null}
        <li
          class:movable
          class:offered={!!offer?.toggle}
          class:dragging={drag.lifted === i}
          class:apart={apart === i}
          style:top={apart === i ? `${i * rowHeight}px` : undefined}
        >
          {#if track}
            <button
              class="song"
              class:playing={track.id === data.currentKey}
              class:picked={picked.has(key)}
              class:unplayable={!!error}
              class:left-out={offer?.chosen === false}
              class:away={mark?.away}
              data-index={i}
              tabindex={i === tabStop ? 0 : -1}
              aria-pressed={selecting ? picked.has(key) : undefined}
              title={error ?? offer?.note}
              onfocus={() => (cursor = i)}
              onkeydown={(e) => onKey(e, i)}
              onpointerdown={(e) => press(e, i)}
              onclick={() => activate(i)}
              use:menu={() => trackMenu(engine, library, settings.current.ratings, playlists, downloads, data, view, i, openAlbum && ((key, title) => goToAlbum(i, key, title)), goToArtist)}
            >
              <span class="lead">
                {#if mode !== 'list'}
                  <Artwork {track} art={details ? details.art : undefined} title={track.album ?? ''} size={grid ? undefined : 40} />
                {:else}
                  <span class="number" class:hidden={selecting}>{songNumber(i, details, inAlbum, data.number?.(i))}</span>
                {/if}
                <!-- Over the number or cover, so the row's text stays put when Select mode starts. -->
                {#if selecting}
                  <span class="check" class:on={picked.has(key)} aria-hidden="true">
                    {#if picked.has(key)}<Icon name="check" size={14} />{/if}
                  </span>
                {/if}
              </span>
              {#if grid}
                {#if titles}<span class="title">{trackTitle(track)}</span>{/if}
                {#if artists}<span class="artist">{track.artist || 'Unknown artist'}</span>{/if}
              {:else}
                <span class="text">
                  <span class="title">{trackTitle(track)}</span>
                  {#if offer}<span class="artist">{offer.note}</span>{:else if !inAlbum}<span class="artist">{track.artist || 'Unknown artist'}</span>{/if}
                </span>
                {#if song?.kind === 'downloading'}<span class="device" title="Downloading" aria-label="Downloading"><Ring share={song.share} size={13} /></span>{:else if mark && !song}<span class="device" title={mark.title} aria-label={mark.title}><Icon name="cloud" size={13} /></span>{/if}
                {#if settings.current.ratings === 'hearts' ? details?.favourite : details?.rating}
                  <span class="marks" aria-label={settings.current.ratings === 'hearts' ? 'Loved' : starsLabel(starsOf(details?.rating))}>
                    {#if settings.current.ratings === 'hearts'}<Icon name="heart" size={12} solid />{:else}<span class="stars">{'★'.repeat(starsOf(details?.rating))}</span>{/if}
                  </span>
                {/if}
                <span class="info">{error ?? songInfo(track, details, inAlbum)}</span>
              {/if}
            </button>
            {#if offer?.toggle && !grid}
              <button
                class="button use"
                class:primary={offer.chosen}
                aria-pressed={offer.chosen}
                aria-label="Use it: {trackTitle(track)}. {offer.note}"
                tabindex={i === tabStop ? 0 : -1}
                onfocus={() => (cursor = i)}
                onkeydown={(e) => onKey(e, i)}
                onclick={offer.toggle}>Use it</button
              >
            {/if}
            {#if movable}
              <DragGrip {drag} index={i} label={trackTitle(track)} tabindex={i === tabStop ? 0 : -1} onkeydown={(e) => onKey(e, i)} />
            {/if}
          {:else}
            <div class="song loading" aria-hidden="true">
              {#if mode !== 'list'}<Artwork track={undefined} art={null} size={grid ? undefined : 40} />{/if}
            </div>
          {/if}
        </li>
      {/each}
    </ul>
    {#if count === 0 && data.loaded === false}
      <!-- Not "no songs": they haven't come yet (a guest reconnecting says so above). -->
      <div class="empty" role="status">
        <p>Loading…</p>
      </div>
    {:else if count === 0 && !footer}
      <div class="empty">
        <p>{data.empty.message}</p>
        {#if data.empty.hint}<p class="hint">{data.empty.hint}</p>{/if}
        {#if data.empty.addFolder && engine.can('library')}
          <button class="button primary" onclick={() => addFolder(engine)}>Add folder…</button>
        {/if}
      </div>
    {/if}
    {@render footer?.()}
  </div>
  <Scrollbar target={scroller} />
  {#if selecting && !views.phone}
    <div class="select-bar" transition:surface={{ enter: 'below' }} role="toolbar" aria-label="Selected songs">
      <span class="picked-count" aria-live="polite">{picking.count} selected</span>
      <button onclick={picking.toggleAll}>
        {picking.all ? 'None' : 'All'}
      </button>
      <span class="grow"></span>
      <button class="done" onclick={() => (selecting = false)}>Done</button>
      <div class="picked-actions">
        {#if engine.can('playback')}
          <button disabled={!picking.count} onclick={() => withPicked((tracks) => playTracks(engine, tracks))}>Play</button>
        {/if}
        {#if engine.can('queue')}
          <button disabled={!picking.count} onclick={() => queueTracks(engine, picking.tracks(), true)}>Queue next</button>
        {/if}
        {#if engine.canAdd}
          <button disabled={!picking.count} onclick={() => queueTracks(engine, picking.tracks())}>{engine.addLabel}</button>
        {/if}
        {#if picking.adds && engine.can('library')}
          <button onclick={() => picking.adds && addPicked(engine, picking.adds())}>Add to library</button>
        {/if}
        {#if playlists.canAdd(chosen()) || (also?.count && engine.can('library'))}
          <button aria-haspopup="menu" onclick={addToPlaylist}>Add to playlist…</button>
        {/if}
        {#each also?.count ? [] : downloads.songItems(chosen()) as item (item.label)}
          <button disabled={!picked.size} aria-haspopup={item.items ? 'menu' : undefined} onclick={(e) => (runItem(item, e), item.items || (selecting = false))}>{item.label}</button>
        {/each}
        {#if onremove}
          <button class="danger" disabled={!picked.size} title="Delete from this playlist" onclick={remove}>Delete</button>
        {/if}
      </div>
    </div>
  {/if}
</section>

<style>
  .song-list {
    position: relative;
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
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
    margin: 0;
    padding: 0 16px;
    list-style: none;
  }

  .movable,
  .offered {
    position: relative;
  }

  .dragging {
    z-index: 1;
    background: var(--surface);
  }

  /* Out of the flow, which holds the rows in view, but where its row would be. */
  .apart {
    position: absolute;
    left: 0;
    right: 0;
  }

  /* Over the room the song's button leaves, so its highlight spans the row. */
  .movable > :global(.handle) {
    position: absolute;
    inset: 0 0 0 auto;
    width: 48px;
    height: 100%;
  }

  .rows .movable .song {
    padding-right: 48px;
  }

  /* Beside the song's button, in the room it leaves. */
  .offered .use {
    position: absolute;
    top: 50%;
    right: var(--space-3);
    width: 68px;
    height: 40px;
    margin-top: -20px;
    padding: 0;
  }

  .rows .offered .song {
    padding-right: 92px;
  }

  .rows {
    position: relative;
    padding-left: 0;
    padding-right: 0;
  }

  .song {
    display: flex;
    flex-direction: column;
    width: 100%;
    padding: 0 0 var(--space-2);
    /* A border, not a box-shadow: blurred shadows are slow to repaint when WebKitGTK draws on the CPU. */
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--surface);
    color: var(--text);
    text-align: left;
    cursor: pointer;
    outline: 2px solid transparent;
    outline-offset: 1px;
  }

  .song :global(.art) {
    width: 100%;
    border-radius: var(--radius-sm) var(--radius-sm) 0 0;
  }

  .rows .song {
    flex-direction: row;
    align-items: center;
    gap: var(--space-3);
    height: 52px;
    padding: 0 var(--space-3);
    border: 0;
    border-radius: 0;
    background: none;
    outline-offset: -2px;
  }

  .covers .song {
    height: 56px;
  }

  .rows .song :global(.art) {
    width: 40px;
    border-radius: var(--radius-sm);
    flex: none;
  }

  .rows .song:hover {
    background: var(--hover);
  }

  .song:focus-visible {
    outline-color: var(--text);
  }

  .song.picked,
  .rows .song.picked:hover {
    background: var(--selected);
  }

  .song.playing .title,
  .song.playing .number {
    color: var(--accent);
    font-weight: 600;
  }

  .song.unplayable .title,
  .song.left-out .title {
    color: var(--text-muted);
  }

  /* Dimmed only when nothing can play it (a file gone, a song no source has); a streamed one plays like the rest. */
  .song.unplayable > :not(.lead) {
    opacity: 0.45;
  }

  /* On linked devices, none reachable now. */
  .song.away > :not(.lead) {
    opacity: 0.45;
  }

  .device {
    flex: none;
    display: flex;
    color: var(--text-muted);
  }

  .song {
    position: relative;
  }

  .lead {
    position: relative;
    display: grid;
    place-items: center end;
    flex: none;
    min-width: 2ch;
  }

  ul:not(.rows) .lead {
    display: block;
  }

  .number {
    text-align: right;
    font-variant-numeric: tabular-nums;
    color: var(--text-muted);
  }

  .number.hidden {
    visibility: hidden;
  }

  .check {
    position: absolute;
    top: 50%;
    right: 0;
    display: grid;
    place-items: center;
    width: 20px;
    height: 20px;
    margin-top: -10px;
    border: 1px solid var(--text-muted);
    border-radius: 50%;
    background: var(--bg);
    color: var(--accent-contrast);
  }

  .check.on {
    border-color: var(--accent);
    background: var(--accent);
  }

  /* On a cover, the check sits in its corner. */
  .covers .check,
  ul:not(.rows) .check {
    top: 4px;
    right: 4px;
    margin-top: 0;
  }

  .text {
    flex: 1;
    display: flex;
    flex-direction: column;
    min-width: 0;
  }

  .title,
  .artist,
  .info {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .title {
    margin-top: var(--space-2);
    padding: 0 var(--space-2);
    font-weight: 500;
  }

  .artist {
    padding: 0 var(--space-2);
    font-size: 0.88em;
    color: var(--text-muted);
  }

  .rows .title,
  .rows .artist {
    margin: 0;
    padding: 0;
  }

  .info {
    flex: none;
    max-width: 45%;
    font-size: 0.88em;
    font-variant-numeric: tabular-nums;
    color: var(--text-muted);
  }

  .marks {
    flex: none;
    display: flex;
    align-items: center;
    gap: var(--space-2);
    font-size: 0.88em;
    color: var(--accent);
  }

  .loading {
    min-height: calc(var(--card) + 40px);
    cursor: default;
  }

  .rows .loading {
    min-height: 0;
  }

  .empty {
    padding: var(--space-6) var(--space-4);
    text-align: center;
    color: var(--text-muted);
  }

  .empty p {
    margin: 0 0 var(--space-1);
  }

  .hint {
    font-size: 0.92em;
  }

  .select-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border-top: 1px solid var(--border);
    background: var(--surface);
    flex: none;
  }

  .select-bar button {
    height: 32px;
    padding: 0 var(--space-2);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: none;
    color: var(--text);
    cursor: pointer;
  }

  .select-bar button:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .picked-actions {
    display: contents;
  }

  .select-bar .danger {
    color: var(--danger);
  }

  .select-bar .done {
    border-color: var(--accent);
    background: var(--accent);
    color: var(--accent-contrast);
    font-weight: 600;
  }

  .picked-count {
    font-size: 0.92em;
    font-variant-numeric: tabular-nums;
  }

  .grow {
    flex: 1;
  }

  /* Done at the end of the row. */
  .select-bar .grow,
  .select-bar .done {
    order: 1;
  }
</style>
