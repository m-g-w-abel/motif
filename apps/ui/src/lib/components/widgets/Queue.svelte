<script lang="ts">
  import { openArtist } from '../../views.svelte';
  import { tick } from 'svelte';
  import { getApp } from '../../context';
  import { menu } from '../../contextMenu.svelte';
  import { formatTime, trackTitle } from '../../format';
  import { addedBy } from '../../jam';
  import { gesture, mapped, swipeRow } from '../../gestures';
  import { queueMenu } from '../../menus';
  import type { QueueItem } from '../../protocol/QueueItem';
  import { moveItem } from '../../reorder';
  import Icon from '../Icon.svelte';
  import Artwork from '../player/Artwork.svelte';
  import ReorderList from '../ReorderList.svelte';
  import { measure } from '../../motion/change';
  import { DURATION } from '../../motion/transition';
  import Scrollbar from '../Scrollbar.svelte';

  /**
   * Collapsible queues show a header that folds the list away. `nowPlaying`
   * (the phone sheet) starts with the playing track under the album's name,
   * rows with covers, and leaves the scrolling to the page.
   */
  let { collapsible = false, nowPlaying = false }: { collapsible?: boolean; nowPlaying?: boolean } = $props();

  /** A list context shows this many upcoming tracks until Show all; an album shows all of its own. */
  const PREVIEW = 10;

  const { engine, settings, downloads } = getApp();
  const app = getApp();
  const goToArtist = (name: string) => openArtist(app, name);
  const queue = $derived(engine.queue);
  // Who added each entry during a jam; the host's own entries have no name.
  const added = $derived(addedBy(engine.jamRules?.added));
  // Guests' adds waiting for the host's approval: all of them for the host, a guest's own for that guest.
  const waiting = $derived(engine.jamRules?.pending ?? []);
  const context = $derived(engine.player?.context ?? null);
  // shortcut: a context longer than the engine's window (200) only shows what the window holds; ask for more when someone needs it.
  const upcoming = $derived.by(() => {
    if (context?.next == null) return [];
    return engine.context.items.slice(Math.max(0, context.next - engine.context.offset));
  });
  let showAll = $state(false);
  const fromContext = $derived(context?.kind === 'album' || showAll ? upcoming : upcoming.slice(0, PREVIEW));
  const contextLeft = $derived(context?.next == null ? 0 : context.len - context.next);
  const remainingMs = $derived(
    [...queue, ...upcoming].reduce((n, item) => n + (item.track.duration_ms ?? 0), 0),
  );
  // Time is only known for the entries the client has.
  const meta = $derived(
    `${queue.length + contextLeft} tracks` + (upcoming.length === contextLeft ? ` · ${formatTime(remainingMs)} left` : ''),
  );

  const KEY = 'queue.collapsed';
  let collapsed = $state(load());
  let scroller = $state<HTMLElement>();

  function load(): boolean {
    try {
      return localStorage.getItem(KEY) === 'true';
    } catch {
      return false;
    }
  }

  function toggle() {
    collapsed = !collapsed;
    try {
      localStorage.setItem(KEY, String(collapsed));
    } catch {
      // Just won't persist.
    }
  }

  // Rows that move when another comes or goes (removed, played, dropped elsewhere) slide into place, new ones fade in (`flip`).
  // The engine confirming an order already shown (a reorder's reply) changes nothing, so it doesn't restart the rows mid-slide.
  let root = $state<HTMLElement>();
  let order = '';
  const shownOrder = () => [...queue, ...fromContext].map((item) => item.id).join();
  $effect.pre(() => {
    const next = shownOrder();
    if (next === order) return;
    order = next;
    if (!root) return;
    const then = measure(root, { leaves: false });
    void tick().then(() => then().play(1));
  });

  function move(from: number, to: number) {
    if (!engine.can('queue')) return;
    const item = queue[from];
    // Moved here at once so the dropped row doesn't jump back until the engine replies.
    engine.queue = moveItem(queue, from, to);
    order = shownOrder(); // ReorderList slides the rows of its own moves.
    engine.run({ type: 'move_item', item_id: item.id, to });
  }

  /** Whether this device may take `item` out of the queue: any, or as a jam guest its own. */
  const removable = (item: QueueItem) => engine.can('queue') || engine.owns(item.id);

  function remove(item: QueueItem) {
    if (engine.guest) void engine.jam({ type: 'remove_own', item_id: item.id });
    else engine.run({ type: 'remove_item', item_id: item.id });
  }

  function keydown(e: KeyboardEvent, item: QueueItem, queued: boolean) {
    if (queued && removable(item) && (e.key === 'Delete' || e.key === 'Backspace')) {
      e.preventDefault();
      remove(item);
    }
  }

  const open = $derived(!collapsible || !collapsed);
</script>

