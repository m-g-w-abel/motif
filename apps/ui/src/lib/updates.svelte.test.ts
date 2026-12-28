import { beforeEach, describe, expect, it, vi } from 'vitest';
import { SettingsStore } from './settings.svelte';
import { isNewer, releaseFrom, Updates, type AddOnVersions } from './updates.svelte';

const storage = new Map<string, string>();
vi.stubGlobal('localStorage', {
  getItem: (k: string) => storage.get(k) ?? null,
  setItem: (k: string, v: string) => storage.set(k, v),
});

const DOWNLOADS = 'https://github.com/m-g-w-abel/motif/releases/download';
const PAGE = 'https://github.com/m-g-w-abel/motif/releases/tag/v0.8.1';
const answer = (version: string, url = `${DOWNLOADS}/v${version}/motif-${version}-arm64.apk`) => ({
  tag_name: `v${version}`,
  assets: [
    { name: `motif-ytdlp-addon-${version}.apk`, browser_download_url: `${DOWNLOADS}/v${version}/motif-ytdlp-addon-${version}.apk` },
    { name: `motif-${version}-arm64.apk`, browser_download_url: url },
  ],
});

const DAY = 24 * 60 * 60 * 1000;
let now = 0;
/** What GitHub answers with now: a body, or a status that isn't 200, or nothing at all. */
let github: unknown;
const ask = vi.fn(async () => {
  if (github === 'offline') throw new TypeError('Failed to fetch');
  return typeof github === 'number' ? new Response('{"message":"no"}', { status: github }) : Response.json(github);
});
/** The app opened anew, with what the last run stored. */
const open = (version: string | null = '0.8.0') => new Updates(new SettingsStore(), version, ask as typeof fetch, () => addOn);
/** The add-on on this phone, and the runtime this Motif was built with. */
let addOn: AddOnVersions;

beforeEach(() => {
  storage.clear();
  ask.mockClear();
  vi.stubGlobal('navigator', { onLine: true });
  now = 1_800_000_000_000;
  vi.spyOn(Date, 'now').mockImplementation(() => now);
  github = answer('0.8.1');
  addOn = { installed: null, runtime: '0.18.1' };
});

describe('comparing versions', () => {
  it('goes by number, not by text', () => {
    expect(isNewer('0.8.10', '0.8.9')).toBe(true);
    expect(isNewer('0.10.0', '0.9.9')).toBe(true);
    expect(isNewer('1.0.0', '0.99.99')).toBe(true);
    expect(isNewer('0.8.9', '0.8.10')).toBe(false);
    expect(isNewer('0.8.0', '0.8.0')).toBe(false);
    expect(isNewer('0.18.1.1', '0.18.1')).toBe(true);
    expect(isNewer('0.18.1', '0.18.1.1')).toBe(false);
  });
});

describe("GitHub's answer", () => {
  it("offers Motif's own APK, not the add-on's", () => {
    expect(releaseFrom(answer('0.8.1'))).toEqual({ version: '0.8.1', url: `${DOWNLOADS}/v0.8.1/motif-0.8.1-arm64.apk` });
  });

  it('offers the release page when the APK is missing', () => {
    expect(releaseFrom({ tag_name: 'v0.8.1', assets: [] })?.url).toBe(PAGE);
    expect(releaseFrom({ tag_name: 'v0.8.1' })?.url).toBe(PAGE);
  });

  it.each([
    'https://evil.example/motif-0.8.1-arm64.apk',
    'http://github.com/m-g-w-abel/motif/releases/a.apk',
    'https://github.com.evil.example/m-g-w-abel/motif/a.apk',
    'https://github.com@evil.example/m-g-w-abel/motif/a.apk',
    'https://github.com/m-g-w-abel/motif-fake/a.apk',
    'https://github.com/m-g-w-abel/motif/../../someone/else/a.apk',
    'https://github.com/m-g-w-abel/motif/%2e%2e/%2e%2e/someone/else/a.apk',
    'javascript:alert(1)',
    'not an address',
  ])('never opens %s', (url) => {
    expect(releaseFrom(answer('0.8.1', url))?.url).toBe(PAGE);
  });

  it.each([null, 'text', [], {}, { tag_name: 7 }, { tag_name: 'nightly' }, { tag_name: 'v0.8' }, { tag_name: 'v0.9.0-beta' }, { tag_name: 'v0.8.1/../../x' }])(
    'is no release when malformed: %j',
    (body) => expect(releaseFrom(body)).toBeNull(),
  );
});

