import { flushSync } from 'svelte';
import { ownTouch } from './gestures';
import { glide, type Glide } from './motion/change';
import { rootZoom } from './motion/mover';
import { dropIndex, edgeSpeed, rowsAbove, shift } from './reorder';

/** The list a `RowDrag` moves rows in. Its rows stack without gaps. */
export interface DragRows {
  list: () => HTMLElement | undefined;
  count: () => number;
  /** What tells row `i` from the others, whatever the order. */
  key: (i: number) => string;
  /** Row `i`'s element, if it is drawn. */
  row: (i: number) => HTMLElement | undefined;
  /** Where each row's centre lies below the list's top (CSS pixels), as a drag starts. */
  mids: () => (i: number) => number;
  /** Changes the order: the list shows it at once. */
  move: (from: number, to: number) => void;
}

interface Held {
  count: number;
  key: string;
  from: number;
  to: number;
  el: HTMLElement;
  /** The finger on screen now and as it took hold, and then below the list's top (CSS pixels). */
  y: number;
  startY: number;
  grabbed: number;
  mid: (i: number) => number;
  height: number;
  scroller: HTMLElement | null;
  /** As far as the list scrolls: read at the start, as a row held past the list's end makes it longer. */
  end: number;
  letGo: () => void;
}

const px = (y: number) => (y ? `translateY(${y}px)` : '');

function scrollerOf(list: HTMLElement): HTMLElement | null {
  for (let p = list.parentElement; p; p = p.parentElement) if (/auto|scroll/.test(getComputedStyle(p).overflowY) && p.scrollHeight > p.clientHeight) return p;
  return null;
}

/**
 * Dragging a row of a list to another place (docs/ANIMATION.md, Lists), for
 * `ReorderList` and `SongList`. Works on the rows near the view alone, so it costs the
 * same in any length of list, and in one that draws only those: the held row
 * must stay drawn (`lifted`), and `place` be called as others are drawn. The order changes on
 * the drop; until then rows only shift, by transforms set here.
 *
 * Pointer events, as HTML5 drag-and-drop is swallowed by Tauri's file drop in WebKitGTK.
 */
export class RowDrag {
  /** The row held, then the one dropped until it lands: drawn above the others. */
  lifted = $state<number | null>(null);
  #held: Held | null = null;
  /** The rows moved aside, and by how much. */
  #shifts = new Map<HTMLElement, number>();
  /** The rows near the view when last placed: only these glide, others come into view where they belong. */
  #near = new Set<HTMLElement>();
  #glides = new Map<HTMLElement, Glide>();
  #frame = 0;

  constructor(private rows: DragRows) {}

