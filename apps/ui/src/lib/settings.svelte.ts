import type { ArtColours } from './artAccent';
import type { Action, Gesture, Overrides, Surface } from './gestures';
import type { RatingStyle } from './ratings';
import { withOptions, type OptionsKey, type SavedOptions, type ViewOptions } from './viewOptions';

/**
 * Appearance and player preferences. Client-side and per device; layouts
 * don't touch these.
 */
export interface Settings {
  /** A theme id from themes.ts, or `system` to follow the OS light/dark mode. */
  theme: string;
  accent: string;
  /** How much of the playing album's art colours the interface. */
  artColours: ArtColours;
  density: 'compact' | 'comfortable';
  /** Interface scale in percent, 90 to 150. */
  scale: number;
  /** A font family list that overrides the theme's; empty keeps the theme's (or the app's). */
  font: string;
  /** Songs are rated in stars or loved with a heart; the other mark is hidden everywhere (both stay stored). */
  ratings: RatingStyle;
  /** The always-visible player: a bar along the bottom, or a floating widget. */
  player: 'bar' | 'floating';
  /** The full seek bar draws the track's waveform, or a plain line. */
  seekBar: 'waveform' | 'plain';
  /** Desktop: the left panel folded away. */
  navCollapsed: boolean;
  /** Vim-style list navigation (j/k, gg/G, Ctrl-d/u, counts). */
  vimKeys: boolean;
  /** Desktop: the app draws its own window buttons instead of the system title bar. */
  ownDecorations: boolean;
  /** Touch gestures remapped from their defaults (gestures.ts); empty keeps them all. */
  gestures: Overrides;
  /** Android: a remote engine's playback shows in the notification and lock screen. Off: only this phone's does. */
  remoteControls: boolean;
  /** Each view's display options (`viewOptions.ts`), only those changed. */
  viewOptions: SavedOptions;
  /** Lists, albums, artists and search show only songs on the engine's own device, not its linked ones'. */
  thisDevice: boolean;
  /** Playing along with a jam: this device's sound moves this much later (ms, −500 to 500), for outputs that report their delay wrong. */
  outputDelay: number;
  /** The static guest page jam links open (`jam.ts` JAM_PAGE); empty for Motif's own. */
  jamPage: string;
  /** An album page also shows the songs the library lacks, as a source streams them (#376). */
  missingSongs: boolean;
  /** Android release app: whether it may ask GitHub for newer versions (`updates.svelte.ts`); `ask` until the user says. */
  updateCheck: 'ask' | 'on' | 'off';
}

export const DEFAULT_SETTINGS: Settings = {
  theme: 'graphite',
  accent: '#e8a33d',
  artColours: 'off',
  density: 'compact',
  scale: 100,
  font: '',
  ratings: 'stars',
  player: 'bar',
  seekBar: 'waveform',
  navCollapsed: false,
  vimKeys: false,
  ownDecorations: false,
  gestures: {},
  remoteControls: false,
  viewOptions: {},
  thisDevice: false,
  outputDelay: 0,
  jamPage: '',
  missingSongs: false,
  updateCheck: 'ask',
};

const KEY = 'settings';

export class SettingsStore {
  current = $state<Settings>({ ...DEFAULT_SETTINGS });

  constructor() {
    try {
      const saved = JSON.parse(localStorage.getItem(KEY) ?? '{}');
      // Earlier versions stored a plain light/dark mode.
      if (saved.theme === 'dark') saved.theme = 'graphite';
      // The first version was an on/off switch for the accent alone.
      if (saved.artAccent !== undefined) saved.artColours ??= saved.artAccent ? 'accent' : 'off';
      delete saved.artAccent;
      this.current = { ...DEFAULT_SETTINGS, ...saved };
    } catch {
      // Defaults.
    }
  }

  set<K extends keyof Settings>(key: K, value: Settings[K]) {
    this.current[key] = value;
    try {
      localStorage.setItem(KEY, JSON.stringify(this.current));
    } catch {
      // Applies until reload.
    }
  }

  /** Changes some of a view's options, keeping the rest. */
  setView(key: OptionsKey, patch: Partial<ViewOptions>) {
    this.set('viewOptions', withOptions(this.current.viewOptions, key, patch));
  }

  /** Maps one gesture to `action`, keeping the others. */
  remap(surface: Surface, gesture: Gesture, action: Action | 'none') {
    const g = this.current.gestures;
    this.set('gestures', { ...g, [surface]: { ...g[surface], [gesture]: action } });
  }
}
