import { describe, expect, it } from 'vitest';
import { dropIndex, EDGE, edgeSpeed, keyTarget, landed, moveItem, shift } from './reorder';

describe('reorder', () => {
  it('moves an item', () => {
    expect(moveItem(['a', 'b', 'c'], 0, 2)).toEqual(['b', 'c', 'a']);
    expect(moveItem(['a', 'b', 'c'], 2, 0)).toEqual(['c', 'a', 'b']);
    expect(moveItem(['a', 'b', 'c'], 1, 1)).toEqual(['a', 'b', 'c']);
  });
  it('finds the drop index from the other rows', () => {
    const mids = [10, 30, 50];
    const drop = (from: number, y: number) => dropIndex((i) => mids[i], 3, from, y);
    expect(drop(0, 0)).toBe(0);
    expect(drop(0, 41)).toBe(1);
    expect(drop(0, 99)).toBe(2);
    expect(drop(2, 0)).toBe(0);
    expect(drop(2, 20)).toBe(1);
  });
  it('finds it in a long list without looking at every row', () => {
    let looked = 0;
    expect(dropIndex((i) => (looked++, i * 52 + 26), 50_000, 3, 40_000 * 52)).toBe(39_999);
    expect(looked).toBeLessThan(20);
  });
  it('says where every row is after a move', () => {
    for (const [from, to] of [[1, 3], [3, 0], [2, 2]]) {
      const moved = moveItem([0, 1, 2, 3, 4], from, to);
      expect([0, 1, 2, 3, 4].map((i) => landed(i, from, to))).toEqual([0, 1, 2, 3, 4].map((i) => moved.indexOf(i)));
    }
  });
  it('scrolls near the edges, faster the nearer and no faster beyond', () => {
    const at = (y: number, moved: number) => edgeSpeed(y, 100, 700, moved);
    expect(at(400, 50)).toBe(0);
    expect(at(700 - EDGE, 50)).toBe(0);
    expect(at(690, 50)).toBeGreaterThan(at(660, 50));
    expect(at(660, 50)).toBeGreaterThan(0);
    expect(at(900, 50)).toBe(at(700, 50));
    expect(at(110, -50)).toBe(-at(690, 50));
  });
  it('does not scroll when a row near an edge is picked up, or drawn away from it', () => {
    expect(edgeSpeed(690, 100, 700, 0)).toBe(0);
    expect(edgeSpeed(690, 100, 700, -5)).toBe(0);
    expect(edgeSpeed(110, 100, 700, 5)).toBe(0);
  });
  it('keeps a middle that never scrolls in a short list', () => {
    expect(edgeSpeed(130, 100, 160, 5)).toBe(0);
  });
  it('shifts the rows between', () => {
    expect([0, 1, 2, 3].map((i) => shift(i, 0, 2))).toEqual([0, -1, -1, 0]);
    expect([0, 1, 2, 3].map((i) => shift(i, 3, 1))).toEqual([0, 1, 1, 0]);
  });
  it('maps Alt+Arrow and stops at the ends', () => {
    expect(keyTarget({ key: 'ArrowUp', altKey: true }, 1, 3)).toBe(0);
    expect(keyTarget({ key: 'ArrowUp', altKey: true }, 0, 3)).toBeNull();
    expect(keyTarget({ key: 'ArrowDown', altKey: true }, 2, 3)).toBeNull();
    expect(keyTarget({ key: 'ArrowDown', altKey: false }, 0, 3)).toBeNull();
  });
});
