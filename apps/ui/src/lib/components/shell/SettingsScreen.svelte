<script lang="ts">
  import { PRESETS, presetOf } from '../../access';
  import { QUALITIES } from '../../downloads.svelte';
  import { getApp } from '../../context';
  import type { MobileData } from '../../protocol/MobileData';
  import type { Preset } from '../../protocol/Preset';
  import type { SourceKind } from '../../protocol/SourceKind';
  import type { Quality } from '../../protocol/Quality';
  import type { QualityFor } from '../../protocol/QualityFor';
  import type { Scope } from '../../protocol/Scope';
  import type { SourceStatus } from '../../protocol/SourceStatus';
  import AddEngineDialog from '../pairing/AddEngineDialog.svelte';
  import PairDialog from '../pairing/PairDialog.svelte';
  import { android } from '../../android';
  import { APP_ICONS } from '../../appIcons';
  import { addDownloadFolder, addFolder, androidStorage } from '../../folders';
  import { installTheme } from '../../layout/install';
  import { openUrl } from '../../openUrl';
  import { moveItem } from '../../reorder';
  import type { ReplayGainMode } from '../../protocol/ReplayGainMode';
  import type { ReplayGainSettings } from '../../protocol/ReplayGainSettings';
  import type { Settings } from '../../settings.svelte';
  import type { SettingsGroup } from '../../settingsView.svelte';
  import { SYSTEM_THEMES, THEMES, themeById } from '../../themes';
  import { trackTitle } from '../../format';
  import CopyButton from '../CopyButton.svelte';
  import Icon from '../Icon.svelte';
  import Ring from '../Ring.svelte';
  import ReorderList from '../ReorderList.svelte';
  import Scrollbar from '../Scrollbar.svelte';
  import ShortcutList from './ShortcutList.svelte';
  import Slider from '../Slider.svelte';
  import { CHOICES, mapped, type Action, type Gesture, type Surface } from '../../gestures';
  import { FONT_LIST } from '../../themeFile';
  import { kdlAccept, isAndroid } from '../../platform';
  import { canDecorate } from '../../windowChrome';
  import { canDiscover } from '../../discover';
  import { canShowRemoteMedia } from '../../remoteMedia';
  import { engines, withToken } from '../../engine.svelte';
  import { JAM_PAGE } from '../../jam';
  import { canListenAlong, listenAlong } from '../../listenAlong.svelte';
  import { GROUP_INFO, phoneGroups, searchSettings } from '../../settingsSearch';
  import { SETTINGS_GROUPS } from '../../settingsView.svelte';
  import { awayLink, LOCAL_ID, switchTo } from '../../engines';
  import { forgetWifi, trustedWifi, trustWifi, wifiNow, type Wifi } from '../../wifi';
  import { deviceRows, REACH_LABELS } from '../../devices';
  import WindowButtons from './WindowButtons.svelte';

  // `page`: phones show the list and each group as screens of their own, each fixed to its page; desktop's follows the group.
  const { page }: { page?: 'list' | SettingsGroup } = $props();
  const { settings, themes, engine, library, settingsView, updates, downloads } = getApp();
  /** The page showing now (not one leaving, or one beneath a swipe back), which owns the dialogs and Esc. */
  const active = $derived(page === undefined || page === (settingsView.list ? 'list' : settingsView.group));
  let panel = $state<HTMLElement>();

  const groups = SETTINGS_GROUPS.map((id) => ({ id, label: GROUP_INFO[id].label }));

  // The phone's search icon swaps the title for a box that filters settings by name.
  let searching = $state(false);
  let find = $state('');
  const results = $derived(searchSettings(find, true));
  const showList = $derived(page === undefined ? settingsView.phone && settingsView.list : page === 'list');
  function pick(g: SettingsGroup) {
    searching = false;
    find = '';
    settingsView.open(g);
  }
  const focusOnMount = (node: HTMLElement) => node.focus();
  const group = $derived(page && page !== 'list' ? page : settingsView.group);
  const title = $derived(showList || !group ? 'Settings' : GROUP_INFO[group].label);
  /** What a group's controls need; other devices see that they can't change it. */
  const needs: Partial<Record<SettingsGroup, Scope>> = { library: 'library', playback: 'settings', integrations: 'settings', sources: 'settings', devices: 'pairing' };
  const allowed = $derived(!group || !needs[group] || engine.can(needs[group]));

  const LOG_ACTIONS: Record<string, string> = {
    paired: 'paired automatically',
    approved: 'approved',
    denied: 'denied',
    revoked: 'removed',
    renamed: 'renamed',
    preset_changed: 'access changed',
    linked: 'linked',
  };
  /** The device whose Remove waits for a second click. */
  let removing = $state<string | null>(null);
  const engineTime = (ms: number) =>
    new Date(ms - engine.clockOffset).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });
  function rename(device: string, current: string, input: HTMLInputElement) {
    const name = input.value.trim();
    if (!name) input.value = current;
    else if (name !== current) engine.pair({ type: 'rename', device, name });
  }

  function renameEngine(current: string, input: HTMLInputElement) {
    const name = input.value.trim();
    if (!name) input.value = current;
    else if (name !== current) engine.pair({ type: 'set_name', name });
  }

  /** This phone's own icon, whichever engine is in control; Android keeps the choice. */
  let appIcon = $state(android?.appIcon());
  function pickAppIcon(id: string) {
    android?.setAppIcon(id);
    appIcon = android?.appIcon();
  }

  /** Android only: rechecked when the app comes back from the system toggle. */
  const storage = androidStorage();
  let allFilesAccess = $state(storage?.hasAllFilesAccess() ?? true);

  /** Back from another app (the system's settings, installing the yt-dlp add-on): looks again at what it may have changed. */
  function backInView() {
    allFilesAccess = storage?.hasAllFilesAccess() ?? true;
    const sources = engine.sources;
    // An unchanged source change makes the engine look for the add-on app again.
    if (document.visibilityState === 'visible' && sources?.add_on.companion && sources.sources.length) {
      engine.setSource({ source: sources.sources[0].id });
    }
  }

  // Devices come and go; refresh the list whenever Playback shows.
  $effect(() => {
    if (group === 'playback' && engine.status === 'open') engine.run({ type: 'list_outputs' });
  });

  const decoderLabels: Record<string, string> = {
    libopus: 'libopus · Opus',
    symphonia: 'Symphonia · FLAC, MP3, AAC, Vorbis, WAV',
    ffmpeg: 'FFmpeg · everything else',
  };
  /** Enabled decoders in order, then the disabled ones. */
  const decoders = $derived.by(() => {
    const player = engine.player;
    if (!player) return [];
    const disabled = player.available_decoders.filter((d) => !player.decoders.includes(d));
    return [...player.decoders.map((name) => ({ name, on: true })), ...disabled.map((name) => ({ name, on: false }))];
  });

  const enabledDecoders = $derived(decoders.filter((d) => d.on));

  function setDecoders(order: string[]) {
    engine.run({ type: 'set_decoders', order });
  }

  const SOURCE_KINDS: Record<SourceKind, string> = {
    here: 'Files on this device (own or downloaded)',
    linked_lan: 'Linked devices on this network',
    media_server: 'Media servers',
    linked_internet: 'Linked devices over the internet',
    lossless_web: 'Lossless web sources',
    soundcloud: 'SoundCloud',
    youtube: 'YouTube',
    other_web: 'Other streaming sources',
  };
  const MOBILE_DATA: [MobileData, string][] = [
    ['stream', 'Stream'],
    ['lowest_quality', 'Lowest quality'],
    ['no_streaming', "Don't stream"],
  ];
  const REPLAY_GAIN_MODES: [ReplayGainMode, string][] = [
    ['off', 'Off'],
    ['track', 'Track'],
    ['album', 'Album'],
    ['auto', 'Auto'],
  ];
  /** The ReplayGain sliders go this many dB either way. */
  const GAIN_RANGE = 15;
  const formatDb = (db: number) => `${db > 0 ? '+' : ''}${db} dB`;

  function setReplayGain(change: Partial<ReplayGainSettings>) {
    if (engine.player) engine.run({ type: 'set_replay_gain', settings: { ...engine.player.replay_gain, ...change } });
  }

  function toggleDecoder(name: string, on: boolean) {
    const order = engine.player?.decoders ?? [];
    setDecoders(on ? [...order, name] : order.filter((d) => d !== name));
  }

  function query(q: Parameters<typeof engine.query>[0]) {
    engine.query(q).catch((e: Error) => (engine.error = e.message));
  }

  const accents = ['#e8a33d', '#a47cf3', '#4fa3ff', '#4fb3a9', '#ff5c8a', '#7ac74f'];

  type Choice<K extends keyof Settings> = { key: K; label: string; options: [Settings[K], string][] };
  const choices = [
    { key: 'density', label: 'Density', options: [['compact', 'Compact'], ['comfortable', 'Comfortable']] },
    { key: 'ratings', label: 'Rate songs with', options: [['stars', 'Stars'], ['hearts', 'Hearts']] },
    { key: 'player', label: 'Player', options: [['bar', 'Bar'], ['floating', 'Floating']] },
    { key: 'seekBar', label: 'Seek bar', options: [['waveform', 'Waveform'], ['plain', 'Plain']] },
  ] as [Choice<'density'>, Choice<'ratings'>, Choice<'player'>, Choice<'seekBar'>];

  const SURFACES: Record<Surface, string> = { bar: 'the player bar', artwork: 'the artwork', row: 'a track or album', queued: 'a queued track', view: 'a view' };
  const GESTURE_NAMES: Record<Gesture, string> = {
    'swipe-left': 'Swipe left on',
    'swipe-right': 'Swipe right on',
    'drag-vertical': 'Drag up or down on',
    'long-press': 'Long-press',
  };
  const ACTIONS: Record<Action | 'none', string> = {
    next: 'Next track',
    previous: 'Previous track',
    queue: 'Add to queue',
    'play-next': 'Queue next',
    volume: 'Volume',
    seek: 'Seek',
    remove: 'Remove from queue',
    back: 'Go back',
    forward: 'Go forward',
    close: 'Close or show the queue',
    select: 'Select',
    none: 'None',
  };
  const gestureRows = (Object.keys(CHOICES) as Surface[]).flatMap((surface) =>
    (Object.entries(CHOICES[surface]) as [Gesture, Action[]][]).map(([gesture, options]) => ({
      surface,
      gesture,
      options: [...options, 'none'] as const,
    })),
  );

  const snapScale = (v: number) => 90 + Math.round(v / 5) * 5;
  // The number follows the thumb; the layout is only redone on release.
  let scaleDraft = $state<number>();
  // Output delay, −500 to 500 ms in steps of 5, as a slider from 0 to 1000.
  const snapDelay = (v: number) => Math.round(v / 5) * 5 - 500;
  let delayDraft = $state<number>();
  const delayShown = $derived(delayDraft ?? settings.current.outputDelay);
  const delayText = $derived(`${delayShown > 0 ? '+' : ''}${delayShown} ms`);
  function setDelay(ms: number) {
    settings.set('outputDelay', ms);
    delayDraft = undefined;
    // Heard at once while playing along, to set it by ear.
    if (listenAlong.state && engines.guest) void listenAlong.start(engines.guest, ms).catch(() => {});
  }
  const scaleShown = $derived(scaleDraft ?? settings.current.scale);
  const OTHER = '\0other';
  const FONTS = [['', 'Theme default'], ['system-ui', 'System UI'], ['sans-serif', 'Sans-serif'], ['serif', 'Serif'], ['monospace', 'Monospace'], ['Inter', 'Inter'], ['Allo', 'Allo']];
  let fontOther = $state(!FONTS.some(([v]) => v === settings.current.font));

  let themeInput = $state<HTMLInputElement>();
  let listenBrainzToken = $state('');
  let mpdPassword = $state('');
  let relayUrl = $state('');

  /** Wi-Fi networks where this phone's jams open the LAN (#354). */
  let trustedNetworks = $state<string[]>([]);
  /** The phone's network now: the LAN stays closed unless it is a trusted Wi-Fi. */
  let wifi = $state<Wifi | null>(null);
  let trustError = $state('');
  const ownPhone = $derived(isAndroid && engines.current.id === LOCAL_ID);
  async function loadNetworks() {
    [trustedNetworks, wifi] = await Promise.all([trustedWifi(), wifiNow()]).catch(() => [[], null]);
  }
  $effect(() => {
    // Again when the LAN opens or closes: the network may have changed.
    void engine.pairing?.lan.open;
    if (ownPhone && group === 'devices') void loadNetworks();
  });
  async function forgetNetwork(ssid: string) {
    await forgetWifi(ssid);
    await loadNetworks();
  }
  async function trustNetwork() {
    trustError = '';
    try {
      await trustWifi();
    } catch (err) {
      trustError = String(err);
    }
    await loadNetworks();
  }

  /** A browser paired at home may get a link to control its engine from away (#337); the hosted page and the app have their own ways. */
  const canGoAway = $derived(!('__TAURI_INTERNALS__' in window) && !!engines.current.token && !engines.current.away && !engines.guest);
  let awayHref = $state('');
  let awayError = $state('');
  async function makeAwayLink() {
    awayError = '';
    try {
      const response = await fetch(withToken(`${engine.httpBase}/away`));
      if (!response.ok) throw new Error((await response.text()) || response.statusText);
      const token = engines.current.token!;
      awayHref = awayLink(await response.json(), token, engine.pairing?.name ?? 'Motif', settings.current.jamPage || JAM_PAGE);
    } catch (e) {
      awayError = `Can't make the link: ${e instanceof Error ? e.message : e}`;
    }
  }
  /** Every other device, not the engine in control (it heads the list). */
  const rows = $derived(
    deviceRows(
      engines.list.engines.filter((e) => e.id !== engines.list.current),
      engine.pairing?.devices ?? [],
      engine.pairing?.net.links ?? [],
    ),
  );
  /** Passwords being typed into Settings → Sources, by source. */
  const sourcePasswords = $state<Record<string, string>>({});
  /** The media server being added in Settings → Sources (#381). */
  const newServer = $state({ url: '', user: '', password: '' });
  function sourceStatus(status: SourceStatus): string {
    switch (status.kind) {
      case 'working':
        return 'Working.';
      case 'needs_sign_in':
        return 'Sign in to play from it.';
      case 'needs_add_on':
        return `Plays once the ${status.add_on} add-on is here (below); search works without it.`;
      case 'needs_js_runtime':
        return 'Needs a JavaScript runtime (Deno or Node) on this computer.';
      case 'blocked':
        return 'The site is blocking Motif until you pass its check.';
      case 'bot_check':
        return 'YouTube wants this device to sign in. Try again later, or sign in below.';
      case 'broken':
        return `Not working: ${status.reason}`;
    }
  }
  /** The browser picked to use the YouTube sign-in of: the first one found if none is. */
  let youTubeBrowser = $state('');
  const browserName = (id: string) => (id === 'edge' ? 'Edge' : id[0].toUpperCase() + id.slice(1));
  let cookiesInput = $state<HTMLInputElement>();
  /** Signs source `id` in to YouTube with an imported cookies.txt. */
  async function importCookies(id: string, files: FileList | null) {
    const file = files?.[0];
    if (cookiesInput) cookiesInput.value = '';
    if (file) engine.setSource({ source: id, sign_in: await file.text() });
  }
  /** Signs source `id` in to YouTube through the phone's sign-in page, which hands its cookies back. */
  function signInOnPhone(id: string) {
    (window as { motifYouTubeSignedIn?: (cookies: string | null) => void }).motifYouTubeSignedIn = (cookies) => {
      if (cookies) engine.setSource({ source: id, sign_in: cookies });
    };
    androidStorage()?.signInToYouTube();
  }
  /** Signs the host in to a scrobbling service (a ListenBrainz user token; anything for Last.fm and Libre.fm), or out with ''. */
  function signIn(service: 'listenbrainz' | 'lastfm' | 'librefm', credential: string) {
    const account = engine.integrations?.[service];
    if (account) engine.setIntegrations({ [service]: { ...account, sign_in: credential } });
  }
  // Opens a service's sign-in page once the host has one, in the window that asked only.
  let browserSignIn = $state<'lastfm' | 'librefm' | null>(null);
  $effect(() => {
    const url = browserSignIn && engine.integrations?.[browserSignIn].auth_url;
    if (url) {
      browserSignIn = null;
      void openUrl(url);
    }
  });
  const activeUserTheme = $derived(themes.byId(settings.current.theme));

  async function pickThemes(files: FileList | null) {
    for (const file of files ?? []) {
      const id = installTheme(themes, await file.text(), file.name);
      if (id) settings.set('theme', id);
    }
    if (themeInput) themeInput.value = '';
  }

  const themeOptions = $derived([
    ...[...THEMES, ...themes.list].map((t) => ({ id: t.id, name: t.name, preview: t, split: null })),
    // "System" previews both of its themes, half and half.
    {
      id: 'system',
      name: 'System',
      preview: themeById(SYSTEM_THEMES.light),
      split: themeById(SYSTEM_THEMES.dark),
    },
  ]);