  /** A press on row `from`'s grip. */
  start(e: PointerEvent, from: number) {
    const list = this.rows.list();
    const el = this.rows.row(from);
    if (e.button !== 0 || this.#held || !list || !el) return;
    // Not also a swipe of the view or the sheet.
    e.stopPropagation();
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    this.#settle([], () => {});
    const scroller = scrollerOf(list);
    const z = rootZoom();
    const mine = (act: (ev: PointerEvent) => void) => (ev: Event) => (ev as PointerEvent).pointerId === e.pointerId && act(ev as PointerEvent);
    const moved = mine((ev) => {
      this.#held!.y = ev.clientY;
      this.#follow();
      this.#frame ||= requestAnimationFrame((now) => this.#scroll(now, now - 16));
    });
    const up = mine(() => this.#drop(true));
    const cancelled = mine(() => this.#drop(false));
    const scrolled = () => this.#follow();
    // A still finger is not a long press: its menu would cancel the drag.
    const noMenu = (ev: Event) => ev.preventDefault();
    const freeTouch = ownTouch();
    window.addEventListener('pointermove', moved);
    window.addEventListener('pointerup', up);
    window.addEventListener('pointercancel', cancelled);
    window.addEventListener('contextmenu', noMenu, true);
    scroller?.addEventListener('scroll', scrolled);
    // The browser would scroll along with a row it takes for its anchor as the order changes.
    if (scroller) scroller.style.overflowAnchor = 'none';
    this.#held = {
      count: this.rows.count(),
      key: this.rows.key(from),
      from,
      to: from,
      el,
      y: e.clientY,
      startY: e.clientY,
      grabbed: (e.clientY - list.getBoundingClientRect().top) / z,
      mid: this.rows.mids(),
      height: el.getBoundingClientRect().height / z,
      scroller,
      end: scroller ? scroller.scrollHeight - scroller.clientHeight : 0,
      letGo: () => {
        freeTouch();
        window.removeEventListener('pointermove', moved);
        window.removeEventListener('pointerup', up);
        window.removeEventListener('pointercancel', cancelled);
        window.removeEventListener('contextmenu', noMenu, true);
        scroller?.removeEventListener('scroll', scrolled);
        cancelAnimationFrame(this.#frame);
        this.#frame = 0;
        if (scroller) requestAnimationFrame(() => this.#held || (scroller.style.overflowAnchor = ''));
      },
    };
    this.lifted = from;
    this.place();
  }

  /** Whether the list changed under the held row, so that dropping it would move another. */
  stale(): boolean {
    const h = this.#held;
    return !!h && (this.rows.count() !== h.count || this.rows.key(h.from) !== h.key);
  }

  /** Lets go of the row, which goes back: the list changed under it, or may no longer be reordered. */
  cancel() {
    this.#drop(false);
  }

  /** The list is going. */
  destroy() {
    this.#held?.letGo();
    this.#held = null;
  }

  /** Alt+arrow: moves row `from`, which trades places with its neighbour `to`. */
  step(from: number, to: number) {
    if (this.#held) return;
    this.#settle([this.rows.row(from), this.rows.row(to)], () => {
      this.rows.move(from, to);
      flushSync();
    });
  }

  /** Puts the held row under the finger and finds where it would land. */
  #follow() {
    const h = this.#held;
    const list = this.rows.list();
    if (!h || !list) return;
    const dy = (h.y - list.getBoundingClientRect().top) / rootZoom() - h.grabbed;
    h.el.style.transform = px(dy);
    h.to = dropIndex(h.mid, this.rows.count(), h.from, h.mid(h.from) + dy);
    this.place();
  }

  /** Moves the rows near the view aside for the held one: those that were there already glide. */
  place() {
    const h = this.#held;
    const list = this.rows.list();
    if (!h || !list) return;
    const z = rootZoom();
    const top = list.getBoundingClientRect().top;
    const view = h.scroller?.getBoundingClientRect() ?? { top: 0, bottom: window.innerHeight };
    const margin = 2 * h.height;
    const count = this.rows.count();
    const first = rowsAbove(h.mid, count, (view.top - top) / z - margin);
    const last = rowsAbove(h.mid, count, (view.bottom - top) / z + margin);
    const near = new Set<HTMLElement>();
    for (let i = first; i < last; i++) {
      const el = i === h.from ? undefined : this.rows.row(i);
      if (!el) continue;
      near.add(el);
      const was = this.#shifts.get(el) ?? 0;
      const to = shift(i, h.from, h.to) * h.height;
      if (was === to) continue;
      this.#shifts.set(el, to);
      const running = this.#glides.get(el);
      const drawn = running?.at ?? was;
      running?.end();
      el.style.transform = px(to);
      if (this.#near.has(el)) this.#glide(el, drawn, to);
    }
    this.#near = near;
  }

  #glide(el: HTMLElement, from: number, to: number) {
    const g = glide(el, from, to);
    this.#glides.set(el, g);
    void g.done.then(() => this.#glides.get(el) === g && this.#glides.delete(el));
    return g;
  }

  /** Scrolls a list whose edge the finger is near, a frame at a time while there is further to go. */
  #scroll(now: number, before: number) {
    this.#frame = 0;
    const h = this.#held;
    if (!h?.scroller) return;
    const { top, bottom } = h.scroller.getBoundingClientRect();
    const z = rootZoom();
    const speed = edgeSpeed(h.y / z, top / z, bottom / z, (h.y - h.startY) / z);
    const at = h.scroller.scrollTop;
    // At least a pixel: a browser may round a smaller step away.
    const step = Math.sign(speed) * Math.max(1, Math.abs(speed) * Math.min(0.05, (now - before) / 1000));
    const to = Math.max(0, Math.min(h.end, at + step));
    if (!speed || to === at) return;
    h.scroller.scrollTop = to;
    this.#follow();
    this.#frame = requestAnimationFrame((next) => this.#scroll(next, now));
  }

  #drop(commit: boolean) {
    const h = this.#held;
    if (!h) return;
    h.letGo();
    this.#held = null;
    const moves = commit && h.from !== h.to;
    this.#settle([h.el, ...this.#near], () => {
      h.el.style.transform = '';
      for (const el of this.#shifts.keys()) el.style.transform = '';
      this.#shifts.clear();
      this.#near.clear();
      if (!moves) return;
      this.lifted = h.to;
      this.rows.move(h.from, h.to);
      flushSync();
    });
    const landing = this.#glides.get(h.el);
    if (landing) void landing.done.then(() => this.#held || this.#glides.has(h.el) || (this.lifted = null));
    else this.lifted = null;
  }

  /** Changes the rows' places by `apply`, `els` gliding there from where they are drawn. */
  #settle(els: (HTMLElement | undefined)[], apply: () => void) {
    const drawn = els.filter((el) => el !== undefined);
    const was = drawn.map((el) => el.getBoundingClientRect().top);
    for (const g of [...this.#glides.values()]) g.end();
    this.#glides.clear();
    apply();
    const now = drawn.map((el) => el.getBoundingClientRect().top);
    const z = rootZoom();
    drawn.forEach((el, i) => {
      const by = (was[i] - now[i]) / z;
      if (el.isConnected && Math.abs(by) > 0.5) this.#glide(el, by, 0);
    });
  }
}
