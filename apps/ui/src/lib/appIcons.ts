export interface AppIcon {
  /** Its launcher entry in the Android manifest is `.Icon<id>`, so an id never changes once released. */
  id: string;
  label: string;
  background: string;
  letter: string;
  /** The letter's size, 1 being its size in `public/icon.svg`. */
  scale?: number;
}

/**
 * The icons Android can show in its launcher, the default first. scripts/icons.mjs draws them:
 * run it after a change here, and give a new icon its `activity-alias` in `AndroidManifest.xml`.
 */
export const APP_ICONS: readonly AppIcon[] = [
  { id: 'White', label: 'White', background: '#FFFFFF', letter: '#000000' },
  { id: 'Black', label: 'Black', background: '#000000', letter: '#FFFFFF' },
  { id: 'SheetMusic', label: 'Sheet music', background: '#F3E6CF', letter: '#1E1A17' },
  { id: 'Indigo', label: 'Indigo', background: '#2E2A63', letter: '#F2B544' },
  { id: 'Teal', label: 'Teal', background: '#1F6B69', letter: '#F6E9D2' },
  { id: 'Burgundy', label: 'Burgundy', background: '#6B1420', letter: '#F7C9B4' },
  { id: 'Coral', label: 'Coral oversized', background: '#D9573B', letter: '#F6E9D2', scale: 1.9 },
];
