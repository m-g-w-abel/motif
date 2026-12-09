import { describe, expect, it } from 'vitest';
import { gone, jamLink, jamMark, parseJamLink, versionProblem, votesNeeded } from './jam';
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
    expect(jamLink({ ...ticket, lan: [] }, null, 'https://x.test')).toMatch(/^https:\/\/x\.test\/jam#t=/);
  });

  it('opens the internet page when the host is on a relay, which reaches it from anywhere', () => {
    const relayed = { ...ticket, relay: 'https://relay.test/' };
    expect(jamLink(relayed)).toMatch(/^https:\/\/m-g-w-abel\.github\.io\/motif\/jam#t=/);
    expect(jamLink(relayed, 'https://me.test/music')).toMatch(/^https:\/\/me\.test\/music\/jam#t=/);
    expect(jamLink(relayed, 'https://me.test/')).toMatch(/^https:\/\/me\.test\/jam#t=/);
    // Not a page this can link to: the host's own.
    expect(jamLink(relayed, 'not a url')).toMatch(/^http:\/\/192\.168\.1\.5:7700\/jam#t=/);
  });
});

describe('parseJamLink', () => {
  it('reads back what jamLink makes, unicode too', () => {
    const named = { ...ticket, relay: 'https://relay.test/', direct: ['1.2.3.4:5'], secret: 'ü' };
    expect(parseJamLink(jamLink(named))).toEqual(named);
  });

  it('reads the internet page link', () => {
    const relayed = { ...ticket, relay: 'https://relay.test/' };
    expect(parseJamLink(jamLink(relayed, 'https://me.test/music/'))).toEqual(relayed);
  });

  it('takes the app link, with the ticket in the query, and spaces around', () => {
    const link = jamLink(ticket).replace('http://', 'motif://').replace('#t=', '?t=');
    expect(parseJamLink(` ${link}\n`)).toEqual(ticket);
  });

  it('refuses anything else', () => {
    const good = jamLink(ticket);
    for (const text of ['', 'hello', good.replace('/jam', '/pair'), good.replace('#t=', '#x='), 'http://h/jam#t=!!!', `http://h/jam#t=${btoa('{"secret":"x"}')}`, `http://h/jam#t=${btoa('null')}`]) {
      expect(parseJamLink(text), text).toBeNull();
    }
  });
});

describe('versionProblem', () => {
  it('says which side is too old', () => {
    expect(versionProblem(9, 9, 'Desk')).toBeNull();
    expect(versionProblem(8, 9, 'Desk')).toMatch(/^Desk runs an older Motif .*update/);
    expect(versionProblem(10, 9, 'Desk')).toMatch(/^This page is older than Desk's Motif.*reload/);
  });
});

describe('gone', () => {
  it('reads why the host closed a guest', () => {
    expect(gone(4001)).toBe('kicked');
    expect(gone(4002)).toBe('ended');
    expect(gone(1006)).toBeNull();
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
    const session = (n: number, waiting = 0) => ({ guests: Array(n).fill(g), rules: { pending: Array(waiting).fill({}) } }) as JamSession;
    expect(jamMark(session(1))).toBe('Jam · 1 guest');
    expect(jamMark(session(2))).toBe('Jam · 2 guests');
  });

  it('says how many adds wait for the host', () => {
    const g = { id: 1, name: 'a', key: null };
    const session = { guests: [g], rules: { pending: [{}, {}] } } as JamSession;
    expect(jamMark(session)).toBe('Jam · 1 guest · 2 to allow');
  });
});
