import { describe, expect, it } from 'vitest';
import { Render } from './render';

/** A chunk whose samples are their own song positions. */
const ramp = (start: number, length: number) => Float32Array.from({ length }, (_, i) => start + i);

function block(render: Render, frame: number, frames = 128): Float32Array[] {
  const out = [new Float32Array(frames), new Float32Array(frames)];
  render.render(out, frame);
  return out;
}

describe('Render', () => {
  it('is silent until told where to play, then waits for its frame', () => {
    const r = new Render(48_000);
    r.chunk(0, [ramp(0, 1000)]);
    expect(block(r, 0)[0].every((s) => s === 0)).toBe(true);
    r.seek(100, 256);
    expect(block(r, 128)[0].every((s) => s === 0)).toBe(true);
    const [left, right] = block(r, 256);
    expect(left[0]).toBe(100);
    expect(left[127]).toBe(227);
    expect(right[5]).toBe(105);
    expect(r.position).toBe(228);
  });

  it('catches up when its frame already went by', () => {
    const r = new Render(48_000);
    r.chunk(0, [ramp(0, 1000)]);
    r.seek(100, 0);
    expect(block(r, 128)[0][0]).toBe(228);
  });

  it('plays silence where nothing came, keeping time, and plays what comes later', () => {
    const r = new Render(48_000);
    r.chunk(0, [ramp(0, 64)]);
    r.seek(0, 0);
    const first = block(r, 0);
    expect(first[0][63]).toBe(63);
    expect(first[0][64]).toBe(0);
    r.chunk(128, [ramp(128, 128)]);
    expect(block(r, 128)[0][0]).toBe(128);
  });

  it('plays across chunks, resampled to the output rate and speed', () => {
    const r = new Render(96_000);
    r.chunk(0, [ramp(0, 10)]);
    r.chunk(10, [ramp(10, 10)]);
    r.seek(8, 0);
    expect([...block(r, 0, 6)[0]]).toEqual([8, 8.5, 9, 9.5, 10, 10.5]);
    r.rate = 2;
    expect([...block(r, 6, 3)[0]]).toEqual([11, 12, 13]);
  });

  it('lets go of what has played', () => {
    const r = new Render(48_000);
    r.chunk(0, [ramp(0, 128)]);
    r.chunk(128, [ramp(128, 128)]);
    r.seek(0, 0);
    block(r, 0);
    expect(r.buffered).toBe(1);
  });

  it('stops', () => {
    const r = new Render(48_000);
    r.chunk(0, [ramp(0, 1000)]);
    r.seek(0, 0);
    r.stop();
    expect(block(r, 0)[1].every((s) => s === 0)).toBe(true);
    expect(r.position).toBeNull();
    expect(r.buffered).toBe(0);
  });
});
