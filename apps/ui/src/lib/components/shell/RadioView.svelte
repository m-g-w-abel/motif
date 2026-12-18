<script lang="ts">
  import { untrack } from 'svelte';
  import { getApp } from '../../context';
  import { playTracks } from '../../menus';
  import type { Station } from '../../protocol/Station';
  import { favouriteOf, favouritePath, stationLine, stationTrack } from '../../radio';
  import Icon from '../Icon.svelte';

  // The Radio view: internet radio stations to search and play, and the favourites kept in the library.
  const { engine } = getApp();

  let text = $state('');
  let favourites = $state.raw<Station[]>([]);
  let found = $state.raw<Station[]>([]);
  let error = $state('');
  let busy = $state(true);

  // Only the latest search's answer is shown; typing waits a moment.
  let asked = 0;
  $effect(() => {
    // Asks again once connected.
    if (engine.status !== 'open') return;
    const search = text.trim();
    const ask = ++asked;
    busy = true;
    const timer = setTimeout(
      () =>
        engine
          .query({ type: 'stations', search })
          .then((r) => {
            if (ask !== asked || r.type !== 'stations') return;
            [favourites, found, error] = [r.favourites, r.found, ''];
          })
          .catch((e: Error) => ask === asked && (error = e.message))
          .finally(() => ask === asked && (busy = false)),
      untrack(() => (found.length || favourites.length ? 300 : 0)),
    );
    return () => clearTimeout(timer);
  });

  const isFavourite = (s: Station) => favourites.some((f) => f.id === s.id);
  const canFavourite = $derived(engine.can('library'));

  function toggle(s: Station) {
    const now = isFavourite(s);
    favourites = now ? favourites.filter((f) => f.id !== s.id) : [...favourites, s].sort((a, b) => a.name.localeCompare(b.name));
    engine
      .query(now ? { type: 'remove_streamed', paths: [favouritePath(s)] } : { type: 'add_streamed', songs: [favouriteOf(s)] })
      .catch((e: Error) => (engine.error = e.message));
  }

  const canPlay = $derived(engine.can('playback'));
  const play = (s: Station) => playTracks(engine, [stationTrack(s)]);
  const playing = (s: Station) => engine.current?.track.source === 'radio' && engine.current.track.id === s.id;
  // A favourite listed above is not listed again below.
  const others = $derived(found.filter((s) => !isFavourite(s)));
</script>

{#snippet row(s: Station)}
  <li>
    <button class="station" disabled={!canPlay} onclick={() => play(s)} aria-label="Play {s.name}">
      <span class="cover"><Icon name={playing(s) ? 'volume' : 'radio'} size={18} /></span>
      <span class="lines">
        <span class="title">{s.name}</span>
        <span class="line">{stationLine(s)}</span>
      </span>
    </button>
    {#if canFavourite}
      <button
        class="icon-button"
        class:on={isFavourite(s)}
        aria-pressed={isFavourite(s)}
        aria-label={isFavourite(s) ? `Remove ${s.name} from favourites` : `Add ${s.name} to favourites`}
        title={isFavourite(s) ? 'Remove from favourites' : 'Add to favourites'}
        onclick={() => toggle(s)}
      >
        <Icon name="heart" size={18} solid={isFavourite(s)} />
      </button>
    {/if}
  </li>
{/snippet}

<div class="radio">
  <label class="field">
    <Icon name="search" size={20} />
    <input type="search" placeholder="Search stations" aria-label="Search internet radio stations" autocomplete="off" bind:value={text} />
  </label>
  {#if error}<p class="empty error" role="alert">{error}</p>{/if}
  {#if favourites.length}
    <h2>Favourites</h2>
    <ul class="stations">{#each favourites as s (s.id)}{@render row(s)}{/each}</ul>
  {/if}
  {#if others.length}
    <h2>{text.trim() ? 'Stations' : 'Popular stations'}</h2>
    <ul class="stations">{#each others as s (s.id)}{@render row(s)}{/each}</ul>
  {:else if !busy && !error && !favourites.length}
    <p class="empty">No station found{text.trim() ? ` for “${text.trim()}”` : ''}.</p>
  {/if}
</div>

<style>
  .radio {
    padding: 0 var(--space-3) var(--space-3);
  }

  .field {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    height: 48px;
    padding: 0 var(--space-3);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--surface-2);
    color: var(--text-muted);
  }

  .field input {
    flex: 1;
    min-width: 0;
    border: 0;
    outline: 0;
    background: none;
    color: var(--text);
    font: inherit;
    font-size: 1.15em;
  }

  .field input::-webkit-search-cancel-button {
    display: none;
  }

  h2 {
    margin: var(--space-4) 0 var(--space-1);
    font-size: 0.88em;
    font-weight: 600;
    color: var(--text-muted);
  }

  .stations {
    margin: 0;
    padding: 0;
    list-style: none;
  }

  .stations li {
    display: flex;
    align-items: center;
  }

  .station {
    display: flex;
    flex: 1;
    align-items: center;
    gap: var(--space-3);
    min-width: 0;
    padding: var(--space-2) 0;
    border: 0;
    background: none;
    color: var(--text);
    text-align: left;
    cursor: pointer;
  }

  .station:disabled {
    cursor: default;
  }

  .station:hover:not(:disabled) .title {
    text-decoration: underline;
  }

  .cover {
    display: grid;
    place-items: center;
    width: 40px;
    height: 40px;
    border-radius: var(--radius-sm);
    background: var(--surface-2);
    color: var(--text-muted);
    flex: none;
  }

  .lines {
    display: flex;
    flex: 1;
    flex-direction: column;
    min-width: 0;
  }

  .title,
  .line {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .title {
    font-weight: 500;
  }

  .line {
    color: var(--text-muted);
    font-size: 0.88em;
  }

  .on {
    color: var(--accent);
  }

  .empty {
    padding: var(--space-4) 0;
    color: var(--text-muted);
  }

  .error {
    color: var(--danger);
  }
</style>
