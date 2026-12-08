import { afterEach, describe, expect, it, vi } from 'vitest';
import { ListenAlong, listenLabel } from './listenAlong.svelte';
import type { Listening } from './protocol/Listening';
import type { JamTicket } from './protocol/JamTicket';

const ticket: JamTicket = { engine_key: 'host', secret: 's', direct: [], relay: null, lan: [] };
const guest = { ticket, token: 't1', name: 'Ann' };
const along = (sync: 'in_sync' | 'catching_up'): Listening => ({ host: 'host', offset_ms: 40, status: { type: 'along', sync } });

afterEach(() => vi.useRealTimers());

describe('ListenAlong', () => {
  it('plays along with the offset and the guest token, and stops', async () => {
    const invoke = vi.fn(async (cmd: string, args?: { command: { type: string } }) => (cmd === 'listen_along' && args?.command.type === 'stop_listening' ? null : along('in_sync')));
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
