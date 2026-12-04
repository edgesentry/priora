# priora

Local CLI entry point: `cargo run -- --help` (CLI name `priora` is provisional; product name undecided).
List the local fixture: `cargo run -- list fixtures/snapshot.json`.
Check the fixture against the schema (CI runs it): `cargo run -- check fixtures/snapshot.json schema.json` (`schema.json` from `ontographia schema ontology/lineage.native.yaml --json-out schema.json`; never hand-edit it).
Rebuild the fixture from the pinned public metadata in `fixtures/pins/` (no network, byte-identical): `cargo run -- rebuild fixtures/pins OUT.json`; emit it with the same canonical bytes: `cargo run -- emit fixtures/snapshot.json OUT.json`.
List the assets linked to a robot id on the in-memory Relate engine (no server, no network): `cargo run -- traverse fixtures/snapshot.json SO-101`.
Live-fetch the pinned public sources' metadata, or, wider, plus the committed search `searches/so101.json`, into an `OUT_DIR` outside `fixtures/`: `cargo run -- live /tmp/priora-live`, `cargo run -- live-search /tmp/priora-live-search`; the same answers, no network: `cargo run -- ask fixtures/live`, `cargo run -- ask-search fixtures/live-search`.
Bundle, compare (local dirs or static HTTP URLs, in-process with no query server), and scheduled collect (no network on recorded paths): `cargo run -- bundle fixtures/live OUT_DIR so101-pinned`, `cargo run -- compare fixtures/bundles/so101-pinned fixtures/bundles/so101-search`, `cargo run -- collect-search fixtures/live-search OUT_DIR so101-search`. Live scheduled refresh (network, manual workflow push from `templates/collect-search-schedule.yml`): `cargo run -- collect-search live OUT_DIR SNAPSHOT_ID`.
Opened evaluation sources (no network): `cargo run -- collect-evaluations fixtures/evaluation-candidate-records.json OUT_DIR`, `cargo run -- ask-evaluations fixtures/bundles/so101-evaluation-sources` (LatchBench-only: `collect-latchbench`, bundle `latchbench-so101`).
