#!/usr/bin/env bash
# Every check a change must pass before it is committed or merged; CI runs it too.
#   scripts/check.sh          UI checks, plus Rust checks if any *.rs / Cargo.* file
#                             differs from origin/master (committed, staged, unstaged or new)
#   scripts/check.sh ui|rust|all
# Runs every step, then lists the ones that failed; exits 1 if any did.
cd "$(dirname "$0")/.." || exit 1

what=${1:-auto}
if [ "$what" = auto ]; then
  base=$(git merge-base HEAD origin/master 2>/dev/null || echo HEAD)
  changed=$( { git diff --name-only "$base"; git ls-files --others --exclude-standard; } )
  if printf '%s\n' "$changed" | grep -Eq '(\.rs|(^|/)Cargo\.(toml|lock))$'; then what=all; else what=ui; fi
fi

failed=()
step() {
  echo "── $*" >&2
  "$@" || failed+=("$*")
}

if [ "$what" = ui ] || [ "$what" = all ]; then
  step npm run check
  step npm test
fi
if [ "$what" = rust ] || [ "$what" = all ]; then
  # tauri::generate_context! embeds the built UI, so a fresh clone needs it first.
  [ -d apps/ui/dist ] || step npm run build
  step cargo fmt --all --check
  step cargo clippy --workspace --all-targets -- -D warnings
  step cargo test --workspace
  # cargo test regenerates the protocol bindings; they must be committed. Linux only:
  # Windows checkouts convert line endings.
  [ "$(uname)" = Linux ] && step git diff --exit-code apps/ui/src/lib/protocol
fi

if [ ${#failed[@]} -gt 0 ]; then
  echo "check.sh ($what): FAILED: ${failed[*]}" >&2
  exit 1
fi
echo "check.sh ($what): all passed"
