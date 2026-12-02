<script lang="ts">
  import { getApp } from '../../context';
  import { trackTitle } from '../../format';
  import type { PendingAdd } from '../../protocol/PendingAdd';

  /** A guest's songs waiting for the host, with Allow and Deny (as `PendingRequest` does for devices). */
  let { request }: { request: PendingAdd } = $props();

  const { engine } = getApp();
  const first = $derived(request.tracks[0]);
  const what = $derived(request.tracks.length === 1 ? trackTitle(first) : `${request.tracks.length} songs`);
</script>

<div class="request">
  <p><strong>{request.name}</strong> wants to add <span class="what">{what}</span></p>
  <div class="actions">
    <button class="button primary" onclick={() => engine.jam({ type: 'approve', pending: request.id })}>Allow</button>
    <button class="button" onclick={() => engine.jam({ type: 'deny', pending: request.id })}>Deny</button>
  </div>
</div>

<style>
  .request {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }

  p {
    margin: 0;
    overflow-wrap: anywhere;
  }

  .actions {
    display: flex;
    gap: var(--space-2);
  }
</style>
