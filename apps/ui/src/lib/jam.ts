import type { JamAdded } from './protocol/JamAdded';
import type { JamOptions } from './protocol/JamOptions';
import type { JamSession } from './protocol/JamSession';
import type { JamTicket } from './protocol/JamTicket';
import type { PairingState } from './protocol/PairingState';
import type { TrackRef } from './protocol/TrackRef';

/**
 * The link a guest opens: the guest page (the host's own on the LAN) with the
 * ticket in the fragment, which a page's host never sees. The page itself is
 * #332's; it reads `#t=<base64url JSON of the ticket>`.
 * shortcut: without a LAN address the link points at this page's own origin, until #332 sets the hosted page.
 */
export function jamLink(ticket: JamTicket, origin?: string): string {
  const lan = ticket.lan[0];
  const json = JSON.stringify(ticket);
  const bytes = new TextEncoder().encode(json);
  const b64 = btoa(String.fromCharCode(...bytes)).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
  return `${lan ? `http://${lan}` : (origin ?? location.origin)}/jam#t=${b64}`;
}

/**
 * The ticket in a jam link ({@link jamLink}), or in the `motif://` one that
 * opens the Android app, which may carry it in the query; null for anything else.
 */
export function parseJamLink(text: string): JamTicket | null {
  try {
    // As http: so the path parses the same everywhere (older WebViews don't for other schemes).
    const url = new URL(text.trim().replace(/^motif:\/\//, 'http://'));
    const b64 = new URLSearchParams(url.hash.slice(1)).get('t') ?? url.searchParams.get('t');
    if (url.pathname !== '/jam' || !b64) return null;
    const bytes = Uint8Array.from(atob(b64.replaceAll('-', '+').replaceAll('_', '/')), (c) => c.charCodeAt(0));
    const t = JSON.parse(new TextDecoder().decode(bytes)) as JamTicket;
    const strings = (a: unknown) => Array.isArray(a) && a.every((x) => typeof x === 'string');
    const ok = typeof t?.engine_key === 'string' && typeof t.secret === 'string' && strings(t.direct) && strings(t.lan) && (t.relay === null || typeof t.relay === 'string');
    return ok ? t : null;
  } catch {
    return null;
  }
}

/** Why the host closed a guest's connection: its close code (`GUEST_GONE` in crates/server), or null if it didn't say. */
export function gone(code: number): 'kicked' | 'ended' | null {
  return code === 4001 ? 'kicked' : code === 4002 ? 'ended' : null;
}

/** Who added each queue entry, by entry id. */
export const addedBy = (added: JamAdded[] | undefined) => new Map((added ?? []).map((a) => [a.item, a.name]));

/** Votes that skip the playing song with `voters` able to vote (the host and the guests): half, rounded up, unless set. */
export function votesNeeded(options: JamOptions, guests: number): number {
  return options.skip_votes ?? Math.ceil((guests + 1) / 2);
}

/** The words for the player bar's mark, with the adds waiting for the host (they show in its queue). */
export function jamMark(session: JamSession): string {
  const n = session.guests.length;
  const waiting = session.rules.pending.length;
  return `Jam · ${n} ${n === 1 ? 'guest' : 'guests'}${waiting ? ` · ${waiting} to allow` : ''}`;
}

/** `?dev-jam`: this state with a made-up session (`empty`: no guests yet), to look at the host's UI without guests. */
export function devJam(state: PairingState, empty = false): PairingState {
  const guests = empty ? [] : [{ id: 1, name: 'Sam', key: 'k1', listening: true }, { id: 2, name: 'A very long guest name indeed', key: null, listening: false }, { id: 3, name: 'Robin', key: null, listening: false }];
  const track = { source: 'local', id: '/x.flac', title: 'Teardrop', artist: 'Massive Attack' } as TrackRef;
  const session: JamSession = {
    ticket: { engine_key: 'ab'.repeat(32), secret: 'cd'.repeat(16), direct: ['192.168.1.5:41000'], relay: null, lan: ['192.168.1.5:7700'] },
    guests,
    rules: {
      options: { approve_adds: true, vote_skip: true, guest_transport: false },
      added: [],
      pending: empty ? [] : [{ id: 1, guest: 1, name: 'Sam', tracks: [track] }],
      skip: null,
    },
  };
  return { ...state, jam: { ...state.jam, session, known: [{ key: 'k9', name: 'Blocked Bob', blocked: true }] } };
}
