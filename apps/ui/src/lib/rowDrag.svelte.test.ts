import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RowDrag } from './rowDrag.svelte';

vi.mock('./motion/mover', () => ({ rootZoom: () => 1, motionLayer: () => null }));

const ROW = 50;
const VIEW = 400;

/** A list as `SongList` draws it: only the rows in view exist, below a header, in a scroller at the page's top. */
class FakeList {
  scroller = Object.assign(new EventTarget(), { scrollTop: 0, scrollHeight: 0, clientHeight: VIEW, style: {} as Record<string, string>, parentElement: null });
  drawn = new Map<number, FakeRow>();
  parentElement = this.scroller;
  constructor(
    readonly count: number,
    readonly header: number,
  ) {
    this.scroller.scrollHeight = header + count * ROW;
    Object.assign(this.scroller, { getBoundingClientRect: () => ({ top: 0, bottom: VIEW }) });
  }
  getBoundingClientRect = () => ({ top: this.header - this.scroller.scrollTop });
  /** Draws the rows in view and `held`, as the list does after a scroll. */
  draw(held: number | null) {
    const first = Math.max(0, Math.floor((this.scroller.scrollTop - this.header) / ROW) - 2);
    const last = Math.min(this.count, first + VIEW / ROW + 5);
    for (const i of this.drawn.keys()) if ((i < first || i >= last) && i !== held) this.drawn.delete(i);
    for (let i = first; i < last; i++) if (!this.drawn.has(i)) this.drawn.set(i, new FakeRow(this, i));
  }
}

class FakeRow {
  style: Record<string, string> = { transform: '' };
  isConnected = true;
  constructor(
    readonly list: FakeList,
    readonly index: number,
  ) {}
  get shift() {
    return Number(/translateY\((.*)px\)/.exec(this.style.transform)?.[1] ?? 0);
  }
  getBoundingClientRect = () => ({ top: this.list.getBoundingClientRect().top + this.index * ROW + this.shift, height: ROW });
  animate = () => ({ currentTime: 0, playState: 'running', pause() {}, play() {}, cancel() {}, finished: new Promise(() => {}) });
}

let frames: ((now: number) => void)[] = [];
let page: EventTarget;
beforeEach(() => {
  frames = [];
  page = Object.assign(new EventTarget(), { innerHeight: VIEW });
  vi.stubGlobal('window', page);
  vi.stubGlobal('getComputedStyle', () => ({ overflowY: 'auto' }));
  vi.stubGlobal('requestAnimationFrame', (f: (now: number) => void) => frames.push(f));
  vi.stubGlobal('cancelAnimationFrame', () => (frames = []));
});
afterEach(() => vi.unstubAllGlobals());

function setup(count = 1000, header = 100, scrollTop = 0) {
  const list = new FakeList(count, header);
  list.scroller.scrollTop = scrollTop;
  const move = vi.fn();
  const keys = Array.from({ length: count }, (_, i) => `k${i}`);
  const drag = new RowDrag({
    list: () => list as unknown as HTMLElement,
    count: () => keys.length,
    key: (i) => keys[i],
    row: (i) => list.drawn.get(i) as unknown as HTMLElement | undefined,
    mids: () => (i) => i * ROW + ROW / 2,
    move,
  });
  list.draw(null);
  const fire = (type: string, y: number, pointerId = 1) => page.dispatchEvent(Object.assign(new Event(type), { clientY: y, pointerId }));
  const hold = (i: number) => {
    const y = list.header - list.scroller.scrollTop + i * ROW + ROW / 2;
    drag.start({ button: 0, clientY: y, pointerId: 1, stopPropagation() {}, currentTarget: { setPointerCapture() {} } } as unknown as PointerEvent, i);
    return y;
  };
  let now = 0;
  /** Runs `n` frames of whatever the drag has asked for; how many ran. */
  const play = (n: number) => {
    let ran = 0;
    for (; ran < n && frames.length; ran++) {
      const due = frames;
      frames = [];
      now += 16;
      for (const f of due) f(now);
      list.draw(drag.lifted);
      drag.place();
    }
    return ran;
  };
  return { keys, list, drag, move, fire, hold, play };
}

