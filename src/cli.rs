use crate::ask::ask_parquet_dir;
use crate::ask_search::ask_search_parquet_dir;
use crate::bundle::bundle;
use crate::collect_search::collect_search;
use crate::evaluations::{ask_evaluations, collect_evaluations, collect_latchbench};
use crate::hardware_validations::{ask_hardware_validations, collect_hardware_validations};
use crate::http_bundle::compare_bundle_sources;
use crate::intent_compile::FILTER_OPERATORS_HELP;
use crate::live::live_fetch_and_answer;
use crate::preflight::preflight_bundle;
use crate::publish_layout::publish_layout;
use crate::publish_upload_plan::publish_upload_plan;
use crate::query::{explain_parquet_dir, query_parquet_dir};
use crate::rebuild::rebuild_snapshot;
use crate::render::{emit_snapshot, list_snapshot};
use crate::schema::{check_snapshot, print_committed_lineage_schema};
use crate::search::live_search_fetch_and_answer;
use crate::traverse::traverse_snapshot;

/// Minimal Intent JSON printed in `priora query --help`; tests execute it on fixtures/live.
pub const QUERY_HELP_INTENT_EXAMPLE: &str = crate::embedded::QUERY_HELP_INTENT_EXAMPLE;

pub(crate) const AGENT_PATH: &str = "\
Coding-agent path (JSON in, JSON out): recorded bundle directory, then `priora schema`, then \
caller-written Intent JSON, then `priora query <PARQUET_DIR> <INTENT.json>`. Rows use return \
`as_name` keys from the Intent (node and edge properties allowed by the schema). Run \
`priora query --help` for operators, traverse, and examples. A `live-search` output directory \
is a valid PARQUET_DIR.
";

pub(crate) const SCHEMA_HELP: &str = "\
priora schema — print committed node kinds, edge kinds, and properties as JSON

Usage: priora schema

No arguments. Prints one JSON object with `labels` (node kinds and properties), \
`relationship_types` (edge kinds, endpoints, and edge properties such as asserting_source), \
`claim_evidence_kinds`, `conflict_resolution_rules`, and `property_notes` (`license` is \
normalised to SPDX; raw upstream values stay in `license_raw`).

Use this before writing Intent JSON for `priora query`. \
Filter operators for Intent filters: eq, neq, lt, lte, gt, gte, in, contains (string comparisons are case-sensitive; contains is a substring match). \
Traverse directions: out (from_class to to_class), in (to_class to from_class), both.
";

pub(crate) const PUBLISH_LAYOUT_HELP: &str = "\
priora publish-layout — write an immutable, checksummed snapshot upload tree

Usage: priora publish-layout <BUNDLE_DIR> <OUT_DIR>

Checks BUNDLE_DIR against the allow-list in ontology/publish-allowlist.json and validates it \
with the local bundle reader before writing only beneath OUT_DIR/v1, with no network access. \
Publish-layout refuses tables, columns or values outside the allow-list. Every string value is \
length-bounded in characters: only ids, relationships, source URLs and short values are \
published, never upstream document bodies. The three Parquet tables are copied byte-for-byte to \
v1/snapshots/<snapshot_id>/ beside manifest.json. The snapshot manifest has format \
priora-snapshot and records data_format_major, snapshot_id, schema_version, \
min_priora_version, and each table's row count and sha256.

v1/latest/manifest.json is a priora-snapshot-pointer manifest with the same compatibility \
fields, a relative snapshot_path (snapshots/<snapshot_id>), and sha256 values for the snapshot \
manifest and all three tables. It is replaced by a temporary-file rename after the snapshot is \
complete and verified. Remote base URLs are intentionally not recorded.

Snapshots are staged under a hidden `.tmp-` directory next to the final one and renamed into \
place; stale `.tmp-` directories are ignored. Snapshot directories are immutable: republishing \
identical bytes succeeds and rewrites the pointer, but any differing or additional file is an \
error and writes nothing, and a partial final snapshot is refused rather than replaced. Invalid \
bundles, conflicting snapshots, and write failures exit 2. Other data-format majors, such as v2, \
are never read, written, or removed.
";

