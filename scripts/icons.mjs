// Makes every icon from apps/ui/public/icon.svg (itself the web UI's favicon):
//   node scripts/icons.mjs
// Desktop: apps/desktop/icons, drawn by `tauri icon`. Android: vector adaptive icons (minSdk 26 needs no PNGs).
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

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
copyFileSync(join(temp, 'mac/icon.icns'), join(desktop, 'icon.icns'));
rmSync(temp, { recursive: true });

const res = 'apps/desktop/gen/android/app/src/main/res';
const made = '<!-- Made by scripts/icons.mjs. -->';
mkdirSync(`${res}/mipmap-anydpi`, { recursive: true });
// Launchers show the middle 72 of an adaptive icon's 108 dp, so the whole icon shrinks to that.
const scale = (72 / 108).toFixed(4);
writeFileSync(
  `${res}/drawable/ic_launcher_foreground.xml`,
  `<?xml version="1.0" encoding="utf-8"?>
${made}
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="108dp"
    android:height="108dp"
    android:viewportWidth="108"
    android:viewportHeight="108">
    <group android:pivotX="54" android:pivotY="54" android:scaleX="${scale}" android:scaleY="${scale}">
        <path android:fillColor="#000000" android:pathData="${letter}" />
    </group>
</vector>
`,
);
writeFileSync(
  `${res}/mipmap-anydpi/ic_launcher.xml`,
  `<?xml version="1.0" encoding="utf-8"?>
${made}
<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">
    <background android:drawable="@color/ic_launcher_background" />
    <foreground android:drawable="@drawable/ic_launcher_foreground" />
    <monochrome android:drawable="@drawable/ic_launcher_foreground" />
</adaptive-icon>
`,
);
writeFileSync(
  `${res}/values/ic_launcher_background.xml`,
  `<?xml version="1.0" encoding="utf-8"?>
${made}
<resources>
    <color name="ic_launcher_background">#FFFFFF</color>
</resources>
`,
);
