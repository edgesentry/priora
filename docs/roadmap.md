# priora Roadmap

`priora` (provisional CLI name) collects public metadata about robots, simulation assets, datasets, models, simulation evaluations, and real-hardware validation results (starting from LeRobot, MuJoCo, and SO-100 / SO-101) from GitHub and Hugging Face. It publishes that metadata as a static, ontology-bound Parquet snapshot, and lets a user query it and compare it with values they declare locally, before any simulation or hardware work starts.

## Invariants

- **Public sources only in published artifacts**: no videos or model weights. Every edge carries the `asserting_source` URL of the public source that asserts it. Source conflicts stay unresolved and visible. Published `asserting_source` values stay `https://`; local overlay input is validated separately from published bundles.
- **Scheduled collection, static distribution, client-side query**: collection runs on a schedule, the snapshot is served from static hosting, and queries run in-process in the CLI (Relate) from committed Intent JSON compiled by Ontographia. Nothing published needs server-side compute.
- **Local-only join**: the published snapshot is joined with values the user holds locally, on the user's side only. Local data is never uploaded or published.
- **Deterministic and offline-testable**: the same input gives byte-identical output, and every Done-when item maps to a CI test that fails before the change and makes no public-internet call.
- **No guessed links**: a value or edge that no opened public source asserts is reported as unconfirmed or absent, never matched or inferred.
- **Scope**: priora compares public sources with user-declared values. Checks of local files (URDF / MJCF, calibration, training or simulation config) are not priora's job.

## Epic and Release Rule

One Epic is one end-to-end scenario a user can run from an installed binary (collect or fetch, publish, query or join, report), never a layer-by-layer split. Each completed Epic is one release. An Epic is done only when its scenario passes in offline CI on committed fixtures and the release smoke check passes on the tagged archives. Release notes live on the GitHub Release only.

## What Has Shipped

- **v0.1.0 – v0.1.4**: pinned SO-101 lineage snapshot, live collection through Parquet, Relate, and Ontographia, static bundles with compare and trend, linked public simulation evaluations and real-hardware validation results, local-overlay preflight, `schema` and `query` for caller-supplied Intent JSON, ontology and Intents embedded in the binary, release workflow with prebuilt binaries and a Homebrew tap.
- **v0.1.5 – v0.1.6**: checksummed versioned snapshot layout with a publish allow-list, claim evidence kinds, SPDX licence normalisation, fetch of the latest published snapshot with cache and offline fallback, JSON compare summary, conflict flag on query rows, upload plan for the snapshot tree.
- **v0.1.7**: scheduled collection with a token-gated Medium search and a documented request budget, ontology admission tests, skipped-candidate records, a metadata-index Parquet published beside each snapshot, and the end-to-end scheduled fixture.

Epic L (`#149`) is not finished for a user: the compiled-in default snapshot endpoint is still a placeholder (`#146`), so an installed priora needs `--base-url` until a public snapshot exists.

## Release Gates (not Epics)

- `#158` (post-release smoke in CI on Linux and macOS) lands before the next release is tagged.
- `#154` (offline source check scans all production code) lands before Epic N, because the check scans only part of `src/live.rs` and `src/search.rs`, where fetch code lives, and N adds ingest code.
- `#146` (real default snapshot endpoint) lands in the first release after the first public snapshot is readable at its URL. It is a fix inside that release, not an Epic.

## Next Vertical-Slice Epics

Each epic below has a `User scenario` field that names who the user is and the commands they run, and a `Done when` field. The title carries exactly one target release version.

