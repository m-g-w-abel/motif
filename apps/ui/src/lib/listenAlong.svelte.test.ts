import { afterEach, describe, expect, it, vi } from 'vitest';
import { ListenAlong, listenLabel, pausesHere } from './listenAlong.svelte';
import type { Listening } from './protocol/Listening';
import type { JamTicket } from './protocol/JamTicket';

const ticket: JamTicket = { engine_key: 'host', secret: 's', direct: [], relay: null, lan: [] };
const guest = { ticket, token: 't1', name: 'Ann' };
const along = (sync: 'in_sync' | 'catching_up'): Listening => ({ host: 'host', offset_ms: 40, status: { type: 'along', sync } });

afterEach(() => vi.useRealTimers());

describe('ListenAlong', () => {
  it('plays along with the offset and the guest token, and stops', async () => {
    const invoke = vi.fn(async (cmd: string, args?: object) => (cmd === 'listen_along' && JSON.stringify(args).includes('stop_listening') ? null : along('in_sync')));
    const l = new ListenAlong(invoke);
    await l.start(guest, 40);
    expect(invoke).toHaveBeenCalledWith('listen_along', { command: { type: 'listen_along', ticket, name: 'Ann', offset_ms: 40, token: 't1' } });
    expect(l.state?.status).toEqual({ type: 'along', sync: 'in_sync' });
    await l.stop();
    expect(invoke).toHaveBeenLastCalledWith('listen_along', { command: { type: 'stop_listening' } });
    expect(l.state).toBeNull();
  });

  it('asks how it goes every second while on, and stops asking when off', async () => {
    vi.useFakeTimers();
    let now: Listening | null = along('catching_up');
    const invoke = vi.fn(async (): Promise<Listening | null> => now);
    const l = new ListenAlong(invoke);
    await l.start(guest, 0);
    now = along('in_sync');
    await vi.advanceTimersByTimeAsync(1000);
    expect(l.state?.status).toEqual({ type: 'along', sync: 'in_sync' });
    now = null;
    await l.stop();
    const calls = invoke.mock.calls.length;
    await vi.advanceTimersByTimeAsync(5000);
    expect(invoke.mock.calls.length).toBe(calls);
  });
});

describe('listenLabel', () => {
  it('says how in step it is, or why not', () => {
    expect(listenLabel(null)).toBeNull();
    expect(listenLabel({ host: 'h', offset_ms: 0, status: { type: 'joining' } })).toBe('Joining…');
    expect(listenLabel(along('in_sync'))).toBe('In sync');
    expect(listenLabel(along('catching_up'))).toBe('Catching up');
    expect(listenLabel({ host: 'h', offset_ms: 0, status: { type: 'along', sync: 'buffering' } })).toBe('Buffering');
    expect(listenLabel({ host: 'h', offset_ms: 0, status: { type: 'along', sync: 'paused_here' } })).toBe('Paused here');
    expect(listenLabel({ host: 'h', offset_ms: 0, status: { type: 'failed', problem: "can't reach the host" } })).toBe("Can't reach the host");
  });
});

describe('a guest listening along pauses', () => {
  const l = along('in_sync');
  it('the jam where the host lets guests pause, else only this device', () => {
    expect(pausesHere(true, l, false)).toBe(true);
    expect(pausesHere(true, l, true)).toBe(false);
    expect(pausesHere(true, null, false)).toBe(false);
    expect(pausesHere(false, l, false)).toBe(false);
  });

  it('here: shows paused at once, and Play rejoins', async () => {
    // As the app's engine answers: how it goes now.
    const invoke = vi.fn(async (cmd: string, args?: object): Promise<Listening | null> =>
      cmd === 'pause_here' ? { ...along('in_sync'), status: { type: 'along', sync: args && 'paused' in args && args.paused ? 'paused_here' : 'buffering' } } : along('in_sync'),
    );
    const la = new ListenAlong(invoke);
    await la.start(guest, 0);
    await la.pauseHere(true);
    expect(invoke).toHaveBeenLastCalledWith('pause_here', { paused: true });
    expect(la.state?.status).toEqual({ type: 'along', sync: 'paused_here' });
    await la.pauseHere(false);
    expect(invoke).toHaveBeenLastCalledWith('pause_here', { paused: false });
    expect(la.state?.status).toEqual({ type: 'along', sync: 'buffering' });
    await la.stop();
  });
});
