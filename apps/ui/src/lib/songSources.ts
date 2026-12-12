import { contextMenu, type MenuItem } from './contextMenu.svelte';
import type { EngineClient } from './engine.svelte';
import type { SongSource } from './protocol/SongSource';
import type { TrackRef } from './protocol/TrackRef';
import { toasts } from './toast.svelte';

/** How a source of a song is named in its menu: the source, how sure the match is, its quality. */
function sourceLabel(engine: EngineClient, s: SongSource): string {
  const name = engine.sources?.sources.find((info) => info.id === s.source)?.name ?? s.source;
  const quality = s.quality?.kind === 'lossless' ? 'lossless' : s.quality ? `${s.quality.kbps} kbps` : null;
  return `${name} (${[`${Math.round(s.score * 100)}%`, quality].filter(Boolean).join(', ')})`;
}

/** Pin (or Unpin) and Wrong match for each streaming source `track` was found on (#372). */
export function sourceItems(engine: EngineClient, track: TrackRef, sources: SongSource[]): MenuItem[] {
  const send = (query: Parameters<EngineClient['query']>[0], done: string) =>
    void engine.query(query).then(
      () => toasts.show(done),
      (e: unknown) => toasts.show(`Couldn't change the song's sources: ${e instanceof Error ? e.message : String(e)}`),
    );
  return sources.flatMap((s) => {
    const label = sourceLabel(engine, s);
    const source = { source: s.source, id: s.id };
    return [
      s.pinned
        ? { label: `Unpin ${label}`, checked: true, run: () => send({ type: 'pin_source', track, source: null }, 'Unpinned') }
        : { label: `Pin ${label}`, run: () => send({ type: 'pin_source', track, source }, 'Pinned: it plays this song from now on') },
      { label: `Wrong match: ${label}`, run: () => send({ type: 'wrong_match', track, source }, 'Thrown out: the next match plays it') },
    ];
  });
}

/** "Sources…": the song's streaming sources, asked for when it is opened. Only where there are any sources and the library can change. */
export function sourcesItem(engine: EngineClient, track: TrackRef): MenuItem | null {
  if (!engine.can('library') || !engine.sources?.sources.length) return null;
  return {
    label: 'Sources…',
    run: () => {
      const { x, y } = contextMenu;
      const origin = document.activeElement as HTMLElement | null;
      void engine.query({ type: 'song_sources', track }).then((result) => {
        const items = result.type === 'song_sources' ? sourceItems(engine, track, result.sources) : [];
        if (items.length) contextMenu.show(items, x, y, origin, true);
        else toasts.show('No streaming source has this song yet');
      });
    },
  };
}
