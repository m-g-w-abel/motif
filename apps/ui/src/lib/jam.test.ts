import { describe, expect, it } from 'vitest';
import { jamLink, jamMark, votesNeeded } from './jam';
import type { JamSession } from './protocol/JamSession';
import type { JamTicket } from './protocol/JamTicket';

const ticket: JamTicket = { engine_key: 'ab', secret: 'cd', direct: [], relay: null, lan: ['192.168.1.5:7700'] };

describe('jamLink', () => {
  it('puts the ticket in the fragment of the host page', () => {
    const link = new URL(jamLink(ticket));
    expect(link.origin).toBe('http://192.168.1.5:7700');
    expect(link.search).toBe('');
    const b64 = link.hash.slice('#t='.length).replaceAll('-', '+').replaceAll('_', '/');
    expect(JSON.parse(atob(b64))).toEqual(ticket);
  });

  it('falls back to the given origin without a LAN address', () => {
    expect(jamLink({ ...ticket, lan: [] }, 'https://x.test')).toMatch(/^https:\/\/x\.test\/jam#t=/);
  });
});

describe('votesNeeded', () => {
  const options = { approve_adds: false, vote_skip: true, guest_transport: false };
  it('is half of the voters, rounded up, unless set', () => {
    expect(votesNeeded(options, 3)).toBe(2);
    expect(votesNeeded(options, 4)).toBe(3);
    expect(votesNeeded({ ...options, skip_votes: 1 }, 4)).toBe(1);
  });
});

describe('jamMark', () => {
  it('counts guests', () => {
    const g = { id: 1, name: 'a', key: null };
    const session = (n: number) => ({ guests: Array(n).fill(g) }) as JamSession;
    expect(jamMark(session(1))).toBe('Jam · 1 guest');
    expect(jamMark(session(2))).toBe('Jam · 2 guests');
  });
});
