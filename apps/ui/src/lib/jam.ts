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

/** Who added each queue entry, by entry id. */
export const addedBy = (added: JamAdded[] | undefined) => new Map((added ?? []).map((a) => [a.item, a.name]));

/** Votes that skip the playing song with `voters` able to vote (the host and the guests): half, rounded up, unless set. */
export function votesNeeded(options: JamOptions, guests: number): number {
  return options.skip_votes ?? Math.ceil((guests + 1) / 2);
}

/** The words for the player bar's mark. */
export const jamMark = (session: JamSession) => `Jam · ${session.guests.length} ${session.guests.length === 1 ? 'guest' : 'guests'}`;

/** `?dev-jam`: this state with a made-up session (`empty`: no guests yet), to look at the host's UI without guests. */
export function devJam(state: PairingState, empty = false): PairingState {
  const guests = empty ? [] : [{ id: 1, name: 'Sam', key: 'k1' }, { id: 2, name: 'A very long guest name indeed', key: null }, { id: 3, name: 'Robin', key: null }];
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
  return { ...state, jam: { session, known: [{ key: 'k9', name: 'Blocked Bob', blocked: true }] } };
}