</script>

<svelte:window onkeydown={(e) => active && e.key === 'Escape' && settingsView.close()} />
<svelte:document onvisibilitychange={backInView} />

<!--
  To add a setting: put a `<div class="row">` with a `<span class="label">` and
  its control in the right group's `{#if}` below.
-->
<section class="screen" aria-label="Settings">
  {#if settingsView.phone}
    <header class="phone-head">
      {#if searching}
        <button class="icon-button" aria-label="Close search" onclick={() => ((searching = false), (find = ''))}><Icon name="chevron-left" size={22} /></button>
        <input type="search" placeholder="Search settings" aria-label="Search settings" bind:value={find} use:focusOnMount />
      {:else}
        <h1>{title}</h1>
        <button class="icon-button" aria-label="Search settings" onclick={() => (searching = true)}><Icon name="search" size={20} /></button>
      {/if}
    </header>
  {:else}
    <header {...settings.current.ownDecorations && canDecorate ? { 'data-tauri-drag-region': '' } : {}}>
      <button class="button" onclick={() => settingsView.close()}>← Back</button>
      <h1 data-tauri-drag-region={settings.current.ownDecorations && canDecorate ? '' : undefined}>Settings</h1>
      <WindowButtons />
    </header>
  {/if}

  <div class="layout">
    {#if !settingsView.phone}
      <nav class="groups" aria-label="Settings groups">
        {#each groups as g (g.id)}
          <button class:active={group === g.id} aria-current={group === g.id ? 'page' : undefined} onclick={() => settingsView.open(g.id)}>
            {g.label}
          </button>
        {/each}
      </nav>
    {/if}

    {#if settingsView.phone && searching}
      <ul class="phone-list">
        {#each results as r (`${r.group}:${r.label}`)}
          <li>
            <button onclick={() => pick(r.group)}>
              <span class="text"><span class="name">{r.label}</span>{#if r.label !== GROUP_INFO[r.group].label}<span class="summary">{GROUP_INFO[r.group].label}</span>{/if}</span>
            </button>
          </li>
        {:else}
          <li class="none">{find.trim() ? 'No settings match.' : 'Type a setting’s name.'}</li>
        {/each}
      </ul>
    {:else if showList}
      <ul class="phone-list">
        {#each phoneGroups() as g (g)}
          {@const info = GROUP_INFO[g]}
          <li>
            <button onclick={() => pick(g)}>
              <span class="icon" style:color={info.colour}><Icon name={info.icon} size={26} /></span>
              <span class="text"><span class="name">{info.label}</span><span class="summary">{info.summary}</span></span>
            </button>
          </li>
        {/each}
      </ul>
    {/if}

    <div class="panel" bind:this={panel} hidden={settingsView.phone && (showList || searching)}>
      {#if group === 'devices'}
        <div class="row">
          <span class="label">Devices</span>
          <p class="status">Controlling {engines.current.name}: {engine.unpaired ? 'not paired' : { connecting: 'connecting…', open: 'connected', closed: 'disconnected' }[engine.status]}.</p>
          {#each rows as row (row.key)}
            {@const { device, saved } = row}
            {@const connections = device ? engine.pairing?.connected.filter((c) => c.device === device.id) ?? [] : []}
            {@const preset = device ? presetOf(device.scopes) : null}
            <!-- A link from before pairing was mutual: no token here, so no access to choose. -->
            {@const linkOnly = row.linked && device?.scopes.length === 1}
            <div class="device">
              {#if device}
                <input
                  class="select name"
                  aria-label="Name of {device.name}"
                  value={device.name}
                  maxlength="64"
                  onchange={(e) => rename(device.id, device.name, e.currentTarget)}
                  onkeydown={(e) => e.key === 'Enter' && e.currentTarget.blur()}
                />
              {:else}
                <span class="name">{row.name}</span>
              {/if}
              <span class="acts">
              {#if device && !linkOnly}
                <select
                  class="select preset"
                  aria-label="Access for {device.name}"
                  value={preset ?? ''}
                  onchange={(e) => engine.pair({ type: 'set_preset', device: device.id, preset: e.currentTarget.value as Preset })}
                >
                  {#if !preset}<option value="" disabled>Custom</option>{/if}
                  {#each PRESETS as [value, label] (value)}<option {value}>{label}</option>{/each}
                </select>
              {/if}
              {#if saved}<button class="button" onclick={() => engines.update((list) => switchTo(list, saved.id))}>Switch to</button>{/if}
              {#if device || saved?.id !== LOCAL_ID}<button class="button" onclick={() => (removing = row.key)}>Remove</button>{/if}
              </span>
              {#if removing === row.key}
                <p class="status confirm">
                  {#if device && saved}Remove {row.name} everywhere? You stop controlling it and it stops controlling this device{row.linked ? ', stops syncing, and its songs leave this library' : ''}.
                  {:else if device}Remove {row.name}? It will need a new code to connect again{row.linked ? ', stops syncing with this device, and its songs leave this library' : ''}.
                  {:else}Forget {row.name}? You stop controlling it, and this device stops syncing with it: its songs leave this library.{/if}
                  <button
                    class="button"
                    onclick={async () => {
                      removing = null;
                      // Revoked first: on this app's own engine both are one entry, which forgetting removes.
                      if (device) await engine.pair({ type: 'revoke', device: device.id });
                      if (saved) await engines.forget(saved.id);
                    }}>{device && saved ? 'Remove everywhere' : 'Remove'}</button>
                  <button class="button" onclick={() => (removing = null)}>Cancel</button>
                </p>
              {/if}
              <p class="status seen">
                {#if row.browser}<span class="badge">browser</span>{/if}
                {#if device}<span class="badge" title="Can control this engine">controls this · {linkOnly ? 'link only' : preset ? PRESETS.find(([v]) => v === preset)![1] : 'Custom'}</span>{/if}
                {#if saved}<span class="badge">you control it</span>{/if}
                <!-- Sync is both ways or none: below Full on either side, linked engines don't sync. -->
                {#if row.linked && device?.scopes.includes('sync')}<span class="badge syncs" title="Shares its library and synced data with this device">⇄ linked</span>{/if}
                {#if row.reach}
                  <span class:online={row.reach !== 'unreachable'} title="Over the encrypted link between the engines">{REACH_LABELS[row.reach]}</span>
                {/if}
                {#if connections.length}
                  <span class="online">● Connected now</span>
                  {#each connections as c (c.id)}
                    <button class="link" title="Close this connection; the device stays paired" onclick={() => engine.pair({ type: 'disconnect', connection: c.id })}>Disconnect {c.address.replace(/:\d+$/, '')}</button>
                  {/each}
                {:else if !row.reach}
                  {#if !device}<span>Status unknown</span>
                  {:else if device.last_seen_ms}<span>Last seen {engineTime(device.last_seen_ms)}</span>
                  {:else}<span>Never connected</span>{/if}
                {/if}
              </p>
            </div>
          {:else}
            <p class="status">No other devices yet.</p>
          {/each}
          <p class="status">Controls one engine at a time. Music playing on this device keeps playing while you control another.</p>
        </div>
      {/if}
      {#if group === 'devices' && canGoAway}
        <div class="row">
          <span class="label">Away from home</span>
          <p class="status">Control this engine from this browser anywhere, through the relay: open the link once here, then bookmark the page it opens. Whoever has the link can control the engine as this browser; removing this browser above stops it.</p>
          <div class="actions">
            {#if awayHref}<a class="button primary" href={awayHref} target="_blank" rel="noopener">Open the away page</a>
            {:else}<button class="button" onclick={makeAwayLink}>Make the link</button>{/if}
          </div>
          {#if awayError}<p class="status">{awayError}</p>{/if}
        </div>
      {/if}
      {#if group === 'devices' && canDiscover()}
        <div class="row">
          <span class="label">Other engines</span>
          <p class="status">Control Motif running on another computer on this network.</p>
          <div class="actions">
            <button class="button" onclick={() => (settingsView.addingEngine = true)}>Add an engine…</button>
          </div>
        </div>
      {/if}
      {#if group === 'devices' && ownPhone}
        <div class="row">
          <span class="label">Trusted networks</span>
          {#each trustedNetworks as ssid (ssid)}
            <div class="device">
              <span class="name selectable">{ssid}</span>
              <button class="button" onclick={() => forgetNetwork(ssid)}>Remove</button>
            </div>
          {/each}
          <p class="status">
            {#if trustedNetworks.length}Only on these Wi-Fi networks does this phone open to the network: jam guests and paired devices on them connect directly.{:else}None yet.{/if}
            Starting a jam on a new Wi-Fi asks whether to trust it.
          </p>
        </div>
      {/if}
      {#if group === 'devices' && canShowRemoteMedia}
        <div class="row">
          <span class="label">Remote playback controls</span>
          <div class="segmented" role="radiogroup" aria-label="Remote playback controls">
            {#each [[false, 'Off'], [true, 'On']] as [value, text] (text)}
              <button
                role="radio"
                aria-checked={settings.current.remoteControls === value}
                class:active={settings.current.remoteControls === value}
                onclick={() => settings.set('remoteControls', value as boolean)}
              >
                {text}
              </button>
            {/each}
          </div>
          <p class="status">While you control another engine, its track and buttons show in the notification and on the lock screen.</p>
        </div>
      {/if}
      {#if group === 'playback' && canListenAlong()}
        <!-- This device's own, so it shows even as a jam guest, which can't change the host's playback settings. -->
        <div class="row">
          <span class="label">Output delay</span>
          <div class="scale">
            <Slider
              label="Output delay"
              value={delayShown + 500}
              max={1000}
              valueText={delayText}
              oninput={(v) => (delayDraft = snapDelay(v))}
              onchange={(v) => setDelay(snapDelay(v))}
            />
            <span class="status">{delayText}</span>
          </div>
          <p class="status">
            Listening along with a jam, this device's sound moves this much later (or earlier, below 0) than its output says it
            takes, which Bluetooth and phone speakers often get wrong. To set it, stand between the two devices while a song with a
            sharp beat plays, tap along to the host's beat, and slide this until this device's beat lands on your taps.
          </p>
        </div>
      {/if}
      {#if !allowed}
        <p class="status">This device can't change these settings. The host can give it Full access under Settings → Devices.</p>
      {:else if group === 'interface'}
        <div class="row">
          <span class="label">Theme</span>
          <div class="themes" role="radiogroup" aria-label="Theme">
            {#each themeOptions as option (option.id)}
              <button
                class="theme"
                class:active={settings.current.theme === option.id}
                role="radio"
                aria-checked={settings.current.theme === option.id}
                onclick={() => settings.set('theme', option.id)}
              >
                <span
                  class="preview"
                  style:background={option.split
                    ? `linear-gradient(135deg, ${option.preview.tokens.bg} 50%, ${option.split.tokens.bg} 50%)`
                    : option.preview.tokens.bg}
                >
                  <span class="bar" style:background={option.preview.tokens.surface}></span>
                  <span class="line" style:background={option.preview.tokens.text}></span>
                  <span class="line short" style:background={settings.current.accent}></span>
                </span>
                <span class="name">{option.name}</span>
              </button>
            {/each}
          </div>
          <div class="actions">
            <button class="button" onclick={() => themeInput?.click()}>Install theme…</button>
            {#if activeUserTheme}
              <button
                class="button"
                onclick={() => {
                  themes.remove(activeUserTheme.id);
                  settings.set('theme', 'graphite');
                }}
              >
                Remove “{activeUserTheme.name}”
              </button>
            {/if}
            <input bind:this={themeInput} type="file" accept={kdlAccept} multiple hidden onchange={(e) => pickThemes(e.currentTarget.files)} />
          </div>
          {#if !isAndroid}<p class="status">Or drop a theme .kdl file onto the window.</p>{/if}
        </div>

        {#if android}
          <div class="row">
            <span class="label">App icon</span>
            <div class="themes" role="radiogroup" aria-label="App icon">
              {#each APP_ICONS as icon (icon.id)}
                <button
                  class="theme"
                  class:active={appIcon === icon.id}
                  role="radio"
                  aria-checked={appIcon === icon.id}
                  onclick={() => pickAppIcon(icon.id)}
                >
                  <svg class="app-icon" viewBox="0 0 108 108" style:background={icon.background} aria-hidden="true">
                    <use href="/icon.svg#mezzo" fill={icon.letter} />
                  </svg>
                  <span class="name">{icon.label}</span>
                </button>
              {/each}
            </div>
            <p class="status">Some launchers take Motif off the home screen when its icon changes; add it again from the app list.</p>
          </div>
        {/if}

        {#each choices as choice (choice.key)}
          <div class="row">
            <span class="label">{choice.label}</span>
            <div class="segmented" role="radiogroup" aria-label={choice.label}>
              {#each choice.options as [value, text] (value)}
                <button
                  role="radio"
                  aria-checked={settings.current[choice.key] === value}
                  class:active={settings.current[choice.key] === value}
                  onclick={() => settings.set(choice.key, value as never)}
                >
                  {text}
                </button>
              {/each}
            </div>
          </div>
        {/each}

        <div class="row">
          <span class="label">Scale</span>
          <div class="scale">
            <Slider
              label="Interface scale"
              value={settings.current.scale - 90}
              max={60}
              valueText="{scaleShown}%"
              oninput={(v) => (scaleDraft = snapScale(v))}
              onchange={(v) => {
                settings.set('scale', snapScale(v));
                scaleDraft = undefined;
              }}
            />
            <span class="status">{scaleShown}%</span>
          </div>
        </div>

        <div class="row">
          <span class="label">Font</span>
          <select
            class="select"
            aria-label="Font family"
            value={fontOther ? OTHER : settings.current.font}
            onchange={(e) => {
              fontOther = e.currentTarget.value === OTHER;
              if (!fontOther) settings.set('font', e.currentTarget.value);
            }}
          >
            {#each FONTS as [value, text] (value)}<option {value}>{text}</option>{/each}
            <option value={OTHER}>Other…</option>
          </select>
          {#if fontOther}
            <input
              class="select"
              placeholder="Installed font family"
              aria-label="Other font family"
              value={settings.current.font}
              onchange={(e) => settings.set('font', FONT_LIST.test(e.currentTarget.value) ? e.currentTarget.value : '')}
            />
          {/if}
        </div>

        {#if canDecorate}
          <div class="row">
            <span class="label">Window buttons in the app</span>
            <div class="segmented" role="radiogroup" aria-label="Window buttons in the app">
              {#each [[false, 'Off'], [true, 'On']] as [value, text] (text)}
                <button
                  role="radio"
                  aria-checked={settings.current.ownDecorations === value}
                  class:active={settings.current.ownDecorations === value}
                  onclick={() => settings.set('ownDecorations', value as boolean)}
                >
                  {text}
                </button>
              {/each}
            </div>
            <p class="status">Replaces the system title bar; takes effect at once.</p>
          </div>
        {/if}

        <div class="row">
          <span class="label">Colours from artwork</span>
          <div class="segmented" role="radiogroup" aria-label="Colours from artwork">
            {#each [['off', 'Off'], ['accent', 'Accent'], ['tint', 'Tinted theme'], ['full', 'Full theme']] as const as [value, text] (value)}
              <button role="radio" aria-checked={settings.current.artColours === value} class:active={settings.current.artColours === value} onclick={() => settings.set('artColours', value)}>{text}</button>
            {/each}
          </div>
        </div>

        <div class="row">
          <span class="label">Accent</span>
          <div class="swatches">
            {#each accents as color (color)}
              <button
                class="swatch"
                class:active={settings.current.accent === color}
                style:background={color}
                aria-label="Accent {color}"
                onclick={() => settings.set('accent', color)}
              ></button>
            {/each}
            <label class="swatch custom" title="Custom colour">
              <input
                type="color"
                value={settings.current.accent}
                aria-label="Custom accent colour"
                oninput={(e) => settings.set('accent', e.currentTarget.value)}
              />
            </label>
          </div>
        </div>
      {:else if group === 'library'}
        {#if !allFilesAccess && storage}
          <div class="row">
            <span class="label">All files access</span>
            <p class="status">
              Motif plays music straight from the folders you add, with their cover images and lyrics files. Android only
              allows that with All files access.
            </p>
            <div class="actions">
              <button class="button primary" onclick={() => storage.openAllFilesSettings()}>Allow All files access…</button>
            </div>
          </div>
        {/if}
        {#if library.status}
          {@const status = library.status}
          <div class="row">
            <span class="label">Music folders</span>
            {#each status.roots as root (root)}
              <div class="item">
                <span class="path selectable" title={root}>{root}</span>
                <button class="icon-button small" aria-label="Remove {root}" title="Remove from the library (files stay)" onclick={() => query({ type: 'remove_root', path: root })}>
                  <Icon name="close" size={12} />
                </button>
              </div>
            {/each}
            <div class="actions">
              <button class="button" onclick={() => addFolder(engine)}>Add folder…</button>
              <button class="button" disabled={status.scanning || status.roots.length === 0} onclick={() => query({ type: 'rescan' })}>Rescan</button>
            </div>
            <p class="status">
              {status.tracks} tracks
              {#if status.missing}{' · '}{status.missing} missing{/if}
              {#if status.scanning}{' · '}scanning ({status.scanned} files){/if}
              {#if status.hashing}{' · '}hashing {status.hashing} files{/if}
            </p>
            {#if status.error}<p class="status error selectable">{status.error} <CopyButton text={status.error} /></p>{/if}
            <label class="decoder">
              <input
                type="checkbox"
                checked={status.watching}
                onchange={(e) => query({ type: 'set_watching', enabled: e.currentTarget.checked })}
              />
              Pick up changes made outside Motif
            </label>
          </div>
          <div class="row">
            <span class="label">Missing songs</span>
            <p class="status">
              An album you have some songs of also shows the rest, dimmed, as a streaming source plays them. Play them, or
              add them to your library from their menu. Needs Search online.
            </p>
            <div class="actions">
              <span>Show missing songs of albums</span>
              <div class="segmented" role="radiogroup" aria-label="Show missing songs of albums">
                {#each [[true, 'On'], [false, 'Off']] as const as [value, text] (text)}
                  <button role="radio" aria-checked={settings.current.missingSongs === value} class:active={settings.current.missingSongs === value} onclick={() => settings.set('missingSongs', value)}>{text}</button>
                {/each}
              </div>
            </div>
          </div>
          <div class="row">
            <span class="label">Downloads</span>
            <p class="status">
              Songs, albums, artists and playlists you download from linked devices are kept here to play offline. Choose
              Download in their menus; they're listed under Downloaded.
            </p>
            <!-- One of the music folders, so downloads are scanned in; a new one joins them. -->
            <div class="actions">
              <span>Save in</span>
              <select
                class="select"
                aria-label="Download folder"
                value={status.downloads.folder}
                onchange={(e) => {
                  const path = e.currentTarget.value;
                  if (path) return query({ type: 'set_download_folder', path });
                  e.currentTarget.value = status.downloads.folder;
                  void addDownloadFolder(engine);
                }}
              >
                {#if !status.roots.includes(status.downloads.folder)}<option value={status.downloads.folder}>{status.downloads.folder}</option>{/if}
                {#each status.roots as root (root)}<option value={root}>{root}</option>{/each}
                <option value="">Add a new folder…</option>
              </select>
            </div>
            {#if engine.pairing}
              {@const net = engine.pairing.net}
              <div class="actions">
                <span>Quality</span>
                <select class="select narrow" aria-label="Download quality" value={net.quality.download} onchange={(e) => engine.pair({ type: 'set_quality', of: 'download', quality: e.currentTarget.value as Quality })}>
                  {#each QUALITIES as [value, label] (value)}<option {value}>{label}</option>{/each}
                </select>
              </div>
              <div class="actions">
                <span>Download on mobile data</span>
                <div class="segmented" role="radiogroup" aria-label="Download on mobile data">
                  {#each [[true, 'On'], [false, 'Off']] as const as [value, text] (text)}
                    <button role="radio" aria-checked={net.downloads_on_metered === value} class:active={net.downloads_on_metered === value} onclick={() => engine.pair({ type: 'set_downloads_on_metered', allowed: value })}>{text}</button>
                  {/each}
                </div>
              </div>
              {#if net.metered && !net.downloads_on_metered && status.downloads.waiting}<p class="status">Waiting for Wi-Fi; this network is metered.</p>{/if}
              <div class="actions">
                <span>Full-size covers in downloads</span>
                <div class="segmented" role="radiogroup" aria-label="Full-size covers in downloads">
                  {#each [[true, 'On'], [false, 'Off']] as const as [value, text] (text)}
                    <button role="radio" aria-checked={net.full_size_covers === value} class:active={net.full_size_covers === value} onclick={() => engine.pair({ type: 'set_full_size_covers', allowed: value })}>{text}</button>
                  {/each}
                </div>
              </div>
              <p class="status">Uses more space; off keeps covers to 500 px.</p>
            {/if}
            <!-- #246's auto-fill size goes here. -->
            <p class="status">
              {#if status.downloads.waiting}{status.downloads.waiting} {status.downloads.waiting === 1 ? 'song' : 'songs'} to download{:else}Nothing waiting to download{/if}
            </p>
            {#if status.downloads.error}<p class="status error selectable">{status.downloads.error} <CopyButton text={status.downloads.error} /></p>{/if}
          </div>
          {#if status.saves}
            {@const { saves } = downloads}
            {@const net = engine.pairing?.net}
            <div class="row">
              <span class="label">Saved files</span>
              <p class="status">
                Save as file, in the menu of songs and albums from sources that allow it, keeps them as files in your first
                music folder that isn't the download folder, or in Motif Saved in your Music folder if you have none.
              </p>
              <p class="status" aria-live="polite">
                {#if status.saves.waiting}{status.saves.waiting} {status.saves.waiting === 1 ? 'song' : 'songs'} to save{:else}Nothing waiting to be saved{/if}
              </p>
              {#if status.saves.waiting && net?.metered && !net.downloads_on_metered}<p class="status">Waiting for Wi-Fi; this network is metered.</p>{/if}
              {#if status.saves.error}<p class="status error selectable">Trying again: {status.saves.error}</p>{/if}
              {#if saves.list.length}
                <ul class="saves">
                  <!-- shortcut: the first 50; the count above says how many there are. -->
                  {#each saves.list.slice(0, 50) as { path, song, error } (path)}
                    {@const share = saves.share(song.track)}
                    <li>
                      <span class="what"><b>{trackTitle(song.track)}</b><span class={error ? 'status error selectable' : ''}>{error ?? song.track.artist}</span></span>
                      {#if share !== null}<span aria-label="{Math.round(share * 100)} percent">{Math.round(share * 100)}% <Ring {share} size={16} /></span>{/if}
                      {#if engine.can('library')}
                        <button class="icon-button" aria-label="{error ? 'Dismiss' : 'Cancel'}: {trackTitle(song.track)}" title={error ? 'Dismiss' : 'Cancel saving'} onclick={() => saves.cancel([path])}><Icon name="close" size={16} /></button>
                      {/if}
                    </li>
                  {/each}
                </ul>
                {#if engine.can('library')}
                  <div class="actions">
                    {#if status.saves.failed}<button class="button" onclick={() => void saves.retry()}>Try again</button>{/if}
                    <button class="button" onclick={() => saves.cancel(saves.list.map((s) => s.path))}>{status.saves.waiting ? 'Cancel all' : 'Dismiss all'}</button>
                  </div>
                {/if}
              {/if}
            </div>
          {/if}
        {:else}
          <p class="status">The library isn't available yet.</p>
        {/if}
      {:else if group === 'playback'}
        {#if engine.player}
          {@const player = engine.player}
          <div class="row">
            <span class="label">Output</span>
            <select
              class="select"
              aria-label="Output device"
              value={player.output ?? ''}
              onchange={(e) => engine.run({ type: 'set_output', device: e.currentTarget.value || null })}
            >
              <option value="">System default</option>
              {#each player.outputs as device (device.id)}
                <option value={device.id}>{device.name}</option>
              {/each}
              {#if player.output && !player.outputs.some((d) => d.id === player.output)}
                <option value={player.output}>{player.output} (not found)</option>
              {/if}
            </select>
          </div>

          {@const rg = player.replay_gain}
          <div class="row">
            <span class="label">ReplayGain</span>
            <div class="segmented" role="radiogroup" aria-label="ReplayGain">
              {#each REPLAY_GAIN_MODES as [mode, text] (mode)}
                <button
                  role="radio"
                  aria-checked={rg.mode === mode}
                  class:active={rg.mode === mode}
                  onclick={() => setReplayGain({ mode })}
                >
                  {text}
                </button>
              {/each}
            </div>
            <p class="status">Auto uses album gain when playing an album, track gain otherwise.</p>
          </div>
          {#if rg.mode !== 'off'}
            {@render gainSlider('Preamp', 'preamp_db', rg.preamp_db)}
            {@render gainSlider('Files without gain tags', 'untagged_db', rg.untagged_db)}
            <div class="row">
              <label class="decoder">
                <input
                  type="checkbox"
                  checked={rg.prevent_clipping}
                  onchange={(e) => setReplayGain({ prevent_clipping: e.currentTarget.checked })}
                />
                Prevent clipping (lower the gain to keep the tagged peak)
              </label>
            </div>
          {/if}

          <div class="row">
            <span class="label">Skip songs that can't be reached</span>
            <div class="segmented" role="radiogroup" aria-label="Skip songs that can't be reached">
              {#each [[false, 'Off'], [true, 'On']] as const as [value, text] (text)}
                <button
                  role="radio"
                  aria-checked={player.skip_unreachable === value}
                  class:active={player.skip_unreachable === value}
                  onclick={() => engine.run({ type: 'set_skip_unreachable', skip: value })}
                >
                  {text}
                </button>
              {/each}
            </div>
            <p class="status">Off: playback stops on a song whose device can't be reached, with Retry in place of Play.</p>
          </div>
        {/if}

        {#if decoders.length}
          <div class="row">
            <span class="label">Decoders</span>
            <ReorderList
              items={enabledDecoders}
              label="Decoders"
              key={(d) => d.name}
              onmove={(from, to) => setDecoders(moveItem(enabledDecoders, from, to).map((d) => d.name))}
            >
              {#snippet row(decoder)}
                {@render decoderLabel(decoder)}
              {/snippet}
            </ReorderList>
            {#each decoders.filter((d) => !d.on) as decoder (decoder.name)}
              <div class="item off">{@render decoderLabel(decoder)}</div>
            {/each}
            <p class="status">Each file plays with the first of these that can open it.</p>
          </div>
        {:else if !engine.player}
          <p class="status">Not connected to the engine.</p>
        {/if}

        {#if engine.sources}
          {@const ranking = engine.sources.ranking}
          <div class="row">
            <span class="label">Play songs from</span>
            <ReorderList
              items={ranking.order}
              label="Play songs from"
              key={(kind) => kind}
              onmove={(from, to) => engine.setRanking({ ...ranking, order: moveItem(ranking.order, from, to) })}
            >
              {#snippet row(kind)}
                <span>{SOURCE_KINDS[kind]}</span>
              {/snippet}
            </ReorderList>
            <p class="status">A song plays from the first of these that has it and can be reached now. A source pinned to the song (Sources… in its menu) comes first.</p>
          </div>
          <div class="row">
            <span class="label">Streaming on mobile data</span>
            <div class="segmented" role="radiogroup" aria-label="Streaming on mobile data">
              {#each MOBILE_DATA as [value, text] (value)}
                <button role="radio" aria-checked={ranking.mobile_data === value} class:active={ranking.mobile_data === value} onclick={() => engine.setRanking({ ...ranking, mobile_data: value })}>{text}</button>
              {/each}
            </div>
            <p class="status">On a metered network: stream as usual, the smallest stream a song has, or only files on this device.</p>
          </div>
        {/if}
      {:else if group === 'keyboard'}
        <div class="row">
          <span class="label">Vim keys (navigation only)</span>
          <div class="segmented" role="radiogroup" aria-label="Vim keys">
            {#each [[false, 'Off'], [true, 'On']] as [value, text] (text)}
              <button
                role="radio"
                aria-checked={settings.current.vimKeys === value}
                class:active={settings.current.vimKeys === value}
                onclick={() => settings.set('vimKeys', value as boolean)}
              >
                {text}
              </button>
            {/each}
          </div>
        </div>
        <ShortcutList />
      {:else if group === 'gestures'}
        <p class="status">Touch and pen only; the mouse keeps its clicks and drags.</p>
        {#each gestureRows as { surface, gesture, options } (`${surface}:${gesture}`)}
          {@const label = `${GESTURE_NAMES[gesture]} ${SURFACES[surface]}`}
          {@const current = mapped(settings.current.gestures, surface)[gesture] ?? 'none'}
          <div class="row">
            <span class="label">{label}</span>
            <div class="segmented" role="radiogroup" aria-label={label}>
              {#each options as action (action)}
                <button
                  role="radio"
                  aria-checked={current === action}
                  class:active={current === action}
                  onclick={() => settings.remap(surface, gesture, action)}
                >
                  {ACTIONS[action]}
                </button>
              {/each}
            </div>
          </div>
        {/each}
        <div class="actions">
          <button class="button" onclick={() => settings.set('gestures', {})}>Reset to defaults</button>
        </div>
      {:else if group === 'integrations'}
        {#if engine.integrations}
          {@const integrations = engine.integrations}
          <div class="row">
            <span class="label">Lyrics from LRCLIB</span>
            <div class="segmented" role="radiogroup" aria-label="Lyrics from LRCLIB">
              {#each [[true, 'On'], [false, 'Off']] as const as [value, text] (text)}
                <button role="radio" aria-checked={integrations.lrclib === value} class:active={integrations.lrclib === value} onclick={() => engine.setIntegrations({ lrclib: value })}>{text}</button>
              {/each}
            </div>
            <p class="status">Looks up lyrics for what plays on lrclib.net. Applies to every window and device using this engine.</p>
          </div>
          {@const lb = integrations.listenbrainz}
          <div class="row">
            <span class="label">ListenBrainz</span>
            {#if lb.user}
              <div class="segmented" role="radiogroup" aria-label="Scrobble to ListenBrainz">
                {#each [[true, 'On'], [false, 'Off']] as const as [value, text] (text)}
                  <button role="radio" aria-checked={lb.enabled === value} class:active={lb.enabled === value} onclick={() => engine.setIntegrations({ listenbrainz: { ...lb, enabled: value } })}>{text}</button>
                {/each}
              </div>
              <div class="actions">
                <p class="status">Signed in as {lb.user}.</p>
                <button class="button" onclick={() => signIn('listenbrainz', '')}>Sign out</button>
              </div>
            {:else}
              <form
                class="actions token"
                onsubmit={(e) => {
                  e.preventDefault();
                  signIn('listenbrainz', listenBrainzToken.trim());
                  listenBrainzToken = '';
                }}
              >
                <input class="select" type="password" autocomplete="off" placeholder="User token" aria-label="ListenBrainz user token" bind:value={listenBrainzToken} />
                <button class="button" disabled={!listenBrainzToken.trim()}>Sign in</button>
              </form>
              <p class="status">Paste the user token from your settings page on listenbrainz.org.</p>
            {/if}
            {#if lb.error}<p class="status error selectable">{lb.error}</p>{/if}
            <p class="status">Scrobbles what this engine plays, from any window or none.</p>
          </div>
          {#each [['lastfm', 'Last.fm'], ['librefm', 'Libre.fm']] as const as [service, name] (service)}
          {@const fm = integrations[service]}
          <div class="row">
            <span class="label">{name}</span>
            {#if fm.user}
              <div class="segmented" role="radiogroup" aria-label="Scrobble to {name}">
                {#each [[true, 'On'], [false, 'Off']] as const as [value, text] (text)}
                  <button role="radio" aria-checked={fm.enabled === value} class:active={fm.enabled === value} onclick={() => engine.setIntegrations({ [service]: { ...fm, enabled: value } })}>{text}</button>
                {/each}
              </div>
              <div class="actions">
                <p class="status">Signed in as {fm.user}.</p>
                <button class="button" onclick={() => signIn(service, '')}>Sign out</button>
              </div>
            {:else if fm.auth_url}
              {@const url = fm.auth_url}
              <div class="actions">
                <p class="status">Allow Motif on the {name} page in your browser.</p>
                <button class="button" onclick={() => openUrl(url)}>Open it again</button>
                <button class="button" onclick={() => signIn(service, '')}>Cancel</button>
              </div>
            {:else}
              <div class="actions">
                <button
                  class="button"
                  onclick={() => {
                    browserSignIn = service;
                    signIn(service, 'browser');
                  }}>Sign in with {name}</button
                >
              </div>
            {/if}
            {#if fm.error}<p class="status error selectable">{fm.error}</p>{/if}
            <p class="status">Scrobbles what this engine plays, from any window or none.</p>
          </div>
          {/each}
          <!-- The phone's own engine can't reach Discord; a computer's engine still can, from the phone. -->
          {#if !storage}
          <div class="row">
            <span class="label">Discord status</span>
            <div class="segmented" role="radiogroup" aria-label="Discord status">
              {#each [[true, 'On'], [false, 'Off']] as const as [value, text] (text)}
                <button role="radio" aria-checked={integrations.discord === value} class:active={integrations.discord === value} onclick={() => engine.setIntegrations({ discord: value })}>{text}</button>
              {/each}
            </div>
            <p class="status">Shows what plays on your Discord profile, as "Listening to" the artist, while Discord runs on the computer playing. Cover art comes from the Cover Art Archive for tracks tagged with a MusicBrainz release.</p>
          </div>
          {/if}
          {#if integrations.secrets_unencrypted}
            <p class="status">No system keyring found: sign-ins are stored unencrypted, readable only by your user.</p>
          {/if}
        {:else}
          <p class="status">Integration settings aren't available yet.</p>
        {/if}
      {:else if group === 'sources'}
        {#if engine.integrations}
          {@const on = engine.integrations.online_search}
          <div class="row">
            <span class="label">Search online</span>
            <div class="segmented" role="radiogroup" aria-label="Search online">
              {#each [[true, 'On'], [false, 'Off']] as const as [value, text] (text)}
                <button role="radio" aria-checked={on === value} class:active={on === value} onclick={() => engine.setIntegrations({ online_search: value })}>{text}</button>
              {/each}
            </div>
            <p class="status">The Search online button in search asks MusicBrainz and these sources for songs, albums and artists not in your library. Off, nothing is asked. Applies to every window and device using this engine.</p>
          </div>
        {/if}
        {#if engine.sources}
          {@const state = engine.sources}
          {#each state.sources as source (source.id)}
            <div class="row">
              <span class="label">{source.name}</span>
              <div class="segmented" role="radiogroup" aria-label={source.name}>
                {#each [[true, 'On'], [false, 'Off']] as const as [value, text] (text)}
                  <button role="radio" aria-checked={source.enabled === value} class:active={source.enabled === value} onclick={() => engine.setSource({ source: source.id, enabled: value })}>{text}</button>
                {/each}
              </div>
              <p class="status" class:error={source.status.kind !== 'working' && source.status.kind !== 'needs_sign_in'}>{sourceStatus(source.status)}</p>
              {#each source.switches as sw (sw.id)}
                <div class="actions">
                  <span>{sw.label}</span>
                  <div class="segmented" role="radiogroup" aria-label={sw.label}>
                    {#each [[true, 'On'], [false, 'Off']] as const as [value, text] (text)}
                      <button role="radio" aria-checked={sw.on === value} class:active={sw.on === value} onclick={() => engine.setSource({ source: source.id, switch: { id: sw.id, on: value } })}>{text}</button>
                    {/each}
                  </div>
                </div>
              {/each}
              {#if source.sign_in?.kind === 'youtube'}
                {@const browsers = source.sign_in.browsers}
                {#if source.user}
                  <div class="actions">
                    <p class="status">Signed in to YouTube {source.user}.</p>
                    <button class="button" onclick={() => engine.setSource({ source: source.id, sign_in: '' })}>Sign out</button>
                  </div>
                {:else}
                  <div class="actions">
                    {#if androidStorage()}
                      <button class="button" onclick={() => signInOnPhone(source.id)}>Sign in to YouTube</button>
                    {:else}
                      {#if browsers.length}
                        {@const picked = browsers.includes(youTubeBrowser) ? youTubeBrowser : browsers[0]}
                        <select class="select" aria-label="Browser to use the YouTube sign-in of" value={picked} onchange={(e) => (youTubeBrowser = e.currentTarget.value)}>
                          {#each browsers as browser (browser)}<option value={browser}>{browserName(browser)}</option>{/each}
                        </select>
                        <button class="button" onclick={() => engine.setSource({ source: source.id, sign_in: `browser:${picked}` })}>Use its YouTube sign-in</button>
                      {/if}
                    {/if}
                    <button class="button" onclick={() => cookiesInput?.click()}>Import cookies.txt…</button>
                    <input bind:this={cookiesInput} type="file" accept=".txt,text/plain" hidden onchange={(e) => importCookies(source.id, e.currentTarget.files)} />
                  </div>
                  <p class="status">Off until set. Only for when YouTube asks this device to prove it isn't a bot: {androidStorage() ? 'sign in on YouTube’s page' : 'Motif reads the browser’s YouTube sign-in on the computer running it'}, or imports a cookies.txt exported from a browser signed in to YouTube. Either is checked for a YouTube sign-in first. Only YouTube gets them.</p>
                  {#if !androidStorage() && !browsers.length}<p class="status">No browser Motif can read a sign-in from was found on the computer running it; import a cookies.txt instead.</p>{/if}
                {/if}
              {:else if source.sign_in?.kind === 'password'}
                {#if source.user}
                  <div class="actions">
                    <p class="status">Signed in as {source.user}.</p>
                    <button class="button" onclick={() => engine.setSource({ source: source.id, sign_in: '' })}>Sign out</button>
                  </div>
                {:else}
                  <form
                    class="actions token"
                    onsubmit={(e) => {
                      e.preventDefault();
                      engine.setSource({ source: source.id, sign_in: sourcePasswords[source.id]?.trim() ?? '' });
                      sourcePasswords[source.id] = '';
                    }}
                  >
                    <input class="select" type="password" autocomplete="off" placeholder="Password" aria-label="{source.name} password" bind:value={sourcePasswords[source.id]} />
                    <button class="button" disabled={!sourcePasswords[source.id]?.trim()}>Sign in</button>
                  </form>
                {/if}
              {/if}
              {#if source.id === 'server'}
                {#each state.servers as server (server.id)}
                  <div class="actions">
                    <p class="status selectable" class:error={!!server.error}>
                      {server.name} ({server.kind === 'jellyfin' ? 'Jellyfin' : 'Subsonic'}), {server.url} as {server.user}:
                      {server.error ?? (server.songs === null ? 'fetching its songs…' : `${server.songs} ${server.songs === 1 ? 'song' : 'songs'}`)}
                    </p>
                    <button class="button" onclick={() => engine.setSource({ source: source.id, remove_server: server.id })}>Remove</button>
                  </div>
                {/each}
                <form
                  class="actions token"
                  onsubmit={(e) => {
                    e.preventDefault();
                    engine.setSource({ source: source.id, add_server: { ...newServer, url: newServer.url.trim(), user: newServer.user.trim() } });
                    newServer.password = '';
                  }}
                >
                  <input class="select" autocomplete="off" placeholder="Address" aria-label="Media server address" bind:value={newServer.url} />
                  <input class="select" autocomplete="off" placeholder="User" aria-label="Media server user" bind:value={newServer.user} />
                  <input class="select" type="password" autocomplete="off" placeholder="Password" aria-label="Media server password" bind:value={newServer.password} />
                  <button class="button" disabled={!newServer.url.trim() || !newServer.user.trim()}>Add server</button>
                </form>
                <p class="status">A Subsonic server (Navidrome, Funkwhale, Gonic and the like) or Jellyfin. Its songs join your library, marked with the server, and play from it unless you have them nearer. The password is checked and not kept: the server's sign-in goes to the keyring.</p>
              {/if}
              {#if source.error}<p class="status error selectable">{source.error}</p>{/if}
            </div>
          {:else}
            <p class="status">No streaming sources yet. They come with the next updates.</p>
          {/each}
          {@const addOn = state.add_on}
          {#if state.sources.length}
            <div class="row">
              <span class="label">yt-dlp add-on</span>
              {#if addOn.can_fetch}
                <button class="button" disabled={addOn.updating} onclick={() => engine.setSource({ source: state.sources[0].id, update_add_on: true })}>
                  {addOn.updating ? 'Updating…' : addOn.own_copy ? 'Update now' : 'Get yt-dlp'}
                </button>
              {:else if addOn.companion}
                <button class="button" onclick={() => openUrl(addOn.companion!)}>Get the add-on app</button>
              {/if}
              <p class="status">
                {#if addOn.version}
                  yt-dlp {addOn.version}, {addOn.own_copy ? 'Motif’s own copy; it updates itself.' : 'installed on this device.'}
                {:else if addOn.companion}
                  Install the add-on app (yt-dlp with Python, from Motif’s releases), then get yt-dlp here. Without it, these songs play through a linked computer.
                {:else}
                  Not here. Get it to play YouTube and links from other sites (Niconico, Mixcloud, Bilibili, SoundCloud…).
                {/if}
              </p>
              {#if addOn.error}<p class="status error selectable">{addOn.error}</p>{/if}
            </div>
          {/if}
          {#if state.secrets_unencrypted}
            <p class="status">No system keyring found: sign-ins are stored unencrypted, readable only by your user.</p>
          {/if}
        {:else}
          <p class="status">Sources aren't available yet.</p>
        {/if}
      {:else if group === 'devices'}
        {#if engine.pairing}
          {@const p = engine.pairing}
          <div class="row">
            <span class="label">Name</span>
            <input
              class="select"
              aria-label="Name of this engine"
              value={p.name}
              maxlength="64"
              onchange={(e) => renameEngine(p.name, e.currentTarget)}
              onkeydown={(e) => e.key === 'Enter' && e.currentTarget.blur()}
            />
            <p class="status">What other devices call this one.</p>
          </div>
          <div class="row">
            <span class="label">Other devices</span>
            <div class="segmented" role="radiogroup" aria-label="Other devices">
              {#each [[true, 'Allowed'], [false, 'Off']] as const as [value, text] (text)}
                <button role="radio" aria-checked={p.lan.allowed === value} class:active={p.lan.allowed === value} onclick={() => engine.pair({ type: 'set_lan', allowed: value })}>{text}</button>
              {/each}
            </div>
            <p class="status">
              {#if p.lan.open}Reachable on the network at <span class="selectable">{p.lan.addresses.join(', ')}</span>.
              {:else if ownPhone && wifi && !wifi.trusted}Closed on {wifi.wifi ? (wifi.ssid ?? 'this Wi-Fi') : 'mobile data'}: this phone opens to the network only on Wi-Fi you trust. Linked devices still reach it over the internet.
              {:else if p.lan.allowed}Opens to the network while a device is paired or pairing.
              {:else}Only this computer can use the engine; paired devices stay paired.{/if}
            </p>
            {#if trustError}<p class="status">{trustError}</p>{/if}
            <div class="actions">
              {#if ownPhone && wifi?.wifi && !wifi.trusted}<button class="button" onclick={trustNetwork}>Trust this Wi-Fi</button>{/if}
              <button class="button primary" onclick={() => (settingsView.pairing = true)}>Pair a device…</button>
            </div>
          </div>
          <div class="row">
            <span class="label">Linked devices over the internet</span>
            <div class="segmented" role="radiogroup" aria-label="Linked devices over the internet">
              {#each [[true, 'Allowed'], [false, 'Off']] as const as [value, text] (text)}
                <button role="radio" aria-checked={p.net.internet === value} class:active={p.net.internet === value} onclick={() => engine.pair({ type: 'set_internet', allowed: value })}>{text}</button>
              {/each}
            </div>
            <p class="status">
              {#if p.net.internet}Devices that sync reach each other anywhere, end-to-end encrypted: directly, or through a relay that can't read what passes.
              {:else}Devices that sync meet only on the same network, directly.{/if}
            </p>
            <form
              class="actions token"
              onsubmit={(e) => {
                e.preventDefault();
                engine.pair({ type: 'set_relay', url: relayUrl });
                relayUrl = '';
              }}
            >
              <input class="select" type="url" autocomplete="off" placeholder="https://relay.example.com" aria-label="Your own relay" bind:value={relayUrl} />
              <button class="button" disabled={!relayUrl.trim()}>Use</button>
              {#if p.net.own_relay}
                <button class="button" type="button" onclick={() => engine.pair({ type: 'set_relay', url: null })}>Use public relays</button>
              {/if}
            </form>
            <p class="status">
              {#if p.net.own_relay}Using your relay at <span class="selectable">{p.net.own_relay}</span>.
              {:else}Uses the public iroh relays, which are slow (about 4 Mbit/s). Your own relay makes syncing away from home faster, and lets more than 5 jam guests play along in a browser.{/if}
            </p>
          </div>
          <div class="row">
            <span class="label">Jam page</span>
            <input class="select" type="url" autocomplete="off" placeholder={JAM_PAGE} aria-label="Jam page" value={settings.current.jamPage} onchange={(e) => settings.set('jamPage', e.currentTarget.value.trim())} />
            <p class="status">Jam links open this page, which lets guests join from a browser anywhere. Empty uses Motif's own; publish your own copy with <span class="selectable">scripts/build-web.sh</span>.</p>
          </div>
          <div class="row">
            <span class="label">Quality from linked devices</span>
            {#each [['stream', 'Streams away from home'], ['metered', 'Streams on metered networks']] as const as [of, text] (of)}
              <div class="actions">
                <span>{text}</span>
                <select class="select narrow" aria-label={text} value={p.net.quality[of]} onchange={(e) => engine.pair({ type: 'set_quality', of: of as QualityFor, quality: e.currentTarget.value as Quality })}>
                  {#each QUALITIES as [value, label] (value)}<option {value}>{label}</option>{/each}
                </select>
              </div>
            {/each}
            <p class="status">
              Lossless files and those above the bitrate come as Opus; other lossy files come as they are. On the same network, streams are always the original.
              Downloads have their own quality, under Library.
              {#if p.net.metered}This device's network is metered now.{/if}
            </p>
          </div>
          <div class="row">
            <span class="label">Approve new devices automatically</span>
            <select
              class="select narrow"
              aria-label="Approve new devices automatically"
              value={p.auto_approve ?? ''}
              onchange={(e) => engine.pair({ type: 'set_auto_approve', preset: (e.currentTarget.value || null) as Preset | null })}
            >
              <option value="">Off: ask every time</option>
              {#each PRESETS as [value, label] (value)}<option {value}>On, with {label}</option>{/each}
            </select>
            <p class="status">Anyone with a code gets in without asking you.</p>
          </div>
          <div class="row">
            <span class="label">MPD clients</span>
            <div class="segmented" role="radiogroup" aria-label="MPD clients">
              {#each [[true, 'On'], [false, 'Off']] as const as [value, text] (text)}
                <button role="radio" aria-checked={p.mpd.enabled === value} class:active={p.mpd.enabled === value} onclick={() => engine.pair({ type: 'set_mpd', enabled: value })}>{text}</button>
              {/each}
            </div>
            <p class="status">
              {#if !p.mpd.enabled}Lets MPD apps such as ncmpcpp or M.A.L.P. control this engine.
              {:else if !p.mpd.listening}Can't listen on port {p.mpd.port}; is another MPD server running?
              {:else if p.lan.allowed}Listening on port {p.mpd.port}, for this computer and the network.
              {:else}Listening on port {p.mpd.port}, for this computer only.{/if}
            </p>
            <form
              class="actions token"
              onsubmit={(e) => {
                e.preventDefault();
                engine.pair({ type: 'set_mpd_password', password: mpdPassword });
                mpdPassword = '';
              }}
            >
              <input class="select" type="password" autocomplete="off" placeholder={p.mpd.password_set ? 'New password' : 'Password'} aria-label="MPD password" bind:value={mpdPassword} />
              <button class="button" disabled={!mpdPassword}>Set</button>
              {#if p.mpd.password_set}
                <button class="button" type="button" onclick={() => engine.pair({ type: 'set_mpd_password', password: '' })}>Remove</button>
              {/if}
            </form>
            <p class="status">
              {#if p.mpd.password_set}Apps that send the password can control playback; others can only look.
              {:else}Without a password, MPD apps can only look, not control playback.{/if}
            </p>
          </div>
          <div class="row">
            <span class="label">Pairing log</span>
            {#each [...p.log].reverse() as entry, i (i)}
              <p class="status">{engineTime(entry.at_ms)} · {entry.device} {LOG_ACTIONS[entry.action]}</p>
            {:else}
              <p class="status">Nothing yet.</p>
            {/each}
          </div>
        {:else}
          <p class="status">Pairing isn't available yet.</p>
        {/if}
      {:else if group === 'technical'}
        <div class="row">
          <span class="label">Engine connection</span>
          <p class="status">{engine.status}</p>
        </div>
      {:else if group === 'about'}
        <div class="row">
          <span class="label">Motif</span>
          <p class="status">A music player for collectors.</p>
        </div>
        {#if updates.version}
          <div class="row">
            <span class="label">Check for updates</span>
            <div class="segmented" role="radiogroup" aria-label="Check for updates">
              {#each [['on', 'On'], ['off', 'Off']] as const as [value, text] (value)}
                <button role="radio" aria-checked={settings.current.updateCheck === value} class:active={settings.current.updateCheck === value} onclick={() => updates.allow(value === 'on')}>{text}</button>
              {/each}
            </div>
            <p class="status">Asks GitHub once a day whether a newer Motif is out. Nothing about you or your library is sent.</p>
            <div class="actions">
              <button class="button" disabled={updates.manual === 'checking'} onclick={() => updates.checkNow()}>Check now</button>
              {#if updates.newer}
                {@const { version, url } = updates.newer}
                <button class="button primary" onclick={() => openUrl(url)}>Download {version}</button>
              {/if}
            </div>
            <p class="status" role="status">
              {#if updates.manual === 'checking'}Checking…
              {:else if updates.manual === 'failed'}Couldn't check now. Try again later.
              {:else if updates.newer}Motif {updates.newer.version} is available; you have {updates.version}.
              {:else if updates.manual === 'done'}You have the newest version, {updates.version}.
              {:else}You have version {updates.version}.{/if}
            </p>
          </div>
        {/if}
      {/if}
    </div>
    <Scrollbar target={panel} />
  </div>
</section>

{#if active && settingsView.addingEngine}<AddEngineDialog onClose={() => (settingsView.addingEngine = false)} />{/if}
{#if active && settingsView.pairing}<PairDialog onClose={() => (settingsView.pairing = false)} />{/if}

{#snippet gainSlider(label: string, key: 'preamp_db' | 'untagged_db', db: number)}
  <div class="row">
    <span class="label">{label}</span>
    <div class="scale">
      <Slider
        {label}
        value={db + GAIN_RANGE}
        max={GAIN_RANGE * 2}
        valueText={formatDb(db)}
        onchange={(v) => setReplayGain({ [key]: Math.round(v - GAIN_RANGE) })}
      />
      <span class="status">{formatDb(db)}</span>
    </div>
  </div>
{/snippet}

{#snippet decoderLabel(decoder: { name: string; on: boolean })}
  <label class="decoder">
    <input type="checkbox" checked={decoder.on} onchange={(e) => toggleDecoder(decoder.name, e.currentTarget.checked)} />
    {decoderLabels[decoder.name] ?? decoder.name}
  </label>
{/snippet}

<style>
  .saves {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    max-height: 20rem;
    margin: 0;
    padding: 0;
    overflow-y: auto;
    list-style: none;
  }

  .saves li {
    display: flex;
    align-items: center;
    gap: var(--space-3);
  }

  .saves .what {
    display: flex;
    flex: 1;
    flex-direction: column;
    min-width: 0;
  }

  .screen {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--bg);
  }

  header {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: var(--space-3);
    border-bottom: 1px solid var(--divider);
    flex: none;
  }

  h1 {
    margin: 0;
    font-size: 16px;
  }

  .layout {
    display: flex;
    flex: 1;
    min-height: 0;
  }

  .groups {
    display: flex;
    flex-direction: column;
    width: 180px;
    padding: var(--space-2);
    border-right: 1px solid var(--divider);
    flex: none;
  }

  .groups button {
    height: 32px;
    padding: 0 var(--space-3);
    border: 0;
    border-radius: var(--radius-md);
    background: none;
    text-align: left;
    cursor: pointer;
  }

  .groups button:hover {
    background: var(--hover);
  }

  .groups button.active {
    background: var(--hover);
    color: var(--accent);
    font-weight: 600;
  }

  .panel {
    flex: 1;
    min-width: 0;
    max-width: 640px;
    display: flex;
    flex-direction: column;
    gap: var(--space-4);
    padding: var(--space-4);
    overflow-y: auto;
  }

  .row {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .item {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-height: 24px;
  }

  .path,
  .decoder {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 12px;
  }

  .decoder {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    cursor: pointer;
  }

  .off {
    padding-left: 22px;
  }

  .icon-button.small {
    width: 22px;
    height: 22px;
  }

  .select {
    width: 100%;
    height: 28px;
    padding: 0 var(--space-2);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--surface-2);
    color: var(--text);
    font: inherit;
    font-size: 12px;
  }

  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
  }

  .device {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1) var(--space-2);
    align-items: center;
    padding: var(--space-2) 0;
    border-bottom: 1px solid var(--border);
  }

  .device .name {
    flex: 1 1 10em;
    min-width: 0;
  }

  .acts {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
  }

  .device .preset {
    width: auto;
  }

  .seen {
    flex-basis: 100%;
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
  }

  .confirm {
    flex-basis: 100%;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    color: var(--danger);
  }

  .badge {
    padding: 0 var(--space-1);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm, 4px);
  }

  .online,
  .syncs {
    color: var(--ok);
  }

  .link {
    padding: 0;
    border: 0;
    background: none;
    color: var(--accent);
    font: inherit;
    cursor: pointer;
  }

  .select.narrow {
    width: auto;
    align-self: flex-start;
  }

  .token .button {
    flex: none;
  }

  .status {
    margin: 0;
    font-size: 11px;
    color: var(--text-muted);
  }

  .status.error {
    color: var(--danger);
  }

  .label {
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--text-muted);
  }

  .segmented {
    display: flex;
    align-self: flex-start;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    overflow: hidden;
  }

  .segmented button {
    height: 26px;
    padding: 0 var(--space-3);
    border: 0;
    border-right: 1px solid var(--border);
    background: none;
    font-size: 12px;
    cursor: pointer;
  }

  .segmented button:last-child {
    border-right: 0;
  }

  .segmented button:hover {
    background: var(--hover);
  }

  .segmented button.active {
    background: var(--accent);
    color: var(--accent-contrast);
    font-weight: 600;
  }

  .themes {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(72px, 1fr));
    gap: var(--space-2);
  }

  .theme {
    display: flex;
    flex-direction: column;
    gap: 3px;
    padding: 0;
    border: 0;
    background: none;
    cursor: pointer;
  }

  .preview {
    display: flex;
    flex-direction: column;
    gap: 4px;
    height: 40px;
    padding: 0 0 6px;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    overflow: hidden;
  }

  .app-icon {
    align-self: center;
    width: 56px;
    height: 56px;
    border: 1px solid var(--border);
    border-radius: 22%;
  }

  .theme.active .app-icon,
  .theme.active .preview {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }

  .preview .bar {
    height: 9px;
    flex: none;
  }

  .preview .line {
    height: 3px;
    width: 70%;
    margin-left: 6px;
    border-radius: 1px;
    opacity: 0.8;
  }

  .preview .line.short {
    width: 40%;
    opacity: 1;
  }

  .theme .name {
    font-size: 11px;
    color: var(--text-muted);
  }

  .theme.active .name {
    color: var(--text);
    font-weight: 600;
  }

  .scale {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    width: 220px;
  }

  .scale :global(.slider) {
    flex: 1;
  }

  /* A fixed width, so the slider doesn't resize as the number changes. */
  .scale .status {
    min-width: 7ch;
    text-align: right;
    font-variant-numeric: tabular-nums;
  }

  .swatches {
    display: flex;
    gap: var(--space-2);
  }

  .swatch {
    position: relative;
    width: 24px;
    height: 24px;
    padding: 0;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    cursor: pointer;
  }

  .swatch.active {
    outline: 2px solid var(--text);
    outline-offset: 1px;
  }

  .custom {
    background: conic-gradient(red, yellow, lime, cyan, blue, magenta, red);
    overflow: hidden;
  }

  .custom input {
    position: absolute;
    inset: 0;
    opacity: 0;
    cursor: pointer;
  }

  @media (max-width: 700px) {
    /* Full screen, over the player bar too. */
    .screen {
      position: fixed;
      inset: 0;
      z-index: 30;
      padding: env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left);
    }

    .layout {
      flex-direction: column;
    }

    .panel[hidden] {
      display: none;
    }

    .phone-head {
      gap: var(--space-2);
      padding: var(--space-2);
    }

    .phone-head h1 {
      flex: 1;
      padding-left: var(--space-1);
      font-size: 20px;
    }

    .phone-head input {
      flex: 1;
      min-width: 0;
      height: 40px;
      padding: 0 var(--space-3);
      border: 1px solid var(--border);
      border-radius: var(--radius-md);
      background: var(--surface-2);
      color: var(--text);
      font: inherit;
    }

    .phone-list {
      flex: 1;
      margin: 0;
      padding: var(--space-2) 0;
      list-style: none;
      overflow-y: auto;
    }

    .phone-list button {
      display: flex;
      align-items: center;
      gap: var(--space-4);
      width: 100%;
      padding: var(--space-3) var(--space-4);
      border: 0;
      background: none;
      color: var(--text);
      text-align: left;
      cursor: pointer;
    }

    .phone-list .icon {
      display: grid;
      place-items: center;
      width: 36px;
      flex: none;
    }

    .phone-list .text {
      display: flex;
      flex-direction: column;
      min-width: 0;
    }

    .phone-list .name {
      font-size: 17px;
      font-weight: 600;
    }

    .phone-list .summary,
    .phone-list .none {
      color: var(--text-muted);
      font-size: 13px;
    }

    .phone-list .none {
      padding: var(--space-4);
    }
  }
</style>
