# SO-101 evaluation sources: can any be linked without guessing?

**Answer: Yes, for one source.** The opened LatchBench repository page (`latchbench-github`) states both a model version and an SO-101 environment version.

"Without guessing" means the opened source itself ties the result to a model version and to an environment or simulation-asset version for SO-101. A source counts only if both are present in its record and the environment version names the SO-101 environment or asset, not just a generic simulator.

All figures below come from `fixtures/evaluation-candidate-records.json` (the eight pages opened in #24, all HTTP 200 on 2026-12-02). No other source was added.

## Per-source table

Pinned revision is the first 12 characters of `pinned_revision.value`; `-` means none.

| id | contents | license | model version | env/asset version | seed | pinned revision |
|----|----------|---------|---------------|-------------------|------|-----------------|
| so101-bench-project | Project page for SO-101 Bench, a real2sim2real benchmark on a digital twin; names evaluated policies; links to paper, code, leaderboard, data, assets, checkpoints | no | yes | no | no | - |
| so101-bench-leaderboard | Live leaderboard page; the fetched HTML shows loading placeholders and no policy names or scores | no | no | no | no | - |
| so101-bench-arxiv | arXiv abstract 2610.36420, "SO-101 Bench: Accessible Spatial Manipulation" | yes (CC BY 4.0 link) | no | no | no | 2610.36420v1 |
| so101-bench-github | README of the SO-101 Bench repository: install, evaluation scripts, policy-server table | yes (Apache-2.0) | yes | yes | no | 470e09e2b666 |
| nvidia-so101-sim-evaluation | NVIDIA course page on running sim evaluation with a GR00T server and client; names GR00T N1.5 and N1.6 | no | yes | no | no | - |
| lerobot-so101-tabletop-mujoco | LeRobot EnvHub card for an SO-101 MuJoCo tabletop environment; usage commands pin a hub commit and a Menagerie commit | yes (Apache-2.0) | no | yes | no | e68145d8bd79 |
| davidlinjiahao-so101-mujoco-pickplace | Model card for a 50,000-step ACT checkpoint trained for SO-101 pick-and-place in MuJoCo | yes (Apache-2.0) | yes | no | no | 6ad4dcb49d93 |
| latchbench-github | README of an Isaac Lab-Arena SO-101 RJ45 insertion benchmark; pinned dependency versions; GR00T N1.7 fine-tunes | yes (Apache-2.0, README text only) | yes | yes | no | 2bcf73de9343 |

Counts over the eight records: license 5, model version 5, environment or asset version 3, seed 0. Model version and environment or asset version together: 2 (`so101-bench-github`, `latchbench-github`).

## Why only LatchBench counts

- `latchbench-github` records "GR00T N1.7" fine-tunes (v0 and v1) and the pinned versions IsaacLab-Arena `aa36f19` and `isaaclab-so101` `12a3ecc`. The second is an SO-101 environment package.
- `so101-bench-github` has model names, but its environment version is "Isaac Sim 5.1 and Isaac Lab (tested with Isaac Lab 0.54)". That versions the simulator, not an SO-101 environment or asset, so it does not count.
- `lerobot-so101-tabletop-mujoco` pins the environment and a Menagerie commit but has no model version. `davidlinjiahao-so101-mujoco-pickplace` has a model checkpoint but no environment or asset version.

## Limits of this answer

- No record contains a score, and the leaderboard HTML had none. Which result belongs to which fine-tune is not established here; ingest would have to open the page again for that.
- Seed is absent in all eight records, so no result is reproducible from the records alone.
- None of the eight sources is in `fixtures/snapshot.json`. `priora traverse fixtures/snapshot.json SO-101` returns only dataset `2` and `robotstudio_so101` (Menagerie commit `79a68d43`). The LeRobot card names a different Menagerie commit (`0059d433`); this write-up does not claim the two are the same asset.

Ingest of evaluation results is out of scope.
