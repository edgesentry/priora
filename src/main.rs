//! Minimal local CLI: `list` renders a snapshot, `check` validates one against a schema,
//! `emit` writes one back out with deterministic bytes, `rebuild` reconstructs one from
//! local pins with no network, `traverse` walks the lineage graph of a robot id on
//! the in-memory Relate engine, `live` fetches the pinned public sources' metadata
//! into Parquet tables, `ask` answers the committed Ontographia intents on them,
//! `live-search` widens that slice per the named committed public search, and
//! `ask-search` answers the widened questions. `bundle` packages the tables and
<<<<<<< HEAD
//! `compare` diffs two static bundles on Relate, and `preflight` joins a bundle with a local overlay.
=======
//! `compare` diffs two static bundles on Relate.
//! `collect-latchbench` records the pinned LatchBench evaluation tables and
//! `ask-evaluations` answers their committed intent from a static bundle.
>>>>>>> origin/main
//! The binary name `priora` is provisional: the product name is undecided.

mod ask;
mod ask_search;
mod bundle;
mod cli;
mod compare;
mod evaluations;
mod front_matter;
mod json;
mod live;
mod parquet;
mod preflight;
mod rebuild;
mod render;
mod schema;
mod search;
mod traverse;

#[cfg(test)]
mod helper_tests;
#[cfg(test)]
mod tests;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match cli::run(&args) {
        Ok(output) => print!("{output}"),
        Err(message) => {
            eprint!("{message}");
            std::process::exit(2);
        }
    }
}
