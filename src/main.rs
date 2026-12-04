//! Minimal local CLI: `list` renders a snapshot, `check` validates one against a schema,
//! `emit` writes one back out with deterministic bytes, `rebuild` reconstructs one from
//! local pins with no network, `traverse` walks the lineage graph of a robot id on
//! the in-memory Relate engine, `live` fetches the pinned public sources' metadata
//! into Parquet tables, `ask` answers the committed Ontographia intents on them,
//! `live-search` widens that slice per the named committed public search, and
//! `ask-search` answers the widened questions. `bundle` packages the tables,
//! `compare` diffs two static bundles on Relate, `collect-search` emits a scheduled static bundle,
//! and `preflight` joins a bundle with a local overlay.
//! `collect-latchbench`, `collect-evaluations`, and `collect-hardware-validations`
//! record opened evaluation or validation tables; `ask-evaluations` and
//! `ask-hardware-validations` answer their committed intents from a static bundle.
//! The binary name `priora` is provisional: the product name is undecided.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match priora::cli::run(&args) {
        Ok(output) => print!("{output}"),
        Err(message) => {
            eprint!("{message}");
            std::process::exit(2);
        }
    }
}
