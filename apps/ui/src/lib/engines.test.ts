import { describe, expect, it } from 'vitest';
import { addEngine, currentEngine, loadEngines, LOCAL_ID, removeEngine, routeAt, setName, setToken, switchTo, toHandOver, withControlled, type SavedEngine } from './engines';

const desk: SavedEngine = { id: 'abc', name: 'Desk', addresses: ['192.168.1.5:7700', '[fe80::1]:7700'], token: 'desk-token' };

describe('engine list', () => {
  it('starts with this device in control', () => {
    const list = loadEngines(null, null);
    expect(list.engines.map((e) => e.id)).toEqual([LOCAL_ID]);
    expect(currentEngine(list).id).toBe(LOCAL_ID);
    expect(currentEngine(list).token).toBeNull();
  });

  it('moves the old single token to this device', () => {
    expect(currentEngine(loadEngines(null, 'old')).token).toBe('old');
  });

  it('round-trips through storage', () => {
    const list = switchTo(addEngine(loadEngines(null, null), desk), 'abc');
    const again = loadEngines(JSON.stringify(list), 'ignored');
    expect(again).toEqual(list);
    expect(currentEngine(again)).toEqual(desk);
  });

  it('recovers from broken storage', () => {
    for (const raw of ['{', '42', '{"engines":[],"current":"x"}', '{"engines":[{"id":"abc"}],"current":"abc"}']) {
      const list = loadEngines(raw, null);
      expect(currentEngine(list).id).toBe(LOCAL_ID);
    }
  });

  it('adding again replaces the entry in place', () => {
    const once = addEngine(loadEngines(null, null), desk);
    const twice = addEngine(once, { ...desk, token: 'new', addresses: ['10.0.0.2:7700'] });
    expect(twice.engines.map((e) => e.id)).toEqual([LOCAL_ID, 'abc']);
    expect(twice.engines[1].token).toBe('new');
    expect(addEngine(once, desk)).toEqual(once);
  });

  it("uses the current engine's token", () => {
    const list = addEngine(loadEngines(null, 'mine'), desk);
    expect(currentEngine(list).token).toBe('mine');
    expect(currentEngine(switchTo(list, 'abc')).token).toBe('desk-token');
    expect(currentEngine(switchTo(switchTo(list, 'abc'), LOCAL_ID)).token).toBe('mine');
  });

  it('sets the token of one engine only', () => {
    const list = setToken(addEngine(loadEngines(null, null), desk), LOCAL_ID, 'paired');
    expect(list.engines.map((e) => e.token)).toEqual(['paired', 'desk-token']);
  });

  it('names an engine by the name it gives, whatever it was saved under', () => {
    const list = addEngine(loadEngines(null, null), { ...desk, name: '192.168.1.5:7700' });
    const named = setName(list, 'abc', 'Kitchen');
    expect(named.engines.map((e) => e.name)).toEqual(['This device', 'Kitchen']);
    expect(setName(named, 'abc', 'Desk').engines[1].name).toBe('Desk');
  });

  it('leaves the list as it is when the name is the same', () => {
    const list = addEngine(loadEngines(null, null), desk);
    expect(setName(list, 'abc', 'Desk')).toBe(list);
  });

  it('ignores switching to an engine it does not know', () => {
    const list = loadEngines(null, null);
    expect(switchTo(list, 'nope')).toEqual(list);
  });

  it('removing the engine in control switches back to this device', () => {
    const list = switchTo(addEngine(loadEngines(null, null), desk), 'abc');
    const removed = removeEngine(list, 'abc');
    expect(removed.engines.map((e) => e.id)).toEqual([LOCAL_ID]);
    expect(currentEngine(removed).id).toBe(LOCAL_ID);
    expect(removeEngine(removed, 'abc')).toEqual(removed);
  });

  it('keeps this device', () => {
    const list = loadEngines(null, null);
    expect(removeEngine(list, LOCAL_ID)).toEqual(list);
  });
});

describe('routeAt', () => {
  it("uses this device's own engine for the local entry", () => {
    expect(routeAt(currentEngine(loadEngines(null, null)), 3, true)).toEqual({ kind: 'own' });
  });

  it('tries each LAN address in turn, then the tunnel', () => {
    expect([0, 1, 2, 3].map((attempt) => routeAt(desk, attempt, true))).toEqual([
      { kind: 'lan', address: '192.168.1.5:7700' },
      { kind: 'lan', address: '[fe80::1]:7700' },
      { kind: 'tunnel' },
      { kind: 'lan', address: '192.168.1.5:7700' },
    ]);
  });

  it('goes through the tunnel only to an engine with no LAN address (one that paired with this device)', () => {
    const phone = { ...desk, addresses: [] };
    expect([0, 1].map((attempt) => routeAt(phone, attempt, true))).toEqual([{ kind: 'tunnel' }, { kind: 'tunnel' }]);
  });

  it('stays on the LAN without an engine of its own to tunnel through', () => {
    expect([0, 1, 2].map((attempt) => routeAt(desk, attempt, false))).toEqual([
      { kind: 'lan', address: '192.168.1.5:7700' },
      { kind: 'lan', address: '[fe80::1]:7700' },
      { kind: 'lan', address: '192.168.1.5:7700' },
    ]);
  });
});

describe('engines kept by this app\'s engine', () => {
  const phone: SavedEngine = { id: 'def', name: 'Phone', addresses: [], token: 'phone-token' };

  it("lists what this app's engine keeps, keeping this device's entry and the one in control", () => {
    const list = switchTo(addEngine(loadEngines(null, 'own'), desk), desk.id);
    const synced = withControlled(list, [desk, phone]);
    expect(synced.engines.map((e) => e.id)).toEqual([LOCAL_ID, desk.id, phone.id]);
    expect(synced.engines[0].token).toBe('own');
    expect(synced.current).toBe(desk.id);
  });

  it('drops an engine its engine forgot, and goes back to this device if that one was in control', () => {
    const list = switchTo(addEngine(loadEngines(null, null), desk), desk.id);
    const synced = withControlled(list, [phone]);
    expect(synced.engines.map((e) => e.id)).toEqual([LOCAL_ID, phone.id]);
    expect(synced.current).toBe(LOCAL_ID);
  });

  it('hands over the saved tokens its engine lacks', () => {
    const keyed = { ...desk, id: 'cd'.repeat(32) };
    const list = addEngine(addEngine(loadEngines(null, 'own'), keyed), { ...phone, id: 'ef'.repeat(32), token: null });
    expect(toHandOver(list, [])).toEqual([keyed]);
    expect(toHandOver(list, [keyed]), 'already there').toEqual([]);
  });

  it('skips entries that are no engine key, which its engine would refuse (?dev-engine=host:port)', () => {
    const key = 'ab'.repeat(32);
    const dev = { ...desk, id: '127.0.0.1:7711' };
    const list = addEngine(addEngine(loadEngines(null, null), dev), { ...desk, id: key });
    expect(toHandOver(list, []).map((e) => e.id)).toEqual([key]);
  });
});
