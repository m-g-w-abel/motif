import { describe, expect, it, vi } from 'vitest';
import type { EngineClient } from './engine.svelte';
import type { LibraryQuery } from './protocol/LibraryQuery';
import type { SongSource } from './protocol/SongSource';
import type { TrackRef } from './protocol/TrackRef';
import { sourceItems, sourcesItem } from './songSources';

const track: TrackRef = { source: 'local', id: '/a.flac', keys: { musicbrainz_recording: null, isrc: null, audio_hash: 'h' }, title: 'A', artist: 'B', album: null, duration_ms: null };
const found = (source: string, id: string, state: '' | 'pinned' | 'wrong' = ''): SongSource => ({
  source,
  id,
  quality: { kind: 'lossy', kbps: 160 },
  score: 0.92,
  checked: 1,
  pinned: state === 'pinned',
  wrong: state === 'wrong',
});

function engine(sources: SongSource[] = []) {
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

const labels = (items: { label: string; note?: boolean }[]) => items.map((i) => (i.note ? `— ${i.label}` : i.label));

describe('song sources', () => {
  it('picks a source to play from (pinning it), throws one out, and takes a wrong match back', async () => {
    const { e, sent } = engine();
    const items = sourceItems(e, track, [found('yt', 'one', 'pinned'), found('sc', 'two'), found('sc', 'old', 'wrong')], () => {});
    expect(labels(items)).toEqual([
      'Always play from YouTube (92%, 160 kbps)',
      'Wrong match: YouTube (92%, 160 kbps)',
      'Always play from sc (92%, 160 kbps)',
      'Wrong match: sc (92%, 160 kbps)',
      '— Thrown out',
      'Not wrong: sc (92%, 160 kbps)',
    ]);
    expect(items.map((i) => i.checked)).toEqual([true, undefined, false, undefined, undefined, undefined]);
    for (const i of [0, 2, 3, 5]) items[i].run();
    await Promise.resolve();
    const source = (id: string) => ({ source: 'sc', id });
    expect(sent).toEqual([
      { type: 'pin_source', track, source: null },
      { type: 'pin_source', track, source: source('two') },
      { type: 'wrong_match', track, source: source('two'), wrong: true },
      { type: 'wrong_match', track, source: source('old'), wrong: false },
    ]);
  });

  it('says when nothing else is known, and shows the sources again after a wrong match', async () => {
    const { e } = engine();
    const again = vi.fn();
    const items = sourceItems(e, track, [found('yt', 'one')], again);
    expect(labels(items).at(-1)).toBe('— No other matches known yet: searching online for more comes in a later update');
    items[1].run();
    await vi.waitFor(() => expect(again).toHaveBeenCalled());
    expect(labels(sourceItems(e, track, [], again))).toEqual(['— No matches known yet: searching online for them comes in a later update']);
  });

  it('shows only where the engine has streaming sources and the library can change', () => {
    const { e } = engine();
    expect(sourcesItem(e, track)?.label).toBe('Sources…');
    expect(sourcesItem({ ...e, sources: { sources: [] } } as unknown as EngineClient, track)).toBeNull();
    expect(sourcesItem({ ...e, can: () => false } as unknown as EngineClient, track)).toBeNull();
  });
});
