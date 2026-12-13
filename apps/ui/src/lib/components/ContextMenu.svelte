<script lang="ts">
  import { contextMenu } from '../contextMenu.svelte';
  import { surface } from '../motion/surface';

  // A centred one fades in, as a view's ⋮ sheet does; the rest show at once.
  const appear = (node: HTMLElement) => (contextMenu.centred ? surface(node, { enter: 'fade' }) : { duration: 0 });

  // Clamps the menu into the window, opening upwards from `y` when it doesn't
  // fit below (a centred one on a phone sits where its CSS puts it), and puts
  // the focus on its first item.
  function place(node: HTMLElement) {
    if (contextMenu.centred && matchMedia('(max-width: 700px)').matches) {
      node.querySelector('button')?.focus();
      return;
    }
    const height = node.offsetHeight;
    const top = contextMenu.y + height > innerHeight ? contextMenu.y - height : contextMenu.y;
    node.style.left = `${Math.max(0, Math.min(contextMenu.x, innerWidth - node.offsetWidth))}px`;
    node.style.top = `${Math.max(0, Math.min(top, innerHeight - height))}px`;
    node.querySelector('button')?.focus();
  }

  function onKey(e: KeyboardEvent) {
    if (!contextMenu.items.length) return;
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation(); // Settings and the sheet also close on Esc
      contextMenu.close(true);
    }
  }

  function onMenuKey(e: KeyboardEvent) {
    const buttons = [...(e.currentTarget as HTMLElement).querySelectorAll('button')];
    const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key as 'ArrowDown'];
    if (step) buttons[(at + step + buttons.length) % buttons.length]?.focus();
    else if (e.key === 'Home') buttons[0]?.focus();
    else if (e.key === 'End') buttons.at(-1)?.focus();
    else if (e.key === 'Tab') contextMenu.close();
    else return;
    e.preventDefault();
  }
</script>

<svelte:window
  onkeydowncapture={onKey}
  onpointerdowncapture={(e) => !(e.target as Element).closest?.('.context-menu, .scrim') && contextMenu.close()}
  onblur={() => contextMenu.close()}
/>

{#if contextMenu.items.length}
  <!-- Keyed by position (and centring) so a second right-click re-places the menu. -->
  <!-- On phones, a tap beside a centred one only closes it: the scrim takes the tap, so nothing under it gets it. -->
  {#if contextMenu.centred}<button class="scrim" tabindex="-1" aria-label="Close" onclick={() => contextMenu.close(true)} in:surface|global={{ enter: 'fade' }}></button>{/if}
  {#key `${contextMenu.x},${contextMenu.y},${contextMenu.centred}`}
    <div class="context-menu" class:centred={contextMenu.centred} role="menu" tabindex="-1" use:place in:appear|global onkeydown={onMenuKey}>
      <!-- By position: playlists in an Add to playlist menu may share a name. -->
      {#each contextMenu.items as item, i (i)}
        {#if item.note}
          <p class="note" role="none">{item.label}</p>
        {:else}
        <button
          role={item.checked === undefined ? 'menuitem' : 'menuitemcheckbox'}
          aria-checked={item.checked}
          onclick={() => {
            contextMenu.close(true);
            item.run();
          }}
        >
          {item.checked === undefined ? '' : item.checked ? '✓ ' : '\u2003 '}{item.label}
        </button>
        {/if}
      {/each}
    </div>
  {/key}
{/if}

<style>
  .context-menu {
    position: fixed;
    z-index: 47;
    min-width: 180px;
    padding: var(--space-1) 0;
    border: 1px solid var(--border);
    border-radius: var(--radius-lg);
    background: var(--surface);
    box-shadow: var(--shadow);
  }

  .context-menu button {
    display: block;
    width: 100%;
    padding: var(--space-2) var(--space-3);
    border: 0;
    background: none;
    text-align: left;
    cursor: pointer;
  }

  .note {
    max-width: 320px;
    margin: 0;
    padding: var(--space-2) var(--space-3) var(--space-1);
    color: var(--text-muted);
    font-size: 0.85em;
  }

  .context-menu button:hover,
  .context-menu button:focus-visible {
    background: var(--hover);
  }

  .scrim {
    display: none;
    padding: 0;
    border: 0;
    cursor: default;
  }

  /* Phones: a centred one is a modal in the middle of the screen, as a view's ⋮ sheet is (ViewOptionsSheet). */
  @media (max-width: 700px) {
    .scrim {
      display: block;
      position: fixed;
      inset: 0;
      z-index: 46;
      background: rgb(0 0 0 / 0.4);
    }

    .centred {
      inset: 0 16px;
      height: fit-content;
      max-height: calc(100% - 32px);
      margin: auto 0;
      overflow-y: auto;
    }

    .centred button {
      min-height: 48px;
    }
  }
</style>
