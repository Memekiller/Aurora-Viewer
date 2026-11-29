# HANDOFF: teleport arrival drop pod (delete this file before the PR)

Branch: `feat/arrival-drop-pod` (pushed as `wip/arrival-drop-pod` on the fork).
No issue, no PR yet. State on 2026-11-28.

## Done (2 commits under this one)
- `1886b184b` Add a teleport arrival effect with a drop pod: Preferences ›
  Just for fun › "Teleport arrival effect" (None by default, Drop pod). A pod
  falls with a glowing trail, lands with a dust burst and a short shake,
  opens its door, lets our avatar out by the rez line, sinks into the
  ground. Own avatar only, local, nothing sent. Modular: `arrival/` (shared
  lifecycle, one script per effect), `scene/arrival/` (one drawer per
  effect). Under a roof or flying it falls back to the rez line.
  `AURORA_ARRIVAL_EFFECT` overrides the setting; `AURORA_DEMO_DROP_POD`
  plays it in the demo (open sky and under a canopy). i18n en/fr/ja,
  ARCHITECTURE.md and docs/TESTING.md updated.
- `952233f30` Polish: the trail is a continuous streak (segment direction
  was a unit vector, the particle shader takes the length from it); our
  name tag stays hidden while in the pod; the demo capture's clock steps
  once per saved picture (even 30 fps GIFs).
- This branch also carries the one-line `fs_particle` fix for LINE
  particles (fade by `uv.y`, not `uv.x`). The same fix is being made alone
  on `main` (task `line-particles-across`, `wip/line-particles-across`):
  once that merges, rebase this branch and drop the duplicate.

## Left to do
1. Run the full `./scripts/check.ps1` (only fmt, clippy and ~394 related
   tests were run after the polish).
2. Human test on the grid: setting on Drop pod, teleport into open sky;
   also under a roof, while flying, and pressing a walk key during the fall.
3. TASKS.md line (🔧 then 🟡/✅), look for a matching issue (AGENTS.md
   section 15), then the PR (`feature`, `render`/`avatar` labels) with the
   GIFs as screenshots. The GIFs were only in the laptop's `.scratch/`:
   make them again with `AURORA_DEMO_DROP_POD` if needed.