pub(crate) const PUBLISH_UPLOAD_PLAN_HELP: &str = "\
priora publish-upload-plan — print a deterministic dry-run object upload plan

Usage: priora publish-upload-plan <TREE_DIR> [--key-prefix <PREFIX>] [--freeze-major <N>...]

TREE_DIR is a publish-layout tree. The command reads local files only: it is a dry run with no \
network access, no credentials, no bucket creation, and no upload. Stdout is one \
priora-upload-plan JSON object containing source paths, destination keys, content types, sha256 \
checksums, and byte lengths. Manifest checksums are verified when listed.

Snapshot objects are sorted lexicographically by destination key and written first. All \
v<N>/latest/manifest.json pointer objects follow, also sorted by key, so every latest pointer is \
last. Expected snapshot objects are nodes.parquet, edges.parquet, conflicts.parquet, and \
manifest.json. Hidden .tmp- staging directories are ignored.

--key-prefix <PREFIX> prepends PREFIX/ to every destination key while source stays tree-relative. \
Prefixes have no leading slash and no empty, '.' or '..' components. Without it, key equals source.
--freeze-major <N> omits major v<N>, including its snapshots and latest pointer. Repeat the flag \
to freeze several majors. N contains digits only, without a v prefix. Freezing every major is an error.
Flags may appear before or after TREE_DIR and may be combined.

A tree with both v1/ and v2/ dual-writes both majors unless a major is frozen. This supports a \
breaking-major transition without moving a frozen major's latest pointer. Invalid trees, flags, \
checksums, and argument counts exit 2 without printing a plan.
";

pub(crate) const QUERY_HELP: &str = "\
priora query — compile a caller Intent and print JSON rows

Usage: priora query <PARQUET_DIR> <INTENT.json>
       priora query --explain <PARQUET_DIR> <INTENT.json>

Workflow: open a bundle directory (including a `live-search` output directory), run \
`priora schema`, write Intent JSON, then run this command. Return keys use each return \
field's `as_name` (including relationship properties such as asserting_source when bound as \
`source`). `traverse` is optional and may list several hops; `order_by` is optional and its \
`alias` must name a projected `as_name` or a bound pattern alias. \
An Intent without `traverse` is valid and returns matching nodes whether or not they have edges. \
Traverse `direction` may be `out` (from `from_class` to `to_class`), `in` (from `to_class` to \
`from_class`), or `both` (validated against the current class).

";

pub(crate) const QUERY_HELP_UNLINKED_INTRO: &str = "\
Intent without traverse (returns nodes with or without edges):

";

/// Top-level subcommands accepted by `priora run` (offline guard for README examples).
pub const SUBCOMMANDS: &[&str] = &[
    "list",
    "check",
    "emit",
    "rebuild",
    "traverse",
    "live",
    "ask",
    "collect-latchbench",
    "collect-evaluations",
    "collect-hardware-validations",
    "ask-evaluations",
    "ask-hardware-validations",
    "live-search",
    "ask-search",
    "bundle",
    "publish-layout",
    "publish-upload-plan",
    "compare",
    "collect-search",
    "preflight",
    "schema",
    "query",
];

pub(crate) const USAGE: &str = "\
priora (provisional CLI name; product name undecided)

Usage: priora [OPTIONS]
       priora list <SNAPSHOT.json>
       priora check <SNAPSHOT.json> <SCHEMA.json>
       priora emit <IN.json> <OUT.json>
       priora rebuild <PINS_DIR> <OUT.json>
       priora traverse <SNAPSHOT.json> <ROBOT_ID>
       priora live <OUT_DIR>
       priora ask <PARQUET_DIR>
       priora collect-latchbench <RECORDS.json> <OUT_DIR>
       priora collect-evaluations <RECORDS.json> <OUT_DIR>
       priora collect-hardware-validations <RECORDS.json> <OUT_DIR>
       priora ask-evaluations <BUNDLE_DIR>
       priora ask-hardware-validations <BUNDLE_DIR>
       priora live-search <OUT_DIR>
       priora ask-search <PARQUET_DIR>
       priora bundle <PARQUET_DIR> <BUNDLE_DIR> <SNAPSHOT_ID>
       priora publish-layout <BUNDLE_DIR> <OUT_DIR>
       priora publish-upload-plan <TREE_DIR>
       priora compare <OLD_BUNDLE> <NEW_BUNDLE>
       priora collect-search <PARQUET_DIR|live> <BUNDLE_DIR> <SNAPSHOT_ID>
       priora preflight <BUNDLE_DIR> <OVERLAY.json>
       priora schema
       priora query <PARQUET_DIR> <INTENT.json>

