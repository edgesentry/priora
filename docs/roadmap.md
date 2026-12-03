# priora Roadmap

`priora` (provisional CLI name) is building toward a public-information simulation process and data management (SPDM) system.

## Product Direction

The target system collects public metadata about robots, simulation assets, datasets, models, simulation results, and real-hardware validation results — starting from LeRobot, MuJoCo, and SO-100 / SO-101 — from GitHub and Hugging Face. It stores that metadata as Parquet tables and a property graph for trend research and pre-design discovery before simulation or hardware work begins.

Core architectural invariants:

- **Public sources only in published artifacts**: only public metadata is collected and published; no videos or model weights are stored. Edges exist only when a public source asserts them, and source conflicts stay unresolved and visible.
- **Scheduled collection**: metadata is refreshed on a schedule via GitHub Actions or an equivalent. Workflow file changes are pushed manually rather than edited by automated runs.
- **Static distribution, client-side query**: the published artifact is a static metadata database (Parquet and related static files) served from static hosting such as Cloudflare. Nothing in the published path requires server-side compute; queries run on the client (Relate in-process in the CLI, or a static web application running client-side queries such as Relate WASM in the browser).
- **Engine separation**: Ontographia is an engine dependency (`ontographia-core` and `ontographia-adapters`, currently `=0.1.11` in `Cargo.toml`) that compiles committed Intent JSON into parameter-bound Cypher executed in-process on Relate (`1.5.0` in `Cargo.toml`), with no Neo4j server.
- **Local-only join with non-public data**: users can join the published public metadata database with non-public data they already hold locally or on a network they control. That join runs strictly on the user side and non-public data is never uploaded and never published.
- **Vertical slices only**: from Epic C onward, every epic is a runnable end-to-end user scenario through the layers it needs, never a layer-by-layer split.

## What Has Shipped

- **Local fixture CLI (`#3`, closed)**: `list`, `check`, `emit`, and in-memory Relate `traverse` over a committed snapshot (`README.md`).
- **Epic A — Pinned SO-101 lineage snapshot (`#16`, under `#1`; children `#18`–`#22` closed)**: ontology with `Robot`, `SimulationAsset`, `Dataset`, and `Model` (`ontology/lineage.native.yaml`), generated `schema.json` checked in CI (`.github/workflows/ci.yml`), byte-identical `rebuild` from `fixtures/pins/`, and unresolved conflicts (`dataset-robot-type` and `menagerie-upstream-commit` in `fixtures/snapshot.json`).
- **Epic B — Public SO-101 simulation-evaluation linkability (`#17`, under `#2`; children `#23`–`#25` closed)**: checked 8 opened public sources (`fixtures/evaluation-candidate-records.json`) and answered yes for one source (`latchbench-github`) in `docs/so101-linkability.md`. Evaluation ingest stayed out of scope.
- **Epic C — Live SO-101 lineage through Parquet, Relate, and Ontographia (`#43`, under `#1`; children `#44`–`#45` closed via PRs `#47`–`#48`, plus PR `#49` merged)**: `live` and `ask` commands fetch metadata live from GitHub and Hugging Face, write `nodes.parquet`, `edges.parquet`, and `conflicts.parquet`, and execute committed Ontographia Intent JSON compiled with `ontographia-core` `=0.1.11` so each returned row carries its link's `asserting_source` directly.
- **Module split (`#50`, closed via PR `#51`)**: behavior-preserving split of `src/main.rs` into focused modules under `src/` (`main` at `1924c87`).

## Open Umbrellas and Remaining Work

- **Umbrellas `#1` and `#2`**: remain open as long-lived tracking umbrellas for public lineage snapshots (`#1`) and public simulation evaluation linkability (`#2`).
- **Next decided implementation (`#46`, under Epic C `#43`)**: widen the live slice with a finite, named public search and show which fetched sources stay unlinked because of unresolved conflicts.
- **Open non-epic tooling issues**: `#29` (`cargo fmt` gate) and `#34` (clippy and advisory gates).

## Next Vertical-Slice Epics (After `#46`)

1. **Epic D — Scheduled static snapshot and multi-snapshot trend query (CLI and static browser client)**: publish the widened public metadata bundle as static files on a schedule (workflow files pushed manually) and compare published snapshots client-side (Relate in-process in the CLI and an optional static web view using client-side query such as Relate WASM, with zero server-side compute) to report newly linked SO-100 / SO-101 assets, revision changes, and persistent conflicts.
2. **Epic E — Linked public simulation evaluations and real-hardware validation results for pre-design checks**: extend the ontology, static public bundle, and client-side queries to attach verifiable public simulation evaluation metadata (starting from `latchbench-github` in `docs/so101-linkability.md`) and public real-hardware validation results whenever an opened public source asserts them, leaving missing results and missing provenance fields (such as seed) explicitly visible with no guessed links.
3. **Epic F — Local-only join and pre-design preflight check**: join the published static public bundle with local-only metadata on the user's machine or controlled network to run preflight impact checks on planned robot, dataset, model, or simulation-asset changes without uploading or publishing local data.

## Later Collection Scope

The next slices above stay focused on SO-100 / SO-101 so each vertical path is checkable against known public sources. Once Epic D stabilizes scheduled static publication and multi-snapshot diffs within the public API limits recorded in `#43` and `#46`, later collection slices widen the finite named searches to a broader LeRobot catalog across additional public robots. Once Epic E establishes the evaluation and validation provenance schema, later slices add MuJoCo simulation assets and evaluations beyond incidental SO-101 mentions, and record simulation-result or hardware-validation scores only when an opened public source explicitly states both the score and the linked model and environment or hardware versions (never guessed or inferred from placeholder pages).
