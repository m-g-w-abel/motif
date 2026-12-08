import { describe, expect, it } from 'vitest';
import { Clock, OutputClock, heardAfterS, hostAt, latencyUs, opusHead, parseAudio, place, steer, type OutputReading } from './sync';
import type { ListenNow } from '../protocol/ListenNow';

describe('Clock', () => {
  it('trusts the quickest pings', () => {
    const clock = new Clock();
    expect(clock.offset()).toBeNull();
    // The host's clock is 1 s ahead. Quick pings, symmetric: exact.
    for (let i = 0; i < 5; i++) clock.add(i * 100_000, i * 100_000 + 1_000_500, i * 100_000 + 1_000);
    // Slow ones, held up one way only, would say otherwise.
    for (let i = 5; i < 20; i++) clock.add(i * 100_000, i * 100_000 + 1_030_000, i * 100_000 + 31_000);
    expect(clock.offset()).toBe(1_000_000);
  });

  it('lets old pings go', () => {
    const clock = new Clock();
    for (let i = 0; i < 40; i++) clock.add(i * 1000, i * 1000 + 500, i * 1000 + 1000);
    expect(clock.offset()).toBe(0);
    for (let i = 0; i < 40; i++) clock.add(1_000_000 + i * 1000, 1_000_000 + i * 1000 + 2_500, 1_000_000 + i * 1000 + 1000);
    expect(clock.offset()).toBe(2000);
  });
});

describe('hostAt', () => {
  const now = { entry: 1, position_us: 1_000_000, at_us: 5_000_000, playing: true } as ListenNow;
  it('moves on in real time while playing, on the host clock', () => {
    // The host is 2 s ahead: 3.5 s here is 5.5 s there, half a second on.
    expect(hostAt(now, 3_500_000, 2_000_000)).toBe(1_500_000);
  });
  it('stays put while paused', () => {
    expect(hostAt({ ...now, playing: false }, 9_000_000, 0)).toBe(1_000_000);
  });
});

/** A reading of the output, as the browser gives it. */
function reading(over: Partial<OutputReading> = {}): OutputReading {
  return { contextS: 10, perfMs: 5000, stamp: { contextTime: 9.9084, performanceTime: 4999.2 }, baseS: 0.0213, outputS: 0.072, ...over };
}

describe('heardAfterS', () => {
  it("takes the browser's timestamp of what plays now, base latency and all (Chromium)", () => {
    // 91.6 ms behind the audio clock, read 0.8 ms after it was taken.
    expect(heardAfterS(reading())).toBeCloseTo(0.0908, 6);
  });
  it('adds the base latency to the output latency where the timestamp is wrong (WebKitGTK: 0.7 s ahead)', () => {
    expect(heardAfterS(reading({ stamp: { contextTime: 9.997, performanceTime: 5696 } }))).toBeCloseTo(0.0933, 6);
  });
  it('takes a default for an output that says nothing', () => {
    expect(heardAfterS(reading({ stamp: { contextTime: 0, performanceTime: 0 }, baseS: 0.0027, outputS: 0 }))).toBeCloseTo(0.0327, 6);
  });
});

describe('latencyUs', () => {
  it('takes off the manual offset, which moves the sound later (Output delay: positive is later)', () => {
    expect(latencyUs(0.09, 10)).toBe(80_000);
    expect(latencyUs(0.05, -20)).toBe(70_000);
  });
});

describe('OutputClock', () => {
  it('maps the audio clock to this page clock by the reading taken soonest after a step', () => {
    const out = new OutputClock();
    expect(out.perfUs(1)).toBeNull();
    expect(out.heardAfterS()).toBeNull();
    // currentTime moves in steps; read up to 20 ms after each, 0.25 ms at best.
    for (const [late, at] of [[20_000, 1], [7_000, 2], [250, 3], [12_000, 4]]) {
      out.add(reading({ perfMs: (at * 1e6 + 5_000_000 + late) / 1000, contextS: at, stamp: { contextTime: 0, performanceTime: 0 } }));
    }
    expect(out.perfUs(10)).toBe(15_000_250);
    expect(out.contextS(15_000_250)).toBe(10);
  });

  it('takes the middle of the latest latencies, which jitter', () => {
    const out = new OutputClock();
    for (const output of [0.08, 0.072, 0.5, 0.072, 0.08]) out.add(reading({ stamp: { contextTime: 0, performanceTime: 0 }, baseS: 0, outputS: output }));
    expect(out.heardAfterS()).toBe(0.08);
  });
});

/** An audio message as the host sends it. */
function message(id: number, kind: number, body: number[]): ArrayBuffer {
  return new Uint8Array([0, 0, id >> 8, id & 255, kind, ...body]).buffer;
}

describe('parseAudio', () => {
  it('reads the start', () => {
    // 2 channels, pre-skip 312, from 70 000 ms.
    const start = message(7, 0, [2, 1, 56, 0, 1, 17, 112]);
    expect(parseAudio(start)).toEqual({ id: 7, kind: 'start', channels: 2, preSkip: 312, fromMs: 70_000 });
  });
  it('reads packets with their frames', () => {
    const packets = parseAudio(message(300, 1, [0, 2, 3, 192, 9, 8, 0, 1, 1, 224, 5]));
    expect(packets).toEqual({
      id: 300,
      kind: 'packets',
      packets: [
        { data: new Uint8Array([9, 8]), frames: 960 },
        { data: new Uint8Array([5]), frames: 480 },
      ],
    });
  });
  it('refuses what it can not read', () => {
    expect(parseAudio(message(1, 9, []))).toBeNull();
    expect(parseAudio(message(1, 1, [0, 9, 3, 192, 1]))).toBeNull();
    expect(parseAudio(new ArrayBuffer(2))).toBeNull();
  });
});

describe('opusHead', () => {
  it('is the 19-byte head with the channels and pre-skip', () => {
    const head = opusHead(2, 312);
    expect(new TextDecoder().decode(head.slice(0, 8))).toBe('OpusHead');
    expect([...head.slice(8)]).toEqual([1, 2, 56, 1, 128, 187, 0, 0, 0, 0, 0]);
  });
});

describe('place', () => {
  // The stream starts at 0.5 s; its first packet's 960 frames include 312 of pre-skip.
  const from = 24_000;
  const firstEnd = from + 960 - 312;
  it('lands output that dropped the pre-skip (Chromium) at the start', () => {
    expect(place(firstEnd, 648, from)).toEqual({ start: from, skip: 0 });
  });
  it('trims the pre-skip a decoder left in (WebKit)', () => {
    expect(place(firstEnd, 960, from)).toEqual({ start: from - 312, skip: 312 });
  });
  it('lands later packets end to end', () => {
    expect(place(firstEnd + 960, 960, from)).toEqual({ start: firstEnd, skip: 0 });
  });
});

describe('steer', () => {
  it('leaves it alone in step', () => {
    expect(steer(0)).toEqual({ seek: false, rate: 1, sync: 'in_sync' });
  });
  it('slows down when ahead and speeds up when behind, by at most 0.5 %', () => {
    expect(steer(4_800)).toEqual({ seek: false, rate: 0.995, sync: 'catching_up' });
    const behind = steer(-96);
    expect(behind.seek === false && behind.rate > 1 && behind.rate < 1.005 && behind.sync === 'in_sync').toBe(true);
  });
  it('seeks past 200 ms', () => {
    expect(steer(-9_700)).toEqual({ seek: true });
  });
});
