<script lang="ts">
  import { nextRating, STARS, starsLabel, starsOf } from '../ratings';
  import Icon from './Icon.svelte';

  /**
   * Five stars, filled up to the rating and open after it; pressing one rates that many, pressing the one the
   * rating already shows clears it. `tabbable` off (table rows) leaves them out of the tab order.
   */
  let { rating, size = 18, tabbable = true, set }: { rating: number | null; size?: number; tabbable?: boolean; set: (rating: number | null) => void } = $props();
  const shown = $derived(starsOf(rating));
</script>

<div class="stars" role="group" aria-label="Rating">
  {#each { length: STARS } as _, i (i)}
    {@const n = i + 1}
    <!-- A press here is not the row's: it neither selects it nor plays it. -->
    <button
      class="star"
      class:on={n <= shown}
      aria-pressed={n === shown}
      aria-label={starsLabel(n)}
      title={starsLabel(n)}
      tabindex={tabbable ? 0 : -1}
      onpointerdown={(e) => e.stopPropagation()}
      ondblclick={(e) => e.stopPropagation()}
      onclick={(e) => {
        e.stopPropagation();
        set(nextRating(rating, n));
      }}
    >
      <Icon name="star" {size} />
    </button>
  {/each}
</div>

<style>
  .stars {
    display: inline-flex;
    flex: none;
    color: var(--accent);
  }

  .star {
    display: grid;
    place-items: center;
    padding: 1px;
    border: 0;
    background: none;
    color: inherit;
    cursor: pointer;
  }

  .star :global(svg) {
    display: block;
    opacity: 0.3;
  }

  .on :global(svg) {
    opacity: 1;
  }

  .star:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: -1px;
  }
</style>
