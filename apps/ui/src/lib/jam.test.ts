import { describe, expect, it } from 'vitest';
import { gone, jamLink, jamMark, parseJamLink, versionProblem, votesNeeded } from './jam';
import type { JamSession } from './protocol/JamSession';
import type { JamTicket } from './protocol/JamTicket';

const KEY = 'a16b35fa5ec50077754c8b12dab752c834fa4e05db189544885ab176b0cc3b23';
const SECRET = '762e0612b2e85101adcc5fe281d8392e';
const ticket: JamTicket = { engine_key: KEY, secret: SECRET, direct: [], relay: null, lan: ['192.168.1.5:7700'] };
const PUBLIC = 'https://euc1-1.relay.n0.iroh.link/';

describe('jamLink', () => {
  it('puts the ticket in the fragment of the host page', () => {
    const link = new URL(jamLink(ticket));
    expect(link.origin).toBe('http://192.168.1.5:7700');
    expect(link.search).toBe('');
    expect(parseJamLink(link.href)).toEqual(ticket);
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

  it('is short: packed bytes, a public relay by its region, no direct addresses, IPv4 LAN only', () => {
    const full: JamTicket = {
      ...ticket,
      relay: PUBLIC,
      direct: ['88.97.216.187:1649', '[2a0e:1d47:9208:b500:4633:7a68:b28d:3627]:41000'],
      lan: ['192.168.1.119:7761', '[fd00::1]:7761'],
    };
    const link = jamLink(full);
    expect(link.length).toBeLessThanOrEqual(125);
    expect(parseJamLink(link)).toEqual({ ...full, direct: [], lan: ['192.168.1.119:7761'] });
  });
});

describe('parseJamLink', () => {
  it('reads back what jamLink makes: an own relay, several LAN addresses, none', () => {
    for (const t of [
      { ...ticket, relay: 'https://relay.example.com:8443/' },
      { ...ticket, relay: PUBLIC, lan: ['10.0.0.2:1', '192.168.1.5:65535'] },
      { ...ticket, lan: [] },
    ]) {
      expect(parseJamLink(jamLink(t, 'https://me.test/music/', 'https://x.test'))).toEqual(t);
    }
  });

  it('takes the app link, with the ticket in the query, and spaces around', () => {
    const link = jamLink(ticket).replace('http://', 'motif://').replace('#t=', '?t=');
    expect(parseJamLink(` ${link}\n`)).toEqual(ticket);
  });

  it('refuses anything else, old JSON links too', () => {
    const good = jamLink(ticket);
    const json = btoa(JSON.stringify(ticket));
    const short = good.slice(0, good.length - 20);
    for (const text of ['', 'hello', good.replace('/jam', '/pair'), good.replace('#t=', '#x='), 'http://h/jam#t=!!!', `http://h/jam#t=${json}`, short]) {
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

  it('sends a browser on the host\'s LAN page to the jam link when the LAN closes, and lets the app rejoin', () => {
    expect(gone(4003)).toBe('lan_closed');
    expect(gone(4003, true)).toBeNull();
  });
});

describe('votesNeeded', () => {
  const options = { approve_adds: false, vote_skip: true, guest_transport: false };
  it('is half of the voters, rounded up, unless set', () => {
    expect(votesNeeded(options, 3)).toBe(2);
    expect(votesNeeded(options, 4)).toBe(3);
    expect(votesNeeded({ ...options, skip_votes: 1 }, 4)).toBe(1);
  });
  it('never asks for more votes than there are voters', () => {
    expect(votesNeeded({ ...options, skip_votes: 4 }, 1)).toBe(2);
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
