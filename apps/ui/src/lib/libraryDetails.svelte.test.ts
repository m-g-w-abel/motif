import { describe, expect, it } from 'vitest';
import type { EngineClient } from './engine.svelte';
import { LibraryClient } from './library.svelte';
import type { QueryResult } from './protocol/QueryResult';
import type { TrackRef } from './protocol/TrackRef';

const track = { source: 'local', id: '/a.flac' } as TrackRef;
const settle = () => new Promise((r) => setTimeout(r, 0));

/** An engine whose lookups find `/a.flac` with cover `k1`, open or not. */
function engine(status: string, library: object | null) {
  return {
    status,
    library,
    query: async (): Promise<QueryResult> => ({ type: 'tracks', total: 1, offset: 0, tracks: [{ track, art: 'k1' }] }) as unknown as QueryResult,
  } as unknown as Omit<EngineClient, 'status' | 'library'> & { status: string; library: object | null };
}

describe('track details', () => {
  it('are looked up once connected, when asked for while the connection was down (a guest rejoining)', async () => {
    const e = engine('closed', { revision: 1, ratings: 0 });
    const client = new LibraryClient(e as unknown as EngineClient);
    expect(client.details(track) ?? null).toBeNull();
    await settle();
    e.status = 'open';
    client.details(track);
    await settle();
    expect(client.details(track)?.art).toBe('k1');
  });

  it('wait for the library status, which comes after the connection opens', async () => {
    const e = engine('open', null);
    const client = new LibraryClient(e as unknown as EngineClient);
    client.details(track);
    await settle();
    e.library = { revision: 1, ratings: 0 };
    client.details(track);
    await settle();
    expect(client.details(track)?.art).toBe('k1');
  });
});