1. **Epic N — Compare local scene conditions with a few public LeRobot datasets (v0.1.8, `#163`)**:
User scenario: An installed user writes fps, camera keys, and action and state names into a local overlay and points priora at a recorded published bundle of a few public SO-101 datasets whose `meta/info.json` fields were ingested with `asserting_source` equal to each `info_json_url`. They run `priora preflight` and receive a deterministic report per dataset and per premise: matched, mismatched, or unconfirmed, each with the source URL. Names match exactly or through an explicit alias map; near misses are listed as candidates under unconfirmed. Numeric premises keep the original raw string for provenance and also store a typed numeric column; comparison uses the typed value, so fps `30` and `30.0` match.
Done when: each ingested dataset has a recorded pin; a golden report covers matched, mismatched, alias, candidate, and unconfirmed rows and is byte-identical on a second run; a CI test that fails before the change asserts that the typed numeric column is present and that `30` and `30.0` compare as equal; pin-only overlays and default `compare` output are unchanged; no new SO-101-specific literal is added to validation code. Children N1 (ingest and check one dataset), N2 (list candidates from recorded datasets), N3 (one offline end-to-end fixture).
2. **Epic O — Compare local runtime versions with public source-asserted versions (v0.1.9, `#159`)**:
User scenario: An installed user writes the runtime versions they intend to use into a `runtime` object in the same local overlay family, then points priora at a recorded published bundle whose ontology already stores Dataset `codebase_version` and SimulationEvaluation `environment_version` with their source URLs. They run `priora preflight` and receive a deterministic report per node and premise: matched, mismatched, or unconfirmed, with `asserting_source`.
Done when: the three slices in `#159` pass offline on committed fixtures, Epic N overlays and goldens stay unchanged, and no substring or range matching exists.
3. **Epic P — Print one evidence report for a named model and robot (v0.1.10, `#160`)**:
User scenario: An installed user names a model and a robot and runs `priora ask-evaluations` against an evaluation bundle that was fetched and published as a static bundle. The command answers with one deterministic JSON report of linked evaluations, with explicit seed and score absence, plus the robot's unlinked opened sources with `missing_required_field`; a search-only bundle fails closed.
Done when: the three slices in `#160` pass offline and default text goldens stay byte-identical. Also done when `src/evaluations.rs` (1,245 lines today) is split before the report adds code, so no file exceeds 1,500 lines.
4. **Epic Q — Query a second robot from the same published snapshot (v0.1.11, `#164`)**:
User scenario: An installed user fetches an already published snapshot that links datasets and simulation assets to both SO-100 and SO-101, and runs `priora query` and `priora preflight` with a caller-supplied robot id. They get source-asserted rows for either robot, and each robot's unresolved conflicts stay visible.
Done when: a test fails if an SO-101 literal appears in validation or rebuild code outside one robot-profile file; the robot id is supplied by the caller instead of fixed in committed Intent files; a recorded two-robot bundle has goldens for each robot; existing SO-101 goldens stay byte-identical; the published v1 schema, allow-list, and snapshot compatibility file are unchanged; the scheduled search names its own request cap with a full-cap request-count test.
5. **Epic M — Surface notable projects and projects to look at from graph statistics (v0.1.12)**:
User scenario: An installed user fetches the published snapshot (and optionally the previous one), may pass a seed list of ids or source URLs, and runs a documented `priora` command that prints a deterministic report of two ranked JSON lists, `notable` and `look_at`, with committed weights and `asserting_source` on every reason. The command can compare against the previous snapshot for growth.
Done when: the five drafted children (M1–M5) are filed and completed; the ranking runs after Epic Q so the catalog has more than a handful of nodes.

6. **Epic R — Rank competition reference projects by sim and real relevance (v0.1.13)**:
User scenario: An installed user entering a physical AI competition (for example a robot-learning challenge with SO-101-class arms) writes a small statement file with their task, robot, and constraints, and states the competition's stage format: sim-only, sim qualifier + real final, or real only. They fetch the published snapshot and run `priora rank-competition` (provisional name). The command computes client-side and prints a deterministic report of ranked public reference projects with provenance and a reason why each is relevant. The report is split into a sim section and a real section, and the stage format decides which sections are shown: sim-only shows the sim section, real only shows the real section, and sim qualifier + real final shows both, with the sim-to-real projects marked in each. Every row carries a relevance tag from the fixed set sim, real, both, unconfirmed, with the source URL that justifies the tag.
Done when: for each of the three stage formats a committed fixture and golden output exist, and a CI test fails before the change; the sim vs real tagging is deterministic: every returned row carries a relevance tag from the fixed set and its justifying source URL; a project with no public source asserting a sim or real character is tagged unconfirmed, never guessed; a second run is byte-identical; the tests make no public-internet call. Papers and real-hardware evidence are returned only when a collected public source asserts them, otherwise they are listed as not found or unconfirmed: the committed ontology has no Paper class, the scheduled search definition names no paper source (an arXiv abstract page appears only as an opened evaluation source), and the committed hardware bundle records no linked real-hardware validation.

## Parked Until a User Scenario Names a Trigger

Each item below stays out of Epics until a scenario needs it. No Issue is filed for it now.

- **Units and range or unit conversion**: trigger is a scenario that compares ranges or converts units from a value a public source states with a unit. Public `meta/info.json` files checked so far state no units. Typed numeric columns for values that must compare as numbers (fps in Epic N) are not parked.
- **Multilingual labels and synonyms**: trigger is a collected public source whose text is not English.
- **Non-`https` local sources**: trigger is a local overlay entry that must cite a non-`https` source. Published bundles stay `https://`.
- **Graph load performance**: trigger is a measured cold-start time on the first real published snapshot. Measure before changing the per-node load.
- **Crate split or plug-in traits for a commercial edition**: trigger is a second consumer of the library. None exists today.

## Open questions

- **Manufacturing standards mapping (STEP, OpenUSD, FMEA, QIF, PLM connectors)**: deferred to a later discussion. This roadmap does not schedule it and does not close it.
- **Competition use case delivery form (priora core, extension, or companion app)**: undecided. Recommendation: build it in priora core first — the deterministic path it needs (fetched published snapshot, committed ontology, client-side report with byte-identical offline goldens) already lives in the one crate, and no extension mechanism or companion app exists today. Revisit only if a second consumer of the library appears.

