<script lang="ts">
  import { onDestroy, tick, untrack, type Component } from 'svelte';
  import { setApp } from './lib/context';
  import { demoLibrary } from './lib/demo';
  import { SETTINGS_GROUPS, SettingsView, type SettingsGroup } from './lib/settingsView.svelte';
  import SettingsScreen from './lib/components/shell/SettingsScreen.svelte';
  import { EngineClient, engines, PlaybackPosition } from './lib/engine.svelte';
  import { addEngine, LOCAL_ID, switchTo } from './lib/engines';
  import { accentFromPixels, artPalette } from './lib/artAccent';
  import { ColourFade } from './lib/colourFade';
  import { lastArtPixels, rememberArtPixels } from './lib/artMemory';
  import { setBarIconsDark } from './lib/folders';
  import { LibraryClient } from './lib/library.svelte';
  import { installLayoutFiles } from './lib/layout/install';
  import { LayoutStore } from './lib/layout/store.svelte';
  import { SettingsStore } from './lib/settings.svelte';
  import { gesture, hideKeyboard, mapped, viewMap } from './lib/gestures';
  import { SYSTEM_THEMES, themeById } from './lib/themes';
  import { FONT_LIST } from './lib/themeFile';
  import { UserThemes } from './lib/userThemes.svelte';
  import { MediaQuery } from 'svelte/reactivity';
  import { PlayerSheet } from './lib/sheet.svelte';
  import CopyButton from './lib/components/CopyButton.svelte';
  import { openUrl } from './lib/openUrl';
  import { devGitHub, Updates } from './lib/updates.svelte';
  import { toasts } from './lib/toast.svelte';
  import { skippedLabel } from './lib/format';
  import { routeVolumeKeys } from './lib/volumeKeys';
  import { remoteMedia, routeRemoteButtons, showRemoteMedia } from './lib/remoteMedia';
  import { android } from './lib/android';
  import { routeBack } from './lib/back';
  import { parsePairLink } from './lib/discover';
  import { contextMenu } from './lib/contextMenu.svelte';
  import { applyDecorations } from './lib/windowChrome';
  import { shortcutFor } from './lib/shortcuts';
  import ResizeEdges from './lib/components/shell/ResizeEdges.svelte';
  import ContextMenu from './lib/components/ContextMenu.svelte';
  import ShortcutHelp from './lib/components/shell/ShortcutHelp.svelte';
  import Changelog from './lib/components/shell/Changelog.svelte';
  import LayoutEditor from './lib/components/shell/LayoutEditor.svelte';
  import ContentArea from './lib/components/shell/ContentArea.svelte';
  import ViewScreen from './lib/components/shell/ViewScreen.svelte';
  import { devViews, parseViewLink, Views, type View } from './lib/views.svelte';
  import { Stage } from './lib/motion/stage.svelte';
  import { Transition, type Drive } from './lib/motion/transition';
  import { landings } from './lib/motion/mover';
  import type { Swipe } from './lib/gestures';
  import PlaylistPrompt from './lib/components/playlists/PlaylistPrompt.svelte';
  import { Playlists } from './lib/playlists.svelte';
  import { Downloads } from './lib/downloads.svelte';
  import Nav from './lib/components/shell/Nav.svelte';
  import ExpandedPlayer from './lib/components/player/ExpandedPlayer.svelte';
  import FloatingPlayer from './lib/components/player/FloatingPlayer.svelte';
  import NowPlayingBar from './lib/components/player/NowPlayingBar.svelte';
  import PairPage from './lib/components/pairing/PairPage.svelte';
  import PendingRequest from './lib/components/pairing/PendingRequest.svelte';
  import JamDialog from './lib/components/jam/JamDialog.svelte';
  import { listenAlong } from './lib/listenAlong.svelte';
  import { devJam, jamLink, parseJamLink } from './lib/jam';

  const engine = new EngineClient();
  const position = new PlaybackPosition(engine);
  const settings = new SettingsStore();
  const library = new LibraryClient(engine, () => settings.current.thisDevice);
  const layout = new LayoutStore();
  const themes = new UserThemes();
  const sheet = new PlayerSheet();
  const settingsView = new SettingsView();
  const views = new Views();
  const playlists = new Playlists(engine);
  const downloads = new Downloads(engine, (title, detail, action) => playlists.confirm(title, detail, action));
  // `?dev-update=0.9.0` acts as the Android release app at 0.8.0, with that release on GitHub (faked); add
  // `&dev-addon=0.17.0` for a yt-dlp add-on with that runtime, where 0.18.1 is the newest.
  const devParam = (name: string) => (import.meta.env.DEV ? new URLSearchParams(location.search).get(name) : null);
  const devUpdate = devParam('dev-update');
  const devAddOn = devParam('dev-addon');
  // Always this app's own version, whichever engine it controls; a jam guest isn't bothered with it.
  const updates = new Updates(
    settings,
    engines.guest ? null : devUpdate ? '0.8.0' : (android?.releaseVersion() ?? null),
    devUpdate ? devGitHub(devUpdate) : undefined,
    () => {
      if (devAddOn) return { installed: `0.7.0 (youtubedl-android ${devAddOn})`, runtime: '0.18.1' };
      return android ? { installed: android.addOnVersion(), runtime: android.addOnRuntime() } : null;
    },
  );
  void updates.inFront();
  setApp({ engine, library, position, layout, themes, settings, sheet, settingsView, views, playlists, downloads, updates });
  // The lists are wanted everywhere: Add to playlist and Download menus, the Playlists and Downloaded views.
  $effect(() => playlists.sync());
  $effect(() => downloads.sync());
  $effect(() => downloads.saves.sync());
  // All Songs is the layout-arranged view on desktop, where it also stands in for the Library home (the left
  // panel); phones use no layouts and show it as a song view.
  const allSongs = $derived(!views.phone && (views.top.kind === 'songs' || views.top.kind === 'home'));
  onDestroy(() => engine.close());

  $effect(() => position.track());

  // Apply appearance settings to the document: the theme's colour tokens,
  // the accent and the density.
  const prefersDark = new MediaQuery('(prefers-color-scheme: dark)');
  /** Android's font size setting, which the page applies as part of its zoom (1 elsewhere). */
  const fontScale = android?.fontScale() ?? 1;
  const themeId = $derived(
    settings.current.theme === 'system'
      ? SYSTEM_THEMES[prefersDark.current ? 'dark' : 'light']
      : settings.current.theme,
  );
  // A removed or broken user theme falls back to the first built-in.
  const theme = $derived(themes.byId(themeId) ?? themeById(themeId));
  const colourFade = new ColourFade((token, value) => document.documentElement.style.setProperty(`--${token}`, value));
  $effect(() => {
    const { density, scale, font } = settings.current;
    const accent = art?.accent ?? settings.current.accent;
    const root = document.documentElement;
    colourFade.to({ ...theme.tokens, ...art?.tokens, accent });
    root.style.colorScheme = art?.scheme ?? theme.scheme;
    setBarIconsDark(root.style.colorScheme === 'light');
    // The user's own font beats the theme's, which beats the app's.
    for (const [prop, themed] of [['--font-sans', theme.fonts?.sans], ['--font-mono', theme.fonts?.mono]] as const) {
      const value = (prop === '--font-sans' && FONT_LIST.test(font) && font) || themed;
      if (value) root.style.setProperty(prop, value);
      else root.style.removeProperty(prop);
    }
    // Zoom on the root scales everything, but media queries (the 700px phone
    // breakpoint) still see real pixels. On Android it includes the system font
    // size, which the WebView leaves to the page (`MainActivity.kt`), so text
    // grows with the rest and what is measured is what is drawn.
    // The shell is sized in viewport units, so it divides the zoom back out to fit the window.
    const zoom = (scale / 100) * fontScale;
    root.style.zoom = zoom === 1 ? '' : String(zoom);
    root.style.setProperty('--scale', String(zoom));
    root.dataset.density = density;
    root.style.setProperty('--accent-contrast', contrastFor(accent));
  });

  $effect(() => void applyDecorations(settings.current.ownDecorations));

  // Waveforms for the playing track and the next two, so the seek bar has them when they play (#16).
  $effect(() => {
    const current = engine.current;
    if (settings.current.seekBar !== 'waveform' || !current) return;
    const next = engine.player?.context?.next;
    const upcoming = [
      ...engine.queue,
      ...(next == null ? [] : engine.context.items.slice(Math.max(0, next - engine.context.offset))),
    ];
    // Untracked: the waveforms arriving mustn't rerun this.
    untrack(() => library.prefetchWaveforms([current, ...upcoming.slice(0, 2)].map((item) => item.track)));
  });

  // The playing track's art: 16px of pixels sampled from the art once
  // per track (and cached per art id), never while idle. It asks for the
  // 256px size the album grid already loaded, so it is usually a cache hit.
  // Starts in the last cover's colours, so a restart doesn't flash the theme's.
  // Songs skipped because their device couldn't be reached: one toast, replaced as the count grows (an error's lasts until the next skip).
  let skippedToast: number | undefined;
  let skipped = 0;
  $effect(() => {
    const unreachable = engine.player?.unreachable;
    const now = unreachable?.skipped ?? 0;
    if (unreachable && now > skipped) {
      if (skippedToast) toasts.dismiss(skippedToast);
      skippedToast = toasts.show(skippedLabel(unreachable), 'error');
    }
    skipped = now;
  });

  let artPixels = $state<Uint8ClampedArray | null>(lastArtPixels());
  $effect(() => rememberArtPixels(artPixels));
  const pixelCache = new Map<string, Uint8ClampedArray | null>();
  // `undefined` until the engine says what plays and while the track's details are looked up: keep the last colours rather than flashing the theme's.
  const artId = $derived.by(() => {
    if (settings.current.artColours === 'off') return null;
    if (!engine.player) return undefined;
    if (!engine.current) return null;
    const details = library.details(engine.current.track);
    // A streamed song isn't in the library (or has no cover there): its own art, as Artwork shows it.
    return details === undefined ? undefined : (details?.art ?? engine.current.track.art ?? null);
  });
  $effect(() => {
    const id = artId;
    if (id === undefined) return;
    if (!id) {
      artPixels = null;
      return;
    }
    if (pixelCache.has(id)) {
      artPixels = pixelCache.get(id)!;
      return;
    }
    let stale = false;
    const img = new Image();
    img.crossOrigin = 'anonymous';
    img.onload = () => {
      const ctx = document.createElement('canvas').getContext('2d', { willReadFrequently: true })!;
      ctx.canvas.width = ctx.canvas.height = 16;
      let pixels: Uint8ClampedArray | null = null;
      try {
        ctx.drawImage(img, 0, 0, 16, 16);
        pixels = ctx.getImageData(0, 0, 16, 16).data;
      } catch {
        // Tainted canvas (art served from another origin): keep the theme's colours.
      }
      pixelCache.set(id, pixels);
      if (!stale) artPixels = pixels;
    };
    img.onerror = () => !stale && (artPixels = null);
    img.src = library.artUrl(id, 256);
    return () => (stale = true);
  });
  // What the cover changes: accent only, or also the theme's backgrounds and text.
  const art = $derived.by(() => {
    const mode = settings.current.artColours;
    if (!artPixels || mode === 'off') return null;
    if (mode === 'accent') return { scheme: theme.scheme, tokens: {}, accent: accentFromPixels(artPixels, theme.tokens.bg) };
    return artPalette(artPixels, theme, mode);
  });

  /** Black or white text, whichever reads better on the accent colour. */
  function contrastFor(color: string): string {
    const probe = document.createElement('span');
    probe.style.color = color;
    document.body.append(probe);
    const [r, g, b] = getComputedStyle(probe).color.match(/\d+(\.\d+)?/g)?.map(Number) ?? [0, 0, 0];
    probe.remove();
    return 0.299 * r + 0.587 * g + 0.114 * b > 150 ? '#111111' : '#ffffff';
  }

  // In-app shortcuts (the table is in lib/shortcuts.ts). Plain keys leave
  // buttons, sliders and list rows to their own handling.
  let helpOpen = $state(false);
  const typing = (t: EventTarget | null) => !!(t as Element | null)?.closest?.('input, textarea, select, [contenteditable="true"]');
  const focusable = (t: EventTarget | null) => !!(t as Element | null)?.closest?.('button, a, [tabindex]');

  async function onShortcut(e: KeyboardEvent) {
    if (e.key === 'b' && (e.ctrlKey || e.metaKey) && !views.phone) {
      e.preventDefault();
      settings.set('navCollapsed', !settings.current.navCollapsed);
      return;
    }
    if (e.defaultPrevented || helpOpen || typing(e.target)) return;
    const id = shortcutFor(e);
    if (!id || ((e.key === ' ' || e.key.startsWith('Arrow')) && focusable(e.target))) return;
    e.preventDefault();
    const seek = (by: number) => engine.run({ type: 'seek', position_ms: Math.max(0, position.ms + by) });
    switch (id) {
      case 'play_pause': engine.run({ type: 'toggle_playback' }); break;
      case 'seek_back': seek(-5000); break;
      case 'seek_forward': seek(5000); break;
      case 'previous': engine.run({ type: 'previous' }); break;
      case 'next': engine.run({ type: 'next' }); break;
      case 'help': helpOpen = true; break;
      case 'settings': if (settingsView.group) settingsView.close(); else settingsView.open(); break;
      case 'search':
        settingsView.close();
        await tick();
        document.querySelector<HTMLInputElement>('input[aria-label="Search the library"]')?.focus();
        break;
    }
  }

  // The app has its own interactions; the browser's context menu ("Inspect",
  // "Reload"…) only makes sense in text fields.
  function onContextMenu(e: MouseEvent) {
    const target = e.target as HTMLElement;
    if (!target.closest('input, textarea, [contenteditable="true"]')) e.preventDefault();
  }

  // Dropping .kdl files anywhere installs them as layouts or themes.
  let dragDepth = $state(0);
  const hasFiles = (e: DragEvent) => e.dataTransfer?.types.includes('Files') ?? false;

  function onDragEnter(e: DragEvent) {
    if (hasFiles(e)) dragDepth++;
  }
  function onDragLeave(e: DragEvent) {
    if (hasFiles(e)) dragDepth = Math.max(0, dragDepth - 1);
  }
  function onDragOver(e: DragEvent) {
    if (hasFiles(e)) e.preventDefault();
  }
  function onDrop(e: DragEvent) {
    if (!hasFiles(e)) return;
    e.preventDefault();
    dragDepth = 0;
    void installLayoutFiles(layout, e.dataTransfer?.files ?? [], themes);
  }

  // Development only (stripped from builds): URL parameters that set up a
  // state for visual checks in other webviews, e.g.
  // ?dev-layout=builtin:details.kdl&dev-theme=light&dev-play=5&dev-sheet=1 (also dev-changelog)
  let StressTest = $state<Component | null>(null);
  if (import.meta.env.DEV) {
    const params = new URLSearchParams(location.search);
    const devLayout = params.get('dev-layout');
    if (devLayout) layout.select(devLayout);
    const devTheme = params.get('dev-theme');
    if (devTheme) settings.current.theme = devTheme;
    const devArt = params.get('dev-art');
    if (devArt) settings.current.artColours = devArt as typeof settings.current.artColours;
    if (params.get('dev-player') === 'floating') settings.current.player = 'floating';
    const devScale = Number(params.get('dev-scale'));
    if (devScale) settings.current.scale = devScale;
    const devFont = params.get('dev-font');
    if (devFont !== null) settings.current.font = devFont;
    if (params.has('dev-sheet')) sheet.expand();
    const step = params.get('dev-sheet');
    if (step === 'half' || step === 'full') sheet.step = step;
    if (params.has('dev-lyrics')) sheet.step = 'lyrics';
    if (params.has('dev-changelog')) views.changelog = true;
    const devView = devViews(params.get('dev-view') ?? '');
    if (devView) views.stack = devView;
    if (params.has('dev-arrange')) layout.arranging = true;
    const devSettings = params.get('dev-settings') as SettingsGroup;
    if (SETTINGS_GROUPS.includes(devSettings)) settingsView.open(devSettings);
    if (params.has('dev-pair')) settingsView.pairing = true;
    if (params.has('dev-jam')) {
      views.jam = true;
      // A made-up session, shown over the engine's state until its next pairing event.
      $effect(() => {
        const state = engine.pairing;
        if (state && !state.jam.session) engine.pairing = devJam(state, params.get('dev-jam') === 'empty');
      });
    }
    if (params.has('dev-add-engine')) settingsView.addingEngine = true;
    // A second engine to switch to, e.g. ?dev-engine=127.0.0.1:7711&dev-token=…
    const devEngine = params.get('dev-engine');
    if (devEngine) engines.update((list) => addEngine(list, { id: devEngine, name: devEngine, addresses: [devEngine], token: params.get('dev-token') }));
    // Holds the next transition at this progress, to inspect a frame (?dev-scrub=0.3).
    const devScrub = params.get('dev-scrub');
    if (devScrub !== null) Transition.hold = Math.min(1, Math.max(0, Number(devScrub) || 0));
    (globalThis as { motifLandings?: typeof landings }).motifLandings = landings;
    if (params.has('dev-stress')) import('./lib/components/StressTest.svelte').then((m) => (StressTest = m.default));
    const devPlay = params.get('dev-play');
    if (devPlay !== null) {
      $effect(() => {
        if (engine.status === 'open') {
          engine.run({ type: 'set_context', tracks: demoLibrary, start: Number(devPlay), kind: 'list', label: 'Library' });
        }
      });
    }
  }

  const remote = engines.current.id !== LOCAL_ID;
  // Lost for a second, not a blip (a guest changing networks redials in less): only then the notice shows.
  let lost = $state(false);
  $effect(() => {
    if (engine.status !== 'closed') {
      lost = false;
      return;
    }
    const timer = setTimeout(() => (lost = true), 1000);
    return () => clearTimeout(timer);
  });
  // A jam guest controls nothing of the host's: the phone's keys and notification stay its own.
  $effect(() => (remote && !engine.guest ? routeVolumeKeys(engine) : undefined));
  // Apart from the updates below, so each change redraws the notification instead of hiding it first.
  const remoteControls = $derived(remote && !engine.guest && settings.current.remoteControls);
  $effect(() => (remoteControls ? routeRemoteButtons(engine) : undefined));
  $effect(() => {
    if (!remoteControls) return;
    const art = library.details(engine.current?.track)?.art;
    const cover = art ? library.artUrl(art, 512, true) : null;
    showRemoteMedia(remoteMedia(engine.status, engine.player, position.at(Date.now()), cover));
  });

  // Opened by a motif:// link (`MainActivity.kt`): a launcher shortcut shows its view; a host's
  // pairing page ("Open in Motif") pairs as if its QR was scanned.
  const takeLink = () => {
    const text = android?.takeLink();
    if (!text) return;
    const view = parseViewLink(text);
    const link = parsePairLink(text);
    const jam = parseJamLink(text);
    if (view) {
      settingsView.close();
      sheet.collapse();
      views.show(view);
    } else if (link) settingsView.pairWith(link);
    else if (jam) views.joinJam(jam);
    else toasts.show("That isn't a Motif link.");
  };
  (globalThis as { motifLinkArrived?: () => void }).motifLinkArrived = takeLink;
  takeLink();

  // A jam's link opens the host's own page (or this dev server's, or the static guest page) at …/jam: join it.
  const jamTicket = location.pathname.endsWith('/jam') ? parseJamLink(location.href) : null;
  if (jamTicket) {
    // Taken: leaving the jam later starts the app over without asking again.
    history.replaceState(null, '', `${location.pathname.slice(0, -'jam'.length)}${location.search}`);
    // `?dev-join=<name>` joins it at once, to look at the guest's view without clicking.
    const devJoin = import.meta.env.DEV ? new URLSearchParams(location.search).get('dev-join') : null;
    if (devJoin && !engines.guest) void engines.join(jamTicket, devJoin);
    else if (!engines.guest) views.joinJam(jamTicket);
  }
  // `?dev-listen` (with `dev-join`): plays along at once, as "Play here too" (dev-mute keeps it silent).
  if (import.meta.env.DEV && engines.guest && new URLSearchParams(location.search).has('dev-listen')) {
    void listenAlong.start(engines.guest, settings.current.outputDelay);
  }

  let editing = $state(false);

  // Android back closes the topmost layer. Menus and dialogs close through
  // their own Esc handling (the pair dialog also cancels its code there).
  /**
   * The music area's screens (`lib/motion/stage.svelte.ts`): a view, desktop's
   * All Songs (the layout's), or Settings (phones: its list and each group
   * are screens of their own). Each has a key; the same key is the same screen.
   */
  type Shown = { key: string; depth: number; over: boolean } & (
    | { kind: 'view'; view: View }
    | { kind: 'songs' }
    | { kind: 'settings'; page?: 'list' | SettingsGroup }
  );
  /** The screen for the views' stack `stack`. */
  function viewScreen(stack: View[]): Shown {
    const top = stack.at(-1)!;
    if (!views.phone && (top.kind === 'songs' || top.kind === 'home')) return { key: 'songs', depth: stack.length, over: false, kind: 'songs' };
    return { key: `view:${JSON.stringify(top)}`, depth: stack.length, over: false, kind: 'view', view: top };
  }
  /** Phones' Settings covers the bar too, so its screens sit over it. */
  function settingsScreen(page?: 'list' | SettingsGroup): Shown {
    const deep = page !== undefined && page !== 'list' ? 2 : 1;
    return { key: `settings:${page ?? ''}`, depth: views.stack.length + deep, over: views.phone, kind: 'settings', page };
  }
  const phonePage = () => (settingsView.list ? 'list' : settingsView.group!);
  const current = $derived(settingsView.group ? settingsScreen(settingsView.phone ? phonePage() : undefined) : viewScreen(views.stack));
  /** Where back goes, drawn beneath while a swipe back decides. */
  const under = $derived.by((): Shown | null => {
    if (settingsView.group) return settingsView.phone && !settingsView.list ? settingsScreen('list') : viewScreen(views.stack);
    if (!views.parent) return null;
    return viewScreen(views.stack.length > 1 ? views.stack.slice(0, -1) : [views.parent]);
  });
  let stageEl = $state<HTMLElement>();
  const stage = new Stage<Shown>(untrack(() => current), () => stageEl);
  $effect(() => {
    const next = current;
    untrack(() => stage.go(next));
  });

  const goBack = () => (settingsView.group ? settingsView.back() : views.back());
  /** The swipe back under way, which finishing the swipe (or Android's back) releases. */
  let backing: Drive | null = null;
  /**
   * What a swipe back (touch, or Android's predictive back) moves: once the
   * finger moves, the screen it goes back to is mounted beneath and the
   * change follows the finger, then finishes or springs back.
   */
  function backDrag(): Drive | undefined {
    const to = under;
    if (!to) return undefined;
    const drive = (backing = stage.drag(to, goBack));
    return {
      seek: (p) => drive.seek(p),
      release(commit) {
        if (backing === drive) backing = null;
        drive.release(commit);
      },
    };
  }
  /** The same, for a touch swipe right. */
  const swipeBackDrag: Swipe = (way) => {
    const drive = way > 0 ? backDrag() : undefined;
    return drive ? { drive, distance: stageEl?.getBoundingClientRect().width || innerWidth } : null;
  };
  /** Back by a swipe that is driving the change (it lets go), or at once. */
  const back = () => {
    const b = backing;
    backing = null;
    if (b) b.release(true);
    else goBack();
  };
  const escape = () => document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  $effect(() =>
    routeBack(() => [
      { open: settingsView.scanning, close: () => void import('@tauri-apps/plugin-barcode-scanner').then((s) => s.cancel()) },
      { open: contextMenu.items.length > 0, close: escape },
      { open: views.options, close: () => (views.options = false) },
      { open: views.pickMenu, close: () => (views.menu = null) },
      { open: views.selecting, close: () => (views.selecting = false) },
      { open: views.sorting, close: () => (views.sorting = false) },
      { open: !!playlists.asking, close: () => playlists.answer(null) },
      { open: helpOpen || views.changelog || settingsView.pairing || settingsView.addingEngine, close: escape },
      { open: editing, close: () => (editing = false) },
      { open: layout.arranging, close: () => (layout.arranging = false) },
      { open: !!settingsView.group, close: back, follow: backDrag },
      { open: sheet.open, close: () => sheet.back() },
      { open: !!views.menu, close: () => (views.menu = null) },
      { open: !!views.parent, close: back, follow: backDrag },
    ]),
  );
  const player = $derived(settings.current.player);
  /** Forward to the view back last left, from the Library home only. */
  const forward = () => {
    if (!settingsView.group && views.top.kind === 'home') views.forward();
  };
  /** Touch: swiping right on a view or Settings goes back, swiping left on the Library home forward, unless the press drags a control or scrolls a row (Search's chips) sideways. */
  function swipeBack(e: PointerEvent) {
    if ((e.target as Element).closest('[role="slider"], input, textarea, .resize, .divider, .grip, .chips')) return;
    // The screen follows the finger, when there is somewhere to go back to.
    gesture(
      e,
      viewMap(mapped(settings.current.gestures, 'view'), !settingsView.group && views.top.kind === 'home'),
      { back, forward },
      swipeBackDrag,
    );
  }