Commands:
  list <SNAPSHOT.json>                  List nodes, edges, and conflicts from a local snapshot
  check <SNAPSHOT.json> <SCHEMA.json>   Fail unless the snapshot conforms to the schema (exit 2)
  emit <IN.json> <OUT.json>              Write the snapshot JSON back out, byte-identical on every run
  rebuild <PINS_DIR> <OUT.json>          Rebuild the snapshot from a local pins directory,
                                        with no network, byte-identical on every run
  traverse <SNAPSHOT.json> <ROBOT_ID>   List the SimulationAsset/Dataset/Model nodes linked to a
                                        robot id, each connecting edge's asserting_source, and the
                                        unresolved conflicts, on the in-memory Relate engine
  live <OUT_DIR>                        Fetch metadata only, live and unauthenticated, from the
                                        pinned public sources, write OUT_DIR's three Parquet tables,
                                        then print the answer `ask` prints on them
  ask <PARQUET_DIR>                     No network: load the directory's three Parquet tables into
                                        the in-memory Relate engine, answer the committed
                                        Ontographia intents, and print each link's asserting
                                        source and the unresolved conflicts
  collect-latchbench <RECORDS.json> <OUT_DIR>
                                        Collect the recorded LatchBench evaluation tables
  collect-evaluations <RECORDS.json> <OUT_DIR>
                                        Collect every recorded opened evaluation source;
                                        only LatchBench is linked without guessing
  collect-hardware-validations <RECORDS.json> <OUT_DIR>
                                        Collect opened hardware validation sources;
                                        link only when a record asserts model and hardware
  ask-evaluations <BUNDLE_DIR>          Answer the committed simulation evaluation intent
  ask-hardware-validations <BUNDLE_DIR> Answer real-hardware validation and absence intents
  live-search <OUT_DIR>                 Fetch metadata only, live and unauthenticated, per the
                                        named committed public search, widening the pinned
                                        sources' slice, write OUT_DIR's three Parquet tables,
                                        then print the widened answer `ask-search` prints
  ask-search <PARQUET_DIR>              No network: load the directory's three Parquet tables into
                                        the in-memory Relate engine with the recorded conflicts
                                        as Conflict nodes, answer the committed linked and
                                        unlinked-with-conflict intents, and print each link's
                                        asserting source, the unlinked-but-named-SO-101 rows,
                                        and the unresolved conflicts
  bundle <PARQUET_DIR> <BUNDLE_DIR> <SNAPSHOT_ID>
                                        Package recorded tables as a versioned static bundle
  publish-layout <BUNDLE_DIR> <OUT_DIR>  Publish an immutable v1 snapshot and latest pointer;
                                        run `priora publish-layout --help` for the manifest layout
  publish-upload-plan <TREE_DIR>          Print a deterministic dry-run object upload plan;
                                        run `priora publish-upload-plan --help` for plan options
  compare <OLD_BUNDLE> <NEW_BUNDLE>     Compare two static bundles (local directories or
                                        static HTTP URLs) in-process with no query server
  collect-search <PARQUET_DIR|live> <BUNDLE_DIR> <SNAPSHOT_ID>
                                        Emit a versioned static bundle from recorded search tables
                                        or from the committed public search (network)
  preflight <BUNDLE_DIR> <OVERLAY.json>
                                        Join a bundle with a local overlay in-process and print
                                        affected public assets, models, evaluation links, and conflicts
  schema                                Print the committed ontology's node kinds, edge kinds, and
                                        properties as JSON (deterministic; matches schema.json)
  query <PARQUET_DIR> <INTENT.json>     Compile a caller-supplied Intent JSON against the committed
                                        ontology, execute it in-process on Relate over the directory's
                                        Parquet tables, and print JSON rows (each carrying
                                        return as_name keys from the Intent)

