# Reviewing a Motif change

For whoever reviews a branch or PR (a fresh session, `/code-review`,
`/ponytail-review`). Review the diff against `origin/master` after `git fetch`.

## Always Important

- **The engine is playback-only.** UI concerns (layouts, themes, view state,
  client settings) in `crates/engine`, `crates/protocol` or `crates/server`.
- **Losing the user's data.** A migration or write in `crates/library` (`db.rs`)
  that can drop plays, ratings, playlists or roots; a scan that removes tracks
  because a folder is briefly missing; settings overwritten with defaults.
- **Tokens and pairing.** A paired device's scoped token reaching more than its
  scope; anything but loopback skipping auth (`crates/server/src/pairing.rs`);
  secrets written to plain files instead of the keyring.
- **Commands that aren't safe to repeat.** Remote clients retry, so a handler
  that does something twice when sent twice.
- **Sound where there should be none.** Tests or scripts that can play through
  the user's engine on 7700 or change the phone's volume.
- **WebKitGTK performance rules** (CLAUDE.md, Testing the UI): work every frame
  while idle, long-running CSS/Web Animations, blurred shadows or filters on or
  over scrolling content, rendering rows out of view.
- **A second copy of a shared component.** Markup, gestures or selection written
  again instead of reusing the shared one (CLAUDE.md, Reuse the shared
  components), or a song or album that can't be selected, swiped or added
  where others can. Name the component it should use.

## Evidence

- A claim about behaviour cites a file and line (or a test that shows it).
- A bug that is a pattern: say so and list every place it occurs, so all get fixed.
- Logic without a test that would fail if it broke is a finding.
- A comment the change made wrong is a finding; a comment that only repeats
  the code is a Nit.

## Skip

- Generated files (`apps/ui/src/lib/protocol/*.ts`), lockfiles, `CHANGELOG.md`
  wording.
- Anything `scripts/check.sh` already checks (formatting, clippy, svelte-check).

## Nits

Style and naming are Nits: at most five per review, and never a reason for
another review round. On a re-review, look only at what changed since the last
one, and stop after two rounds.
