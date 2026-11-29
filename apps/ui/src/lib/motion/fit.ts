/**
 * Geometry for moving things (docs/ANIMATION.md): boxes and the maps
 * between them. Pure, so where things land is tested without a browser.
 */

export type Box = { left: number; top: number; width: number; height: number };

/** A move and scale, origin top left: (x, y) ↦ (sx·x + x, sy·y + y). */
export type Map2 = { sx: number; sy: number; x: number; y: number };

export const ID: Map2 = { sx: 1, sy: 1, x: 0, y: 0 };

/** `a` after `b`. */
export const compose = (a: Map2, b: Map2): Map2 => ({ sx: a.sx * b.sx, sy: a.sy * b.sy, x: a.sx * b.x + a.x, y: a.sy * b.y + a.y });

export const invert = (m: Map2): Map2 => ({ sx: 1 / m.sx, sy: 1 / m.sy, x: -m.x / m.sx, y: -m.y / m.sy });

export const lerp = (a: Map2, b: Map2, t: number): Map2 => ({
  sx: a.sx + (b.sx - a.sx) * t,
  sy: a.sy + (b.sy - a.sy) * t,
  x: a.x + (b.x - a.x) * t,
  y: a.y + (b.y - a.y) * t,
});

export const apply = (m: Map2, b: Box): Box => ({ left: m.sx * b.left + m.x, top: m.sy * b.top + m.y, width: m.sx * b.width, height: m.sy * b.height });

/** The map that puts box `a` on box `b`. */
export const onto = (a: Box, b: Box): Map2 => {
  const sx = b.width / a.width || 1;
  const sy = b.height / a.height || 1;
  return { sx, sy, x: b.left - sx * a.left, y: b.top - sy * a.top };
};

/** Box `b` in the coordinates of a drawing whose top left is at `at`. */
const local = (b: Box, at: Box): Box => ({ left: b.left - at.left, top: b.top - at.top, width: b.width, height: b.height });

const shift = (x: number, y: number): Map2 => ({ sx: 1, sy: 1, x, y });

/** As a CSS transform (with `transform-origin: 0 0`). */
export const css = (m: Map2) => `translate(${m.x}px, ${m.y}px) scale(${m.sx}, ${m.sy})`;

/**
 * A drawing that travels from box `from` to box `to`: a copy of the old one
 * placed at `from` (`'from'`), or of the new one placed at `to`. Its two
 * transforms, in its own coordinates.
 */
export function boxFlight(from: Box, to: Box, copy: 'from' | 'to') {
  const there = copy === 'from' ? onto(local(from, from), local(to, from)) : onto(local(to, to), local(from, to));
  return { frames: copy === 'from' ? [ID, there] : [there, ID] };
}

/**
 * Words that move from `from` to `to` (element boxes; `fromGlyph` and
 * `toGlyph` the first letter's), as `steps + 1` keyframes of three maps:
 * - `clip`: a box placed at `to` that clips the words, from the old element's
 *   box to the new one's, so a long title is cut where each end cuts it;
 * - `dest`: the new drawing (placed at the clip's top left), scaled evenly
 *   from the old words' size and place to its own, counter to the clip's
 *   stretch (sampled, since that isn't linear);
 * - `source`: the old drawing (placed at `from`'s offset from `to`), locked
 *   onto the new words, to fade out over them where the two look different.
 * With `fromView` and `toView` (what shows of each element, cut by the boxes
 * that clip it: a marquee's line), the clip runs between those instead and
 * sits at `toView`, the new words at the element's offset in it and the old
 * at `from`'s, drawn where they would be without them.
 * With `ink` (each drawing's words' width, when neither is cut off), the two
 * also stretch a little across, so that in another weight their words span
 * the same width all the way: the old at its own width at the start, the new
 * at its own at the end.
 */
export function textFlight({
  from,
  fromGlyph,
  to,
  toGlyph,
  fromView = from,
  toView = to,
  steps,
  ink,
  scale,
}: {
  from: Box;
  fromGlyph: Box;
  to: Box;
  toGlyph: Box;
  fromView?: Box;
  toView?: Box;
  steps: number;
  ink?: { from: number; to: number };
  /** How much larger the old words are drawn (their font sizes'), when known: glyph boxes are rounded to whole pixels. */
  scale?: number;
}) {
  const s = scale ?? fromGlyph.height / toGlyph.height;
  const a = local(fromGlyph, to);
  const b = local(toGlyph, to);
  const words0: Map2 = { sx: s, sy: s, x: a.left - s * b.left, y: a.top + a.height / 2 - s * (b.top + b.height / 2) };
  const clip0 = onto(local(to, to), local(from, to));
  const at = shift(from.left - to.left, from.top - to.top);
  // The old drawing in the new one's coordinates.
  const old = compose(invert(words0), at);
  const clip: Map2[] = [];
  const dest: Map2[] = [];
  const source: Map2[] = [];
  // How much wider the new words are than the old, at the same size; each drawing stretches across about its first letter.
  const k = ink && ink.from > 0 ? (ink.to * s) / ink.from : 1;
  const across = (w: number, x: number): Map2 => ({ sx: w, sy: 1, x: x * (1 - w), y: 0 });
  for (let i = 0; i <= steps; i++) {
    const t = i / steps;
    const o = lerp(clip0, ID, t);
    const words = lerp(words0, ID, t);
    const w = 1 + (k - 1) * t;
    clip.push(o);
    dest.push(compose(invert(o), compose(words, across(w / k, b.left))));
    source.push(compose(invert(at), compose(invert(o), compose(words, compose(old, across(w, fromGlyph.left - from.left))))));
  }
  if (fromView === from && toView === to) return { clip, dest, source };
  // The same drawings, in a clip between the visible boxes: each word map conjugated into its new place in the clip.
  const d = shift(to.left - toView.left, to.top - toView.top);
  const ad = compose(d, at);
  const view0 = onto(local(toView, toView), local(fromView, toView));
  const seen = clip.map((_, i) => lerp(view0, ID, i / steps));
  return {
    clip: seen,
    dest: dest.map((m, i) => compose(invert(d), compose(invert(seen[i]), compose(d, compose(clip[i], m))))),
    source: source.map((m, i) => compose(invert(ad), compose(invert(seen[i]), compose(d, compose(clip[i], compose(at, m)))))),
  };
}

/**
 * Whether inline words keep a space at an end that a copy, a block, would drop: the " · " between artist and album
 * is drawn with its spaces (they follow words), but alone on a line its first would collapse and the dot hop left.
 */
export const spaced = (text: string, display: string, whiteSpace: string) => display === 'inline' && /^(normal|nowrap)$/.test(whiteSpace) && /^\s|\s$/.test(text);

/** `text` as a line draws it: each run of white space a single space. */
export const squeezed = (text: string) => text.replace(/\s+/g, ' ');

/** How a shared element's old box maps onto its new one (`data-fit`). */
export type Fit = 'box' | 'even' | 'text' | 'line';

/**
 * The box at the start of a flight that the new drawing (`to`) starts on:
 * all of `from` (`box`), the largest box of `to`'s shape centred in it
 * (`even`), or `to`'s own height centred on `from`'s line (`line`).
 */
export function fitted(from: Box, to: Box, fit: Fit): Box {
  if (fit === 'line') return { left: from.left, width: from.width, top: from.top + (from.height - to.height) / 2, height: to.height };
  if (fit !== 'even') return from;
  const s = Math.min(from.width / to.width, from.height / to.height);
  const [width, height] = [to.width * s, to.height * s];
  return { left: from.left + (from.width - width) / 2, top: from.top + (from.height - height) / 2, width, height };
}
