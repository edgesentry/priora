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

6. **Epic R — Tag public projects with evidence-backed sim and real environment metadata that an agent can query (v0.1.13, `#167`)**:
User scenario: An installed user (for example an agent or app that calls priora on behalf of a person) fetches the published snapshot, whose scheduled collection now covers more public sources, including real-robot evidence. They run `priora query` with a committed Intent and receive JSON rows for public projects, each carrying an environment tag from the fixed set sim, real, both, unconfirmed and the source URL that backs the tag. Priora supplies this metadata and the query; the caller decides what to do with it.
Done when: the scheduled search names its own request cap for each added source and a full-cap request-count test holds a recorded run to a named constant. A committed deterministic rule table, not a model call, classifies opened public pages and linked records into the fixed tag set. Anything the rule cannot decide is tagged unconfirmed, never guessed. Every tag carries the source URL that backs it, and only short values are stored. The tag properties are additive optional properties, so the published v1 schema, allow-list rules, and snapshot compatibility file stay compatible and existing goldens stay byte-identical. Committed fixtures hold one page that the rule classifies as sim, one as real, one as both, and one as unconfirmed, with golden `priora query` JSON output; a second run is byte-identical, the tests make no public-internet call, and the CI test fails before the change. `priora schema` or `--help` describes the JSON row shape. The committed ontology has no Paper class and the committed hardware bundle records no linked real-hardware validation, so this Epic claims only what collected pages assert.
Boundary: the competition stage format input (sim-only, sim qualifier + real final, or real only) and the ranked report of reference projects belong to a separate app layer that uses priora. That app layer is out of scope for priora releases, and this Epic creates no new repository.

## Parked Until a User Scenario Names a Trigger

Each item below stays out of Epics until a scenario needs it. No Issue is filed for it now.

- **Units and range or unit conversion**: trigger is a scenario that compares ranges or converts units from a value a public source states with a unit. Public `meta/info.json` files checked so far state no units. Typed numeric columns for values that must compare as numbers (fps in Epic N) are not parked.
- **Multilingual labels and synonyms**: trigger is a collected public source whose text is not English.
- **Non-`https` local sources**: trigger is a local overlay entry that must cite a non-`https` source. Published bundles stay `https://`.
- **Graph load performance**: trigger is a measured cold-start time on the first real published snapshot. Measure before changing the per-node load.
- **Crate split or plug-in traits for a commercial edition**: trigger is a second consumer of the library. None exists today.

## Open questions

- **Manufacturing standards mapping (STEP, OpenUSD, FMEA, QIF, PLM connectors)**: deferred to a later discussion. This roadmap does not schedule it and does not close it.

