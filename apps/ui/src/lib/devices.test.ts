import { describe, expect, it } from 'vitest';
import { albumMark, cantReach, deviceMark, deviceRows, elsewhere, pageMark } from './devices';
import type { LibraryTrack } from './protocol/LibraryTrack';
import type { PairedDevice } from './protocol/PairedDevice';
import type { Reach } from './protocol/Reach';

const track = (path: string, devices: string[]) =>
  ({ track: { source: 'local', id: path, title: 'Song' }, devices }) as unknown as LibraryTrack;
const here = track('/music/a.flac', ['k-here']);
const away = track('remote:k-laptop:7', ['k-laptop']);
const both = track('remote:k-laptop:8', ['k-desk', 'k-laptop']);

// The linked engines as the engine lists them (`PairingState.linked`, or a jam guest's `linked`), by link id.
const pairing = (reach: Record<string, Reach>) =>
  [
    { key: 'k-laptop', name: 'Laptop', reachable: (reach.d1 ?? 'unreachable') !== 'unreachable' },
    { key: 'k-desk', name: 'Desk', reachable: (reach.d2 ?? 'unreachable') !== 'unreachable' },
  ];

describe('tracks on other devices', () => {
  it('are those from a linked engine’s catalog', () => {
    expect(elsewhere(here)).toBe(false);
    expect(elsewhere(away)).toBe(true);
  });

  it('can’t be reached while no device holding them is', () => {
    expect(cantReach(away, pairing({ d1: 'unreachable' }))).toBe('Laptop');
    expect(cantReach(away, pairing({}))).toBe('Laptop');
    expect(cantReach(both, pairing({ d1: 'unreachable', d2: 'unreachable' }))).toBe('Desk or Laptop');
  });

  it('can be reached when any one is, directly or relayed', () => {
    expect(cantReach(away, pairing({ d1: 'direct' }))).toBeNull();
    expect(cantReach(both, pairing({ d1: 'unreachable', d2: 'relayed' }))).toBeNull();
  });

  it('name a device no longer paired vaguely', () => {
    expect(cantReach(track('remote:k-gone:1', ['k-gone']), pairing({}))).toBe('another device');
  });

  it('are never called unreachable when here, or when reach is unknown', () => {
    expect(cantReach(here, pairing({}))).toBeNull();
    expect(cantReach(away, null)).toBeNull();
    expect(cantReach(undefined, pairing({}))).toBeNull();
  });

  it('get a mark naming where they are, dimmed while unreachable', () => {
    expect(deviceMark(here, pairing({}))).toBeNull();
    expect(deviceMark(away, pairing({ d1: 'direct' }))).toEqual({ title: 'On Laptop', away: false });
    expect(deviceMark(away, pairing({}))).toEqual({ title: 'On Laptop, which can’t be reached now', away: true });
    expect(deviceMark(away, null)).toEqual({ title: 'On another device', away: false });
  });

  it('mark a media server’s song and album with the server, never dimmed', () => {
    const servers = [{ id: 'nd', name: 'Navidrome' }];
    const served = track('server:nd:s1', ['server:nd']);
    expect(deviceMark(served, pairing({}), [], servers)).toEqual({ title: 'On Navidrome', away: false });
    expect(deviceMark(served, null)).toEqual({ title: 'On a media server', away: false });
    expect(albumMark({ devices: ['server:nd'], here: false }, pairing({}), servers)).toEqual({ title: 'Some songs are on Navidrome', away: false });
    expect(albumMark({ devices: ['k-laptop', 'server:nd'], here: false }, pairing({ d1: 'direct' }), servers)).toEqual({ title: 'Some songs are on Navidrome or Laptop', away: false });
    // The server plays them, so it never dims; the engine that can't be reached is still named so.
    expect(albumMark({ devices: ['k-laptop', 'server:nd'], here: false }, pairing({}), servers)).toEqual({
      title: 'Some songs are on Navidrome or Laptop, which can’t be reached now',
      away: false,
    });
  });

  it('mark a streamed song with the source it streams from, never dimmed', () => {
    const streamed = track('stream:youtube:abc', []);
    const sources = [{ id: 'youtube', name: 'YouTube Music' }];
    expect(deviceMark(streamed, pairing({}), sources)).toEqual({ title: 'Streamed from YouTube Music', away: false });
    expect(deviceMark(streamed, null)).toEqual({ title: 'Streamed from youtube', away: false });
  });

  it('mark a page when any of its songs is elsewhere, dimmed while none of those can be reached', () => {
    const desk = track('remote:k-desk:2', ['k-desk']);
    expect(pageMark([here, undefined], pairing({}))).toBeNull();
    expect(pageMark([here, away, both], pairing({ d1: 'direct' }))).toEqual({ title: 'Some songs are on Laptop or Desk', away: false });
    expect(pageMark([away, desk], pairing({ d2: 'relayed' }))).toEqual({ title: 'Some songs are on Laptop or Desk', away: false });
    expect(pageMark([here, away], pairing({}))).toEqual({ title: 'Some songs are on Laptop, which can’t be reached now', away: true });
  });
});

