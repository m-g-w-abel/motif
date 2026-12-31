import { describe, expect, it } from 'vitest';
import { COMMAND_SCOPES, presetOf } from './access';
import type { Downloads } from './downloads.svelte';
import type { EngineClient } from './engine.svelte';
import { albumMenu, queueMenu } from './menus';
import type { Preset } from './protocol/Preset';
import type { QueueItem } from './protocol/QueueItem';
import type { Scope } from './protocol/Scope';

/** `Preset::scopes` in crates/protocol. */
const SCOPES: Record<Preset, Scope[]> = {
  full: ['playback', 'queue', 'library', 'settings', 'pairing', 'sync'],
  control_playback: ['playback', 'queue'],
  view_only: [],
};

const engineFor = (preset: Preset) => ({ can: (scope: Scope) => SCOPES[preset].includes(scope), guest: false, owns: () => false }) as unknown as EngineClient;
/** A jam guest, which added entry `mine`: no scopes, but it may add to the jam and remove its own songs. */
const guest = (mine: number) => ({ can: () => false, guest: true, owns: (id: number) => id === mine }) as unknown as EngineClient;
const item: QueueItem = {
  id: 1,
  track: { source: 'demo', id: 'a', keys: {} as QueueItem['track']['keys'], title: 'A', artist: 'B', album: null, duration_ms: 1000 },
  error: null,
};
/** No source here saves files. */
const downloads = { saves: { items: () => [] } } as unknown as Downloads;
const labels = (preset: Preset) => ({
  queued: queueMenu(engineFor(preset), downloads, item, true).map((i) => i.label),
  album: albumMenu(engineFor(preset), { title: 'X', artist: 'Y' }, () => {}, async () => []).map((i) => i.label),
});

describe('presets', () => {
  it('hide what a device may not do', () => {
    expect(labels('full')).toEqual({
      queued: ['Play', 'Remove from queue', 'Copy title', 'Copy artist – title'],
      album: ['Play', 'Queue next', 'Add to queue', 'Copy album title', 'Copy artist – album'],
    });
    expect(labels('control_playback')).toEqual(labels('full'));
    expect(labels('view_only')).toEqual({
      queued: ['Copy title', 'Copy artist – title'],
      album: ['Copy album title', 'Copy artist – album'],
    });
  });

  it('give a jam guest Add to jam, and removing only its own songs', () => {
    const album = albumMenu(guest(1), { title: 'X', artist: 'Y' }, () => {}, async () => []).map((i) => i.label);
    expect(album).toEqual(['Add to jam', 'Copy album title', 'Copy artist – album']);
    expect(queueMenu(guest(1), downloads, item, true).map((i) => i.label)).toEqual(['Remove my song', 'Copy title', 'Copy artist – title']);
    expect(queueMenu(guest(2), downloads, item, true).map((i) => i.label)).toEqual(['Copy title', 'Copy artist – title']);
  });

  it('are recognised from scopes', () => {
    for (const preset of Object.keys(SCOPES) as Preset[]) expect(presetOf(SCOPES[preset])).toBe(preset);
    expect(presetOf(['playback'])).toBe(null);
    // An engine this one paired with: linked, with no control here.
    expect(presetOf(['sync'])).toBe(null);
  });

  it('cover every command', () => {
    expect(COMMAND_SCOPES.toggle_playback).toBe('playback');
    expect(COMMAND_SCOPES.enqueue).toBe('queue');
  });
});
