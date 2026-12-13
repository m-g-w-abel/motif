<script lang="ts">
  import { getApp } from '../../context';
  import { menu, type MenuItem } from '../../contextMenu.svelte';
  import { formatTime } from '../../format';
  import { playTracks, queueTracks } from '../../menus';
  import type { OnlineAt } from '../../protocol/OnlineAt';
  import type { OnlineSong } from '../../protocol/OnlineSong';
  import type { TrackRef } from '../../protocol/TrackRef';

  // Search online's results (#375): songs with what would play them, albums and artists, filling in as they come.
  const { engine } = getApp();
  const results = $derived(engine.online);

  const track = (song: OnlineSong, at: OnlineAt): TrackRef => ({
    source: at.source,
    id: at.id,
    keys: { musicbrainz_recording: song.musicbrainz, isrc: song.isrc, audio_hash: null },
    title: song.title,
    artist: song.artist,
    album: song.album,
    duration_ms: song.duration_ms,
  });

  function songMenu(song: OnlineSong): MenuItem[] {
    const best = song.plays[0];
    if (!best) return [];
    const items: MenuItem[] = song.plays.map((at) => ({ label: `Play from ${at.name}`, run: () => playTracks(engine, [track(song, at)]) }));
    if (engine.canAdd) {
      items.push(
        { label: 'Queue next', run: () => queueTracks(engine, [track(song, best)], true) },
        { label: 'Add to queue', run: () => queueTracks(engine, [track(song, best)]) },
      );
    }
    return items;
  }

  const status = $derived.by(() => {
    const mb = results?.musicbrainz;
    if (!results || mb?.type === 'searching') return 'Searching MusicBrainz…';
    if (mb?.type === 'busy') return `MusicBrainz is busy; asking again in ${mb.retry_s} s`;
    if (mb?.type === 'failed') return `MusicBrainz didn't answer: ${mb.reason}`;
    return null;
  });
  const names = (at: OnlineAt[]) => at.map((a) => a.name).join(', ');
</script>

<div class="online">
  {#if status}<p class="status" role="status">{status}</p>{/if}
  {#each results?.failed ?? [] as failed (failed)}<p class="status">{failed}</p>{/each}

  {#if results?.songs.length}
    <h2 class="sub">Songs</h2>
    <ul>
      {#each results.songs as song, i (`${song.musicbrainz ?? ''}|${song.plays[0]?.source}:${song.plays[0]?.id}|${i}`)}
        <li>
          <button class="row" disabled={!song.plays.length} use:menu={() => songMenu(song)} onclick={() => playTracks(engine, [track(song, song.plays[0])])}>
            <span class="lines">
              <span class="title">{song.title}</span>
              <span class="meta">{[song.artist, song.album, song.duration_ms ? formatTime(song.duration_ms) : null].filter(Boolean).join(' · ')}</span>
            </span>
            <span class="plays" class:none={!song.plays.length}>
              {#if song.plays.length}{names(song.plays)}{:else if song.looking}Looking…{:else}Nowhere to play{/if}
            </span>
          </button>
        </li>
      {/each}
    </ul>
  {/if}

  {#if results?.albums.length}
    <h2 class="sub">Albums</h2>
    <ul>
      {#each results.albums as album, i (i)}
        <li class="row">
          <span class="lines">
            <span class="title">{album.title}</span>
            <span class="meta">{album.artist}</span>
          </span>
          <span class="plays">{names(album.on) || (album.musicbrainz ? 'MusicBrainz' : '')}</span>
        </li>
      {/each}
    </ul>
  {/if}

  {#if results?.artists.length}
    <h2 class="sub">Artists</h2>
    <ul>
      {#each results.artists as artist, i (i)}
        <li class="row">
          <span class="lines">
            <span class="title">{artist.name}</span>
            {#if artist.about}<span class="meta">{artist.about}</span>{/if}
          </span>
          <span class="plays">{names(artist.on) || (artist.musicbrainz ? 'MusicBrainz' : '')}</span>
        </li>
      {/each}
    </ul>
  {/if}

  {#if results?.done && !results.songs.length && !results.albums.length && !results.artists.length}
    <p class="status">Nothing found online for “{results.search}”.</p>
  {/if}
</div>

<style>
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }

  .status {
    margin: 0;
    padding: var(--space-2) var(--space-3);
    color: var(--text-muted);
  }

  .sub {
    margin: var(--space-3) var(--space-3) var(--space-1);
    color: var(--text-muted);
    font-size: 0.9em;
    font-weight: 700;
    text-transform: uppercase;
  }

  .row {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    width: 100%;
    padding: var(--space-2) var(--space-3);
    border: 0;
    background: none;
    color: var(--text);
    font: inherit;
    text-align: left;
  }

  button.row {
    cursor: pointer;
  }

  button.row:hover:not(:disabled) {
    background: var(--hover);
  }

  button.row:disabled {
    cursor: default;
  }

  .lines {
    display: flex;
    flex: 1;
    flex-direction: column;
    min-width: 0;
  }

  .lines > span,
  .plays {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .title {
    font-weight: 600;
  }

  .meta,
  .plays {
    color: var(--text-muted);
    font-size: 0.9em;
  }

  .plays {
    max-width: 40%;
    flex: none;
  }

  .plays.none {
    opacity: 0.7;
  }
</style>
