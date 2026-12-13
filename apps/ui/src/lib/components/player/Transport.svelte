<script lang="ts">
  import { getApp } from '../../context';
  import Icon from '../Icon.svelte';
  import { listenAlong, pausesHere } from '../../listenAlong.svelte';

  /** Previous / play-pause / next; `compact` is play-pause alone. */
  let { compact = false, size = 20 }: { compact?: boolean; size?: number } = $props();

  const { engine } = getApp();
  // Listening along without the host's leave to pause the jam: play/pause acts on this device only.
  const here = $derived(pausesHere(engine.guest, listenAlong.state, !!engine.jamRules?.options.guest_transport));
  const pausedHere = $derived(listenAlong.state?.status.type === 'along' && listenAlong.state.status.sync === 'paused_here');
  const playing = $derived(engine.player?.status === 'playing' && !(here && pausedHere));
  /** Playing, but not heard yet (a stream opening): a ring turns around Play. */
  const loading = $derived(playing && !!engine.player?.loading);
  /** Stopped on a song whose device couldn't be reached: play becomes Retry. */
  const retry = $derived(!!engine.player?.unreachable?.stopped);
  // A jam guest: play, pause and next only where the host allows them, and a vote to skip where that's on.
  const options = $derived(engine.guest ? engine.jamRules?.options : null);
  const controls = $derived(engine.can('playback') || !!options?.guest_transport || here);
  const skip = $derived(engine.jamRules?.skip);
  const current = $derived(engine.current?.id);
  const votes = $derived(skip && skip.item === current ? `${skip.votes}/${skip.needed}` : '');
</script>

{#snippet vote()}
  <button class="icon-button vote" aria-label="Vote to skip{votes ? ` (${votes} votes)` : ''}" title="Vote to skip" disabled={current == null} onclick={() => current != null && engine.jam({ type: 'vote_skip', item_id: current })}>
    <Icon name="next" {size} />{#if votes}<span class="votes">{votes}</span>{/if}
  </button>
{/snippet}

<!-- Hidden on devices that may only look (View only). -->
{#if controls || (options?.vote_skip && !compact)}
<div class="transport" class:guest={engine.guest} style:--size="{size}px">
  {#if !controls}
    {@render vote()}
  {:else}
  {#if !compact && engine.guest}
    <!-- A guest has no Previous: its place stays, so Play sits where it always does. -->
    <span class="icon-button placeholder" aria-hidden="true"></span>
  {:else if !compact}
    <button class="icon-button" aria-label="Previous" onclick={() => engine.run({ type: 'previous' })}>
      <Icon name="previous" {size} />
    </button>
  {/if}
  <button
    class="icon-button play"
    data-move="play:now"
    data-fit="even"
    aria-label={retry ? 'Retry' : playing ? 'Pause' : 'Play'}
    aria-busy={loading}
    title={retry ? 'Retry' : undefined}
    disabled={!engine.current && !engine.queue.length && !engine.context.items.length}
    onclick={() => (here ? void listenAlong.pauseHere(playing).catch(() => {}) : engine.run({ type: retry ? 'retry' : 'toggle_playback' }))}
  >
    <Icon name={retry ? 'retry' : playing ? 'pause' : 'play'} size={size * (retry ? 1.1 : 1.35)} />
    {#if loading}<span class="loading" aria-hidden="true"></span>{/if}
  </button>
  {#if !compact && here && options?.vote_skip}
    {@render vote()}
  {:else if !compact && here}
    <span class="icon-button placeholder" aria-hidden="true"></span>
  {:else if !compact}
    <button class="icon-button" aria-label="Next" onclick={() => engine.run({ type: 'next' })}>
      <Icon name="next" {size} />
    </button>
  {/if}
  {/if}
</div>
{/if}

<style>
  .transport {
    display: flex;
    align-items: center;
    gap: 2px;
  }

  /* A guest has no shuffle or repeat beside it (the phone sheet's row spreads them to the edges): centred. */
  .transport.guest {
    margin-inline: auto;
  }

  .placeholder {
    visibility: hidden;
  }

  .vote {
    width: auto;
    min-width: calc(var(--size) * 1.7);
    gap: 4px;
    padding: 0 6px;
  }

  .votes {
    font-size: 0.8em;
    font-variant-numeric: tabular-nums;
  }

  .icon-button {
    width: calc(var(--size) * 1.7);
    height: calc(var(--size) * 1.7);
    color: var(--text);
  }

  /* Play is marked by size alone, not a filled box. */
  .play {
    position: relative;
    width: calc(var(--size) * 2);
    height: calc(var(--size) * 2);
  }

  /* Only while a song opens (seconds at most), in steps: few repaints. Shown
     after 300 ms, so a local file's instant start doesn't flash it. */
  .loading {
    position: absolute;
    inset: 1px;
    border: 2px solid transparent;
    border-top-color: var(--accent);
    border-radius: 50%;
    opacity: 0;
    pointer-events: none;
    animation:
      loading-in 150ms 300ms forwards,
      loading-turn 1s steps(12) infinite;
  }

  @keyframes loading-in {
    to {
      opacity: 1;
    }
  }

  @keyframes loading-turn {
    to {
      transform: rotate(1turn);
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .loading {
      animation: loading-in 150ms 300ms forwards;
    }
  }

  .icon-button:hover:not(:disabled) {
    background: none;
    color: var(--accent);
  }
</style>
