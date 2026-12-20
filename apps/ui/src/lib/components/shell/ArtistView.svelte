<script lang="ts" module>
  import type { ArtistOnline } from '../../protocol/ArtistOnline';
  import type { LibraryAlbum } from '../../protocol/LibraryAlbum';
  import type { OnlineArtist } from '../../protocol/OnlineArtist';
  import type { TrackRef } from '../../protocol/TrackRef';

  /** What artist pages showed, so going back to one shows it at once while it's asked for again. */
  // shortcut: kept until the app closes, every artist visited; bound it if that ever adds up.
  const shownOnline = new Map<string, { page: ArtistOnline | null; choices: OnlineArtist[] | null }>();
  const shownMine = new Map<string, { albums: LibraryAlbum[]; owned: TrackRef[] }>();
</script>

<script lang="ts">
  import { getApp } from '../../context';
  import { menu, type MenuItem } from '../../contextMenu.svelte';
  import { markOf, popularMark, sectionsOf, type Mark } from '../../artistPage';
  import { formatTime } from '../../format';
  import { playTracks } from '../../menus';
  import type { OnlineRelease } from '../../protocol/OnlineRelease';
  import type { OnlineSong } from '../../protocol/OnlineSong';
  import { addAlbum, addStreamed, streamedSong } from '../../streamed';
  import { viewOptions } from '../../viewOptions';
  import { releaseKey } from '../../views.svelte';
  import Icon from '../Icon.svelte';
  import Artwork from '../player/Artwork.svelte';

  // An artist's page (#377): what the library has of them, then, with Search online on, who they are, their
  // discography marked with what plays it, and their popular songs. Phones get the same, in one column.
  const { name }: { name: string } = $props();
  const { engine, library, views } = getApp();
  const ALBUM_SORT = viewOptions({}, 'albums').sort ?? [];

  /** Their albums in the library, and those albums' songs. */
  let albums = $state.raw<LibraryAlbum[]>([]);
  let owned = $state.raw<TrackRef[]>([]);
  $effect(() => {
    void engine.library?.revision;
    if (engine.status !== 'open') return;
    let current = true;
    const mine = shownMine.get(name);
    if (mine) ({ albums, owned } = mine);
    void (async () => {
      const found = await engine.query({ type: 'albums', search: null, artist: name, sort: ALBUM_SORT, filter: library.scope(), offset: 0, limit: 500 });
      const theirs = found.type === 'albums' ? found.albums : [];
      const tracks = theirs.length
        ? await engine.query({ type: 'album_tracks', albums: theirs.map((a) => a.key), sort: [], filter: library.scope() })
        : null;
      if (!current) return;
      albums = theirs;
      owned = tracks?.type === 'tracks' ? tracks.tracks.map((t) => t.track) : [];
      shownMine.set(name, { albums, owned });
    })().catch(() => {});
    return () => (current = false);
  });

  const online = $derived(engine.integrations?.online_search !== false && engine.can('playback'));
  let page = $state.raw<ArtistOnline | null>(null);
  let choices = $state.raw<OnlineArtist[] | null>(null);
  let failed = $state<string | null>(null);
  /** The MusicBrainz artist picked here when this device may not keep the pick. */
  let picked = $state<string | null>(null);
  $effect(() => {
    if (!online || engine.status !== 'open') return;
    let current = true;
    const key = `${name}\n${picked ?? ''}`;
    ({ page, choices } = shownOnline.get(key) ?? { page: null, choices: null });
    failed = null;
    engine
      .query({ type: 'artist_online', name, musicbrainz: picked ?? undefined })
      .then((r) => {
        if (!current) return;
        page = r.type === 'artist_online' ? r.page : null;
        choices = r.type === 'artist_choices' ? r.choices : null;
        shownOnline.set(key, { page, choices });
      })
      .catch((e: Error) => current && (failed = e.message));
    return () => (current = false);
  });

  /** Picks which artist of the name this is: kept and synced where the library may be changed. */
  async function choose(artist: OnlineArtist) {
    if (!artist.musicbrainz) return;
    if (engine.can('library')) {
      await engine.query({ type: 'set_artist_id', name, musicbrainz: artist.musicbrainz }).catch(() => {});
    }
    picked = artist.musicbrainz;
  }

  let all = $state(false);
  const shown = $derived(sectionsOf(page?.releases ?? [], all));

  const onlineTrack = (song: OnlineSong): TrackRef => ({
    source: song.plays[0].source,
    id: song.plays[0].id,
    keys: { musicbrainz_recording: song.musicbrainz, isrc: song.isrc, audio_hash: null },
    title: song.title,
    artist: song.artist,
    album: song.album,
    duration_ms: song.duration_ms,
    art: song.art ?? undefined,
  });
  /** Popular songs, as the library's own where it has them. */
  const popular = $derived(
    (page?.popular ?? []).map((song) => {
      const mark = popularMark(song, owned);
      const mine = mark === 'owned' ? owned.find((t) => popularMark(song, [t]) === 'owned') : undefined;
      return { song, mark, track: mine ?? onlineTrack(song) };
    }),
  );

  /** Play all: the library's songs of theirs, else their popular songs. */
  async function playAll(shuffle: boolean) {
    const tracks = owned.length ? owned : popular.map((p) => p.track);
    if (!tracks.length) return;
    try {
      await engine.send({ type: 'set_shuffle', on: shuffle });
      engine.run({ type: 'set_context', tracks, start: shuffle ? Math.floor(Math.random() * tracks.length) : 0, kind: 'list', label: page?.name ?? name });
    } catch (e) {
      engine.error = (e as Error).message;
    }
  }
  /** Add to library: their popular songs the library lacks. */
  const missing = $derived(popular.filter((p) => p.mark !== 'owned').map((p) => streamedSong(p.track)));

  const openAlbum = (album: LibraryAlbum) => views.open({ kind: 'album', key: album.key, title: album.title, art: album.art, artist: album.artist });
  const artistName = $derived(page?.name ?? name);
  async function playRelease(release: OnlineRelease) {
    try {
      const found = await engine.query({ type: 'album_online', artist: artistName, title: release.title });
      const songs = found.type === 'album_online' ? found.songs : [];
      if (songs.length) engine.run({ type: 'set_context', tracks: songs.map((s) => s.track), start: 0, kind: 'album', label: release.title });
      else engine.error = `No source plays “${release.title}” now`;
    } catch (e) {
      engine.error = (e as Error).message;
    }
  }
  /** A release the library lacks opens its page online (#378), where its track list shows what plays each song. */
  const canOpen = (release: OnlineRelease, mark: Mark) => mark.kind !== 'nowhere' || !!release.musicbrainz;
  /** A cover's shared-element name: it flies to the page it opens (the library's album, else the album online). */
  const moveName = (part: string, release: OnlineRelease, mark: Mark) =>
    mark.kind === 'owned' || mark.kind === 'partly'
      ? `${part}:album:${mark.album.key}`
      : canOpen(release, mark)
        ? `${part}:release:${releaseKey({ musicbrainz: release.musicbrainz, artist: artistName, title: release.title })}`
        : undefined;
  function openRelease(release: OnlineRelease, mark: Mark) {
    if (mark.kind === 'owned' || mark.kind === 'partly') openAlbum(mark.album);
    else if (canOpen(release, mark)) views.open({ kind: 'release', title: release.title, artist: artistName, musicbrainz: release.musicbrainz, art: release.art });
  }
  function releaseMenu(release: OnlineRelease, mark: Mark): MenuItem[] {
    if (mark.kind === 'owned' || mark.kind === 'partly') return [{ label: 'Go to album', run: () => openAlbum(mark.album) }];
    const open: MenuItem[] = canOpen(release, mark) ? [{ label: 'Go to album', run: () => openRelease(release, mark) }] : [];
    if (mark.kind === 'nowhere') return open;
    const items: MenuItem[] = [{ label: 'Play', run: () => void playRelease(release) }, ...open];
    if (engine.can('library')) items.push({ label: 'Add to library', run: () => void addAlbum(engine, artistName, release.title) });
    return items;
  }
  const markLabel = (mark: Mark) =>
    mark.kind === 'owned' ? 'In your library' : mark.kind === 'partly' ? `${mark.have}/${mark.of} in your library` : mark.kind === 'streamable' ? 'Streams' : 'Nowhere to play';
  const picture = $derived(page?.picture ?? albums.find((a) => a.art)?.art ?? null);
