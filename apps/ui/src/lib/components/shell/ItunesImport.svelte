<script lang="ts">
  import { getApp, setViewState } from '../../context';
  import { addFolder, pickItunesFile } from '../../folders';
  import { folderMissing, foundText, missedRows, missedText } from '../../itunes';
  import type { ItunesImport } from '../../protocol/ItunesImport';
  import { fixedData } from '../../sources.svelte';
  import SongList from '../widgets/SongList.svelte';

  // Settings → Library → Import from iTunes: pick the file, see what it would bring, import, see what was left out.
  const { scanning }: { scanning: boolean } = $props();
  const { engine, layout } = getApp();
  // The missed songs are a song list, which keeps its picked songs here.
  setViewState({ source: 'library', layoutId: 'itunes', browse: layout.browseState('itunes') });

  let path = $state('');
  let report = $state.raw<ItunesImport>();
  let done = $state(false);
  let busy = $state<'check' | 'import' | null>(null);
  let error = $state('');

  async function run(check: boolean) {
    busy = check ? 'check' : 'import';
    error = '';
    try {
      const result = await engine.query({ type: 'import_itunes', path, check });
      if (result.type !== 'itunes') throw new Error('this engine needs an update to import');
      report = result.import;
      done = !check;
    } catch (e) {
      error = (e as Error).message;
    } finally {
      busy = null;
    }
  }

  async function choose() {
    const picked = await pickItunesFile();
    if (!picked) return;
    path = picked;
    report = undefined;
    done = false;
    await run(true);
  }

  const missed = $derived(report && fixedData(engine, 'Songs not found', missedRows(report), () => {}, ''));
  const why = $derived(report ? missedText(report) : '');
</script>

<div class="row">
  <span class="label">Import from iTunes</span>
  <p class="status">
    Brings ratings, hearts, playlists, dates added and last plays over from iTunes or the Music app, for songs in your
    music folders. Add those first. In Music, choose File → Library → Export Library; in iTunes, turn on “Share iTunes
    Library XML” in Preferences → Advanced.
  </p>
  <div class="actions">
    <button class="button" disabled={!!busy || scanning} onclick={choose}>Choose library file…</button>
    {#if report && !done}
      <button class="button primary" disabled={!!busy || scanning || !report.found} onclick={() => run(false)}>Import</button>
    {/if}
  </div>
  <div role="status">
    {#if scanning}
      <p class="status">Waiting for the scan of your music folders to finish.</p>
    {:else if busy}
      <p class="status">{busy === 'check' ? 'Reading the file…' : 'Importing…'}</p>
    {:else if report}
      <p class="status">{done ? 'Imported: ' : ''}{foundText(report)}</p>
      {#if !done}
        <p class="status">
          Ratings, hearts and playlists you changed in Motif stay as they are. An import can't be undone. If you use linked
          devices, let them sync first.
        </p>
      {/if}
    {/if}
  </div>
  {#if error}<p class="status error selectable" role="alert">{error}</p>{/if}
  {#if report && !busy}
    {#if folderMissing(report)}
      <p class="status selectable">
        Most songs weren't found.{#if report.folder}{' '}iTunes kept its music in {report.folder}.{/if}
        Add the folder your music is in now, then choose the file again.
      </p>
      <div class="actions"><button class="button" onclick={() => addFolder(engine)}>Add folder…</button></div>
    {/if}
    {#if report.smart.length}
      <p class="status selectable">Smart playlists aren't imported: {report.smart.join(', ')}</p>
    {/if}
    {#if missed?.count}
      <p class="status">{why}{#if missed.count < report.songs - report.found}{' '}(the first {missed.count.toLocaleString()} are listed){/if}</p>
      <div class="missed"><SongList data={missed} /></div>
    {/if}
  {/if}
</div>

<style>
  .row {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  /* As the rows around it in SettingsScreen. */
  .label {
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--text-muted);
  }

  .status {
    margin: 0;
    font-size: 11px;
    color: var(--text-muted);
  }

  .status.error {
    color: var(--danger);
  }

  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
  }

  .missed {
    height: 260px;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    overflow: hidden;
  }
</style>