describe('consent', () => {
  it('asks first, and requests nothing until the answer is yes', async () => {
    const updates = open();
    await updates.checkIfDue();
    expect(updates.asking).toBe(true);
    expect(ask).not.toHaveBeenCalled();

    await updates.allow(true);
    expect(updates.asking).toBe(false);
    expect(ask).toHaveBeenCalledTimes(1);
    expect(updates.notice?.version).toBe('0.8.1');
  });

  it('remembers a no, and never requests', async () => {
    await open().allow(false);
    const updates = open();
    await updates.checkIfDue();
    expect(updates.asking).toBe(false);
    expect(ask).not.toHaveBeenCalled();
  });

  it('still lets Check now ask GitHub, without turning the daily check on', async () => {
    const updates = open();
    await updates.allow(false);
    await updates.checkNow();
    expect(updates.newer?.version).toBe('0.8.1');
    expect(updates.notice).toBeNull();
    now += 2 * DAY;
    await updates.checkIfDue();
    expect(ask).toHaveBeenCalledTimes(1);
  });

  it('does nothing outside the Android release app', async () => {
    storage.set('settings', JSON.stringify({ updateCheck: 'on' }));
    const updates = open(null);
    await updates.checkIfDue();
    await updates.checkNow();
    expect(ask).not.toHaveBeenCalled();
    expect(updates.notice).toBeNull();
    storage.clear();
    expect(open(null).asking).toBe(false);
  });
});

describe('once a day', () => {
  beforeEach(() => storage.set('settings', JSON.stringify({ updateCheck: 'on' })));

  it('asks again only a day later, also after a restart', async () => {
    const first = open();
    await Promise.all([first.checkIfDue(), first.checkIfDue()]);
    now += DAY - 1;
    await open().checkIfDue();
    expect(ask).toHaveBeenCalledTimes(1);
    now += 1;
    await open().checkIfDue();
    expect(ask).toHaveBeenCalledTimes(2);
  });

  it('does not wait for a clock that was set back', async () => {
    await open().checkIfDue();
    now -= 30 * DAY;
    await open().checkIfDue();
    expect(ask).toHaveBeenCalledTimes(2);
  });

  it('leaves the day unused while the phone is offline', async () => {
    vi.stubGlobal('navigator', { onLine: false });
    await open().checkIfDue();
    expect(ask).not.toHaveBeenCalled();
    vi.stubGlobal('navigator', { onLine: true });
    await open().checkIfDue();
    expect(ask).toHaveBeenCalledTimes(1);
  });
});

