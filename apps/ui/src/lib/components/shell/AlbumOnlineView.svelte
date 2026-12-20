<script lang="ts">
  import { getApp } from '../../context';
  import { editionLabel, pageRows } from '../../albumPage';
  import { plain } from '../../artistPage';
  import { formatTime } from '../../format';
  import type { AlbumPage } from '../../protocol/AlbumPage';
  import type { TrackRef } from '../../protocol/TrackRef';
  import { addStreamed } from '../../streamed';
  import { viewOptions } from '../../viewOptions';
  import Icon from '../Icon.svelte';
  import Artwork from '../player/Artwork.svelte';

  // An album online (#378): an edition's MusicBrainz track list (a source's where MusicBrainz lacks it), each song
  // played by the library's copy, else a source's, else nothing; Play, Add to library and a switch of edition.
  const { title, artist, musicbrainz = null, art = null }: { title: string; artist: string; musicbrainz?: string | null; art?: string | null } = $props();
  const { engine, library, views } = getApp();
  const ALBUM_SORT = viewOptions({}, 'albums').sort ?? [];

  const online = $derived(engine.integrations?.online_search !== false && engine.can('playback'));
  let page = $state.raw<AlbumPage | null>(null);
  let failed = $state<string | null>(null);
  /** The edition picked with the switch; null for the page's default. */
  let edition = $state<string | null>(null);
  let loading = $state(false);
  $effect(() => {
    if (!online || engine.status !== 'open') return;
    let current = true;
    loading = true;
    failed = null;
    engine
      .query({ type: 'album_page', artist, title, musicbrainz: musicbrainz ?? undefined, edition: edition ?? undefined })
      .then((r) => current && r.type === 'album_page' && (page = r.page))
      .catch((e: Error) => current && (failed = e.message))
      .finally(() => current && (loading = false));
    return () => (current = false);
  });

  /** The library's songs of this album, by its artist. */
  let owned = $state.raw<TrackRef[]>([]);
  const shownTitle = $derived(page?.title ?? title);
  const shownArtist = $derived(page?.artist ?? artist);
  $effect(() => {
    void engine.library?.revision;
    if (engine.status !== 'open') return;
    let current = true;
    const [name, album] = [shownArtist, shownTitle];
    void (async () => {
      const found = await engine.query({ type: 'albums', search: null, artist: name, sort: ALBUM_SORT, filter: library.scope(), offset: 0, limit: 500 });
      const mine = found.type === 'albums' ? found.albums.filter((a) => plain(a.title) === plain(album)) : [];
      const tracks = mine.length ? await engine.query({ type: 'album_tracks', albums: mine.map((a) => a.key), sort: [], filter: library.scope() }) : null;
      if (current) owned = tracks?.type === 'tracks' ? tracks.tracks.map((t) => t.track) : [];
    })().catch(() => {});
    return () => (current = false);
  });

  const rows = $derived(pageRows(page?.tracks ?? [], owned));
  const playable = $derived(rows.filter((r) => r.play));
  const missing = $derived(rows.flatMap((r) => (r.add ? [r.add] : [])));
  const discs = $derived(new Set(rows.map((r) => r.track.disc)).size > 1);
  const sourceName = (id: string) => engine.sources?.sources.find((s) => s.id === id)?.name ?? id;
  const markLabel = (mark: string) => (mark === 'owned' ? 'In your library' : mark === 'nowhere' ? 'Nowhere to play' : sourceName(mark));

  function play(from = 0, shuffle = false) {
    const tracks = playable.map((r) => r.play!);
    if (!tracks.length) return;
    const start = shuffle ? Math.floor(Math.random() * tracks.length) : from;
    void engine
      .send({ type: 'set_shuffle', on: shuffle })
      .then(() => engine.run({ type: 'set_context', tracks, start, kind: 'album', label: shownTitle }))
      .catch((e: Error) => (engine.error = e.message));
  }

  const editions = $derived(page?.editions ?? []);
  const shownEdition = $derived(editions.find((e) => e.id === page?.edition));
  const editionName = (e: (typeof editions)[number]) => `${e.title !== shownTitle ? `${e.title} · ` : ''}${editionLabel(e)}`;
</script>

