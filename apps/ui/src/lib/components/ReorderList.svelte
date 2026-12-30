<script lang="ts" generics="T">
  import type { Snippet } from 'svelte';
  import { tick, untrack } from 'svelte';
  import { rootZoom } from '../motion/mover';
  import { keyTarget } from '../reorder';
  import { RowDrag } from '../rowDrag.svelte';
  import DragGrip from './DragGrip.svelte';

  // Rows are dragged by their handle (`RowDrag`). Alt+Up/Down on anything in a
  // row moves it too. `onmove` gets the new order.
  let {
    items,
    label,
    key,
    row,
    onmove,
    locked = false,
  }: {
    items: T[];
    label: string;
    key?: (item: T) => string;
    row: Snippet<[T, number]>;
    onmove: (from: number, to: number) => void;
    /** No handles: this device may not reorder (a jam guest, View only). */
    locked?: boolean;
  } = $props();

  let list = $state<HTMLElement>();
  const rowAt = (i: number) => list?.children[i] as HTMLElement | undefined;

  const drag = new RowDrag({
    list: () => list,
    count: () => items.length,
    key: (i) => (key ? key(items[i]) : ''),
    row: rowAt,
    // Measured, as rows can differ in height (long names wrap).
    mids: () => {
      const z = rootZoom();
      const top = list!.getBoundingClientRect().top;
      const mids = [...list!.children].map((el) => {
        const r = el.getBoundingClientRect();
        return (r.top + r.height / 2 - top) / z;
      });
      return (i) => mids[i];
    },
    move: (from, to) => onmove(from, to),
  });
  $effect(() => () => drag.destroy());

  // The list changed under the finger (a song ended, another device removed one): dropping there would move another row.
  $effect.pre(() => {
    if (drag.lifted !== null && (locked || drag.stale())) untrack(() => drag.cancel());
  });

  async function keydown(e: KeyboardEvent, from: number) {
    const to = keyTarget(e, from, items.length);
    if (to === null) return;
    e.preventDefault();
    drag.step(from, to);
    await tick();
    rowAt(to)?.querySelector<HTMLElement>('.handle')?.focus();
  }
</script>

<ol bind:this={list} aria-label={label}>
  {#each items as item, i (key ? key(item) : i)}
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <li class:dragging={drag.lifted === i} data-enter="fade" onkeydown={(e) => keydown(e, i)}>
      {#if !locked}<DragGrip {drag} index={i} label="{label} item {i + 1}" />{/if}
      {@render row(item, i)}
    </li>
  {/each}
</ol>

<style>
  ol {
    margin: 0;
    padding: 0;
    list-style: none;
  }

  li {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }

  li.dragging {
    position: relative;
    z-index: 1;
    background: var(--surface);
  }
</style>
