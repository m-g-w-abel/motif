import { expect, it } from 'vitest';
import manifest from '../../../desktop/gen/android/app/src/main/AndroidManifest.xml?raw';
import colours from '../../../desktop/gen/android/app/src/main/res/values/ic_launcher_background.xml?raw';
import { APP_ICONS } from './appIcons';

const drawables = import.meta.glob<string>('../../../desktop/gen/android/app/src/main/res/drawable/ic_launcher_*.xml', {
  query: '?raw',
  import: 'default',
  eager: true,
});
const aliases = [...manifest.matchAll(/<activity-alias([^>]*)>([\s\S]*?)<\/activity-alias>/g)].map(([, attributes, body]) => ({
  attribute: (name: string) => new RegExp(`android:${name}="([^"]*)"`).exec(attributes)?.[1],
  body,
}));

it('has a launcher entry in the manifest for each icon, and no other', () => {
  expect(aliases.map((a) => a.attribute('name'))).toEqual(APP_ICONS.map((i) => `.Icon${i.id}`));
  for (const alias of aliases) {
    expect(alias.attribute('targetActivity')).toBe('.MainActivity');
    expect(alias.attribute('exported')).toBe('true');
    expect(alias.body).toContain('android.intent.category.LAUNCHER');
  }
  expect(manifest.match(/category\.LAUNCHER"/g)).toHaveLength(APP_ICONS.length);
});

it('starts out with the first icon alone', () => {
  expect(aliases.map((a) => a.attribute('enabled'))).toEqual(APP_ICONS.map((_, i) => String(i === 0)));
});

// Fails when the list changed without running scripts/icons.mjs.
it('shows the colours the launcher does', () => {
  for (const [i, icon] of APP_ICONS.entries()) {
    const resource = i === 0 ? 'ic_launcher' : `ic_launcher_${icon.id.toLowerCase()}`;
    expect(aliases[i].attribute('icon')).toBe(`@mipmap/${resource}`);
    expect(colours).toContain(`<color name="${resource}_background">${icon.background}</color>`);
    const drawable = Object.entries(drawables).find(([path]) => path.endsWith(`/${resource}_foreground.xml`))?.[1];
    expect(drawable).toContain(`android:fillColor="${icon.letter}"`);
  }
});