<div class="album">
  <header class="hero">
    <div class="cover"><Artwork track={undefined} art={page?.art ?? art} title={shownTitle} /></div>
    <div class="who">
      <h2>{shownTitle}</h2>
      <p class="meta">
        <button class="artist-link" title="Go to artist" onclick={() => views.open({ kind: 'artist', name: shownArtist })}>{shownArtist}</button>{page?.year ? ` · ${page.year}` : ''}{rows.length
          ? ` · ${rows.length} ${rows.length === 1 ? 'song' : 'songs'}`
          : ''}
      </p>
      {#if editions.length > 1}
        <select class="edition" aria-label="Edition" value={page?.edition} onchange={(e) => (edition = e.currentTarget.value)}>
          {#each editions as ed (ed.id)}<option value={ed.id}>{editionName(ed)}</option>{/each}
        </select>
      {:else if shownEdition}<p class="meta">{editionLabel(shownEdition)}</p>{/if}
      <div class="actions">
        {#if engine.can('playback')}
          <button class="button primary" disabled={!playable.length} onclick={() => play()}><Icon name="play" size={16} /> Play</button>
          <button class="button" disabled={!playable.length} onclick={() => play(0, true)}><Icon name="shuffle" size={16} /> Shuffle</button>
        {/if}
        {#if engine.can('library') && missing.length}
          <button class="button" title="Add the songs a source streams to your library" onclick={() => addStreamed(engine, missing)}><Icon name="plus" size={16} /> Add to library</button>
        {/if}
      </div>
    </div>
  </header>

  {#if !online}
    <p class="meta note">Turn on Search online in Settings to see this album.</p>
  {:else if failed}
    <p class="meta note">Couldn’t look it up: {failed}</p>
  {:else if !page}
    <p class="meta note" role="status">Looking it up…</p>
  {:else}
    {#if page.failed}<p class="meta note">MusicBrainz didn’t answer ({page.failed}), so this is what the sources have.</p>{/if}
    {#if !rows.length}<p class="meta note">No track list found for this album.</p>{/if}
    <ol class="songs" aria-busy={loading}>
      {#each rows as row, i (i)}
        {@const at = playable.indexOf(row)}
        {#if discs && (i === 0 || rows[i - 1].track.disc !== row.track.disc)}<li class="disc">Disc {row.track.disc}</li>{/if}
        <li>
          <button class="song" class:nowhere={!row.play} disabled={!row.play || !engine.can('playback')} onclick={() => play(at)}>
            <span class="no">{row.track.no}</span>
            <span class="lines">
              <span class="title">{row.track.title}</span>
              {#if row.track.artist !== shownArtist}<span class="meta">{row.track.artist}</span>{/if}
            </span>
            <span class="mark" class:owned={row.mark === 'owned'}>{markLabel(row.mark)}</span>
            <span class="meta time">{row.track.duration_ms ? formatTime(row.track.duration_ms) : ''}</span>
          </button>
        </li>
      {/each}
    </ol>
  {/if}
</div>

<style>
  .album {
    height: 100%;
    overflow-y: auto;
    padding: var(--space-3) var(--space-4) var(--space-6);
  }

  .hero {
    display: flex;
    align-items: flex-end;
    gap: var(--space-4);
    margin-bottom: var(--space-4);
  }

  .cover {
    flex: none;
    width: 180px;
    height: 180px;
    overflow: hidden;
    border-radius: var(--radius-md);
    background: var(--surface-2);
  }

  .who {
    min-width: 0;
  }

  h2 {
    margin: 0 0 var(--space-1);
    font-size: 2em;
    line-height: 1.1;
  }

  .meta {
    margin: 0;
    color: var(--text-muted);
    font-size: 0.92em;
  }

  .note {
    margin: var(--space-4) 0;
  }

  .artist-link {
    padding: 0;
    border: 0;
    background: none;
    color: inherit;
    font: inherit;
    cursor: pointer;
  }

  .artist-link:hover {
    color: var(--text);
    text-decoration: underline;
  }

  .edition {
    max-width: min(100%, 26em);
    height: 28px;
    margin-top: var(--space-2);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--surface);
    color: var(--text);
    font: inherit;
    font-size: 0.92em;
  }

  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
    margin-top: var(--space-2);
  }

  .actions .button {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
  }

  ol {
    margin: 0;
    padding: 0;
    list-style: none;
  }

  ol[aria-busy='true'] {
    opacity: 0.6;
  }

  .songs li + li {
    border-top: 1px solid var(--border);
  }

  .disc {
    padding: var(--space-3) 0 var(--space-1);
    color: var(--text-muted);
    font-size: 0.85em;
    font-weight: 600;
  }

  .song {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    width: 100%;
    padding: var(--space-2) 0;
    border: 0;
    background: none;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
  }

  .song:hover:enabled {
    background: var(--surface-2);
  }

  .song:disabled {
    cursor: default;
  }

  .song.nowhere .lines {
    opacity: 0.5;
  }

  .no {
    flex: none;
    min-width: 2em;
    color: var(--text-muted);
    text-align: right;
  }

  .lines {
    display: flex;
    flex: 1;
    flex-direction: column;
    min-width: 0;
  }

  .title {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .mark {
    flex: none;
    color: var(--text-muted);
    font-size: 0.85em;
  }

  .mark.owned {
    color: var(--accent);
  }

  .time {
    flex: none;
    min-width: 3em;
    text-align: right;
  }

  /* Phones: the cover over the title. */
  @media (max-width: 700px) {
    .album {
      padding: var(--space-3);
    }

    .hero {
      flex-direction: column;
      align-items: center;
      text-align: center;
    }

    .actions {
      justify-content: center;
    }
  }
</style>
