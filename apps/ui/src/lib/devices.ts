import type { SavedEngine } from './engines';
import type { LibraryTrack } from './protocol/LibraryTrack';
import type { LinkedEngine } from './protocol/LinkedEngine';
import type { MediaServer } from './protocol/MediaServer';
import type { LinkState } from './protocol/LinkState';
import type { PairedDevice } from './protocol/PairedDevice';
import type { Reach } from './protocol/Reach';
import type { SourceInfo } from './protocol/SourceInfo';
import { streamedFrom } from './streamed';
import type { TrackRef } from './protocol/TrackRef';

/** Whether a track's audio is on linked engines, not this one: a row of their catalog (`remote:<key>:<id>`). */
export function elsewhere({ track }: { track: TrackRef }): boolean {
  return track.id.startsWith('remote:');
}

/**
 * The devices holding a track that is elsewhere (“Laptop or Desk”) while none of them can be reached, so it
 * can't play now; null if one can, the track is here, or reach is unknown (`linked` null).
 */
export function cantReach(track: LibraryTrack | undefined, linked: LinkedEngine[] | null): string | null {
  if (!track || !elsewhere(track)) return null;
  return awayOn(track.devices, linked);
}

/** Where the engines `keys` are (“Laptop or Desk”) while none can be reached; null if one can or reach is unknown. */
function awayOn(keys: string[], linked: LinkedEngine[] | null): string | null {
  if (!linked || holders(keys, linked).some((d) => d?.reachable)) return null;
  return heldOn(keys, linked);
}

/** The linked engines `keys`, by name (“Laptop or Desk”). */
function heldOn(keys: string[], linked: LinkedEngine[] | null): string {
  const names = holders(keys, linked).map((d) => d?.name).filter((n) => n !== undefined);
  return names.length ? names.join(' or ') : 'another device';
}

const holders = (keys: string[], linked: LinkedEngine[] | null) => keys.map((key) => linked?.find((d) => d.key === key));

/** A media server's songs are held by `server:<id>` (#381); taken as reachable, as their source says when they don't play. */
const SERVER = 'server:';
type Servers = Pick<MediaServer, 'id' | 'name'>[];
const serverName = (key: string, servers?: Servers) => servers?.find((s) => SERVER + s.id === key)?.name ?? 'a media server';

/**
 * A row's device mark: what its tooltip says, and whether the row dims; null for a song here. A streamed song
 * (#376) is marked with its source, named as `sources` (the host's) name it.
 */
export function deviceMark(
  track: LibraryTrack | undefined,
  linked: LinkedEngine[] | null,
  sources?: Pick<SourceInfo, 'id' | 'name'>[],
  servers?: Servers,
): { title: string; away: boolean } | null {
  const from = track && streamedFrom(track.track);
  if (from) return { title: `Streamed from ${sources?.find((s) => s.id === from)?.name ?? from}`, away: false };
  if (track?.track.id.startsWith(SERVER)) return { title: `On ${serverName(track.track.id.split(':', 2).join(':'), servers)}`, away: false };
  if (!track || !elsewhere(track)) return null;
  const away = cantReach(track, linked);
  return away ? { title: `On ${away}, which can’t be reached now`, away: true } : { title: `On ${heldOn(track.devices, linked)}`, away: false };
}

/**
 * An album tile's mark when some of its songs are on the linked engines `devices`; it dims while none of those
 * can be reached and none of its songs are `here`, so nothing on it can play.
 */
export function albumMark({ devices, here }: { devices?: string[]; here?: boolean }, linked: LinkedEngine[] | null, servers?: Servers): { title: string; away: boolean } | null {
  if (!devices?.length) return null;
  const served = devices.filter((d) => d.startsWith(SERVER));
  if (served.length) {
    const engines = devices.filter((d) => !d.startsWith(SERVER));
    const away = engines.length ? awayOn(engines, linked) : null;
    const held = engines.length ? [away ? `${away}, which can’t be reached now` : heldOn(engines, linked)] : [];
    return { title: `Some songs are on ${[...served.map((s) => serverName(s, servers)), ...held].join(' or ')}`, away: false };
  }
  const away = awayOn(devices, linked);
  return away
    ? { title: `Some songs are on ${away}, which can’t be reached now`, away: !here }
    : { title: `Some songs are on ${heldOn(devices, linked)}`, away: false };
}

/** An album's or playlist's page mark when any of its songs is elsewhere; it dims while none of those can be reached. */
export function pageMark(tracks: (LibraryTrack | undefined)[], linked: LinkedEngine[] | null): { title: string; away: boolean } | null {
  const away = tracks.filter((t): t is LibraryTrack => t !== undefined && elsewhere(t));
  if (!away.length) return null;
  const names = [...new Set(away.flatMap((t) => holders(t.devices, linked).map((d) => d?.name ?? 'another device')))].join(' or ');
  return away.every((t) => cantReach(t, linked))
    ? { title: `Some songs are on ${names}, which can’t be reached now`, away: true }
    : { title: `Some songs are on ${names}`, away: false };
}

/** How a linked engine is reached now, in words. */
export const REACH_LABELS: Record<Reach, string> = { direct: 'Online · direct', relayed: 'Online · relayed', unreachable: 'Offline' };

/** One other device in Settings → Devices: what this app controls and what controls the engine in control, joined by engine key. */
export interface DeviceRow {
  /** The engine key; the paired device's id for a client with none (a browser). */
  key: string;
  name: string;
  browser: boolean;
  /** Paired with the engine in control, so it can control that engine. */
  device: PairedDevice | null;
  /** In this app's switcher, so this app can control it. */
  saved: SavedEngine | null;
  linked: boolean;
  /** How it is reached now, from the link to it; null where there is none (not linked, or an engine only this app knows). */
  reach: Reach | null;
}

/**
 * Every other device once. `engines` are this app's (without the one in control, whose list `devices` is),
 * `devices` and `links` the engine in control's. Shortcut: this app's own engine, when it isn't the one in
 * control, shows under its own entry and again as a paired device if that engine paired it; there's no key to match.
 */
export function deviceRows(engines: SavedEngine[], devices: PairedDevice[], links: LinkState[]): DeviceRow[] {
  const rows = new Map<string, DeviceRow>();
  for (const saved of engines) rows.set(saved.id, { key: saved.id, name: saved.name, browser: false, device: null, saved, linked: false, reach: null });
  for (const device of devices) {
    const key = device.public_key ?? device.id;
    const row = rows.get(key) ?? { key, name: device.name, browser: !device.public_key, device: null, saved: null, linked: false, reach: null };
    row.device = device;
    const link = links.find((l) => l.device === device.id);
    // The engine lists every linked device, also one whose access was lowered from Full.
    row.linked = !!link;
    row.reach = link?.reach ?? null;
    rows.set(key, row);
  }
  return [...rows.values()];
}
