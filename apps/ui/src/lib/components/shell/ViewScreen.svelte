<script lang="ts" module>
  /** What Recently Played and Added last showed, songs or albums, so going back finds it as it was (this session). */
  const lastShown = new Map<string, 'songs' | 'albums'>();
</script>

<script lang="ts">
  import { untrack } from 'svelte';
  import { albumKey } from '../../albums';
  import { getApp, setViewState, type ViewState } from '../../context';
  import { contextMenu, type MenuItem } from '../../contextMenu.svelte';
  import { demoLibrary, isDemo } from '../../demo';
  import { pageMark } from '../../devices';
  import { launcherItems } from '../../launcher';
  import { NO_FILTER, type LibraryTracks, type Shown } from '../../library.svelte';
  import { libraryMenu } from '../../menus';
  import type { Downloadable } from '../../protocol/Downloadable';
  import type { TrackFilter } from '../../protocol/TrackFilter';
  import { albumLine, matches } from '../../songs';
  import { addStreamed, removeItems, removeStreamed, withMissing, type AlbumRow } from '../../streamed';
  import { addedNote, editionLabel, releaseRemovable, releaseRows } from '../../albumPage';
  import { plain } from '../../artistPage';
  import type { AlbumPage } from '../../protocol/AlbumPage';
  import type { LibraryTrack } from '../../protocol/LibraryTrack';
  import type { StreamedSong } from '../../protocol/StreamedSong';
  import { moveItem } from '../../reorder';
  import { scrollKey } from '../../scrollMemory';
  import { DEFAULT_RULES, sortRules, viewSort } from '../../sort.svelte';
  import { fixedData, playedData, trackListData } from '../../sources.svelte';
  import { viewOptions, type OptionsKey } from '../../viewOptions';
  import { CATEGORIES, categoriesFor, releaseKey, viewTitle, type View } from '../../views.svelte';
  import { swap } from '../../motion/swap';
  import { canDecorate } from '../../windowChrome';
  import Icon from '../Icon.svelte';
  import DownloadMark from '../DownloadMark.svelte';
  import Artwork from '../player/Artwork.svelte';
  import AlbumGrid from '../widgets/AlbumGrid.svelte';
  import SongList from '../widgets/SongList.svelte';
  import DownloadedView from './DownloadedView.svelte';
  import RadioView from './RadioView.svelte';
  import NavButton from './NavButton.svelte';
  import SearchView from './SearchView.svelte';
  import ArtistView from './ArtistView.svelte';
  import SortMenu from './SortMenu.svelte';
  import ViewOptionsSheet from './ViewOptionsSheet.svelte';
  import WindowButtons from './WindowButtons.svelte';

  // Every view but desktop's All Songs, which the layouts arrange (ContentArea).
  // The parent re-creates this component for each view.
  // `view`: another than the top one (the view a swipe back is going to, drawn beneath).
  const { view: given }: { view?: View } = $props();
  const { engine, library, layout, settings, views, playlists, downloads } = getApp();
  const view = untrack(() => given ?? views.top);

  // The Albums view's grid keeps its own search and selection, apart from All Songs'.
  const area: ViewState = $state({ source: 'library', layoutId: `view:${view.kind}`, browse: layout.browseState(`view:${view.kind}`) });
  setViewState(area);

  const own = $derived(settings.current.ownDecorations && canDecorate);
  const drag = $derived(own ? { 'data-tauri-drag-region': '' } : {});

  /** Opens the menu `items` below the button pressed. */
  function openBelow(e: MouseEvent, items: MenuItem[]) {
    const button = e.currentTarget as HTMLElement;
    const box = button.getBoundingClientRect();
    contextMenu.show(items, box.right - 200, box.bottom + 4, button);
  }

  // A playlist's page shows its current name: renames come from any device.
  const playlist = $derived(view.kind === 'playlist' ? playlists.list.find((p) => p.id === view.id) : undefined);
  const title = $derived(playlist?.name ?? viewTitle(view));
  /** A launcher shortcut's icon: the artwork `art`, at launcher size. */
  const cover = (art: string | null | undefined) => (art ? library.artUrl(art, 256, true) : null);

  // A category's header: its round icon and title, then the toolbar.
  const category = CATEGORIES.find((c) => c.kind === view.kind);
  // Recently Played and Added show their songs or their albums.
  let show = $state(lastShown.get(view.kind) ?? 'songs');
  const recents = view.kind === 'played' || view.kind === 'added';
  const collection = $derived(view.kind === 'albums' || view.kind === 'playlists' || (recents && show === 'albums'));
  /** An album's or playlist's page: it always opens at the top (no scroll memory), so what flies to it lands where it rests. */
  const page = view.kind === 'album' || view.kind === 'playlist' || view.kind === 'release';
  const songView = $derived(!collection && (view.kind === 'songs' || view.kind === 'favourites' || page || recents));
  const optionsKey = $derived.by((): OptionsKey | null => {
    if (view.kind === 'albums' || view.kind === 'playlists') return view.kind;
    if (recents) return show === 'albums' ? view.kind : `${view.kind}:songs`;
    if (view.kind === 'playlist') return `playlist:${view.id}`;
    if (view.kind === 'release') return 'album';
    return view.kind === 'songs' || view.kind === 'favourites' || view.kind === 'album' ? view.kind : null;
  });
  const options = $derived(optionsKey && viewOptions(settings.current.viewOptions, optionsKey));
  // Albums sort like songs, each kind by its own rules (viewOptions.ts).
  const sortDefaults = $derived(collection && optionsKey && viewOptions({}, optionsKey).sort);
  const sort = $derived(collection ? (options?.sort ?? undefined) : undefined);
  // The library breaks ties by path: its own tiers keep an album's tracks in disc and track order.
  const order = $derived(sort && [...sort, ...DEFAULT_RULES.filter((d) => !sort.some((r) => r.key === d.key))]);
  let grid = $state<AlbumGrid>();
  let songList = $state<SongList>();
  let shownColumns = $state(1);
  /** The ⋮ button, which the options sheet grows out of on phones. */
  let more = $state<HTMLElement>();

  // Search in the view: the view's own search, which outlives the view (cleared on closing the box).
  const searchable = view.kind !== 'played';
  let searching = $state(!!area.browse.search);
  let query = $state(area.browse.search);
  let typing: ReturnType<typeof setTimeout> | undefined;
  function search(text: string) {
    query = text;
    clearTimeout(typing);
    typing = setTimeout(() => (area.browse.search = text.trim()), 250);
  }
  // The box opens on a press of Search, to type in.
  const focus = (node: HTMLElement) => node.focus();
  function toggleSearch() {
    searching = !searching;
    if (!searching) search('');
  }

  // An album's or playlist's songs are all fetched; the page's search filters them here.
  let rows = $state.raw<AlbumRow[]>([]);
  /** The page's songs have arrived (a screen sliding in waits for them). */
  let arrived = $state(false);
  /** A playlist's moves the engine hasn't answered: what it holds is behind the page until then. */
  let moving = $state(0);
  $effect(() => {
    if (view.kind === 'album') {
      if (isDemo) {
        rows = demoLibrary.filter((t) => albumKey(t) === view.key).map((track) => ({ track }));
        return;
      }
      void engine.library?.revision;
      // Asked again as the connection opens: one sent while it was down (a guest changing networks) left the page empty.
      if (engine.status !== 'open') return;
      engine
        .query({ type: 'album_tracks', albums: [view.key], sort: [], filter: library.scope() })
        .then((r) => {
          if (r.type === 'tracks') rows = r.tracks.map((details) => ({ track: details.track, details }));
          arrived = true;
        })
        // Cut off (a dropped connection): still loading, and asked again as it opens.
        .catch(() => {});
    } else if (view.kind === 'playlist' && playlists.revision && !moving) {
      let current = true;
      playlists
        .entries(view.id)
        .then((entries) => {
          if (!current) return;
          rows = entries.map((e) => ({ track: e.track.track, details: e.track, item: e.item }));
          arrived = true;
        })
        .catch(() => {});
      return () => (current = false);
    }
  });
  // An album online (#378): an edition's MusicBrainz track list, each song the library's, else a source's, else
  // nowhere to play; the edition switch asks for another.
  let release = $state.raw<AlbumPage | null>(null);
  let edition = $state<string | null>(null);
  let releaseFailed = $state<string | null>(null);
  /** The library's songs of that album, by its artist. */
  let releaseOwned = $state.raw<LibraryTrack[]>([]);
  const lookingUp = view.kind === 'release' && engine.integrations?.online_search !== false && engine.can('playback');
  $effect(() => {
    if (view.kind !== 'release') return;
    // Nothing to ask: the page says why at once.
    if (!lookingUp) return void (arrived = true);
    if (engine.status !== 'open') return;
    let current = true;
    const asked = edition;
    engine
      .query({ type: 'album_page', artist: view.artist, title: view.title, musicbrainz: view.musicbrainz ?? undefined, edition: asked ?? undefined, on: view.on })
      .then((r) => current && r.type === 'album_page' && (release = r.page))
      .catch((e: Error) => current && (releaseFailed = e.message))
      .finally(() => current && (arrived = true));
    return () => (current = false);
  });
  $effect(() => {
    void engine.library?.revision;
    if (view.kind !== 'release' || engine.status !== 'open') return;
    let current = true;
    const [artist, album] = [release?.artist ?? view.artist, release?.title ?? view.title];
    void (async () => {
      const found = await engine.query({ type: 'albums', search: null, artist, sort: [], filter: library.scope(), offset: 0, limit: 500 });
      const mine = found.type === 'albums' ? found.albums.filter((a) => plain(a.title) === plain(album)) : [];
      const tracks = mine.length ? await engine.query({ type: 'album_tracks', albums: mine.map((a) => a.key), sort: [], filter: library.scope() }) : null;
      if (current) releaseOwned = tracks?.type === 'tracks' ? tracks.tracks : [];
    })().catch(() => {});
    return () => (current = false);
  });
  $effect(() => {
    if (view.kind === 'release') rows = releaseRows(release?.tracks ?? [], releaseOwned, release?.title ?? view.title);
  });
  /** Add to library: the songs a source streams that the library lacks. */
  const releaseMissing = $derived(view.kind === 'release' ? rows.flatMap((r) => (r.streamed ? [r.streamed] : [])) : []);

  // With Missing songs on, an album's page also shows the songs it lacks, as a source streams them (#376).
  let online = $state.raw<StreamedSong[]>([]);
  $effect(() => {
    const asks = view.kind === 'album' && !isDemo && settings.current.missingSongs && engine.can('playback') && !engine.guest;
    if (!asks || engine.integrations?.online_search === false || engine.status !== 'open' || !arrived) {
      // Turned off: the missing songs go.
      online = [];
      return;
    }
    // Asked once a page: songs added from it come back as library rows, which leave them out.
    const first = untrack(() => rows[0]);
    const artist = first?.details?.album_artist ?? first?.track.artist;
    const album = first?.track.album;
    if (!artist || !album) return;
    engine
      .query({ type: 'album_online', artist, title: album })
      .then((r) => (online = r.type === 'album_online' ? r.songs : []))
      .catch(() => {});
  });
  const all = $derived(online.length ? withMissing(rows, online) : rows);
  const shown = $derived(all.filter((r) => matches(r.track, area.browse.search)));
  // Unfiltered pages play the album or playlist itself, which the engine keeps up to date; a search's result,
  // or an album with songs it lacks, plays as listed.
  function playRows(start: number) {
    // Lengths, not identity: the missing songs merged in make another array even when none is missing.
    const whole = shown.length === all.length && all.length === rows.length;
    if (whole && view.kind === 'playlist') return playlists.play(view.id, start);
    if (whole && view.kind === 'album' && !isDemo) {
      return engine.query({ type: 'play_album', album: view.key, sort: [], start, filter: library.scope() }).catch((e: Error) => (engine.error = e.message));
    }
    const kind = view.kind === 'album' || view.kind === 'release' ? 'album' : 'list';
    // Songs nothing plays (an album online's) are left out: from one, the next that plays.
    const playing = shown.filter((r) => !r.error);
    const from = shown.slice(start).find((r) => !r.error);
    if (!from) return;
    engine.run({ type: 'set_context', tracks: playing.map((r) => r.track), start: playing.indexOf(from), kind, label: title });
  }

  // Pressed from the tap until the engine has started playing (#224).
  let starting = $state<'play' | 'shuffle' | null>(null);
  async function start(shuffle: boolean) {
    starting = shuffle ? 'shuffle' : 'play';
    try {
      await (collection ? grid : songList)?.playEverything(shuffle);
    } finally {
      starting = null;
    }
  }

  // Recently Added's songs, newest first, as its albums.
  const ADDED = viewOptions({}, 'added').sort ?? [];
  const FAVOURITES: TrackFilter = { ...NO_FILTER, favourite: true };
  const shownList: Shown<LibraryTracks> = {};
  const songs = $derived.by(() => {
    if (page) return fixedData(engine, title, shown, playRows, area.browse.search ? 'No songs match.' : pageEmpty, isDemo || arrived);
    if (view.kind === 'played') return playedData(engine, library.recentPlays);
    const rules = view.kind === 'added' ? ADDED : viewSort(area);
    return trackListData(engine, library, 'library', area.browse.search || null, rules, shownList, view.kind === 'favourites' ? FAVOURITES : NO_FILTER);
  });
  const openAlbum = (key: string, title: string) => views.open({ kind: 'album', key, title });
  // Select mode's Delete on a playlist's page: gone here at once, then from the playlist (a repeat removes nothing more).
  const removeEntries = $derived(
    view.kind === 'playlist' && engine.can('library')
      ? (items: string[]) => {
          rows = rows.filter((r) => !r.item || !items.includes(r.item));
          playlists.remove(view.id, items);
        }
      : undefined,
  );
  // Select mode's grips there: in its place here at once, and as the engine has it (it may refuse) once it has answered.
  // Not in a search's results, whose neighbours aren't the playlist's.
  const moveEntry = $derived(
    view.kind === 'playlist' && engine.can('library') && !area.browse.search
      ? (from: number, to: number) => {
          const items = rows.map((r) => r.item ?? '');
          rows = moveItem(rows, from, to);
          moving++;
          void playlists.move(view.id, items, from, to).then(() => moving--);
        }
      : undefined,
  );
  const first = $derived(rows[0]);
  const pageCloud = $derived(page ? pageMark(rows.map((r) => r.details), engine.linked) : null);
  /** The page's album or playlist as a member of the Downloaded group, and, with songs elsewhere or in the group, its Download or Remove download. */
  // An album online's is the library album its songs join once added (album artist and title, as the library keys it).
  const member: Downloadable | null = $derived(
    view.kind === 'album'
      ? { kind: 'album', album: view.key }
      : view.kind === 'playlist'
        ? { kind: 'playlist', id: view.id }
        : view.kind === 'release' && release
          ? { kind: 'album', album: `${release.artist}\u001f${release.title}` }
          : null,
  );
  /** Whether the page offers Download: an album online's would add the album first, then download it. */
  // shortcut: an album online offers no Download, since downloads skip streamed songs; offer it once #384 saves them.
  const downloadable = $derived(!!member && view.kind !== 'release' && (!!pageCloud || downloads.has(member)));
  const download = $derived(member && downloadable ? downloads.items([member])[0] : undefined);
  /** Add to library on an album online: the songs a source streams, saying which no source has. */
  async function addRelease() {
    const nowhere = rows.filter((r) => r.error).length;
    return addStreamed(engine, releaseMissing, addedNote(releaseMissing.length, nowhere));
  }
  /** Remove from library on an album online: the streamed songs Add put there (a repeat finds none left). */
  const releaseAdded = $derived(view.kind === 'release' ? releaseRemovable(rows) : []);
  const removeRelease = () => removeStreamed(engine, rows.flatMap((r) => (releaseAdded.includes(r.track.id) ? [r.track] : [])));
  /** Download: an album online's songs join the library first, so the album is there to download. */
  async function runDownload() {
    if (view.kind === 'release' && releaseMissing.length && !(await addRelease())) return;
    download?.run();
  }
  // An album's or playlist's ⋮ sheet also holds the page's own actions.
  const pageItems = $derived<MenuItem[]>([
    ...(playlist
      ? playlists.menu(playlist, () => views.back()).filter((item) => item.label !== 'Play')
      : []),
    // Download quality (Download itself is the page's button).
    ...(member && downloadable ? downloads.items([member]).slice(1) : []),
    // An album's songs in the library (not the missing ones a source shows), the streamed of them to remove.
    ...(view.kind === 'album' ? removeItems(engine, rows.flatMap((r) => (r.details ? [r.track] : []))) : []),
  ]);
  /** The page's cover and title fly from and to its card (`AlbumGrid`; an album online's, the artist page's or search's). */
  const card = view.kind === 'album' ? `album:${view.key}` : view.kind === 'playlist' ? `playlist:${view.id}` : view.kind === 'release' ? `release:${releaseKey(view)}` : '';
  const pageEmpty = $derived.by(() => {
    if (view.kind !== 'release') return 'No songs here yet.';
    if (!lookingUp) return 'Turn on Search online in Settings to see this album.';
    return releaseFailed ? `Couldn’t look it up: ${releaseFailed}` : 'No track list found for this album.';
  });
