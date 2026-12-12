import { describe, expect, it, vi } from 'vitest';
import type { EngineClient } from './engine.svelte';
import type { LibraryQuery } from './protocol/LibraryQuery';
import type { SongSource } from './protocol/SongSource';
import type { TrackRef } from './protocol/TrackRef';
import { sourceItems, sourcesItem } from './songSources';

const track: TrackRef = { source: 'local', id: '/a.flac', keys: { musicbrainz_recording: null, isrc: null, audio_hash: 'h' }, title: 'A', artist: 'B', album: null, duration_ms: null };
const found = (source: string, id: string, pinned = false): SongSource => ({ source, id, quality: { kind: 'lossy', kbps: 160 }, score: 0.92, checked: 1, pinned });

function engine(sources: SongSource[]) {
  const sent: LibraryQuery[] = [];
  const e = {
    can: () => true,
    sources: { sources: [{ id: 'yt', name: 'YouTube' }], ranking: null, secrets_unencrypted: false },
    query: vi.fn(async (q: LibraryQuery) => {
      sent.push(q);
      return q.type === 'song_sources' ? { type: 'song_sources', sources } : { type: 'done' };
    }),
  } as unknown as EngineClient;
  return { e, sent };
}

describe('song sources', () => {
  it('offers Pin and Wrong match for each source, Unpin for the pinned one', async () => {
    const { e, sent } = engine([]);
    const items = sourceItems(e, track, [found('yt', 'one', true), found('sc', 'two')]);
    expect(items.map((i) => i.label)).toEqual(['Unpin YouTube (92%, 160 kbps)', 'Wrong match: YouTube (92%, 160 kbps)', 'Pin sc (92%, 160 kbps)', 'Wrong match: sc (92%, 160 kbps)']);
    expect(items[0].checked).toBe(true);
    items[0].run();
    items[3].run();
    await Promise.resolve();
    expect(sent).toEqual([
      { type: 'pin_source', track, source: null },
      { type: 'wrong_match', track, source: { source: 'sc', id: 'two' } },
    ]);
  });

  it('shows only where the engine has streaming sources and the library can change', () => {
    const { e } = engine([]);
    expect(sourcesItem(e, track)?.label).toBe('Sources…');
    expect(sourcesItem({ ...e, sources: { sources: [] } } as unknown as EngineClient, track)).toBeNull();
    expect(sourcesItem({ ...e, can: () => false } as unknown as EngineClient, track)).toBeNull();
  });
});
