<script lang="ts">
  import { renderSVG } from 'uqr';
  import { getApp } from '../../context';
  import { guessName } from '../../deviceName';
  import { openInAppLink, ownEngineName } from '../../discover';
  import { engines } from '../../engine.svelte';
  import { LOCAL_ID } from '../../engines';
  import { JAM_PAGE, jamLink, parseJamLink, votesNeeded } from '../../jam';
  import { canListenAlong, listenAlong, listenLabel } from '../../listenAlong.svelte';
  import { isAndroid } from '../../platform';
  import { openAppSettings, scanQr } from '../../scan';
  import { surface } from '../../motion/surface';
  import type { JamOptions } from '../../protocol/JamOptions';
  import { WebLink } from '../../weblink';
  import { trustWifi, wifiNow } from '../../wifi';
  import CopyButton from '../CopyButton.svelte';

  /**
   * The host's jam: start one, the ticket as QR and link, options, guests, and End. Or joining one as a
   * guest (a link, or its QR on a phone, and a name), and as a guest: who's in, what the host allows, Leave.
   */
  let { onClose }: { onClose: () => void } = $props();

  const { engine, views, settingsView, settings } = getApp();

  // Joining: a ticket from a link or QR, else the link pasted here.
  let joining = $state(!!views.jamTicket);
  let pasted = $state('');
  const ticket = $derived(views.jamTicket ?? parseJamLink(pasted));
  let name = $state(guessName());
  // Prefilled with what this device's engine calls itself, where it has one.
  ownEngineName().then((n) => n && (name = n));
  let busy = $state(false);
  let joinError = $state<string | null>(null);
  let cameraDenied = $state(false);

  async function join(e: SubmitEvent) {
    e.preventDefault();
    if (!ticket || !name.trim()) return;
    busy = true;
    joinError = null;
    const why = await engines.join(ticket, name.trim());
    busy = false;
    // Joined: the app starts over as the guest, and this dialog goes with it.
    if (why) joinError = why.charAt(0).toUpperCase() + why.slice(1);
  }

  async function scan() {
    joinError = null;
    cameraDenied = false;
    try {
      const text = await scanQr((on) => (settingsView.scanning = on));
      if (text === 'denied') cameraDenied = true;
      else if (text && !parseJamLink(text)) joinError = "That isn't a Motif jam QR code.";
      else if (text) pasted = text;
    } catch (err) {
      joinError = (err as Error).message;
    }
  }

  // A phone's browser that opened the host's QR: the app takes the ticket in the query, as fragments carry the intent.
  const inApp = $derived(views.jamTicket && !('__TAURI_INTERNALS__' in window) && /Android/.test(navigator.userAgent) ? openInAppLink(jamLink(views.jamTicket).replace('#t=', '?t=')) : null);

  // The static internet page (#336) reaches the host over the relay: a guest on the host's Wi-Fi does better on its page.
  let internetPage = $state(false);
  if (!('__TAURI_INTERNALS__' in window)) void WebLink.available().then((yes) => (internetPage = yes));
  // The guest says which it is: an HTTPS page can't probe the host's plain-HTTP address first.
  const hostPage = $derived(internetPage && views.jamTicket?.lan[0] ? jamLink(views.jamTicket, null) : null);

  function backFromJoin() {
    joining = false;
    views.jamTicket = null;
    joinError = null;
  }

  const view = $derived(engine.jamView);
  const host = $derived(view?.host ?? engines.current.name);
  const leave = () => engines.leave();
  const jam = $derived(engine.pairing?.jam);
  const session = $derived(jam?.session ?? null);
  const options = $derived(session?.rules.options);
  const link = $derived(session ? jamLink(session.ticket, settings.current.jamPage || JAM_PAGE) : '');
  const qr = $derived(link ? renderSVG(link, { border: 2 }) : '');
  const blocked = $derived((jam?.known ?? []).filter((k) => k.blocked));
  const canShare = typeof navigator !== 'undefined' && 'share' in navigator;

  // "Play here too": this device's own engine plays what the host plays, in step (#334).
  const playHere = $derived(canListenAlong() && !!view?.listen_along && !!engines.guest);
  const along = $derived(listenLabel(listenAlong.state));
  let alongError = $state<string | null>(null);
  async function setPlayHere(on: boolean) {
    alongError = null;
    const guest = engines.guest;
    try {
      if (on && guest) await listenAlong.start(guest, settings.current.outputDelay);
      else await listenAlong.stop();
    } catch (err) {
      alongError = String(err);
    }
  }

  // A phone's own jam on a Wi-Fi it doesn't trust yet asks once (#354): trusted, guests on it skip the relay.
  let askTrust = $state<{ ssid: string | null } | null>(null);
  let trustNote = $state<string | null>(null);
  async function startJam() {
    await engine.pair({ type: 'start_jam' });
    if (!isAndroid || engines.current.id !== LOCAL_ID) return;
    const now = await wifiNow().catch(() => null);
    if (now?.wifi && !now.trusted) askTrust = { ssid: now.ssid };
  }
  async function trust() {
    askTrust = null;
    try {
      trustNote = `Guests on ${await trustWifi()} join directly.`;
    } catch (err) {
      trustNote = `${String(err)} This jam goes over the internet.`;
    }
  }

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
  <div transition:surface={{ enter: views.phone ? 'fade' : 'grow' }} class="sheet" role="dialog" aria-label="Jam" tabindex="-1" use:focus>
    <h2>Jam</h2>
    {#if engine.guest}
      {#if engine.gone || engine.unpaired}
        <!-- The host's Wi-Fi closed to the jam (#354): its link reaches it over the internet. -->
        {@const moved = engine.gone === 'lan_closed' && engines.guest?.ticket.relay ? jamLink(engines.guest.ticket) : null}
        <p role="alert">
          {engine.gone === 'kicked' ? `${host} took you out of the jam.` : engine.gone === 'ended' ? `${host} ended the jam.` : moved ? `${host} left this Wi-Fi or stopped trusting it. The jam goes on over the internet: open the jam link to join again.` : `You're no longer in ${host}'s jam.`}
        </p>
        <div class="actions">
          {#if moved}<a class="button primary open" href={moved}>Open the jam link</a>{/if}
          <button class="button" class:primary={!moved} onclick={leave}>Back to my music</button>
        </div>
      {:else}
        <p>You're a guest in <strong>{host}</strong>'s jam. Add songs from Search and the library; they play in turn with everyone else's.</p>
        {#if view}
          {@const o = view.rules.options}
          <ul class="allowed">
            {#if o.approve_adds}<li>{host} approves the songs you add first.</li>{/if}
            {#if o.vote_skip}<li>You can vote to skip the playing song.</li>{/if}
            {#if o.guest_transport}<li>You can play, pause and skip.</li>{/if}
          </ul>
          {#if playHere}
            <label class="row"><span>Play here too</span>
              <input type="checkbox" role="switch" checked={!!listenAlong.state} onchange={(e) => setPlayHere(e.currentTarget.checked)} />
            </label>
            {#if alongError}<p class="hint error" role="alert">{alongError}</p>
            {:else if along}<p class="hint" role="status">{along}. Its volume, and pausing from the notification, headphones{o.guest_transport ? '' : ' or the player'}, change only this device.</p>
            {:else}<p class="hint">This device plays the jam too, in step with {host}. Set Output delay in Settings → Playback if it sounds early or late.</p>{/if}
          {/if}
          <h3>In the jam · {view.guests.length + 1}</h3>
          <div class="row guest"><span class="name">{host}</span><span class="hint">host</span></div>
          {#each view.guests as guest, i (i)}
            <div class="row guest"><span class="name">{guest}</span></div>
          {/each}
        {/if}
        <div class="actions">
          <button class="button" onclick={onClose}>Done</button>
          <button class="button danger" onclick={leave}>Leave jam</button>
        </div>
      {/if}
    {:else if joining}
      <form onsubmit={join}>
        {#if views.jamTicket}
          {@const t = views.jamTicket}
          <!-- The internet page reaches the host over iroh, not at its LAN address. -->
          {@const onLan = t.lan[0] && ('__TAURI_INTERNALS__' in window || t.lan.includes(location.host))}
          {#if !hostPage}<p class="hint">Join the jam at {onLan ? t.lan[0] : 'a host away from home'}.</p>{/if}
          {#if inApp}
            <a class="button primary open" href={inApp}>Open in Motif</a>
            <p class="hint">Or join in this browser:</p>
          {/if}
        {:else}
          <label>
            <span>Link from the host</span>
            <input class="field" bind:value={pasted} placeholder="http://…/jam#t=…" autocomplete="off" spellcheck="false" use:focus />
          </label>
          {#if pasted.trim() && !ticket}<p class="error" role="alert">That isn't a Motif jam link.</p>{/if}
        {/if}
        <label>
          <span>Your name in the jam</span>
          <input class="field" bind:value={name} maxlength="64" />
        </label>
        {#if cameraDenied}
          <p class="error" role="alert">Motif isn't allowed to use the camera. Allow it in Android's settings: Permissions → Camera.</p>
        {/if}
        {#if joinError}<p class="error selectable" role="alert">{joinError}</p>{/if}
        {#if hostPage}
          <p class="hint">Are you on the same Wi-Fi as the host? There the jam plays at full quality. If that page doesn't open, come back and pick the other.</p>
          <div class="where">
            <a class="button open" class:primary={!inApp} href={hostPage}>I'm on the same Wi-Fi</a>
            <button class="button" class:primary={!inApp} disabled={!name.trim() || busy}>{busy ? 'Joining…' : "I'm somewhere else"}</button>
          </div>
        {/if}
        <div class="actions">
          <button type="button" class="button" onclick={backFromJoin}>Back</button>
          {#if cameraDenied}<button type="button" class="button" onclick={openAppSettings}>Open settings</button>{/if}
          {#if isAndroid && !views.jamTicket}<button type="button" class="button" onclick={scan}>Scan QR</button>{/if}
          {#if !hostPage}<button class="button primary" disabled={!ticket || !name.trim() || busy}>{busy ? 'Joining…' : 'Join'}</button>{/if}
        </div>
      </form>
    {:else if !session || !options}
      <p class="hint">Friends join with a link or QR code and add songs to this queue. It lasts until you end it or quit.</p>
      <div class="actions">
        <button class="button" onclick={onClose}>Close</button>
        <button class="button" onclick={() => (joining = true)}>Join a jam</button>
        <button class="button primary" onclick={startJam}>Start a jam</button>
      </div>
    {:else}
      {#if askTrust}
        <div class="trust" role="alertdialog" aria-label="Trust this network">
          <p><strong>Do you trust {askTrust.ssid ?? 'this Wi-Fi network'}?</strong></p>
          <p class="hint">
            Guests on a trusted Wi-Fi join directly, at full quality; elsewhere they come over the internet. Only trust networks you know, like home.
            {#if !askTrust.ssid}Android asks for Location to tell Wi-Fi networks apart.{/if}
          </p>
          <div class="actions">
            <button class="button" onclick={() => (askTrust = null)}>Not now</button>
            <button class="button primary" onclick={trust}>Trust</button>
          </div>
        </div>
      {:else if trustNote}<p class="hint" role="status">{trustNote}</p>{/if}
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
          {#if guest.listening}<span class="hint">listening along</span>{/if}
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

  form {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
  }

  form label {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    font-size: 12px;
    color: var(--text-muted);
  }

  .field {
    height: 36px;
    padding: 0 var(--space-2);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--surface-2);
    color: var(--text);
    /* 16px keeps phones from zooming in on focus. */
    font: inherit;
    font-size: 16px;
  }

  .error {
    color: var(--danger);
  }

  .open {
    display: grid;
    place-items: center;
    text-decoration: none;
    color: inherit;
  }

  .where {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: var(--space-2);
  }

  .where > .button {
    height: auto;
    min-height: 44px;
    text-align: center;
  }

  .trust {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-3);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
  }

  .allowed {
    margin: 0;
    padding-left: 1.2em;
    color: var(--text-muted);
  }

  .allowed:empty {
    display: none;
  }

  .button.danger {
    border-color: var(--danger);
    color: var(--danger);
  }

  .actions {
    display: flex;
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: var(--space-2);
  }

  /* Phones: a modal in the middle of the screen, as a centred menu is (ContextMenu, the album ⋯ menu). */
  @media (max-width: 700px) {
    .backdrop {
      display: block;
      background: rgb(0 0 0 / 0.4);
    }

    .sheet {
      position: fixed;
      inset: 0 16px;
      width: auto;
      height: fit-content;
      max-height: calc(100% - 32px - env(safe-area-inset-top) - env(safe-area-inset-bottom));
      margin: auto 0;
      overflow-x: hidden;
    }

    .row {
      min-height: 44px;
    }
  }
</style>
