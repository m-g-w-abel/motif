<script lang="ts">
  import { renderSVG } from 'uqr';
  import { getApp } from '../../context';
  import { jamLink, votesNeeded } from '../../jam';
  import { surface } from '../../motion/surface';
  import type { JamOptions } from '../../protocol/JamOptions';
  import CopyButton from '../CopyButton.svelte';
  import JamRequest from './JamRequest.svelte';

  /** The host's jam: start one, the ticket as QR and link, options, guests, and End. */
  let { onClose }: { onClose: () => void } = $props();

  const { engine } = getApp();
  const jam = $derived(engine.pairing?.jam);
  const session = $derived(jam?.session ?? null);
  const options = $derived(session?.rules.options);
  const link = $derived(session ? jamLink(session.ticket) : '');
  const qr = $derived(link ? renderSVG(link, { border: 2 }) : '');
  const blocked = $derived((jam?.known ?? []).filter((k) => k.blocked));
  const canShare = typeof navigator !== 'undefined' && 'share' in navigator;
  // Which guests are listening along isn't in the host's state yet (#333), so the list shows names only.

  function set(change: Partial<JamOptions>) {
    if (options) void engine.jam({ type: 'set_options', options: { ...options, ...change } });
  }

  const needed = $derived(session && options ? votesNeeded(options, session.guests.length) : 0);
  const voters = $derived((session?.guests.length ?? 0) + 1);
  function threshold(by: number) {
    set({ skip_votes: Math.min(voters, Math.max(1, needed + by)) });
  }

  function share() {
    void navigator.share({ title: 'Join my jam on Motif', url: link }).catch(() => {});
  }

  function onKey(e: KeyboardEvent) {
    if (e.key !== 'Escape') return;
    e.stopPropagation();
    onClose();
  }

  function focus(node: HTMLElement) {
    node.focus();
  }
</script>

<svelte:window onkeydowncapture={onKey} />

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div class="backdrop" transition:surface={{ enter: 'fade' }} onclick={(e) => e.target === e.currentTarget && onClose()}>
  <div transition:surface={{ enter: 'grow' }} class="sheet" role="dialog" aria-label="Jam" tabindex="-1" use:focus>
    <h2>Jam</h2>
    {#if !session || !options}
      <p class="hint">Friends join with a link or QR code and add songs to this queue. It lasts until you end it or quit.</p>
      <div class="actions">
        <button class="button" onclick={onClose}>Close</button>
        <button class="button primary" onclick={() => engine.pair({ type: 'start_jam' })}>Start a jam</button>
      </div>
    {:else}
      {#each session.rules.pending as request (request.id)}
        <JamRequest {request} />
      {/each}
      <p class="hint">Scan this with a guest's camera, or send them the link.</p>
      <!-- Dark on light whatever the theme: scanners expect it. -->
      <div class="qr">{@html qr}</div>
      <div class="url"><span class="selectable">{link}</span><CopyButton text={link} /></div>
      {#if canShare}<button class="button" onclick={share}>Share link…</button>{/if}

      <h3>Options</h3>
      <label class="row"><span>Approve songs guests add</span>
        <input type="checkbox" role="switch" checked={options.approve_adds} onchange={(e) => set({ approve_adds: e.currentTarget.checked })} />
      </label>
      <label class="row"><span>Guests vote to skip</span>
        <input type="checkbox" role="switch" checked={options.vote_skip} onchange={(e) => set({ vote_skip: e.currentTarget.checked })} />
      </label>
      {#if options.vote_skip}
        <div class="row">
          <span>Votes to skip{options.skip_votes === undefined ? ' (half)' : ''}</span>
          <span class="step">
            <button aria-label="Fewer votes" disabled={needed <= 1} onclick={() => threshold(-1)}>−</button>
            <b>{needed}</b>
            <button aria-label="More votes" disabled={needed >= voters} onclick={() => threshold(1)}>+</button>
          </span>
        </div>
      {/if}
      <label class="row"><span>Guests may skip and pause</span>
        <input type="checkbox" role="switch" checked={options.guest_transport} onchange={(e) => set({ guest_transport: e.currentTarget.checked })} />
      </label>

      <h3>Guests · {session.guests.length}</h3>
      {#each session.guests as guest (guest.id)}
        <div class="row guest">
          <span class="name">{guest.name}</span>
          <button class="button" onclick={() => engine.pair({ type: 'kick_guest', guest: guest.id })}>Kick</button>
          <!-- Only app guests have a device key to block by (LAN guests are only kicked). -->
          {#if guest.key}<button class="button" onclick={() => engine.pair({ type: 'block_guest', guest: guest.id })}>Block</button>{/if}
        </div>
      {:else}
        <p class="hint">Nobody has joined yet.</p>
      {/each}
      {#if blocked.length}
        <h3>Blocked</h3>
        {#each blocked as known (known.key)}
          <div class="row guest">
            <span class="name">{known.name}</span>
            <button class="button" onclick={() => engine.pair({ type: 'unblock_guest', key: known.key })}>Unblock</button>
          </div>
        {/each}
      {/if}
      <div class="actions">
        <button class="button" onclick={onClose}>Done</button>
        <button class="button danger" onclick={() => engine.pair({ type: 'end_jam' })}>End jam</button>
      </div>
    {/if}
  </div>
</div>

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    z-index: 55;
    padding: env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left);
    display: grid;
    place-items: center;
    background: color-mix(in srgb, var(--bg) 70%, transparent);
  }

  .sheet {
    box-sizing: border-box;
    width: min(400px, calc(100vw - 32px));
    max-height: calc(100dvh - 32px - env(safe-area-inset-top) - env(safe-area-inset-bottom));
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: var(--space-4);
    border: 1px solid var(--border);
    border-radius: var(--radius-lg);
    background: var(--surface);
    box-shadow: var(--shadow);
    outline: none;
  }

  h2 {
    margin: 0;
    font-size: 1.1em;
  }

  h3 {
    margin: var(--space-2) 0 0;
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--text-muted);
  }

  p {
    margin: 0;
  }

  .hint {
    color: var(--text-muted);
    font-size: 12px;
  }

  .qr {
    align-self: center;
    width: 200px;
    height: 200px;
  }

  .qr :global(svg) {
    display: block;
    width: 100%;
    height: 100%;
  }

  .url {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    font-size: 12px;
    /* A long ticket: shows its start, copies whole. */
    min-width: 0;
  }

  .url span {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .row {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-height: 32px;
  }

  .row > span:first-child {
    flex: 1;
    min-width: 0;
  }

  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  input[type='checkbox'] {
    width: 18px;
    height: 18px;
    accent-color: var(--accent);
  }

  .step {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }

  .step button {
    width: 28px;
    height: 28px;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: none;
    cursor: pointer;
  }

  .step button:disabled {
    opacity: 0.4;
    cursor: default;
  }

  .step b {
    min-width: 2ch;
    text-align: center;
  }

  .button.danger {
    border-color: var(--danger);
    color: var(--danger);
  }

  .actions {
    display: flex;
    justify-content: flex-end;
    gap: var(--space-2);
  }

  @media (max-width: 700px) {
    .row {
      min-height: 44px;
    }
  }
</style>