describe('album tiles', () => {
  it('are marked when some songs are elsewhere, dimmed while none of those devices can be reached', () => {
    expect(albumMark({ devices: [], here: true }, pairing({}))).toBeNull();
    expect(albumMark({}, pairing({}))).toBeNull();
    expect(albumMark({ devices: ['k-desk', 'k-laptop'], here: false }, pairing({ d1: 'relayed' }))).toEqual({ title: 'Some songs are on Desk or Laptop', away: false });
    expect(albumMark({ devices: ['k-laptop'], here: false }, pairing({}))).toEqual({ title: 'Some songs are on Laptop, which can’t be reached now', away: true });
    expect(albumMark({ devices: ['k-laptop'], here: false }, null)).toEqual({ title: 'Some songs are on another device', away: false });
  });

  it('stay lit while some of their songs are here', () => {
    expect(albumMark({ devices: ['k-laptop'], here: true }, pairing({}))).toEqual({ title: 'Some songs are on Laptop, which can’t be reached now', away: false });
  });
});

describe('a jam guest', () => {
  it('marks the host’s songs from the linked engines the host lists', () => {
    const desk = track('remote:k-desk:2', ['k-desk']);
    expect(deviceMark(desk, [{ key: 'k-desk', name: 'Desk', reachable: false }])).toEqual({ title: 'On Desk, which can’t be reached now', away: true });
    expect(deviceMark(desk, [{ key: 'k-desk', name: 'Desk', reachable: true }])).toEqual({ title: 'On Desk', away: false });
  });
});

describe('deviceRows', () => {
  const saved = (id: string, name: string) => ({ id, name, addresses: ['1.2.3.4:7700'], token: 't' });
  const dev = (id: string, key: string | null, scopes: PairedDevice['scopes']) =>
    ({ id, name: id, public_key: key, scopes, paired_at_ms: 0, last_seen_ms: null }) as PairedDevice;

  it('joins a linked engine you also control into one row', () => {
    const rows = deviceRows([saved('k1', 'Laptop')], [dev('d1', 'k1', ['sync', 'playback'])], [{ device: 'd1', reach: 'relayed' }]);
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ key: 'k1', browser: false, linked: true, reach: 'relayed' });
    expect(rows[0].saved).not.toBeNull();
    expect(rows[0].device).not.toBeNull();
  });

  it('lists a browser client by its device, marked as one', () => {
    const [row] = deviceRows([], [dev('d2', null, ['playback'])], []);
    expect(row).toMatchObject({ key: 'd2', browser: true, linked: false, saved: null, reach: null });
  });

  it('lists an engine you control that doesn’t know you, with no reach to tell', () => {
    const [row] = deviceRows([saved('k3', 'Desk')], [], []);
    expect(row).toMatchObject({ key: 'k3', device: null, linked: false, reach: null });
    expect(row.saved).not.toBeNull();
  });

  it('lists a device that controls you that you don’t control', () => {
    const [row] = deviceRows([], [dev('d4', 'k4', ['playback'])], []);
    expect(row).toMatchObject({ key: 'k4', saved: null, linked: false, reach: null });
  });

  it('shows an engine as linked while its engine says so, whatever it may do here (lowered from Full)', () => {
    const [row] = deviceRows([], [dev('d5', 'k5', ['playback'])], [{ device: 'd5', reach: 'direct' }]);
    expect(row).toMatchObject({ linked: true, reach: 'direct' });
  });

  it('takes reach only from links: a paired device with none isn’t offline', () => {
    const [row] = deviceRows([], [dev('d5', 'k5', ['playback'])], []);
    expect(row.reach).toBeNull();
  });
});