Options:
  -h, --help     Print usage and exit
  -V, --version  Print version and exit

";

pub(crate) fn usage_text() -> String {
    format!("{USAGE}{AGENT_PATH}")
}

pub(crate) fn query_help_text() -> String {
    format!(
        "{QUERY_HELP}{FILTER_OPERATORS_HELP}\n\nIntent with traverse (fixtures/live, robot id SO-101):\n\n{}{QUERY_HELP_UNLINKED_INTRO}{}\n",
        QUERY_HELP_INTENT_EXAMPLE,
        crate::embedded::QUERY_HELP_UNLINKED_INTENT_EXAMPLE
    )
}

/// Traverse Intent JSON from `priora query --help` (after the fixed preamble).
pub fn query_help_intent_example_from_help(help: &str) -> Option<&str> {
    let body = help.strip_prefix(QUERY_HELP)?;
    let body = body
        .strip_prefix(FILTER_OPERATORS_HELP)
        .unwrap_or(body)
        .trim_start_matches('\n');
    let intro = "Intent with traverse (fixtures/live, robot id SO-101):";
    let body = body.strip_prefix(intro)?.trim_start();
    let (traverse, _) = body.split_once(QUERY_HELP_UNLINKED_INTRO)?;
    let traverse = traverse.strip_suffix('\n').unwrap_or(traverse);
    if traverse.is_empty() {
        return None;
    }
    Some(traverse)
}

/// Unlinked Intent JSON from `priora query --help`.
pub fn query_help_unlinked_intent_example_from_help(help: &str) -> Option<&str> {
    let body = help.strip_prefix(QUERY_HELP)?;
    let (_, unlinked) = body.split_once(QUERY_HELP_UNLINKED_INTRO)?;
    let unlinked = unlinked.strip_suffix('\n').unwrap_or(unlinked);
    if unlinked.is_empty() {
        return None;
    }
    Some(unlinked)
}

fn help_for(args: &[String]) -> String {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        match args.first().map(String::as_str) {
            Some("schema") => return SCHEMA_HELP.to_owned(),
            Some("publish-layout") => return PUBLISH_LAYOUT_HELP.to_owned(),
            Some("publish-upload-plan") => return PUBLISH_UPLOAD_PLAN_HELP.to_owned(),
            Some("query") => return query_help_text(),
            _ => {}
        }
    }
    usage_text()
}

