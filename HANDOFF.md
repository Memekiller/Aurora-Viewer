# HANDOFF: lightning bolts drawn as beads (delete this file before the PR)

Branch: `fix/line-particles-across` (pushed as `wip/line-particles-across`
on the fork). No issue, no PR yet. Snapshot of UNCOMMITTED work, 2026-11-28.

## Done
- The fix: `crates/aurora-render/src/shaders/object.wgsl`, `fs_particle`:
  LINE particles (only the lightning uses them) are also ribbon (AXIS)
  segments, whose texture runs u along and v across since #2024; the fade
  used `uv.x`, so each segment was a bead. Now `uv.y`.
- TASKS.md: 🔧 line "Lightning bolts drawn as beads" under the weather.
- Before/after captures of a pinned bolt were taken (the laptop's
  `.scratch/before.png`, `after.png`), and a leash demo run for
  non-regression; the session stopped while comparing them.

## SCRATCH code to remove before committing
- `crates/aurora-viewer/src/scene/thunder.rs`: `scratch_hold()`
  (`AURORA_SCRATCH_BOLT`, fixed seed, bolt always drawn and held), and
  `Thunder::scratch_aim_last`.
- `crates/aurora-viewer/src/app.rs`: the `scratch_aim_last` call after the
  demo strike.
Keep them only to redo the captures (`AURORA_SCRATCH_BOLT=1` with the
thunder demo strike, `AURORA_THUNDER_AT`), then revert both files.

## Left to do
1. Redo and compare the before/after captures; check that the leash (and
   any other LINE/ribbon user) looks unchanged.
2. Remove the scratch code, `./scripts/check.ps1`.
3. Human check in demo (a bolt is a continuous channel, no beads).
4. Commit, PR `fix(render): …` (`fix`, `render`), TASKS.md 🔧 → 🟡/✅.
5. `feat/arrival-drop-pod` carries the same one-line fix: drop it there
   after this merges.
