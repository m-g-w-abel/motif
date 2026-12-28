import type { SettingsStore } from './settings.svelte';

/** The newest published release: GitHub leaves drafts and pre-releases out of it. */
const LATEST = 'https://api.github.com/repos/m-g-w-abel/motif/releases/latest';
/** The only place a download may come from. */
const REPO = 'https://github.com/m-g-w-abel/motif/';
const KEY = 'updates';
const DAY_MS = 24 * 60 * 60 * 1000;

export interface Release {
  /** `X.Y.Z`. */
  version: string;
  /** The APK, or the release's page if it has none. */
  url: string;
}

/** What is remembered between runs. */
interface Saved {
  checkedAt: number;
  /** The newest release at the last check that got an answer. */
  found: Release | null;
  /** The version whose notice was dismissed. */
  dismissed: string | null;
}

/** Whether version `a` comes after `b` (both `X.Y.Z`), number by number. */
export function isNewer(a: string, b: string): boolean {
  const [x, y] = [a, b].map((v) => v.split('.').map(Number));
  const i = x.findIndex((n, i) => n !== y[i]);
  return i >= 0 && x[i] > y[i];
}

/** The release in GitHub's answer; null if it isn't one of Motif's (`vX.Y.Z`). */
export function releaseFrom(body: unknown): Release | null {
  const { tag_name: tag, assets } = (body ?? {}) as { tag_name?: unknown; assets?: unknown };
  const version = typeof tag === 'string' && /^v(\d+\.\d+\.\d+)$/.exec(tag)?.[1];
  if (!version) return null;
  // The name `.github/workflows/release.yml` gives it.
  const name = `motif-${version}-arm64.apk`;
  const apk = Array.isArray(assets) ? assets.find((a) => a?.name === name)?.browser_download_url : null;
  // Parsed first, so `..` or a user name in it can't disguise another address.
  const url = URL.canParse(apk) ? new URL(apk).href : '';
  return { version, url: url.startsWith(REPO) ? url : `${REPO}releases/tag/v${version}` };
}

/** Tells the Android release app's user about newer releases, once they agree to it asking GitHub. */
export class Updates {
  #saved = $state.raw<Saved>({ checkedAt: 0, found: null, dismissed: null });
  /** How the last Check now went; null before one. */
  manual = $state<'checking' | 'done' | 'failed' | null>(null);

  /** `version` is this app's own, null where it doesn't update itself (anything but the Android release app). */
  constructor(
    private settings: SettingsStore,
    readonly version: string | null,
    private request: typeof fetch = (...args) => fetch(...args),
  ) {
    try {
      const saved = JSON.parse(localStorage.getItem(KEY) ?? '{}');
      this.#saved = { ...this.#saved, ...saved, found: typeof saved.found?.version === 'string' ? saved.found : null };
    } catch {
      // Never checked.
    }
  }

  /** The user hasn't said yet whether Motif may check. */
  get asking(): boolean {
    return this.version !== null && this.settings.current.updateCheck === 'ask';
  }

  /** The newest release known, if it is newer than this app. */
  get newer(): Release | null {
    const { found } = this.#saved;
    return this.version && found && isNewer(found.version, this.version) ? found : null;
  }

  /** The release to show a notice for. */
  get notice(): Release | null {
    const { newer } = this;
    const { dismissed } = this.#saved;
    if (!newer || this.settings.current.updateCheck !== 'on') return null;
    return dismissed && !isNewer(newer.version, dismissed) ? null : newer;
  }

  async allow(yes: boolean) {
    this.settings.set('updateCheck', yes ? 'on' : 'off');
    await this.checkIfDue();
  }

  dismiss() {
    this.#save({ dismissed: this.newer?.version ?? null });
  }

  /** Checks if the user agreed and the last check was a day ago; quiet about what goes wrong. */
  async checkIfDue() {
    const since = Date.now() - this.#saved.checkedAt;
    // Below 0 the clock was set back.
    if (this.settings.current.updateCheck !== 'on' || (since >= 0 && since < DAY_MS) || !navigator.onLine) return;
    await this.#check();
  }

  /** Checks at once: the user asked. */
  async checkNow() {
    this.manual = 'checking';
    this.manual = (await this.#check()) ? 'done' : 'failed';
  }

  /** Whether GitHub answered. */
  async #check(): Promise<boolean> {
    if (!this.version) return false;
    // Before asking, so a failing check isn't repeated each time the app comes to the front.
    this.#save({ checkedAt: Date.now() });
    try {
      const response = await this.request(LATEST, { referrerPolicy: 'no-referrer', signal: AbortSignal.timeout(15_000) });
      // 404: nothing is published.
      const found = response.ok ? releaseFrom(await response.json()) : null;
      if (!found && response.status !== 404) return false;
      this.#save({ found });
      return true;
    } catch {
      return false;
    }
  }

  #save(change: Partial<Saved>) {
    this.#saved = { ...this.#saved, ...change };
    try {
      localStorage.setItem(KEY, JSON.stringify(this.#saved));
    } catch {
      // Applies until reload.
    }
  }
}

/** `?dev-update=0.9.0`: GitHub's answer with that version as the newest (`none`: no release; `offline`: no answer). */
export const devGitHub = (newest: string) => async () => {
  if (newest === 'offline') throw new TypeError('Failed to fetch');
  if (newest === 'none') return new Response('{}', { status: 404 });
  const name = `motif-${newest}-arm64.apk`;
  return Response.json({ tag_name: `v${newest}`, assets: [{ name, browser_download_url: `${REPO}releases/download/v${newest}/${name}` }] });
};