pub fn run(args: &[String]) -> Result<String, String> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        return Ok(help_for(args));
    }
    if args.iter().any(|arg| arg == "-V" || arg == "--version") {
        return Ok(format!("priora {}\n", env!("CARGO_PKG_VERSION")));
    }
    match args.first().map(String::as_str) {
        None => Ok(usage_text()),
        Some("list") => {
            if args.len() != 2 {
                return Err(format!(
                    "error: 'list' needs exactly one local fixture path\n\n{USAGE}"
                ));
            }
            list_snapshot(&args[1])
        }
        Some("check") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'check' needs exactly two local paths: a snapshot JSON and a schema JSON\n\n{USAGE}"
                ));
            }
            check_snapshot(&args[1], &args[2])
        }
        Some("emit") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'emit' needs exactly two local paths: an input snapshot JSON and an output snapshot JSON\n\n{USAGE}"
                ));
            }
            emit_snapshot(&args[1], &args[2])
        }
        Some("rebuild") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'rebuild' needs exactly two arguments: a local pins directory and an output snapshot JSON\n\n{USAGE}"
                ));
            }
            rebuild_snapshot(&args[1], &args[2])
        }
        Some("traverse") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'traverse' needs exactly two arguments: a local snapshot JSON and a robot id\n\n{USAGE}"
                ));
            }
            traverse_snapshot(&args[1], &args[2])
        }
        Some("live") => {
            if args.len() != 2 {
                return Err(format!(
                    "error: 'live' needs exactly one argument: an output directory\n\n{USAGE}"
                ));
            }
            live_fetch_and_answer(&args[1])
        }
        Some("ask") => {
            if args.len() != 2 {
                return Err(format!(
                    "error: 'ask' needs exactly one argument: a Parquet directory\n\n{USAGE}"
                ));
            }
            ask_parquet_dir(&args[1])
        }
        Some("collect-latchbench") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'collect-latchbench' needs exactly two arguments: a records JSON and an output directory\n\n{USAGE}"
                ));
            }
            collect_latchbench(&args[1], &args[2])
        }
        Some("collect-evaluations") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'collect-evaluations' needs exactly two arguments: a records JSON and an output directory\n\n{USAGE}"
                ));
            }
            collect_evaluations(&args[1], &args[2])
        }
        Some("ask-evaluations") => {
            if args.len() != 2 {
                return Err(format!(
                    "error: 'ask-evaluations' needs exactly one argument: a bundle directory\n\n{USAGE}"
                ));
            }
            ask_evaluations(&args[1])
        }
        Some("collect-hardware-validations") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'collect-hardware-validations' needs exactly two arguments: a records JSON and an output directory\n\n{USAGE}"
                ));
            }
            collect_hardware_validations(&args[1], &args[2])
        }
        Some("ask-hardware-validations") => {
            if args.len() != 2 {
                return Err(format!(
                    "error: 'ask-hardware-validations' needs exactly one argument: a bundle directory\n\n{USAGE}"
                ));
            }
            ask_hardware_validations(&args[1])
        }
        Some("live-search") => {
            if args.len() != 2 {
                return Err(format!(
                    "error: 'live-search' needs exactly one argument: an output directory\n\n{USAGE}"
                ));
            }
            live_search_fetch_and_answer(&args[1])
        }
        Some("ask-search") => {
            if args.len() != 2 {
                return Err(format!(
                    "error: 'ask-search' needs exactly one argument: a Parquet directory\n\n{USAGE}"
                ));
            }
            ask_search_parquet_dir(&args[1])
        }
        Some("bundle") => {
            if args.len() != 4 {
                return Err(format!(
                    "error: 'bundle' needs exactly three arguments: a Parquet directory, a bundle directory, and a snapshot id\n\n{USAGE}"
                ));
            }
            bundle(&args[1], &args[2], &args[3])
        }
        Some("publish-layout") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'publish-layout' needs exactly two arguments: a bundle directory and an output directory\n\n{USAGE}"
                ));
            }
            publish_layout(&args[1], &args[2])
        }
        Some("publish-upload-plan") => publish_upload_plan(args),
        Some("compare") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'compare' needs exactly two arguments: an old bundle directory or HTTP URL and a new bundle directory or HTTP URL\n\n{USAGE}"
                ));
            }
            compare_bundle_sources(&args[1], &args[2])
        }
        Some("collect-search") => collect_search(args),
        Some("preflight") => {
            if args.len() != 3 {
                return Err(format!(
                    "error: 'preflight' needs exactly two arguments: a bundle directory and an overlay JSON file\n\n{USAGE}"
                ));
            }
            preflight_bundle(&args[1], &args[2])
        }
        Some("schema") => {
            if args.len() != 1 {
                return Err(format!(
                    "error: 'schema' takes no arguments\n\n{}",
                    SCHEMA_HELP
                ));
            }
            print_committed_lineage_schema()
        }
        Some("query") => {
            let explain = args.iter().any(|arg| arg == "--explain");
            let positionals: Vec<&String> = args
                .iter()
                .skip(1)
                .filter(|arg| arg.as_str() != "--explain")
                .collect();
            if positionals.len() != 2 {
                return Err(format!(
                    "error: 'query' needs a Parquet directory and an intent JSON file \
                     (use priora query --explain to print compiled Cypher without executing)\n\n{}",
                    query_help_text()
                ));
            }
            if explain {
                explain_parquet_dir(positionals[0], positionals[1])
            } else {
                query_parquet_dir(positionals[0], positionals[1])
            }
        }
        Some(other) => Err(format!("error: unexpected argument '{other}'\n\n{USAGE}")),
    }
}
