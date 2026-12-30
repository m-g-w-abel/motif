// Makes every icon from apps/ui/public/icon.svg (itself the web UI's favicon):
//   node scripts/icons.mjs
// Desktop: apps/desktop/icons, drawn by `tauri icon`. Android: vector adaptive icons (minSdk 26 needs no PNGs),
// one for each of apps/ui/src/lib/appIcons.ts.
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { APP_ICONS } from '../apps/ui/src/lib/appIcons.ts';

process.chdir(join(import.meta.dirname, '..'));
const source = 'apps/ui/public/icon.svg';
const svg = readFileSync(source, 'utf8');
const letter = /id="mezzo" d="([^"]+)"/.exec(svg)[1];

const desktop = 'apps/desktop/icons';
const temp = mkdtempSync(join(tmpdir(), 'motif-icons-'));
const tauriIcon = (from, to) => execFileSync('npx', ['tauri', 'icon', from, '-o', join(temp, to)], { stdio: 'pipe' });
tauriIcon(source, 'all');
for (const file of readdirSync(join(temp, 'all'))) if (/\.(png|ico)$/.test(file)) copyFileSync(join(temp, 'all', file), join(desktop, file));
// macOS draws icons as they are: Apple's grid is an 824 px tile in a 1024 px canvas.
const box = (108 * 1024) / 824;
const margin = (108 - box) / 2;
writeFileSync(join(temp, 'mac.svg'), svg.replace('0 0 108 108', `${margin} ${margin} ${box} ${box}`));
tauriIcon(join(temp, 'mac.svg'), 'mac');
// `tauri icon` writes the sizes in a random order: sorted, the same icon is the same file.
const icns = readFileSync(join(temp, 'mac/icon.icns'));
const sizes = [];
for (let at = 8; at < icns.length; at += icns.readUInt32BE(at + 4)) sizes.push(icns.subarray(at, at + icns.readUInt32BE(at + 4)));
writeFileSync(join(desktop, 'icon.icns'), Buffer.concat([icns.subarray(0, 8), ...sizes.sort(Buffer.compare)]));
rmSync(temp, { recursive: true });

const res = 'apps/desktop/gen/android/app/src/main/res';
const xml = (file, body) => writeFileSync(join(res, file), `<?xml version="1.0" encoding="utf-8"?>\n<!-- Made by scripts/icons.mjs. -->\n${body}\n`);
const names = APP_ICONS.map(({ id }, i) => (i === 0 ? 'ic_launcher' : `ic_launcher_${id.toLowerCase()}`));
mkdirSync(`${res}/mipmap-anydpi`, { recursive: true });
// Launchers show the middle 72 of an adaptive icon's 108 dp, so the whole icon shrinks to that.
const scale = (72 / 108).toFixed(4);
for (const [i, name] of names.entries()) {
  xml(
    `drawable/${name}_foreground.xml`,
    `<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="108dp"
    android:height="108dp"
    android:viewportWidth="108"
    android:viewportHeight="108">
    <group android:pivotX="54" android:pivotY="54" android:scaleX="${scale}" android:scaleY="${scale}">
        <path android:fillColor="${APP_ICONS[i].letter}" android:pathData="${letter}" />
    </group>
</vector>`,
  );
  xml(
    `mipmap-anydpi/${name}.xml`,
    `<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">
    <background android:drawable="@color/${name}_background" />
    <foreground android:drawable="@drawable/${name}_foreground" />
    <monochrome android:drawable="@drawable/${name}_foreground" />
</adaptive-icon>`,
  );
}
xml(
  'values/ic_launcher_background.xml',
  `<resources>
${names.map((name, i) => `    <color name="${name}_background">${APP_ICONS[i].background}</color>`).join('\n')}
</resources>`,
);