</script>

{#snippet toolbar()}
  <div class="actions">
    {#if collection || songView}
      {#if engine.can('playback')}
        <button class="tool" class:active={starting === 'shuffle'} aria-label="Shuffle" title="Shuffle" aria-busy={starting === 'shuffle'} onclick={() => start(true)}>
          <Icon name="shuffle" size={18} />
        </button>
        <button class="tool" class:active={starting === 'play'} aria-label="Play" title="Play" aria-busy={starting === 'play'} onclick={() => start(false)}>
          <Icon name="play" size={18} />
        </button>
      {/if}
      {#if searchable}
        <button class="tool" class:active={searching} aria-label="Search in {title}" title="Search" aria-pressed={searching} onclick={toggleSearch}>
          <Icon name="search" size={18} />
        </button>
      {/if}
      {#if songView}
        <button class="tool text" class:active={views.selecting} aria-pressed={views.selecting} onclick={() => (views.selecting = !views.selecting)}>Select</button>
      {/if}
      {#if releaseMissing.length && engine.can('library')}
        <button class="tool" aria-label="Add to library" title="Add the songs a source streams to your library" onclick={addRelease}>
          <Icon name="plus" size={18} />
        </button>
      {/if}
      {#if releaseAdded.length && engine.can('library')}
        <button class="tool active" aria-label="Remove from library" title="Remove the songs you added from your library" onclick={removeRelease}>
          <Icon name="check" size={18} />
        </button>
      {/if}
    {/if}
    <span class="grow"></span>
    {#if collection && optionsKey && sort && sortDefaults}
      <SortMenu rules={sort} defaults={sortDefaults} onchange={(rules) => settings.setView(optionsKey, { sort: rules })} />
    {:else if view.kind === 'songs'}
      <SortMenu rules={sortRules.rules[area.source]} defaults={DEFAULT_RULES} onchange={(rules) => sortRules.set(area.source, rules)} />
    {/if}
    {#if download && member}
      {@const on = downloads.has(member)}
      <button class="tool" class:active={on} aria-pressed={on} aria-label="Download" title={download.label} onclick={runDownload}>
        <DownloadMark {member} />
      </button>
    {:else if pageCloud}
      <span class="cloud" class:away={pageCloud.away} title={pageCloud.title} aria-label={pageCloud.title}><Icon name="cloud" size={18} /></span>
    {/if}
    {#if optionsKey}
      <button
        bind:this={more}
        class="tool"
        aria-label="{title} options"
        title="More"
        aria-haspopup="dialog"
        aria-expanded={views.options}
        onclick={() => (views.options = !views.options)}
      >
        <Icon name="more" size={18} />
      </button>
      {#if views.options}
        <ViewOptionsSheet
          {title}
          {view}
          cover={cover(view.kind === 'album' ? view.art : view.kind === 'release' ? (release?.art ?? view.art) : playlist?.art)}
          items={pageItems}
          key={optionsKey}
          {shownColumns}
          artistsLabel={view.kind === 'playlists' ? 'Show song counts' : 'Show artists'}
          from={more}
          onclose={() => (views.options = false)}
        />
      {/if}
    {/if}
  </div>
  {#if searching && searchable}
    <input
      class="search"
      type="search"
      placeholder="Search {title.toLowerCase()}"
      aria-label="Search {title}"
      use:focus
      value={query}
      oninput={(e) => search(e.currentTarget.value)}
      onkeydown={(e) => e.key === 'Escape' && (e.stopPropagation(), toggleSearch())}
    />
  {/if}
{/snippet}

{#snippet head()}
  <!-- A category's head scrolls with its list, so a cover flying back to a card under it lands where it shows. -->
  {#if category}
    <div class="head">
      <div class="title-row">
        <span class="dot" style:--c={category.colour} data-move={`dot:${category.kind}`}><Icon name={category.icon} size={22} /></span>
        <h1><span data-move={`category:${category.kind}`}>{category.label}</span></h1>
        {#if views.phone && view.kind === 'playlists' && engine.can('library')}
          <button class="tool" aria-label="New playlist" title="New playlist" onclick={() => playlists.create()}>
            <Icon name="plus" size={18} />
          </button>
        {/if}
      </div>
    {#if recents}
      <div class="segmented switch" role="radiogroup" aria-label="Show">
        {#each [['songs', 'Songs'], ['albums', 'Albums']] as const as [value, label] (value)}
          <button
            role="radio"
            aria-checked={show === value}
            class:active={show === value}
            onclick={() => {
              show = value;
              lastShown.set(view.kind, value);
              views.selecting = false;
            }}>{label}</button
          >
        {/each}
      </div>
    {/if}
      {@render toolbar()}
    </div>
  {/if}
{/snippet}

{#snippet hero()}
  <div class="hero">
    <div class="cover" data-move={`cover:${card}`}>
      <!-- The card's artwork until the songs arrive, so the cover it flew from never blinks out. -->
      <Artwork
        track={first?.track}
        art={playlist
          ? playlist.art
          : view.kind === 'release'
            ? (release?.art ?? view.art ?? undefined)
            : first?.details
              ? first.details.art
              : view.kind === 'album' && view.art
                ? view.art
                : undefined}
        {title}
      />
    </div>
    <h2 data-move={`title:${card}`}>{title}</h2>
    <p class="line">
      {#if view.kind === 'album'}
        {@const line = first ? albumLine(first.track, first.details) : { artist: view.artist ?? '', year: undefined }}
        <!-- The tile's artist until the songs arrive, so it has somewhere to fly to. -->
        <button class="artist-link" title="Go to artist" disabled={!line.artist} onclick={() => views.open({ kind: 'artist', name: line.artist })} data-move={`artist:${card}`}>{line.artist}</button>{line.year ? ` · ${line.year}` : ''}
      {:else if view.kind === 'release'}
        <!-- Only the artist, as the card it flew from names them: MusicBrainz answers slowly, and anything it added to
             this centred line mid-flight would move it. The edition below has the date. -->
        <button class="artist-link" title="Go to artist" onclick={() => views.open({ kind: 'artist', name: view.artist })} data-move={`artist:${card}`}>{view.artist}</button>
      {:else}{rows.length}
        {rows.length === 1 ? 'song' : 'songs'}{/if}
    </p>
    {#if release?.editions.length === 1}
      <p class="line">{editionLabel(release.editions[0])}</p>
    {:else if release && release.editions.length > 1}
      <select class="edition" aria-label="Edition" value={release.edition} onchange={(e) => (edition = e.currentTarget.value)}>
        {#each release.editions as ed (ed.id)}<option value={ed.id}>{ed.title !== release.title ? `${ed.title} · ` : ''}{editionLabel(ed)}</option>{/each}
      </select>
    {/if}
    {#if release?.failed}<p class="line">MusicBrainz didn’t answer ({release.failed}), so this is what the sources have.</p>{/if}
    {#if release?.source_failed}<p class="line">Couldn’t ask every source where this plays ({release.source_failed}).</p>{/if}
    {@render toolbar()}
  </div>
{/snippet}

<section class="view" aria-label={title} aria-busy={page && !isDemo && !arrived}>
  <!-- Phones have no bar here: back is the system button or a swipe, the home's menu by its title. -->
  {#if !views.phone}
  <header class="toolbar" {...drag}>
    <NavButton />
    {#if category}<span class="grow" {...drag}></span>{:else}<h1 {...drag}>{title}</h1>{/if}
    {#if view.kind === 'playlists' && engine.can('library')}
      <button class="icon-button" aria-label="New playlist" title="New playlist" onclick={() => playlists.create()}>
        <Icon name="plus" size={16} />
      </button>
    {/if}
    {#if view.kind === 'home'}
      <button class="icon-button" aria-label="More" title="More" aria-haspopup="menu" onclick={(e) => openBelow(e, libraryMenu(engine))}>
        <Icon name="more" size={16} />
      </button>
    {/if}
    <WindowButtons />
  </header>
  {/if}

  {#if views.phone && view.kind === 'home'}
    <div class="head">
      <div class="title-row">
        <h1>{title}</h1>
      </div>
    </div>
  {/if}

  <!-- The recents' Songs / Albums switch: the other list rises into place. -->
  <div class="body" use:swap={show}>
    {#if view.kind === 'home'}
      <ul class="categories">
        {#each categoriesFor(settings.current.ratings, engine.guest) as category (category.kind)}
          <li>
            <button onclick={() => views.open({ kind: category.kind })}>
              <span class="dot" style:--c={category.colour} data-move={`dot:${category.kind}`}><Icon name={category.icon} size={18} /></span>
              <span data-move={`category:${category.kind}`}>{category.label}</span>
            </button>
          </li>
        {/each}
      </ul>
    {:else if collection && options && optionsKey}
      <AlbumGrid
        bind:this={grid}
        bind:shownColumns
        bind:selecting={views.selecting}
        cardSize={150}
        at="view"
        items={view.kind === 'playlists' ? 'playlists' : view.kind === 'played' ? 'played' : 'albums'}
        sort={order}
        mode={options.mode}
        columns={options.columns ?? undefined}
        titles={options.titles}
        artists={options.artists}
        oncolumns={(columns) => optionsKey && settings.setView(optionsKey, { columns })}
        header={category ? head : undefined}
        onopen={(key, title, art, artist) =>
          views.open(view.kind === 'playlists' ? { kind: 'playlist', id: key, name: title } : { kind: 'album', key, title, art, artist })}
      />
    {:else if view.kind === 'search'}
      <SearchView />
    {:else if view.kind === 'artist'}
      <ArtistView name={view.name} memory={scrollKey(view)} />
    {:else if view.kind === 'artist-section'}
      <ArtistView name={view.name} section={view.section} memory={scrollKey(view)} />
    {:else if view.kind === 'downloaded'}
      {@render head()}
      <DownloadedView />
    {:else if view.kind === 'radio'}
      {@render head()}
      <RadioView />
    {:else if songView && options}
      <SongList
        bind:this={songList}
        bind:shownColumns
        bind:selecting={views.selecting}
        data={songs}
        mode={options.mode}
        columns={options.columns ?? undefined}
        titles={options.titles}
        artists={options.artists}
        inAlbum={view.kind === 'album' || view.kind === 'release'}
        header={page ? hero : category ? head : undefined}
        openAlbum={view.kind === 'album' || view.kind === 'release' ? undefined : openAlbum}
        onremove={removeEntries}
        onmove={moveEntry}
        memory={page ? undefined : scrollKey(view)}
      />
    {:else}
      <p class="placeholder">{viewTitle(view)} shows here soon.</p>
    {/if}
  </div>
</section>

<style>
  .view {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }

  .toolbar {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    height: 36px;
    padding: 0 var(--space-2) 0 var(--space-3);
    border-bottom: 1px solid var(--border);
    background: var(--surface);
    flex: none;
  }

  h1 {
    flex: 1;
    min-width: 0;
    margin: 0;
    overflow: hidden;
    font-size: 1em;
    font-weight: 700;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
  }

  .categories {
    margin: 0;
    padding: var(--space-2) 0;
    list-style: none;
  }

  .categories button {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    width: 100%;
    padding: var(--space-2) var(--space-3);
    border: 0;
    background: none;
    color: var(--text);
    font-size: 1.15em;
    text-align: left;
    cursor: pointer;
  }

  .categories button:hover {
    background: var(--hover);
  }

  .dot {
    display: grid;
    place-items: center;
    width: 40px;
    height: 40px;
    border-radius: 50%;
    background: var(--c);
    color: #fff;
    flex: none;
  }

  .grow {
    flex: 1;
    align-self: stretch;
  }

  .head {
    padding: var(--space-3) var(--space-3) var(--space-2);
    flex: none;
  }

  .title-row {
    display: flex;
    align-items: center;
    gap: var(--space-3);
  }

  .title-row .dot {
    width: 48px;
    height: 48px;
  }

  .head h1 {
    flex: 1;
    font-size: 1.8em;
  }

  .actions {
    position: relative;
    display: flex;
    align-items: center;
    gap: var(--space-2);
    margin-top: var(--space-3);
  }

  .tool {
    display: grid;
    place-items: center;
    width: 44px;
    height: 36px;
    padding: 0;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: none;
    color: var(--text);
    cursor: pointer;
  }

  /* The sort button matches the toolbar's. */
  .actions :global(.menu > .icon-button) {
    width: 44px;
    height: 36px;
    border: 1px solid var(--border);
    color: var(--text);
  }

  @media (max-width: 700px) {
    .tool {
      width: 40px;
    }

    .actions {
      gap: var(--space-1);
    }

    /* As heavy as the page title each one flies into. */
    .categories button {
      font-weight: 700;
    }
  }

  /* Sized like a tool, as the download button in its place is. */
  .cloud {
    display: grid;
    place-items: center;
    width: 36px;
    height: 36px;
    color: var(--text-muted);
  }

  .cloud.away {
    opacity: 0.45;
  }

  .tool.text {
    width: auto;
    padding: 0 var(--space-3);
    font-weight: 600;
  }

  .tool:hover,
  .tool.active {
    background: var(--hover);
  }

  .segmented {
    display: flex;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    overflow: hidden;
  }

  .segmented button {
    height: 36px;
    padding: 0 var(--space-3);
    border: 0;
    border-right: 1px solid var(--border);
    background: none;
    cursor: pointer;
  }

  .segmented button:last-child {
    border-right: 0;
  }

  /* The recents' Songs / Albums switch, on its own row under the title. */
  .switch {
    width: fit-content;
    margin-top: var(--space-3);
  }

  .segmented button.active {
    background: var(--accent);
    color: var(--accent-contrast);
    font-weight: 600;
  }

  .search {
    width: 100%;
    height: 36px;
    margin-top: var(--space-2);
    padding: 0 var(--space-3);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--surface-2);
    color: var(--text);
  }

  /* An album's or playlist's page: its cover, title and line, then the toolbar; it scrolls with the songs. */
  .hero {
    padding: var(--space-3) var(--space-3) var(--space-2);
    text-align: center;
  }

  .cover {
    width: min(100%, 320px);
    margin: 0 auto var(--space-3);
  }

  .cover :global(.art) {
    width: 100%;
    border-radius: var(--radius-sm);
  }

  .hero h2 {
    /* As wide as its words, so its cover-to-card flight lines up with the card's title. */
    width: fit-content;
    max-width: 100%;
    margin: 0 auto;
    font-size: 1.4em;
  }

  .line {
    margin: var(--space-1) 0 0;
    color: var(--text-muted);
  }

  /* An album online's edition switch (#378). */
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

  /* The album's artist opens their page (#377), looking just as it did. */
  .artist-link {
    padding: 0;
    border: 0;
    background: none;
    color: inherit;
    font: inherit;
    cursor: pointer;
  }

  .artist-link:disabled {
    cursor: default;
  }

  .artist-link:hover:enabled {
    text-decoration: underline;
  }

  .hero .actions {
    text-align: left;
  }

  .placeholder {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--space-2);
    margin: 0;
    padding: var(--space-4) var(--space-3);
    color: var(--text-muted);
  }
</style>