</script>

<div class="artist">
  <header class="hero">
    <div class="picture">
      {#if picture}<Artwork track={undefined} art={picture} title={artistName} />{:else}<span class="initial">{artistName[0]?.toUpperCase()}</span>{/if}
    </div>
    <div class="who">
      <h2>{artistName}</h2>
      {#if page?.about}<p class="about">{page.about}</p>{/if}
      {#if page?.on.length}<p class="meta">On {page.on.map((a) => a.name).join(', ')}</p>{/if}
      <div class="actions">
        {#if engine.can('playback')}
          <button class="button primary" disabled={!owned.length && !popular.length} onclick={() => playAll(false)}><Icon name="play" size={16} /> Play all</button>
          <button class="button" disabled={!owned.length && !popular.length} onclick={() => playAll(true)}><Icon name="shuffle" size={16} /> Shuffle</button>
        {/if}
        {#if engine.can('library') && missing.length}
          <button class="button" title="Add their popular songs to your library" onclick={() => addStreamed(engine, missing)}><Icon name="plus" size={16} /> Add</button>
        {/if}
      </div>
    </div>
  </header>

  {#if choices}
    <section class="choose" aria-label="Which artist">
      <h3>Which {name}?</h3>
      <p class="meta">Several artists go by this name. Motif remembers which one you pick.</p>
      <ul>
        {#each choices as choice (choice.musicbrainz)}
          <li>
            <button class="choice" onclick={() => choose(choice)}>
              <b>{choice.name}</b>{#if choice.about}<span class="meta">{choice.about}</span>{/if}
            </button>
          </li>
        {/each}
      </ul>
    </section>
  {/if}

  <section aria-label="Your music">
    <h3>Your music</h3>
    {#if albums.length}
      <ul class="grid">
        {#each albums as album (album.key)}
          <li>
            <button class="card" onclick={() => openAlbum(album)}>
              <span class="cover"><Artwork track={undefined} art={album.art} title={album.title} /></span>
              <span class="title">{album.title || 'Unknown album'}</span>
              <span class="meta">{album.tracks} {album.tracks === 1 ? 'song' : 'songs'}{album.year ? ` · ${album.year}` : ''}</span>
            </button>
          </li>
        {/each}
      </ul>
    {:else}
      <p class="meta">Nothing of theirs in your library yet.</p>
    {/if}
  </section>

  {#if !online}
    <p class="meta note">Turn on Search online in Settings to see their discography and popular songs.</p>
  {:else if failed && !page && !choices}
    <p class="meta note">Couldn’t look them up: {failed}</p>
  {:else if !page && !choices}
    <p class="meta note" role="status">Looking them up…</p>
  {:else if page}
    {#if page.failed}<p class="meta note">MusicBrainz didn’t answer ({page.failed}), so this is what the sources have.</p>{/if}
    {#if popular.length}
      <section aria-label="Popular songs">
        <h3>Popular songs</h3>
        <ol class="songs">
          {#each popular as row, i (i)}
            <li>
              <button class="song" onclick={() => engine.run({ type: 'set_context', tracks: popular.map((p) => p.track), start: i, kind: 'list', label: artistName })}>
                <span class="cover small"><Artwork track={row.track} art={row.mark === 'owned' ? undefined : (row.song.art ?? null)} title={row.song.title} /></span>
                <span class="lines">
                  <span class="title">{row.song.title}</span>
                  <span class="meta">{row.song.album ?? ''}</span>
                </span>
                <span class="mark" class:owned={row.mark === 'owned'}>{row.mark === 'owned' ? 'In your library' : row.song.plays[0].name}</span>
                {#if row.song.duration_ms}<span class="meta time">{formatTime(row.song.duration_ms)}</span>{/if}
              </button>
            </li>
          {/each}
        </ol>
        {#if !owned.length}<p class="meta">Play all plays these.</p>{/if}
      </section>
    {/if}

    {#each shown.sections as section (section.section)}
      <section aria-label={section.label}>
        <h3>{section.label}</h3>
        <ul class="grid">
          {#each section.releases as release, i (release.musicbrainz ?? `${release.title}:${i}`)}
            {@const mark = markOf(release, albums)}
            <li>
              <button class="card {mark.kind}" disabled={!canOpen(release, mark)} title={markLabel(mark)} onclick={() => openRelease(release, mark)} use:menu={() => releaseMenu(release, mark)}>
                <span class="cover" data-move={moveName('cover', release, mark)}>
                  <Artwork track={undefined} art={mark.kind === 'owned' || mark.kind === 'partly' ? (mark.album.art ?? release.art) : release.art} title={release.title} />
                  <span class="badge" aria-label={markLabel(mark)}>
                    {#if mark.kind === 'owned'}<Icon name="check" size={14} />{:else if mark.kind === 'partly'}{mark.have}/{mark.of}{:else if mark.kind === 'streamable'}<Icon name="play" size={12} />{:else}—{/if}
                  </span>
                </span>
                <span class="title" data-move={moveName('title', release, mark)}>{release.title}</span>
                <span class="meta">{release.year ?? ''}{release.year && mark.kind !== 'nowhere' ? ' · ' : ''}{mark.kind === 'nowhere' ? '' : markLabel(mark)}</span>
              </button>
            </li>
          {/each}
        </ul>
      </section>
    {/each}
    {#if shown.hidden}
      <button class="button more" onclick={() => (all = true)}>Show all ({shown.hidden} more: bootlegs, remixes, demos)</button>
    {:else if all}
      <button class="button more" onclick={() => (all = false)}>Show fewer</button>
    {/if}
    {#if !page.releases.length && !popular.length}<p class="meta note">Nothing more found online for {artistName}.</p>{/if}
  {/if}
</div>

<style>
  .artist {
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

  .picture {
    flex: none;
    width: 160px;
    height: 160px;
    overflow: hidden;
    border-radius: 50%;
    background: var(--surface-2);
  }

  .initial {
    display: grid;
    place-items: center;
    height: 100%;
    font-size: 4em;
    font-weight: 700;
    color: var(--text-muted);
  }

  .who {
    min-width: 0;
  }

  h2 {
    margin: 0 0 var(--space-1);
    font-size: 2em;
    line-height: 1.1;
  }

  h3 {
    margin: var(--space-4) 0 var(--space-2);
    font-size: 1.1em;
  }

  .about {
    display: -webkit-box;
    margin: 0 0 var(--space-1);
    overflow: hidden;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 3;
    line-clamp: 3;
  }

  .meta {
    margin: 0;
    color: var(--text-muted);
    font-size: 0.92em;
  }

  .note {
    margin: var(--space-4) 0;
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

  ul,
  ol {
    margin: 0;
    padding: 0;
    list-style: none;
  }

  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(140px, 1fr));
    gap: var(--space-3);
  }

  .card,
  .song,
  .choice {
    display: flex;
    width: 100%;
    padding: 0;
    border: 0;
    background: none;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
  }

  .card {
    flex-direction: column;
    gap: 2px;
  }

  .card:disabled {
    cursor: default;
  }

  .card.nowhere .cover {
    opacity: 0.45;
  }

  .cover {
    position: relative;
    display: block;
    aspect-ratio: 1;
    overflow: hidden;
    border-radius: var(--radius-md);
    background: var(--surface-2);
  }

  .cover.small {
    flex: none;
    width: 40px;
    height: 40px;
    border-radius: var(--radius-sm);
  }

  .badge {
    position: absolute;
    right: 6px;
    bottom: 6px;
    display: grid;
    place-items: center;
    min-width: 22px;
    height: 22px;
    padding: 0 6px;
    border-radius: 11px;
    background: var(--surface);
    color: var(--text);
    font-size: 0.8em;
    font-weight: 700;
  }

  .card.owned .badge {
    background: var(--accent);
    color: var(--accent-contrast);
  }

  .title {
    overflow: hidden;
    font-weight: 600;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .songs li + li {
    border-top: 1px solid var(--border);
  }

  .song {
    align-items: center;
    gap: var(--space-3);
    padding: var(--space-2) 0;
  }

  .song:hover,
  .choice:hover {
    background: var(--surface-2);
  }

  .lines {
    display: flex;
    flex: 1;
    flex-direction: column;
    min-width: 0;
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

  .choice {
    flex-direction: column;
    padding: var(--space-2) var(--space-3);
    border-radius: var(--radius-md);
  }

  .more {
    margin-top: var(--space-4);
  }

  /* Phones: the same sections in one column, the picture over the name. */
  @media (max-width: 700px) {
    .artist {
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

    .grid {
      grid-template-columns: repeat(auto-fill, minmax(120px, 1fr));
    }
  }
</style>
