import type { JamTicket } from './protocol/JamTicket';
import type { Listening } from './protocol/Listening';
import type { PairingCommand } from './protocol/PairingCommand';
import { browserListen, canPlayHere } from './listen/player';

/** Whether this is the app, whose own engine plays along with a jam it is a guest in. */
const isApp = () => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

/** Whether this device can play along with a jam it is a guest in: the app's engine, or the browser itself (#335). */
export const canListenAlong = () => isApp() || (typeof window !== 'undefined' && canPlayHere());

/** How often the sync status is asked for while playing along: it changes about as often (the host tells every second). */
const POLL_MS = 1000;

type Invoke = (cmd: string, args?: { command: PairingCommand } | { paused: boolean }) => Promise<Listening | null>;

const tauriInvoke: Invoke = async (cmd, args) => (await import('@tauri-apps/api/core')).invoke<Listening | null>(cmd, args);

/**
 * Whether a guest's own play/pause acts on this device only: it listens along and the host doesn't let guests
 * pause the jam. Then pause quiets this device and Play rejoins the host live (as the notification's do).
 */
export function pausesHere(guest: boolean, listening: Listening | null, guestTransport: boolean): boolean {
  return guest && !!listening && !guestTransport;
}

/** What the guest view says of playing along. */
export function listenLabel(l: Listening | null): string | null {
  if (!l) return null;
  const s = l.status;
  if (s.type === 'joining') return 'Joining…';
  if (s.type === 'failed') return s.problem.charAt(0).toUpperCase() + s.problem.slice(1);
  return { in_sync: 'In sync', catching_up: 'Catching up', buffering: 'Buffering', paused_here: 'Paused here' }[s.sync];
}

/** "Play here too": this app's own engine playing along with the jam the app is a guest in (#334). */
export class ListenAlong {
  /** How it goes; `null` while not playing along. */
  state = $state.raw<Listening | null>(null);
  #poll: ReturnType<typeof setInterval> | null = null;

  constructor(private invoke: Invoke = tauriInvoke) {}

  /** Plays along with the guest's jam, `offsetMs` later on this device. Safe to repeat, with a new offset or token. */
  start(guest: { ticket: JamTicket; token: string; name: string }, offsetMs: number): Promise<void> {
    return this.#send({ type: 'listen_along', ticket: guest.ticket, name: guest.name, offset_ms: offsetMs, token: guest.token });
  }

  stop(): Promise<void> {
    return this.#send({ type: 'stop_listening' });
  }

  /** Pauses this device only while the host plays on, or plays again in step with it. */
  async pauseHere(paused: boolean) {
    this.#set(await this.invoke('pause_here', { paused }));
  }

  /** Picks up playing along that was on before a reload. */
  async refresh() {
    this.#set(await this.invoke('listening').catch(() => null));
  }

  async #send(command: PairingCommand) {
    this.#set(await this.invoke('listen_along', { command }));
  }

  #set(state: Listening | null) {
    this.state = state;
    if (state && !this.#poll) this.#poll = setInterval(() => void this.refresh(), POLL_MS);
    if (!state && this.#poll) {
      clearInterval(this.#poll);
      this.#poll = null;
    }
  }
}

export const listenAlong = new ListenAlong(isApp() ? tauriInvoke : browserListen.invoke);
if (isApp()) void listenAlong.refresh();
