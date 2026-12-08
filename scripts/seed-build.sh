#!/usr/bin/env bash
# Seeds a new worktree's cargo build folder from the main checkout's (or from the
# checkout given as the argument), so third-party dependencies don't compile again:
# the host build, plus Android's aarch64 one with `--android` (only a checkout that
# builds APKs needs it: 1.2 GB). Run it in the worktree before its first build; run it
# again to add what the source built since.
#
# The workspace crates' build records are deleted so they always rebuild from this
# checkout's code: cargo hashes workspace crates without the checkout path, so a
# copied record could otherwise pass another checkout's build off as this one's.
set -euo pipefail

# Prints a checkout's build folder, then its workspace package names.
describe() {
  (cd "$1" && cargo metadata --format-version 1 --no-deps) | python3 -c '
import json, sys
m = json.load(sys.stdin)
print(m.get("build_directory") or m["target_directory"])
print(" ".join(p["name"] for p in m["packages"]))'
}

# One seed at a time, at idle disk priority: several sessions seeding ~14 GB each at
# once made the machine unusable (2026-11-20). Later seeds wait their turn.
if [ -z "${SEED_LOCKED:-}" ]; then
  mkdir -p /var/tmp/motif-build
  echo "Waiting for any other seed to finish..."
  SEED_LOCKED=1 exec flock /var/tmp/motif-build/.seed.lock nice -n 19 ionice -c 3 "$0" "$@"
fi

android=
if [ "${1:-}" = --android ]; then android=1; shift; fi
here=$(git rev-parse --show-toplevel)
main=${1:-$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")}
if [ "$here" = "$main" ]; then
  echo "This is the checkout to seed from; nothing to seed."
  exit 0
fi

mapfile -t src < <(describe "$main")
mapfile -t dst < <(describe "$here")
if [ "${src[0]}" = "${dst[0]}" ]; then
  echo "Both checkouts use ${src[0]}; seeding would share it. Is build-dir set per checkout?" >&2
  exit 1
fi
# Merged, never overwritten: a cross build also adds host tools (build scripts,
# macros) to debug/, so a checkout that has a host build can still lack those.
# Incremental data only ever belongs to workspace crates.
# CMake caches record the absolute build folder and refuse to run anywhere else.
excludes=(--exclude=/incremental --exclude=CMakeCache.txt)
hash=$(printf '[0-9a-f]%.0s' {1..16})
for package in ${dst[1]}; do
  excludes+=("--exclude=/.fingerprint/${package}-$hash" "--exclude=/build/${package}-$hash")
done
mkdir -p "${dst[0]}"
profiles=("${src[0]}"/debug)
[ -n "$android" ] && profiles+=("${src[0]}"/*/debug)
for profile in "${profiles[@]}"; do
  [ -d "$profile" ] || continue
  rel=${profile#"${src[0]}"/}
  mkdir -p "${dst[0]}/$rel"
  # Compiled libraries (about three quarters of the bytes) are hard links, not
  # copies, to spare the SSD: rustc and cargo replace those files rather than
  # rewrite them, so a rebuild here never changes the source's. The small files
  # they do rewrite in place (.d lists, build script outputs) are copied below.
  rsync -a --ignore-existing --link-dest="$profile" "${excludes[@]}" \
    --include='*/' --include='*.rlib' --include='*.rmeta' --include='*.so' --exclude='*' \
    "$profile/" "${dst[0]}/$rel/"
  rsync -a --ignore-existing "${excludes[@]}" "$profile/" "${dst[0]}/$rel/"
  echo "Seeded ${dst[0]}/$rel."
done

# tauri's build script writes `TauriActivity.kt` into the checkout, but the seeded record
# names the source checkout's copy and the build doesn't rerun for this one, so copy it.
generated=apps/desktop/gen/android/app/src/main/java/io/github/mgwabel/motif/generated
if [ -d "$main/$generated" ]; then
  mkdir -p "$here/$generated"
  rsync -a --ignore-existing "$main/$generated/" "$here/$generated/"
  echo "Copied $generated."
fi