{#snippet entry(item: QueueItem, queued: boolean)}
  <!-- Touch swipes only; keys have Delete on the row's button. -->
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class="entry"
    data-move="row:{item.id}"
    onpointerdown={queued && removable(item)
      ? (e) =>
          gesture(
            e,
            mapped(settings.current.gestures, 'queued'),
            // Once the row has slid out: removing it sooner drops it mid-slide.
            { remove: () => setTimeout(() => remove(item), DURATION) },
            // The whole row goes, its drag handle too.
            swipeRow((e.currentTarget as HTMLElement).closest('li') ?? (e.currentTarget as HTMLElement), 'remove'),
          )
      : undefined}
    class:failed={item.error} class:current={nowPlaying && item.id === engine.current?.id}>
    <button
      class="play"
      title={item.error ?? undefined}
      onclick={() => engine.run({ type: 'play_item', item_id: item.id })}
      onkeydown={(e) => keydown(e, item, queued)}
      use:menu={() => queueMenu(engine, downloads, item, queued, goToArtist)}
    >
      {#if nowPlaying}
        <Artwork track={item.track} size={48} />
        <span class="lines">
          <span class="name">{trackTitle(item.track)}</span>
          <span class="artist">
            {[item.track.artist, item.track.duration_ms == null ? '' : formatTime(item.track.duration_ms), added.get(item.id)].filter(Boolean).join(' · ')}
          </span>
        </span>
      {:else}
        <span class="name">{trackTitle(item.track)}</span>
        {#if item.track.artist}<span class="artist">{item.track.artist}</span>{/if}
        {#if added.has(item.id)}<span class="by" title="Added by {added.get(item.id)}">{added.get(item.id)}</span>{/if}
        <span class="time">{item.track.duration_ms == null ? '' : formatTime(item.track.duration_ms)}</span>
      {/if}
    </button>
    {#if queued && removable(item) && !nowPlaying}
      <button
        class="remove"
        aria-label="Remove {trackTitle(item.track)} from the queue"
        title="Remove from queue"
        onclick={() => remove(item)}
      >
        <Icon name="close" size={12} />
      </button>
    {/if}
  </div>
{/snippet}

<section bind:this={root} class="queue" class:open class:now-playing={nowPlaying}>
  {#if !nowPlaying}
  <header>
    {#if collapsible}
      <button class="toggle" aria-expanded={open} onclick={toggle}>
        <Icon name={open ? 'chevron-down' : 'chevron-up'} size={14} />
        <span class="title">Up next</span>
        <span class="meta">{meta}</span>
      </button>
    {:else}
      <span class="title">Up next</span>
      <span class="meta">{meta}</span>
    {/if}
  </header>
  {/if}
  {#if open}
    <div class="body">
      <div class="list custom-scrollbar" bind:this={scroller}>
        {#if nowPlaying && engine.current}
          <h2>{context?.label ?? engine.current.track.album ?? 'Now playing'}</h2>
          <div class="row">{@render entry(engine.current, false)}</div>
        {/if}
        {#if queue.length}
          <div class="heading">
            <h3>Next in queue</h3>
            {#if engine.can('queue')}<button class="link" onclick={() => engine.run({ type: 'clear_queue' })}>Clear</button>{/if}
          </div>
          <ReorderList items={queue} label="Queue" key={(item) => String(item.id)} onmove={move} locked={!engine.can('queue')}>
            {#snippet row(item)}{@render entry(item, true)}{/snippet}
          </ReorderList>
        {/if}
        {#if waiting.length}
          <!-- Placed round-robin once allowed; until then after the queue, where the host decides on them. -->
          <div class="heading"><h3>{engine.guest ? 'Waiting for the host' : 'Waiting for you to allow'}</h3></div>
          <ul class="waiting" aria-label={engine.guest ? 'Your songs waiting for the host' : 'Songs guests want to add'}>
            {#each waiting as add (add.id)}
              <li>
                <span class="name" title={add.tracks.map(trackTitle).join(', ')}>{add.tracks.map(trackTitle).join(', ')}</span>
                {#if engine.guest}
                  <button class="link" onclick={() => engine.jam({ type: 'withdraw', pending: add.id })}>Withdraw</button>
                {:else}
                  <span class="by" title="Added by {add.name}">{add.name}</span>
                  <button class="button primary small" onclick={() => engine.jam({ type: 'approve', pending: add.id })}>Allow</button>
                  <button class="button small" onclick={() => engine.jam({ type: 'deny', pending: add.id })}>Deny</button>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
        {#if fromContext.length}
          <!-- In the phone sheet the album's tracks follow the playing one under its heading. -->
          <div class="heading" class:hidden={nowPlaying && !queue.length}>
            <h3>Next from {context?.label ?? (context?.kind === 'album' ? 'this album' : 'this list')}</h3>
          </div>
          <ol aria-label="Next from {context?.label ?? 'the list'}">
            {#each fromContext as item (item.id)}
              <li>{@render entry(item, false)}</li>
            {/each}
          </ol>
          {#if fromContext.length < upcoming.length}
            <button class="link more" onclick={() => (showAll = true)}>Show all</button>
          {/if}
        {/if}
        {#if !queue.length && !fromContext.length && !waiting.length}
          <p class="empty">{engine.guest ? 'Nothing up next. Search or browse to add songs.' : 'Nothing up next. Double-click a track in the library to play it.'}</p>
        {/if}
      </div>
      <Scrollbar target={scroller} />
    </div>
  {/if}
</section>

<style>
  .queue {
    display: flex;
    flex-direction: column;
    min-height: 0;
    background: var(--bg);
  }

  .queue.open {
    height: 100%;
  }

  header {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    height: 32px;
    padding: 0 var(--space-3);
    border-bottom: 1px solid var(--border);
    flex: none;
  }

  .toggle {
    flex: 1;
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    height: 100%;
    padding: 0;
    border: 0;
    background: none;
    text-align: left;
    cursor: pointer;
  }

  .title,
  h3 {
    margin: 0;
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.06em;
    text-transform: uppercase;
  }

  h3 {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--text-muted);
  }

  .meta {
    flex: 1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 0.9em;
    color: var(--text-muted);
  }

  .body {
    position: relative;
    flex: 1;
    min-height: 0;
    display: flex;
  }

  .list {
    flex: 1;
    min-width: 0;
    overflow-y: auto;
    padding: 0 var(--space-3) var(--space-3);
  }

  .heading {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-3) 0 var(--space-1);
  }

  ol {
    margin: 0;
    padding: 0;
    list-style: none;
  }

  /* Context rows line up with queue rows, which have a drag handle. */
  ol > li {
    padding-left: calc(18px + var(--space-1));
  }

  .entry {
    flex: 1;
    /* A sideways swipe removes a queued row. */
    touch-action: pan-y;
    min-width: 0;
    display: flex;
    align-items: center;
  }

  .play {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
    height: 28px;
    padding: 0 var(--space-1);
    border: 0;
    border-radius: var(--radius-sm);
    background: none;
    text-align: left;
    cursor: pointer;
    line-height: 28px;
  }

  .play:hover {
    background: var(--hover);
  }

  .name {
    flex: 0 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .artist {
    flex: 1 1 0;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 0.9em;
    color: var(--text-muted);
  }

  .waiting {
    margin: 0;
    padding: 0 var(--space-3);
    list-style: none;
  }

  .waiting li {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-height: 36px;
    color: var(--text-muted);
  }

  .waiting .small {
    flex: none;
    height: 26px;
    padding: 0 var(--space-2);
    font-size: 0.85em;
  }

  .waiting .name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .by {
    flex: 0 1 auto;
    max-width: 8em;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    padding: 0 var(--space-2);
    border-radius: 999px;
    background: var(--hover);
    font-size: 0.8em;
    line-height: 1.8;
  }

  .time {
    margin-left: auto;
    flex: none;
    font-size: 0.9em;
    font-variant-numeric: tabular-nums;
    color: var(--text-muted);
  }

  .failed .name {
    color: var(--text-muted);
    text-decoration: line-through;
  }

  .remove {
    flex: none;
    display: grid;
    place-items: center;
    width: 24px;
    height: 24px;
    padding: 0;
    border: 0;
    background: none;
    color: var(--text-muted);
    cursor: pointer;
  }

  .remove:hover,
  .link:hover {
    color: var(--text);
  }

  .link {
    padding: 0;
    border: 0;
    background: none;
    font-size: 0.9em;
    color: var(--text-muted);
    cursor: pointer;
  }

  .more {
    margin: var(--space-2) 0 0 calc(18px + var(--space-2));
  }

  .empty {
    margin: var(--space-4) 0;
    color: var(--text-muted);
  }

  .hidden {
    display: none;
  }

  /* The phone sheet: roomy rows with covers, handles on the right, long names wrapping. */
  .now-playing .list {
    padding: 0 0 var(--space-6);
  }

  .now-playing h2 {
    margin: var(--space-2) var(--space-4) var(--space-3);
    font-size: 1.4em;
    font-weight: 700;
  }

  .now-playing .heading {
    padding: var(--space-4) var(--space-4) var(--space-1);
  }

  .now-playing ol > li {
    padding-left: 0;
  }

  .now-playing :global(li:has(> .handle)) {
    padding-right: var(--space-3);
  }

  .now-playing :global(li > .handle) {
    order: 1;
    width: 40px;
    height: 48px;
  }

  .now-playing .play {
    align-items: center;
    gap: var(--space-3);
    min-height: 64px;
    height: auto;
    padding: var(--space-2) var(--space-4);
    border-radius: 0;
    line-height: 1.3;
  }

  .now-playing .entry.current {
    background: var(--hover);
  }

  .lines {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }

  .now-playing .name {
    font-weight: 600;
  }

  .now-playing :is(.name, .artist) {
    flex: none;
    white-space: normal;
    overflow-wrap: anywhere;
  }
</style>
