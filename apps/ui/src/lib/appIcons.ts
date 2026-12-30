export interface AppIcon {
  /** Its launcher entry in the Android manifest is `.Icon<id>`, so an id never changes once released. */
  id: string;
  label: string;
  background: string;
  letter: string;
}

/**
 * The icons Android can show in its launcher, the default first. scripts/icons.mjs draws them:
 * run it after a change here, and give a new icon its `activity-alias` in `AndroidManifest.xml`.
 */
export const APP_ICONS: readonly AppIcon[] = [
  { id: 'White', label: 'White', background: '#FFFFFF', letter: '#000000' },
  { id: 'Black', label: 'Black', background: '#000000', letter: '#FFFFFF' },
];
