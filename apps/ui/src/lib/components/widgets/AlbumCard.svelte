<script lang="ts">
  import type { Snippet } from 'svelte';
  import type { HTMLButtonAttributes } from 'svelte/elements';
  import { getApp } from '../../context';
  import { menu, type MenuItem } from '../../contextMenu.svelte';
  import { gesture, mapped, swipeRow } from '../../gestures';
  import type { TrackRef } from '../../protocol/TrackRef';
  import type { ViewMode } from '../../viewOptions';
  import Icon from '../Icon.svelte';
  import Artwork from '../player/Artwork.svelte';

  // An album's (or playlist's) card, wherever one shows: the album grid and artist pages. A press opens it or, in
  // Select mode, picks it (`onclick`); touch swipes queue it and a long press starts Select mode.
  let {
    title,
    line,
    hint,
    art,
    track,
    mode = 'grid',
    titles = true,
    artists = true,
    move,
    lineMoves = true,
    selecting = false,
    picked = false,
    playing = false,
    away = false,
    focused = false,
    loading = false,
    mark,
    items,
    onqueue,
    onselect,
    onpress,
    ...rest
  }: Omit<HTMLButtonAttributes, 'title' | 'onpointerdown'> & {
    title: string;
    /** Under the title: the artist, or what an artist's page says of the album. */
    line: string;
    /** Its tooltip. */
    hint?: string;
    art?: string | null;
    /** For the placeholder artwork when there is no real artwork. */
    track?: TrackRef;
    /** A cover with its title below, or a row: a name, or a cover and name. */
    mode?: ViewMode;
    titles?: boolean;
    artists?: boolean;
    /** What it opens (`album:<key>`), for its cover and title to fly to the page (`lib/motion/stage.svelte.ts`). */
    move?: string;
    /** The line flies too: it is the artist. */
    lineMoves?: boolean;
    selecting?: boolean;
    picked?: boolean;
    playing?: boolean;
    /** Dimmed: nothing can play it now. */
    away?: boolean;
    focused?: boolean;
    /** Empty lines in its place, exactly as tall: the rows are measured from cards. */
    loading?: boolean;
    /** Over the cover's corner, or at a row's end. */
    mark?: Snippet;
    items?: () => MenuItem[];
    onqueue?: (next: boolean) => void;
    onselect?: () => void;
    /** Any press, before it is a click. */
    onpress?: (e: PointerEvent) => void;
  } = $props();
  const { settings } = getApp();
  const grid = $derived(mode === 'grid');

  function press(e: PointerEvent) {
    if (selecting) return;
    if (onqueue || onselect) {
      gesture(
        e,
        mapped(settings.current.gestures, 'row'),
        { queue: () => onqueue?.(false), 'play-next': () => onqueue?.(true), select: () => onselect?.() },
        onqueue && swipeRow(e.currentTarget as HTMLElement, 'queue'),
      );
    }
    onpress?.(e);
  }
</script>

{#snippet lines()}
  {#if titles || !grid}<span class="title" data-move={move && `title:${move}`}>{loading ? '\u00a0' : title}</span>{/if}
  {#if artists || !grid}<span class="artist" data-move={move && lineMoves ? `artist:${move}` : undefined}>{loading ? '\u00a0' : line}</span>{/if}
{/snippet}

{#snippet cover()}
  {#if mode !== 'list'}
    <span class="cover" data-move={move && `cover:${move}`}><Artwork {track} art={loading ? null : art} {title} size={grid ? undefined : 40} /></span>
  {/if}
{/snippet}

{#if loading}
  <div class="card loading" class:row={!grid} class:covers={mode === 'covers'} aria-hidden="true">
    {@render cover()}
    {#if grid}{@render lines()}{:else}<span class="text">{@render lines()}</span>{/if}
  </div>
{:else}
  <button
    {...rest}
    title={hint}
    class="card"
    class:row={!grid}
    class:covers={mode === 'covers'}
    class:playing
    class:away
    class:focused={focused || picked}
    aria-pressed={picked}
    use:menu={() => items?.() ?? []}
    onpointerdown={press}
  >
    {@render cover()}
    {@render mark?.()}
    {#if selecting}
      <span class="check" class:on={picked} aria-hidden="true">
        {#if picked}<Icon name="check" size={14} />{/if}
      </span>
    {/if}
    {#if grid}{@render lines()}{:else}<span class="text">{@render lines()}</span>{/if}
  </button>
{/if}

<style>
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

  .card:disabled {
    cursor: default;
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

  .check.on {
    border-color: var(--accent);
    background: var(--accent);
  }

  .row .check {
    top: 50%;
    right: var(--space-3);
    margin-top: -11px;
  }

  .away > :global(:not(.cloud)) {
    opacity: 0.45;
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

  .card.row {
    flex-direction: row;
    align-items: center;
    gap: var(--space-3);
    height: 48px;
    padding: 0 var(--space-3);
    border-radius: 0;
    outline: 2px solid transparent;
    outline-offset: -2px;
  }

  .card.covers {
    height: 56px;
  }

  .card.row :global(.art) {
    width: 40px;
    border-radius: var(--radius-sm);
    flex: none;
  }

  .card.row:hover {
    background: var(--hover);
  }

  .text {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }

  .card:hover .cover,
  .card.row:hover {
    outline-color: var(--border);
  }

  .card.focused .cover,
  .card.row.focused {
    outline-color: var(--text-muted);
  }

  .card.playing .cover,
  .card.row.playing {
    outline-color: var(--accent);
  }

  .card:focus-visible {
    outline: none;
  }

  .card:focus-visible .cover,
  .card.row:focus-visible {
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

  .row .title,
  .row .artist {
    padding: 0;
  }

  .row .title {
    margin: 0;
  }

  .card.loading {
    cursor: default;
  }
</style>
