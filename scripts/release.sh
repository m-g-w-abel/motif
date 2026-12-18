#!/usr/bin/env bash
# Builds the release .deb of the desktop app from this checkout and installs it.
# Run it from master to update; --reinstall because the version stays 0.1.0, so plain install skips it.
# `--no-install` only builds. Without sudo it prints the install command instead.
set -euo pipefail
cd "$(dirname "$0")/.."

npm install
npm run tauri build -- --bundles deb

deb=$(ls -t "$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys;print(json.load(sys.stdin)["target_directory"])')"/release/bundle/deb/*.deb | head -1)
echo "Built $deb ($(du -h "$deb" | cut -f1))"

[ "${1:-}" = "--no-install" ] && exit 0
if [ "$(id -u)" = 0 ] || sudo -n true 2>/dev/null; then
  sudo apt install --reinstall -y "$deb"
else
  echo "Install it with: sudo apt install --reinstall $deb"
fi
