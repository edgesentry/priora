# priora

Local CLI entry point: `cargo run -- --help` (CLI name `priora` is provisional; product name undecided).
List the committed local fixture: `cargo run -- list fixtures/snapshot.json`.
Check the fixture against the schema; CI runs this on every pull request and push to main: `cargo run -- check fixtures/snapshot.json schema.json` (`schema.json` from `ontographia schema ontology/lineage.native.yaml --json-out schema.json`; never hand-edit it).
Rebuild the fixture from the pinned public metadata in `fixtures/pins/`, with no network and byte-identical on every run: `cargo run -- rebuild fixtures/pins OUT.json`; emit it to a new snapshot file with the same canonical bytes: `cargo run -- emit fixtures/snapshot.json OUT.json`.
List the assets linked to a robot id by following the snapshot's relationships in ontology direction on the in-memory Relate engine (no server, no Neo4j, no network): `cargo run -- traverse fixtures/snapshot.json SO-101`.
Live-fetch the pinned public sources' metadata into a scratch `OUT_DIR`, never the committed recording under `fixtures/live`: `cargo run -- live /tmp/priora-live`; the same answer with no network, from the recorded Parquet: `cargo run -- ask fixtures/live`.
