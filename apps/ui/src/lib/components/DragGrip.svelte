<script lang="ts">
  import type { RowDrag } from '../rowDrag.svelte';
  import Icon from './Icon.svelte';

  /** The handle a row is dragged by; Alt+Up and Alt+Down are its list's to handle. */
  let {
    drag,
    index,
    label,
    tabindex,
    onkeydown,
  }: { drag: RowDrag; index: number; label: string; tabindex?: number; onkeydown?: (e: KeyboardEvent) => void } = $props();
</script>

<button
  class="handle"
  class:held={drag.lifted === index}
  {tabindex}
  {onkeydown}
  aria-label="Reorder {label}: drag, or Alt+Up and Alt+Down"
  title="Drag to reorder (Alt+↑/↓)"
  onpointerdown={(e) => drag.start(e, index)}
>
  <Icon name="grip" size={14} />
</button>

<style>
  .handle {
    flex: none;
    display: grid;
    place-items: center;
    width: 18px;
    height: 24px;
    padding: 0;
    border: 0;
    background: none;
    color: var(--text-muted);
    cursor: grab;
    touch-action: none;
  }

  .held {
    cursor: grabbing;
  }
</style>
