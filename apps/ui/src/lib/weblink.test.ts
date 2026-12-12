import { describe, expect, it } from 'vitest';
import { FrameReader, encodeFrame, guestIdentity, leftOut, limited, parseHead, requestHead } from './weblink';

const bytes = (s: string) => new TextEncoder().encode(s);
const text = (b: Uint8Array) => new TextDecoder().decode(b);

describe('HTTP over a stream', () => {
  it('asks in HTTP/1.0, so the host closes the stream after one answer', () => {
    const head = text(requestHead('POST', '/jam', { 'Content-Type': 'application/json' }, 2));
    expect(head).toBe('POST /jam HTTP/1.0\r\nHost: motif\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n');
  });

  it('reads the status, headers and where the body starts; null until the head is all there', () => {
    const answer = bytes('HTTP/1.1 403 Forbidden\r\ncontent-type: text/plain\r\nContent-Length: 4\r\n\r\nnope');
    expect(parseHead(answer.slice(0, 20))).toBeNull();
    const head = parseHead(answer)!;
    expect(head.status).toBe(403);
    expect(head.headers.get('Content-Type')).toBe('text/plain');
    expect(text(answer.slice(head.length))).toBe('nope');
  });
});

describe('WebSocket frames', () => {
  it('masks what the page sends, as clients must', () => {
    const mask = new Uint8Array([1, 2, 3, 4]);
    const frame = encodeFrame(1, bytes('hi'), mask);
    expect([...frame]).toEqual([0x81, 0x82, 1, 2, 3, 4, 'h'.charCodeAt(0) ^ 1, 'i'.charCodeAt(0) ^ 2]);
  });

  it('gives long messages a 16- or 64-bit length', () => {
    const mask = new Uint8Array(4);
    expect(encodeFrame(2, new Uint8Array(300), mask).slice(0, 4)).toEqual(new Uint8Array([0x82, 0xfe, 1, 44]));
    const big = encodeFrame(2, new Uint8Array(70_000), mask);
    expect([...big.slice(0, 10)]).toEqual([0x82, 0xff, 0, 0, 0, 0, 0, 1, 0x11, 0x70]);
    expect(big.length).toBe(10 + 4 + 70_000);
  });

  it('reads messages however the stream splits them, fragments joined', () => {
    const reader = new FrameReader();
    const server = (fin: boolean, op: number, payload: Uint8Array) => {
      const len = payload.length;
      const head = len < 126 ? [len] : [126, len >> 8, len & 255];
      return new Uint8Array([(fin ? 0x80 : 0) | op, ...head, ...payload]);
    };
    const all = new Uint8Array([
      ...server(true, 1, bytes('{"a":1}')),
      ...server(false, 2, new Uint8Array(200).fill(7)),
      ...server(true, 0, new Uint8Array([8, 9])),
      ...server(true, 9, bytes('p')),
      ...server(true, 8, new Uint8Array([0x0f, 0xa2])),
    ]);
    const got = [...reader.push(all.slice(0, 5)), ...reader.push(all.slice(5, 120)), ...reader.push(all.slice(120))];
    expect(got[0]).toEqual({ kind: 'text', data: '{"a":1}' });
    expect(got[1].kind).toBe('binary');
    const binary = new Uint8Array((got[1] as { data: ArrayBuffer }).data);
    expect(binary.length).toBe(202);
    expect([...binary.slice(198)]).toEqual([7, 7, 8, 9]);
    expect(got[2]).toEqual({ kind: 'ping', data: bytes('p') });
    expect(got[3]).toEqual({ kind: 'close', code: 4002 });
    expect(got).toHaveLength(4);
  });
});

describe('limited', () => {
  it('runs at most n at once, in order, and passes results and failures through', async () => {
    let running = 0;
    let most = 0;
    const started: string[] = [];
    const slow = limited(async (path: string) => {
      started.push(path);
      most = Math.max(most, ++running);
      await new Promise((r) => setTimeout(r, 5));
      running--;
      if (path === 'bad') throw new Error('no');
      return path.toUpperCase();
    }, 2);
    const paths = ['a', 'bad', 'c', 'd', 'e'];
    const results = await Promise.allSettled(paths.map(slow));
    expect(most).toBe(2);
    expect(started).toEqual(paths);
    expect(results.map((r) => (r.status === 'fulfilled' ? r.value : 'failed'))).toEqual(['A', 'failed', 'C', 'D', 'E']);
  });
});

describe('leftOut', () => {
  it('tells the host shutting this page out of its jam from a link that only failed', () => {
    // The gate refusing a dial (no jam any more), the session ending, a new session's secret.
    expect(leftOut('Error: closed by peer: not linked (code 1)')).toBe(true);
    expect(leftOut('closed by peer: not in the jam (code 4)')).toBe(true);
    expect(leftOut('closed by peer: wrong secret (code 4)')).toBe(true);
    for (const failed of ['timed out', 'Error: connection lost', 'closed', 'reset by peer', 'closed by peer: left (code 0)', 'not linked']) {
      expect(leftOut(failed)).toBe(false);
    }
  });
});

describe('the guest identity', () => {
  const store = () => {
    const map = new Map<string, string>();
    return { getItem: (k: string) => map.get(k) ?? null, setItem: (k: string, v: string) => void map.set(k, v) };
  };

  it('is made once and every later dial or page load gets the same one', () => {
    const storage = store();
    const first = guestIdentity(storage);
    expect(first).toMatch(/^[0-9a-f]{64}$/);
    expect(guestIdentity(storage)).toBe(first);
    expect(guestIdentity(store())).not.toBe(first);
  });

  it('replaces a damaged one', () => {
    const storage = store();
    storage.setItem('motif.jam-identity', 'nope');
    expect(guestIdentity(storage)).toMatch(/^[0-9a-f]{64}$/);
  });
});
