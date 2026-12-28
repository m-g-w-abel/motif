<script lang="ts" module>
  import type { ArtistOnline } from '../../protocol/ArtistOnline';
  import type { LibraryAlbum } from '../../protocol/LibraryAlbum';
  import type { OnlineArtist } from '../../protocol/OnlineArtist';
  import type { LibraryTrack } from '../../protocol/LibraryTrack';
  import { SvelteSet } from 'svelte/reactivity';

  /** What artist pages showed, so going back to one shows it at once while it's asked for again. */
  // shortcut: kept until the app closes, every artist visited; bound it if that ever adds up.
  const shownOnline = new Map<string, { page: ArtistOnline | null; choices: OnlineArtist[] | null }>();
  const shownMine = new Map<string, { albums: LibraryAlbum[]; owned: LibraryTrack[] }>();
  /** The MusicBrainz artist picked for a name, for when this device may not keep the pick in the library. */
  const pickedIds = new Map<string, string>();
  /** The artists whose bootlegs, remixes and demos show too, on their page and in its sections' views. */
  const showsAll = new SvelteSet<string>();
</script>

<script lang="ts">
  import { untrack, type Snippet } from 'svelte';
  import { getApp } from '../../context';
  import { menu, type MenuItem } from '../../contextMenu.svelte';
  import { coversShown, markOf, popularRows, POPULAR_SHOWN, recordView, sectionLabel, sectionsOf, type ArtistSection, type Mark } from '../../artistPage';
  import type { OnlineRelease } from '../../protocol/OnlineRelease';
  import { fixedData } from '../../sources.svelte';
  import { addAlbum, addStreamed } from '../../streamed';
  import { viewOptions } from '../../viewOptions';
  import { releaseKey } from '../../views.svelte';
  import Icon from '../Icon.svelte';
  import Artwork from '../player/Artwork.svelte';
  import SongList from '../widgets/SongList.svelte';

  // An artist's page (#377): what the library has of them, then, with Search online on, who they are, their
  // discography marked with what plays it, and their popular songs. Phones get the same, in one column.
  // Each section shows its first few; its heading opens all of it, this component again with `section`.
  // The popular songs are the shared song list, which scrolls the rest of the page as its header and footer.
  const { name, section, memory }: { name: string; section?: ArtistSection; memory: string } = $props();
  const { engine, library, views } = getApp();
  const GAP = 12;
  const ALBUM_SORT = viewOptions({}, 'albums').sort ?? [];

  /** Their albums in the library, and those albums' songs. */
  // From the start what was shown before, so coming back finds the page long enough to scroll to where it was left.
  let albums = $state.raw<LibraryAlbum[]>(untrack(() => shownMine.get(name)?.albums ?? []));
  let owned = $state.raw<LibraryTrack[]>(untrack(() => shownMine.get(name)?.owned ?? []));
  $effect(() => {
    void engine.library?.revision;
    if (engine.status !== 'open') return;
    let current = true;
    void (async () => {
      const found = await engine.query({ type: 'albums', search: null, artist: name, sort: ALBUM_SORT, filter: library.scope(), offset: 0, limit: 500 });
      const theirs = found.type === 'albums' ? found.albums : [];
      const tracks = theirs.length
        ? await engine.query({ type: 'album_tracks', albums: theirs.map((a) => a.key), sort: [], filter: library.scope() })
        : null;
      if (!current) return;
      albums = theirs;
      owned = tracks?.type === 'tracks' ? tracks.tracks : [];
      shownMine.set(name, { albums, owned });
    })().catch(() => {});
    return () => (current = false);
  });

  const online = $derived(engine.integrations?.online_search !== false && engine.can('playback'));
  let picked = $state(untrack(() => pickedIds.get(name)));
  const onlineKey = $derived(`${name}\n${picked ?? ''}`);
  let page = $state.raw<ArtistOnline | null>(untrack(() => (online && shownOnline.get(onlineKey)?.page) || null));
  let choices = $state.raw<OnlineArtist[] | null>(untrack(() => (online && shownOnline.get(onlineKey)?.choices) || null));
  let failed = $state<string | null>(null);
  $effect(() => {
    if (!online || engine.status !== 'open') return;
    let current = true;
    const key = onlineKey;
    const shown = shownOnline.get(key);
    ({ page, choices } = shown ?? { page: null, choices: null });
    failed = null;
    // A section's view has what its page showed: no need to ask again.
    if (section && shown) return;
    engine
      .query({ type: 'artist_online', name, musicbrainz: picked })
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
    pickedIds.set(name, artist.musicbrainz);
    picked = artist.musicbrainz;
  }

  const all = $derived(showsAll.has(name));
  /** The discography here: every section, or a section's view's own. */
  const releases = $derived((page?.releases ?? []).filter((r) => !section || r.section === section));
  const shown = $derived(sectionsOf(releases, all));

  /** Popular songs, as the library's own where it has them. */
  const popular = $derived(popularRows(page?.popular ?? [], owned));
  const songsHere = $derived(!section ? popular.slice(0, POPULAR_SHOWN) : section === 'popular' ? popular : []);
  /** The songs as listed; one plays the whole popular list from it. */
  const songs = $derived(
    fixedData(
      engine,
      'Popular songs',
      songsHere,
      (start) => engine.run({ type: 'set_context', tracks: popular.map((p) => p.track), start, kind: 'list', label: artistName }),
      '',
    ),
  );

  let width = $state(0);
  /** Grid columns: as many covers as fit, the gap (--space-3) between them. */
  const columns = $derived(Math.max(1, Math.floor((width + GAP) / ((views.phone ? 120 : 140) + GAP))));
  const few = $derived(section ? Infinity : coversShown(columns));

  /** Play all: the library's songs of theirs, else their popular songs. */
  async function playAll(shuffle: boolean) {
    const tracks = (owned.length ? owned : popular).map((p) => p.track);
    if (!tracks.length) return;
    try {
      await engine.send({ type: 'set_shuffle', on: shuffle });
      engine.run({ type: 'set_context', tracks, start: shuffle ? Math.floor(Math.random() * tracks.length) : 0, kind: 'list', label: page?.name ?? name });
    } catch (e) {
      engine.error = (e as Error).message;
    }
  }
  /** Add to library: their popular songs the library lacks. */
  const missing = $derived(popular.flatMap((p) => (p.streamed ? [p.streamed] : [])));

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
  /** A cover's shared-element name: it flies to the page it opens (`recordView`). */
  function moveName(part: string, release: OnlineRelease, mark: Mark) {
    const view = recordView(release, mark, artistName);
    return view?.kind === 'album' ? `${part}:album:${view.key}` : view?.kind === 'release' ? `${part}:release:${releaseKey(view)}` : undefined;
  }
  function openRelease(release: OnlineRelease, mark: Mark) {
    const view = recordView(release, mark, artistName);
    if (view) views.open(view);
  }
  /** Your music's album you have part of opens online too, as its record in the discography does. */
  function openMine(album: LibraryAlbum) {
    const release = page?.releases.find((r) => {
      const mark = markOf(r, albums);
      return mark.kind === 'partly' && mark.album.key === album.key;
    });
    if (release) openRelease(release, markOf(release, albums));
    else openAlbum(album);
  }
  function releaseMenu(release: OnlineRelease, mark: Mark): MenuItem[] {
    const open: MenuItem[] = recordView(release, mark, artistName) ? [{ label: 'Go to album', run: () => openRelease(release, mark) }] : [];
    if (mark.kind !== 'streamable') return open;
    const items: MenuItem[] = [{ label: 'Play', run: () => void playRelease(release) }, ...open];
    if (engine.can('library')) items.push({ label: 'Add to library', run: () => void addAlbum(engine, artistName, release.title) });
    return items;
  }
  const markLabel = (mark: Mark) =>
    mark.kind === 'owned' ? 'In your library' : mark.kind === 'partly' ? `${mark.have}/${mark.of} in your library` : mark.kind === 'streamable' ? 'Streams' : 'Nowhere to play';
  const picture = $derived(page?.picture ?? albums.find((a) => a.art)?.art ?? null);
</script>

{#snippet heading(of: ArtistSection, more: boolean, beside?: Snippet)}
  <div class="heading">
    <h3>
      {#if more}
        <button class="open" title="Show all" onclick={() => views.open({ kind: 'artist-section', name, section: of })}>{sectionLabel(of)}<Icon name="chevron-right" size={18} /></button>
      {:else}{sectionLabel(of)}{/if}
    </h3>
    {@render beside?.()}
  </div>
{/snippet}

{#snippet select()}
  <button class="button" class:active={views.selecting} aria-pressed={views.selecting} onclick={() => (views.selecting = !views.selecting)}>Select</button>
{/snippet}

{#snippet top()}
  <div class="part">
    {#if section}
      <!-- Desktop's toolbar has the title. -->
      {#if views.phone}
        <h2>{sectionLabel(section)}</h2>
        <p class="meta by">{artistName}</p>
      {/if}
    {:else}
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
    {/if}

    <div bind:clientWidth={width}></div>
    {#if !section || section === 'mine'}
      <section aria-label="Your music">
        {#if !section}{@render heading('mine', albums.length > few)}{/if}
        {#if albums.length}
          <ul class="grid" style:--columns={columns}>
            {#each albums.slice(0, few) as album (album.key)}
              <li>
                <button class="card" onclick={() => openMine(album)}>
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
    {/if}

    {#if section !== 'mine'}
      {#if !online}
        <p class="meta note">Turn on Search online in Settings to see their discography and popular songs.</p>
      {:else if failed && !page && !choices}
        <p class="meta note">Couldn’t look them up: {failed}</p>
      {:else if !page && !choices}
        <p class="meta note" role="status">Looking them up…</p>
      {:else if page?.failed}
        <p class="meta note">MusicBrainz didn’t answer ({page.failed}), so this is what the sources have.</p>
      {/if}
      {#if songsHere.length}
        {#if section}<div class="heading">{@render select()}</div>{:else}{@render heading('popular', popular.length > POPULAR_SHOWN, select)}{/if}
      {/if}
    {/if}
  </div>
{/snippet}

{#snippet rest()}
  <div class="part last">
    {#if page && section !== 'mine' && section !== 'popular'}
      {#if !section && popular.length && !owned.length}<p class="meta">Play all plays these.</p>{/if}
      {#each shown.sections as { section: of, label, releases, hidden } (of)}
        <section aria-label={label}>
          {#if !section}{@render heading(of, releases.length > few || hidden > 0)}{/if}
          <ul class="grid" style:--columns={columns}>
            {#each releases.slice(0, few) as release, i (release.musicbrainz ?? `${release.title}:${i}`)}
              {@const mark = markOf(release, albums)}
              <li>
                <button class="card {mark.kind}" disabled={!recordView(release, mark, artistName)} title={markLabel(mark)} onclick={() => openRelease(release, mark)} use:menu={() => releaseMenu(release, mark)}>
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
        <button class="button more" onclick={() => showsAll.add(name)}>Show bootlegs, remixes and demos ({shown.hidden})</button>
      {:else if releases.some((r) => r.extra)}
        <button class="button more" onclick={() => showsAll.delete(name)}>Hide bootlegs, remixes and demos</button>
      {/if}
      {#if !section && !page.releases.length && !popular.length}<p class="meta note">Nothing more found online for {artistName}.</p>{/if}
    {/if}
  </div>
{/snippet}

<SongList bind:selecting={views.selecting} data={songs} mode="covers" header={top} footer={rest} {memory} openAlbum={(key, title) => views.open({ kind: 'album', key, title })} />

<style>
  /* What scrolls above and below the songs, level with their rows; flow-root, so its margins count as its height. */
  .part {
    display: flow-root;
    padding: var(--space-3) var(--space-3) 0;
  }

  .last {
    padding: 0 var(--space-3) var(--space-6);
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

  .heading {
    display: flex;
    align-items: center;
    justify-content: space-between;
    margin: var(--space-4) 0 var(--space-2);
  }

  h3 {
    margin: 0;
    font-size: 1.1em;
  }

  .open {
    display: flex;
    align-items: center;
    gap: 2px;
    padding: var(--space-1) 0;
    border: 0;
    background: none;
    color: inherit;
    font: inherit;
    cursor: pointer;
  }

  .open:hover {
    color: var(--accent);
  }

  .button.active {
    border-color: var(--accent);
    color: var(--accent);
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

  .by {
    margin-bottom: var(--space-3);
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

  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }

  .grid {
    display: grid;
    grid-template-columns: repeat(var(--columns), minmax(0, 1fr));
    gap: var(--space-3);
  }

  .card,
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

  .choice:hover {
    background: var(--surface-2);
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
