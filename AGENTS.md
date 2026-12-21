# AGENTS.md

Guide for automated and interactive coding agents working in `edgesentry/priora`.
See [README.md](README.md) for quick-start usage and CLI workflow overview.

## Repository overview

`priora` is a local Rust CLI and library that turns public robotics metadata into queryable Parquet bundles (`nodes.parquet`, `edges.parquet`, `conflicts.parquet`) and lineage snapshots. It loads a committed LinkML ontology (`ontology/lineage.linkml.yaml`), compiles Ontographia Intent JSON into parameter-bound Cypher, and executes queries in-process on Relate without a standalone graph server.

### Key directories

| Path | Purpose |
| --- | --- |
| `src/` | Rust library and CLI (`priora`): snapshot rendering/validation, Parquet bundle construction, Ontographia Intent compilation, in-process Relate Cypher execution, preflight overlay checks, and metadata export/CSV import. |
| `tests/` | Integration and unit tests (`tests/*.rs`), fixtures (`tests/fixtures/`), and golden expected outputs (`tests/golden/`). |
| `ontology/` | LinkML lineage ontology (`lineage.linkml.yaml`), publish allowlist (`publish-allowlist.json`), and snapshot compatibility config (`snapshot-compat.json`). |
| `fixtures/` | Committed offline fixtures (`snapshot.json`), pinned bundles, overlays, search definitions, and expected test outputs. |
| `scripts/` | Helper scripts for release versioning, Homebrew tap formula rendering, Miri checks, and post-release smoke testing. |
| `.github/workflows/` | GitHub Actions CI (`ci.yml`), release, and scheduled workflows. Protected; do not edit without explicit human approval. |

Additional top-level assets include `intents/` (committed Ontographia Intent JSON templates), `searches/` (committed public search definitions), `docs/` (roadmap and design notes), and `schema.json` (generated JSON schema).

### Generated `schema.json`

`schema.json` at the repository root is generated from [`ontology/lineage.linkml.yaml`](ontology/lineage.linkml.yaml) using the pinned `otg` version (`OTG_VERSION` and `OTG_SHA256` in [`.github/workflows/ci.yml`](.github/workflows/ci.yml)):

```bash
otg schema ontology/lineage.linkml.yaml --json-out schema.json
```

**Do not hand-edit `schema.json`.** CI regenerates `schema.json` with the pinned `otg` binary and fails if it differs from the committed file.

## Local verification

Run all checks matching [`.github/workflows/ci.yml`](.github/workflows/ci.yml) before pushing:

```bash
cargo fmt --check
cargo build
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- --help
cargo run -- list fixtures/snapshot.json
cargo run -- check fixtures/snapshot.json schema.json
```

When `cargo-deny` is installed, also run the license check from the `license_check` CI job:

```bash
cargo deny check licenses
```

## Contribution guardrails

- **Keep changes minimal:** Limit edits strictly to what the issue or task requires.
- **Protect CI workflows:** Do not modify `.github/workflows/` without explicit human approval.
- **Branching and PRs:** Never push directly to `main`. Create a feature branch from `main` and open **Draft PRs only** (`gh pr create --draft`). Include the verification commands and exact results in the PR body.
- **No privileged actions:** Never merge a PR, mark a Draft PR ready for review, close or delete issues or PRs, edit labels, create releases, or change repository settings or secrets.