describe('RowDrag', () => {
  it('moves the held row with the finger and makes way under it, then sends the one move', () => {
    const { list, drag, move, fire, hold } = setup();
    const y = hold(2);
    fire('pointermove', y + 2 * ROW + 10);
    expect(list.drawn.get(2)!.shift).toBe(2 * ROW + 10);
    expect([1, 3, 4, 5].map((i) => list.drawn.get(i)!.shift)).toEqual([0, -ROW, -ROW, 0]);
    fire('pointerup', y + 2 * ROW + 10);
    expect(move.mock.calls).toEqual([[2, 4]]);
    expect([2, 3, 4].map((i) => list.drawn.get(i)!.shift)).toEqual([0, 0, 0]);
    fire('pointerup', y);
    expect(move).toHaveBeenCalledOnce();
  });

  it('lands by the place in the list, not on screen, when the list is scrolled', () => {
    const { move, fire, hold } = setup(1000, 100, 5000);
    const y = hold(100);
    fire('pointermove', y - 3 * ROW - 10);
    fire('pointerup', y - 3 * ROW - 10);
    expect(move.mock.calls).toEqual([[100, 97]]);
  });

  it('keeps the held row under the finger as it is scrolled, by itself or by a wheel', () => {
    const { list, drag, fire, hold, play } = setup();
    const y = hold(1);
    const under = () => list.drawn.get(1)!.getBoundingClientRect().top + ROW / 2;
    expect(under()).toBe(y);
    fire('pointermove', VIEW - 5);
    expect(play(200)).toBe(200);
    expect(list.scroller.scrollTop).toBeGreaterThan(1500);
    expect(under()).toBeCloseTo(VIEW - 5);
    list.scroller.scrollTop += 300;
    list.scroller.dispatchEvent(new Event('scroll'));
    expect(under()).toBeCloseTo(VIEW - 5);
    // The rows drawn since have made way too.
    list.draw(drag.lifted);
    drag.place();
    const first = Math.min(...[...list.drawn.keys()].filter((i) => i !== 1));
    expect(first).toBeGreaterThan(20);
    expect(list.drawn.get(first)!.shift).toBe(-ROW);
  });

  it('drops where the finger is after scrolling itself', () => {
    const { list, move, fire, hold, play } = setup();
    hold(1);
    fire('pointermove', VIEW - 5);
    play(120);
    const over = (VIEW - 5 + list.scroller.scrollTop - list.header) / ROW - 0.5;
    fire('pointerup', VIEW - 5);
    expect(move.mock.calls).toEqual([[1, Math.ceil(over) - 1]]);
    expect(play(5)).toBeLessThan(2);
  });

  it('keeps asking for frames neither away from the edges nor at the end of the list', () => {
    const { list, fire, hold, play } = setup(12);
    hold(1);
    fire('pointermove', 200);
    expect(play(5)).toBe(1);
    fire('pointermove', VIEW - 1);
    expect(play(1000)).toBeLessThan(100);
    expect(list.scroller.scrollTop).toBe(list.scroller.scrollHeight - VIEW);
  });

  it('sends nothing when let go where it began, interrupted or cancelled', () => {
    const { list, drag, move, fire, hold } = setup();
    let y = hold(2);
    fire('pointermove', y + 10);
    fire('pointerup', y + 10);
    y = hold(2);
    fire('pointermove', y + 3 * ROW);
    fire('pointercancel', y);
    y = hold(2);
    fire('pointermove', y + 3 * ROW);
    drag.cancel();
    fire('pointerup', y + 3 * ROW);
    expect(move).not.toHaveBeenCalled();
    expect([...list.drawn.values()].every((r) => r.shift === 0)).toBe(true);
  });

  it('knows when the list changed under the held row, not when it did elsewhere', () => {
    const { keys, drag, hold } = setup();
    expect(drag.stale()).toBe(false);
    hold(2);
    [keys[5], keys[6]] = [keys[6], keys[5]];
    expect(drag.stale()).toBe(false);
    [keys[2], keys[3]] = [keys[3], keys[2]];
    expect(drag.stale()).toBe(true);
    drag.cancel();
    hold(2);
    expect(drag.stale()).toBe(false);
    keys.pop();
    expect(drag.stale()).toBe(true);
  });

  it('leaves a second finger out of it', () => {
    const { list, move, fire, hold } = setup();
    const y = hold(2);
    fire('pointermove', y + 200, 2);
    expect(list.drawn.get(2)!.shift).toBe(0);
    fire('pointerup', y + 200, 2);
    expect(move).not.toHaveBeenCalled();
    fire('pointermove', y + ROW + 1);
    fire('pointerup', y + ROW + 1);
    expect(move.mock.calls).toEqual([[2, 3]]);
  });
});
