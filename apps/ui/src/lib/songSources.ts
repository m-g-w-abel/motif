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

const note = (label: string): MenuItem => ({ label, note: true, run: () => {} });

/**
 * The streaming sources `track` was found on (#372): pick one to always play it from (pinning it; picked again,
 * the order picks), throw out a wrong match, or take one back. `again` shows the list anew after a wrong match,
 * to pick another there.
 */
export function sourceItems(engine: EngineClient, track: TrackRef, sources: SongSource[], again: () => void): MenuItem[] {
  const send = (query: Parameters<EngineClient['query']>[0], done: string, then?: () => void) =>
    void engine.query(query).then(
      () => (toasts.show(done), then?.()),
      (e: unknown) => toasts.show(`Couldn't change the song's sources: ${e instanceof Error ? e.message : String(e)}`),
    );
  const usable = sources.filter((s) => !s.wrong);
  const wrong = sources.filter((s) => s.wrong);
  const items: MenuItem[] = usable.flatMap((s) => {
    const label = sourceLabel(engine, s);
    const source = { source: s.source, id: s.id };
    return [
      {
        label: `Always play from ${label}`,
        checked: s.pinned,
        run: () =>
          s.pinned
            ? send({ type: 'pin_source', track, source: null }, 'The order in Settings picks where it plays from again')
            : send({ type: 'pin_source', track, source }, `Plays from ${label} from now on`),
      },
      { label: `Wrong match: ${label}`, run: () => send({ type: 'wrong_match', track, source, wrong: true }, 'Thrown out: pick another, or the next match plays', again) },
    ];
  });
  if (wrong.length) items.push(note('Thrown out'));
  for (const s of wrong) {
    const label = sourceLabel(engine, s);
    items.push({ label: `Not wrong: ${label}`, run: () => send({ type: 'wrong_match', track, source: { source: s.source, id: s.id }, wrong: false }, `${label} may play it again`) });
  }
  // Searching online for more candidates comes with #375.
  if (!usable.length) items.push(note('No matches known yet: searching online for them comes in a later update'));
  else if (usable.length === 1) items.push(note('No other matches known yet: searching online for more comes in a later update'));
  return items;
}

/** Asks for `track`'s sources and shows them as a menu at `x`, `y`. */
function show(engine: EngineClient, track: TrackRef, x: number, y: number, origin: HTMLElement | null) {
  void engine.query({ type: 'song_sources', track }).then((result) => {
    const sources = result.type === 'song_sources' ? result.sources : [];
    contextMenu.show(
      sourceItems(engine, track, sources, () => show(engine, track, x, y, origin)),
      x,
      y,
      origin,
      true,
    );
  });
}

/** "Sources…": the song's streaming sources, asked for when it is opened. Only where there are any sources and the library can change. */
export function sourcesItem(engine: EngineClient, track: TrackRef): MenuItem | null {
  if (!engine.can('library') || !engine.sources?.sources.length) return null;
  return {
    label: 'Sources…',
    run: () => show(engine, track, contextMenu.x, contextMenu.y, document.activeElement as HTMLElement | null),
  };
}