describe('the notice', () => {
  beforeEach(() => storage.set('settings', JSON.stringify({ updateCheck: 'on' })));

  it('is still there after a restart, until the app is updated', async () => {
    await open().checkIfDue();
    expect(open().notice?.version).toBe('0.8.1');
    expect(open('0.8.1').notice).toBeNull();
  });

  it('stays dismissed for that version, and shows for a later one', async () => {
    const updates = open();
    await updates.checkIfDue();
    updates.dismiss();
    expect(updates.notice).toBeNull();
    // Settings still offers it.
    expect(updates.newer?.version).toBe('0.8.1');
    now += DAY;
    const later = open();
    await later.checkIfDue();
    expect(later.notice).toBeNull();
    now += DAY;
    github = answer('0.8.2');
    await later.checkIfDue();
    expect(later.notice?.version).toBe('0.8.2');
  });

  it.each([['no release', 404], ['a rate limit', 403], ['a server error', 500], ['no connection', 'offline'], ['a malformed answer', { tag_name: 1 }], ['the running version', answer('0.8.0')], ['an older one', answer('0.7.9')]])(
    'is not shown for %s',
    async (_, body) => {
      github = body;
      const updates = open();
      await updates.checkIfDue();
      expect(ask).toHaveBeenCalledTimes(1);
      expect(updates.notice).toBeNull();
      expect(updates.manual).toBeNull();
    },
  );

  it('goes when the release is withdrawn, and survives a failed check', async () => {
    await open().checkIfDue();
    now += DAY;
    github = 'offline';
    await open().checkIfDue();
    expect(open().notice?.version).toBe('0.8.1');
    now += DAY;
    github = 404;
    await open().checkIfDue();
    expect(open().notice).toBeNull();
  });
});

it('Check now says whether it could check', async () => {
  const updates = open();
  github = 'offline';
  await updates.checkNow();
  expect(updates.manual).toBe('failed');
  github = 404;
  await updates.checkNow();
  expect(updates.manual).toBe('done');
});

it('ignores damaged storage', () => {
  for (const damaged of ['{', 'null', '7', '{"found":{"version":3}}']) {
    storage.set('updates', damaged);
    expect(open().newer).toBeNull();
  }
});

describe("the yt-dlp add-on's notice", () => {
  /** The add-on's notice in a Motif `version`, opened with `installed` as the add-on's version name. */
  const notice = (installed: string | null, version: string | null = '0.8.1') => {
    addOn = { installed, runtime: '0.18.1' };
    const updates = open(version);
    void updates.inFront();
    return updates.addOnNotice;
  };

  it("offers the running version's add-on when its runtime is older, without asking GitHub or for consent", () => {
    expect(notice('0.8.0 (youtubedl-android 0.17.9)')).toBe(`${DOWNLOADS}/v0.8.1/motif-ytdlp-addon-0.8.1.apk`);
    expect(ask).not.toHaveBeenCalled();
  });

  it.each([
    ['an older add-on with the same runtime', '0.7.0 (youtubedl-android 0.18.1)'],
    ['a newer runtime', '0.9.0 (youtubedl-android 0.18.10)'],
    ['no add-on', null],
    ['an unreadable version', '0.8.0'],
    ['an unreadable runtime', '0.8.0 (youtubedl-android next)'],
  ])('is not shown for %s', (_, installed) => expect(notice(installed)).toBeNull());

  it('is not shown outside the Android release app', () => {
    expect(notice('0.8.0 (youtubedl-android 0.17.9)', null)).toBeNull();
  });

  it('goes once the add-on is updated and the app is back in front', () => {
    addOn = { installed: '0.8.0 (youtubedl-android 0.17.9)', runtime: '0.18.1' };
    const updates = open();
    void updates.inFront();
    expect(updates.addOnNotice).not.toBeNull();
    addOn = { installed: '0.8.1 (youtubedl-android 0.18.1)', runtime: '0.18.1' };
    void updates.inFront();
    expect(updates.addOnNotice).toBeNull();
  });

  it('stays dismissed until the runtime changes again', () => {
    addOn = { installed: '0.8.0 (youtubedl-android 0.17.9)', runtime: '0.18.1' };
    const updates = open();
    void updates.inFront();
    updates.dismissAddOn();
    expect(updates.addOnNotice).toBeNull();
    expect(notice('0.8.0 (youtubedl-android 0.17.9)', '0.8.2')).toBeNull();
    addOn = { ...addOn, runtime: '0.19.0' };
    const later = open('0.9.0');
    void later.inFront();
    expect(later.addOnNotice).not.toBeNull();
  });
});