</script>

<svelte:document oncontextmenu={onContextMenu} onvisibilitychange={() => document.visibilityState === 'visible' && updates.inFront()} />
<svelte:window onkeydown={onShortcut} ondragenter={onDragEnter} ondragleave={onDragLeave} ondragover={onDragOver} ondrop={onDrop} />

{#snippet update(text: string, url: string, dismiss: () => void)}
  <div class="update" role="status">
    <span>{text}</span>
    <button class="button primary" onclick={() => openUrl(url)}>Download</button>
    <button class="icon-button" aria-label="Dismiss" onclick={dismiss}>×</button>
  </div>
{/snippet}

<!-- A jam's link in a browser the page's host doesn't know: join it here (its dialog also offers the app). -->
{#if engine.unpaired && !remote && !jamTicket}
  <PairPage unpaired />
{:else}
<div class="shell">
  <Nav />

  <div class="body">
    {#if engine.guest}
      <!-- From a second without the host on: no connection, or one that stopped answering (a dead network). -->
      {#if (lost || !engine.answering) && !engine.gone && !engine.unpaired}
        {@const g = engines.guest}
        <!-- A browser on the host's own page: a phone host that left its trusted Wi-Fi is still in reach over the relay (#354). -->
        {@const hosted = g && !g.tunnel && !('__TAURI_INTERNALS__' in window) && g.ticket.relay ? jamLink(g.ticket) : null}
        <div class="error notice" role="status">
          <span>Reconnecting to {engines.current.name}…{hosted ? ' It may have left this Wi-Fi: the jam link reaches it over the internet.' : ''}</span>
          {#if hosted}<a class="button primary" href={hosted}>Open the jam link</a>{/if}
          <button class="button" onclick={() => engines.leave()}>Leave jam</button>
        </div>
      {/if}
    {:else if remote && (engine.unpaired || lost)}
      <div class="error notice" role="alert">
        <span>{engine.unpaired ? `${engines.current.name} no longer accepts this device.` : `Can't reach ${engines.current.name}.`}</span>
        <button class="button" onclick={() => engines.update((list) => switchTo(list, LOCAL_ID))}>Switch to this device</button>
      </div>
    {/if}
    {#if engine.error}
      <div class="error" role="alert">
        <span>{engine.error}</span>
        <CopyButton text={engine.error} />
        <button class="icon-button" aria-label="Dismiss" onclick={() => (engine.error = null)}>×</button>
      </div>
    {/if}
    {#if updates.asking}
      <div class="update" role="status">
        <span>Check for new versions? Motif asks GitHub once a day.</span>
        <button class="button primary" onclick={() => updates.allow(true)}>Yes</button>
        <button class="button" onclick={() => updates.allow(false)}>No</button>
      </div>
    {:else if updates.notice}
      {@const { version, url } = updates.notice}
      {@render update(`Motif ${version} is available`, url, () => updates.dismiss())}
    {:else if updates.addOnNotice}
      {@render update('The yt-dlp add-on has an update', updates.addOnNotice, () => updates.dismissAddOn())}
    {/if}

    <main onpointerdown={swipeBack} ontouchmove={hideKeyboard} bind:this={stageEl}>
      {#each stage.shown as s (s.key)}
        <div class="screen" class:over={s.over} data-screen={s.key} inert={s.key !== current.key}>
          {#if s.kind === 'settings'}
            <SettingsScreen page={s.page} />
          {:else if s.kind === 'songs'}
            {#key `${layout.source}/${layout.activeId}`}
              <ContentArea onEditLayout={() => (editing = true)} />
            {/key}
          {:else}
            <ViewScreen view={s.view} />
          {/if}
        </div>
      {/each}
    </main>

    <!-- Phones always have the bar: it holds the view buttons and the menu. -->
    {#if player === 'bar' || views.phone}<NowPlayingBar />{/if}

    <ExpandedPlayer />
  </div>

  <!-- Hidden, not unmounted, while the sheet is open: it collapses back into it. -->
  {#if player === 'floating' && !views.phone}<FloatingPlayer />{/if}
</div>

{#if helpOpen}<ShortcutHelp onClose={() => (helpOpen = false)} />{/if}
<!-- A guest the host let go sees why at once. -->
{#if views.jam || engine.gone || (engine.guest && engine.unpaired)}<JamDialog onClose={() => (views.jam = false)} />{/if}
{#if views.changelog}<Changelog onClose={() => (views.changelog = false)} />{/if}

<ContextMenu />
<PlaylistPrompt />
<ResizeEdges />

{#if StressTest}<StressTest />{/if}

{#if editing}<LayoutEditor onClose={() => (editing = false)} />{/if}

{#if dragDepth > 0}
  <div class="drop-overlay" aria-hidden="true"><span>Drop a .kdl file to install it as a layout or theme</span></div>
{/if}
{/if}

<div class="toasts" role="status">
  <!-- Every Full client is asked, not only the one that showed the code. -->
  {#if !settingsView.pairing}
    {#each engine.pairing?.pending ?? [] as request (request.id)}
      <div class="toast"><PendingRequest {request} /></div>
    {/each}
  {/if}
  {#each toasts.items as toast (toast.id)}
    <div class="toast {toast.kind}">
      <button class="message selectable" onclick={() => !getSelection()?.toString() && toasts.dismiss(toast.id)}>{toast.message}</button>
      {#if toast.action}
        {@const action = toast.action}
        <button class="action" onclick={() => (toasts.dismiss(toast.id), action.run())}>{action.label}</button>
      {/if}
      {#if toast.kind === 'error'}<CopyButton text={toast.message} />{/if}
    </div>
  {/each}
</div>

<style>
  .shell {
    display: flex;
    height: calc(100vh / var(--scale, 1));
    height: calc(100dvh / var(--scale, 1));
    padding: env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left);
  }

  .body {
    position: relative;
    flex: 1;
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  main {
    flex: 1;
    min-height: 0;
    /* The leaving screen and the arriving one share the area while they change over. */
    display: grid;
    grid-template: minmax(0, 1fr) / minmax(0, 1fr);
    /* Sideways moves are swipes (back, queue a row), not browser pans. */
    touch-action: pan-y;
  }

  .screen {
    grid-area: 1 / 1;
    min-height: 0;
  }

  /* A sideways touch in a view or Settings is a swipe (back, queue a row), never the browser's pan,
     which cancels the finger. touch-action stops at the nearest scroller, so main's pan-y doesn't reach
     the lists; zero specificity, so a component's own value wins. Search's chips scroll sideways, and
     desktop's layouts (All Songs) keep theirs for wide tables. */
  :global(:where(main .view *, main .screen > .screen *)) {
    touch-action: pan-y;
  }

  :global(:where(main .view .chips, main .view .chips *)) {
    touch-action: auto;
  }

  .screen.over {
    position: fixed;
    inset: 0;
    z-index: 30;
  }

  .error,
  .update {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--space-1) var(--space-3);
    background: color-mix(in srgb, var(--danger) 18%, var(--surface));
    border-bottom: 1px solid var(--danger);
    flex: none;
  }

  .update {
    gap: var(--space-2);
    background: var(--surface);
    border-color: var(--border);
  }

  .error span,
  .update span {
    flex: 1;
  }

  /* Over the music area, not above it: it comes and goes without moving the page. Over the desktop's
     expanded player too. */
  .notice {
    position: absolute;
    top: 0;
    left: 0;
    right: 0;
    z-index: 31;
  }

  .drop-overlay {
    position: fixed;
    inset: 0;
    z-index: 50;
    display: grid;
    place-items: center;
    border: 2px dashed var(--accent);
    background: color-mix(in srgb, var(--bg) 80%, transparent);
    font-weight: 600;
    pointer-events: none;
  }

  .toasts {
    position: fixed;
    left: 50%;
    bottom: calc(var(--bar-height) + env(safe-area-inset-bottom) + 16px);
    z-index: 60;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--space-2);
    transform: translateX(-50%);
    pointer-events: none;
  }

  .toast {
    max-width: min(520px, calc((100vw - 32px) / var(--scale, 1)));
    padding: var(--space-2) var(--space-3);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--surface);
    box-shadow: var(--shadow);
    display: flex;
    align-items: center;
    gap: var(--space-2);
    pointer-events: auto;
  }

  .toast .message {
    padding: 0;
    border: 0;
    background: none;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
  }

  .toast.error {
    border-color: var(--danger);
  }

  .toast .action {
    flex: none;
    padding: var(--space-1) var(--space-2);
    border: 0;
    border-radius: var(--radius-sm);
    background: none;
    color: var(--accent);
    font: inherit;
    font-weight: 600;
    cursor: pointer;
  }

  .toast .action:hover {
    background: var(--hover);
  }

  @media (max-width: 700px) {
    .shell {
      flex-direction: column;
    }

    /* On phones the expanded player covers everything, tab bar included. */
    .body {
      position: static;
    }

    /* Placed in the screen, then (the body isn't): below the status bar, and over the full-screen sheet. */
    .notice {
      top: env(safe-area-inset-top);
      left: env(safe-area-inset-left);
      right: env(safe-area-inset-right);
      z-index: 46;
    }

    /* Above the bottom bar (player, progress, view buttons). */
    .toasts {
      bottom: calc(148px + env(safe-area-inset-bottom));
    }
  }
</style>
