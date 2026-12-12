import type { JamAdded } from './protocol/JamAdded';
import type { JamOptions } from './protocol/JamOptions';
import type { JamSession } from './protocol/JamSession';
import type { JamTicket } from './protocol/JamTicket';
import type { PairingState } from './protocol/PairingState';
import type { TrackRef } from './protocol/TrackRef';

/** The static guest page for the internet (#336), published from this repo (README, "The jam page"). */
export const JAM_PAGE = 'https://m-g-w-abel.github.io/motif/';

/** The link format's version: its first byte. */
const LINK_V1 = 1;
const KEY_BYTES = 32;
const SECRET_BYTES = 16;
/** How the relay is written: none, an iroh public relay by its region (`euc1-1`), or the whole URL. */
const NO_RELAY = 0;
const PUBLIC_RELAY = 1;
const RELAY_URL = 2;
const PUBLIC = /^https:\/\/([a-z0-9-]+)\.relay\.n0\.iroh\.link\/$/;

const hexBytes = (hex: string) => Uint8Array.from(hex.match(/../g) ?? [], (h) => parseInt(h, 16));
const bytesHex = (b: Uint8Array) => [...b].map((x) => x.toString(16).padStart(2, '0')).join('');

/**
 * The ticket packed small for a link (#336): version, key, secret, relay, then each IPv4 LAN address as 4 + 2
 * bytes. Direct UDP addresses are left out (iroh finds a direct path through the relay), and IPv6 LAN ones.
 */
function packTicket(t: JamTicket): Uint8Array {
  const out = [LINK_V1, ...hexBytes(t.engine_key), ...hexBytes(t.secret)];
  const region = t.relay?.match(PUBLIC)?.[1];
  const text = (s: string) => {
    const b = new TextEncoder().encode(s);
    return [b.length, ...b];
  };
  if (!t.relay) out.push(NO_RELAY);
  else if (region) out.push(PUBLIC_RELAY, ...text(region));
  else out.push(RELAY_URL, ...text(t.relay));
  for (const lan of t.lan) {
    const m = lan.match(/^(\d+)\.(\d+)\.(\d+)\.(\d+):(\d+)$/);
    if (m) out.push(...m.slice(1, 5).map(Number), Number(m[5]) >> 8, Number(m[5]) & 255);
  }
  return Uint8Array.from(out);
}

/** {@link packTicket} undone; null if `b` isn't one. */
function unpackTicket(b: Uint8Array): JamTicket | null {
  let at = 1 + KEY_BYTES + SECRET_BYTES;
  if (b[0] !== LINK_V1 || b.length < at + 1) return null;
  const engine_key = bytesHex(b.subarray(1, 1 + KEY_BYTES));
  const secret = bytesHex(b.subarray(1 + KEY_BYTES, at));
  const kind = b[at++];
  let relay: string | null = null;
  if (kind === PUBLIC_RELAY || kind === RELAY_URL) {
    const n = b[at++];
    if (n === undefined || b.length < at + n) return null;
    const text = new TextDecoder().decode(b.subarray(at, at + n));
    at += n;
    relay = kind === PUBLIC_RELAY ? `https://${text}.relay.n0.iroh.link/` : text;
  } else if (kind !== NO_RELAY) return null;
  if ((b.length - at) % 6) return null;
  const lan: string[] = [];
  for (; at < b.length; at += 6) lan.push(`${[...b.subarray(at, at + 4)].join('.')}:${(b[at + 4] << 8) | b[at + 5]}`);
  return { engine_key, secret, direct: [], relay, lan };
}

/**
 * The link a guest opens, with the ticket in the fragment, which a page's host never sees: `#t=<base64url of
 * the packed ticket>` ({@link packTicket}). A host on a relay links to the static guest `page` (its `jam`),
 * which reaches it over iroh from anywhere; else the host's own page on the LAN, else `origin`.
 */
export function jamLink(ticket: JamTicket, page: string | null = JAM_PAGE, origin?: string): string {
  const b64 = btoa(String.fromCharCode(...packTicket(ticket))).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
  if (ticket.relay && page && URL.canParse(page)) return `${new URL('jam', page.endsWith('/') ? page : `${page}/`)}#t=${b64}`;
  const lan = ticket.lan[0];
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
    if (!url.pathname.endsWith('/jam') || !b64) return null;
    return unpackTicket(Uint8Array.from(atob(b64.replaceAll('-', '+').replaceAll('_', '/')), (c) => c.charCodeAt(0)));
  } catch {
    return null;
  }
}

/** What to tell when `engine` (named `host`) speaks another protocol version than this page's `ours`, saying which side is too old; null if they match. */
export function versionProblem(engine: number, ours: number, host: string): string | null {
  if (engine === ours) return null;
  return engine < ours
    ? `${host} runs an older Motif (protocol v${engine}, this page needs v${ours}): it needs an update.`
    : `This page is older than ${host}'s Motif (protocol v${ours}, it speaks v${engine}): reload it, or update the app.`;
}

/** Why the host let a guest go: its close code (`GUEST_KICKED` and the rest in crates/server), or null if it didn't say. */
export type Gone = 'kicked' | 'ended' | 'lan_closed';

/**
 * Why the host closed a guest's connection, or null to rejoin. `lan_closed`: the host closed its LAN (a phone off its
 * trusted Wi-Fi, #354); the `app` rejoins over iroh, a browser on the host's page needs the jam link.
 */
export function gone(code: number, app = false): Gone | null {
  if (code === 4003) return app ? null : 'lan_closed';
  return code === 4001 ? 'kicked' : code === 4002 ? 'ended' : null;
}

/** Who added each queue entry, by entry id. */
export const addedBy = (added: JamAdded[] | undefined) => new Map((added ?? []).map((a) => [a.item, a.name]));

/** Votes that skip the playing song with `voters` able to vote (the host and the guests): half, rounded up, unless set (then kept to 1..voters, as the server does). */
export function votesNeeded(options: JamOptions, guests: number): number {
  const voters = guests + 1;
  return options.skip_votes == null ? Math.ceil(voters / 2) : Math.min(Math.max(1, options.skip_votes), voters);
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
