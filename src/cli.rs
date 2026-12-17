use crate::ask::ask_parquet_dir_for_robot;
use crate::ask_search::ask_search_parquet_dir_for_robot;
use crate::bundle::bundle;
use crate::collect_search::collect_search;
use crate::compare::CompareFormat;
use crate::evaluations::{
    ask_evaluations, ask_evaluations_report, collect_evaluations, collect_latchbench,
};
use crate::export_metadata::{export_metadata, MetadataFormat};
use crate::hardware_validations::{ask_hardware_validations, collect_hardware_validations};
use crate::http_bundle::compare_bundle_sources;
use crate::intent_compile::FILTER_OPERATORS_HELP;
use crate::live::live_fetch_and_answer;
use crate::preflight::{preflight_bundle_with_options, PreflightFormat};
use crate::publish_layout::publish_layout;
use crate::publish_upload_plan::publish_upload_plan;
use crate::published::{ask_search_published, published_snapshot_dir, PublishedOptions};
use crate::query::{explain_parquet_dir_for_robot, query_parquet_dir_for_robot};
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
`claim_evidence_kinds`, `conflict_resolution_rules`, `query_row_reserved_keys`, \
`diff_summary` (the shared compare/preflight JSON fields), `overlay_conditions` (the optional \
conditions object of a priora-local-overlay: premises, alias and candidate rules, and the \
unasserted premises that are always unconfirmed), and `property_notes` (`license` is \
normalised to SPDX; raw upstream values stay in `license_raw`).

Use this before writing Intent JSON for `priora query`. \
Filter operators for Intent filters: eq, neq, lt, lte, gt, gte, in, contains (string comparisons are case-sensitive; contains is a substring match). \
Traverse directions: out (from_class to to_class), in (to_class to from_class), both.
";

pub(crate) const PREFLIGHT_HELP: &str = "\
priora preflight — join a bundle with a local overlay and print the join report

Usage: priora preflight [--robot <ROBOT_ID>] [--runtime-json] <BUNDLE_DIR> <OVERLAY.json>

Reads BUNDLE_DIR's three Parquet tables and the overlay JSON in-process, with no network \
and nothing written. The overlay format is priora-local-overlay format_version 1, whose \
required pin names an asset, a 40-hex commit, and an https source_url. Pin-only overlays keep \
the exact behaviour and bytes they have today.

The overlay may also state an optional conditions object of local scene premises:
  fps             a JSON number.
  camera_keys     an array of strings.
  action_names    an array of strings.
  state_names     an array of strings.
  aliases         an object mapping a local name to the published name it means.
  units, camera_extrinsics, joint_ranges, frames
                   premises a user may state (a string or a number each) that no recorded \
info.json asserts; priora always reports them as unconfirmed with a reason.

When conditions are present, preflight appends one deterministic section after the existing \
report: per dataset in the bundle that carries ingested info.json properties (sorted by id), \
per stated premise in the fixed order fps, camera_keys, action_names, state_names, then \
units, camera_extrinsics, joint_ranges, frames, one row of matched, mismatched, or \
unconfirmed. Each row carries the asserting source (the dataset's recorded info_json_url, \
the public source the premise was checked against, with a reason whenever that source \
asserts nothing for the premise) and the overlay id local:<overlay_id>.

Matching rules, also described by `priora schema`:
  - A name matches only on exact string equality, or exact equality after applying the \
explicit alias map. Never substring, prefix, case-folding, or fuzzy matching.
  - A list premise (camera_keys, action_names, state_names) is matched only when the \
local names and the published names are the same set after that mapping: no extra \
published name, no two local names matched to one published name, no partial local \
list, and an empty local list matches only an empty published list.
  - Near-miss rule: a published name equal to a local name after keeping only ASCII letters \
and digits and lowercasing them (case and punctuation differences) is a near miss, printed as \
a candidate line under an unconfirmed row, never matched.
  - fps compares through the ingested typed numeric column (fps_typed), so 30 and 30.0 are \
equal and a different number is mismatched; the raw source text stays in fps.
  - A premise no recorded info.json asserts is unconfirmed with a reason, never matched.

The overlay may also state an optional runtime object of local runtime versions, each a \
non-empty string, plus an optional aliases object mapping a local version string to the public \
version string it means. Only two public properties are compared, each as one whole string:
  codebase_version     against every Dataset that stores it (and the pinned Dataset); \
asserting_source is the dataset's info_json_url.
  environment_version  against every SimulationEvaluation that stores it; asserting_source \
is the evaluation's source_url.
Any other runtime key (for example a bare simulator version such as isaac_sim) names a \
property no public source stores and is always unconfirmed, never matched. A row is matched \
only on exact string equality or exact equality after the alias map; otherwise it is \
mismatched. A missing public value is unconfirmed with no asserting_source. There is no \
substring, prefix, range, case-folding, or component matching, and priora never inspects the \
local machine. The runtime section prints after everything else, per node (Dataset, then \
SimulationEvaluation, each sorted by id) with a summary, any unresolved conflict ids on that \
node, and one row per premise: status, local, public (when present), alias (when used), \
reason (when unconfirmed), asserting_source (when the public value exists), and overlay. \
--runtime-json prints only that report as one JSON object (format priora-runtime-preflight, \
summary, rows with node {id, kind}, premise, status, local, public, alias, asserting_source, \
reason, unresolved_conflict_ids; absent fields are omitted) and needs a runtime object.

Invalid overlay JSON, an unknown overlay or conditions field, or a wrong-typed conditions or \
runtime value is an error that exits 2 with nothing printed on stdout.
";

pub(crate) const COMPARE_HELP: &str = "\
priora compare — compare two static bundles

Usage: priora compare [--format json|text] <OLD_BUNDLE> <NEW_BUNDLE>
       priora compare <OLD_BUNDLE> <NEW_BUNDLE> [--format json|text]

Both bundle arguments may be local directories or static HTTP URLs. `--format=json` and \
`--format=text` are also accepted. The default is `text`, which prints the existing linked \
assets, models, and conflicts sections unchanged.

`--format json` prints a raw two-bundle edges-table diff, not a wrapper around those text \
sections. It has exactly three lists:
  added_edges: raw edges or asserting sources present only in the new bundle. Fields are \
`from`, `to`, `relation`, and `asserting_source`. When an edge is in both bundles but its \
single asserting source changed, its added item also has `old_asserting_source` and it is \
not listed as removed.
  removed_edges: raw edges or asserting sources present only in the old bundle, with fields \
`from`, `to`, `relation`, and the old `asserting_source`.
  new_or_changed_conflicts: unresolved conflicts introduced in the new bundle or whose claim \
set or status changed. Each item has `id`, `subject`, and `claims`; each claim has `value` \
and `asserting_source` (the conflicts table's `claim_source_url`). Conflicts resolved by the \
evidence-kind rule are omitted. All lists and claims are deterministically sorted.

The same three-list shape is what `preflight --format json` will reuse. For preflight, the \
in-memory join and default text stay additive, while the preflight JSON summary reports \
replacement impact (what would be gained and lost if the pin replaced the public asset).
";

pub(crate) const PUBLISH_LAYOUT_HELP: &str = "\
priora publish-layout — write an immutable, checksummed snapshot upload tree

Usage: priora publish-layout <BUNDLE_DIR> <OUT_DIR>

Checks BUNDLE_DIR against the allow-list in ontology/publish-allowlist.json and validates it \
with the local bundle reader before writing only beneath OUT_DIR/v1, with no network access. \
Publish-layout refuses tables, columns or values outside the allow-list; `uses` and `describes` \
edges must be backed by a declared or stated claim, never a name match alone. Every string value \
is length-bounded in characters: only ids, relationships, source URLs and short values are \
published, never upstream document bodies. The three required Parquet tables and optional \
skipped.parquet are copied byte-for-byte to v1/snapshots/<snapshot_id>/ beside manifest.json. \
When present, skipped.parquet is allow-listed and included in both manifests; `ask-search` then \
appends a `Skipped during collection` section of ids and fixed reason codes. A deterministic \
priora-search-index version 1 table is built beside them as search-index.parquet. The snapshot \
manifest has format \
priora-snapshot and records data_format_major, snapshot_id, schema_version, \
min_priora_version, and each file's row count and sha256; the index entry also carries its format \
and index_format_version.

v1/latest/manifest.json is a priora-snapshot-pointer manifest with the same compatibility \
fields, a relative snapshot_path (snapshots/<snapshot_id>), and sha256 values for the snapshot \
manifest and all published tables, including skipped.parquet when present, and the index (whose \
format and version it also lists). It is replaced by a temporary-file rename after the snapshot is \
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
manifest.json, plus optional skipped.parquet when listed in the snapshot manifest and \
search-index.parquet when present. The skipped sidecar is what lets a cached `ask-search` append \
`Skipped during collection`. Hidden .tmp- staging directories are ignored.

--key-prefix <PREFIX> prepends PREFIX/ to every destination key while source stays tree-relative. \
Prefixes have no leading slash and no empty, '.' or '..' components. Without it, key equals source.
--freeze-major <N> omits major v<N>, including its snapshots and latest pointer. Repeat the flag \
to freeze several majors. N contains digits only, without a v prefix. Freezing every major is an error.
Flags may appear before or after TREE_DIR and may be combined.

A tree with both v1/ and v2/ dual-writes both majors unless a major is frozen. This supports a \
breaking-major transition without moving a frozen major's latest pointer. Invalid trees, flags, \
checksums, and argument counts exit 2 without printing a plan.
";

pub(crate) const ASK_EVALUATIONS_HELP: &str = "\
priora ask-evaluations — answer recorded simulation evaluations from an evaluation bundle

Usage: priora ask-evaluations <BUNDLE_DIR>
       priora ask-evaluations --json --model <MODEL_ID> --robot <ROBOT_ID> <BUNDLE_DIR>

Reads an evaluation bundle produced by `collect-evaluations` or `collect-latchbench` with no \
network access and without rerunning benchmarks. A search-only bundle (no SimulationEvaluation \
or OpenedEvaluationSource nodes) fails closed with exit 2 rather than reporting empty evidence.

With no flags, prints the existing text report for linked evaluations and unlinked opened \
evaluation sources.

With `--json`, both `--model <MODEL_ID>` and `--robot <ROBOT_ID>` are required (`--model=<ID>` \
and `--robot=<ID>` are also accepted; flags may appear before or after BUNDLE_DIR). Prints one \
deterministic JSON object (format `priora-evaluation-evidence`, format_version `1`):
  format, format_version, snapshot_id, model, robot
  linked_evaluations: array of evaluations linked to the named model and robot, each with \
`model`, `evaluation`, `environment`, `model_version`, `environment_version`, `license` (when \
recorded), `metric`, `seed_absent`, `seed` (only when a string was recorded), `score_absent`, \
`score` (only when a string was recorded), and `asserting_source`.
  unlinked_sources: robot-scoped array of unlinked opened evaluation sources in the bundle (not \
attributed to the named model), each with `id`, `source_url`, and `missing_required_field`.

Exit codes: 0 for a valid evaluation bundle and known model/robot pair (including when \
`linked_evaluations` is empty and `unlinked_sources` is non-empty); 2 for invalid arguments, \
non-evaluation bundles, or an unknown model or robot id.
";

pub(crate) const ASK_SEARCH_HELP: &str = "\
priora ask-search — answer the widened search on local tables or a published snapshot

Usage: priora ask-search [--robot <ROBOT_ID>] <PARQUET_DIR>
       priora ask-search [--offline] [--base-url URL] [--cache-dir DIR] [--robot <ROBOT_ID>]

The positional form reads only the local nodes.parquet, edges.parquet, and conflicts.parquet; a \
stray search-index.parquet is ignored. With no positional, resolve and verify the latest published \
snapshot exactly like published `query`. --base-url overrides PRIORA_SNAPSHOT_BASE_URL (default \
https://snapshots.edgesentry.io), and --cache-dir overrides PRIORA_CACHE_DIR. --offline uses \
only the verified cache. Published options cannot be combined with PARQUET_DIR.

When the latest pointer lists a compatible search-index.parquet, fetch it if needed, verify its \
sha256 and snapshot-manifest metadata, cache it atomically, and render the same answer without \
loading the graph. A missing index uses the three tables silently; an unusable index prints one \
notice and falls back to them. The index has one row per node, except a node appearing in multiple \
answer entries has one row per entry (for example, a model derived from two linked datasets). An \
optional skipped.parquet in the snapshot still appends the `Skipped during collection` section.
";

pub(crate) const QUERY_HELP: &str = "\
priora query — compile a caller Intent and print JSON rows

Usage: priora query [--robot <ROBOT_ID>] <PARQUET_DIR> <INTENT.json>
       priora query [--robot <ROBOT_ID>] --explain <PARQUET_DIR> <INTENT.json>
       priora query [--robot <ROBOT_ID>] [--offline] [--base-url URL] [--cache-dir DIR] [--explain] <INTENT.json>

With two positionals, query a local bundle directory (including a `live-search` output \
directory) without network access. With one positional, fetch and verify the latest published \
data-format-major-1 snapshot, cache it, and query it; an online failure falls back to a verified \
cache. --offline makes no network request and requires a usable cache. --base-url overrides \
PRIORA_SNAPSHOT_BASE_URL (default https://snapshots.edgesentry.io). --cache-dir overrides \
PRIORA_CACHE_DIR, then \
$XDG_CACHE_HOME/priora, then $HOME/.cache/priora. --explain compiles without reading tables or \
fetching. The published options cannot be used with the two-positional local form.

Workflow: open a bundle directory, run `priora schema`, write Intent JSON, then run this command. \
Return keys use each return field's `as_name` (including relationship properties such as \
asserting_source when bound as `source`). Every row includes reserved key `unresolved_conflict_ids`, \
an array of unresolved conflict ids; that name cannot be used as a return `as_name`. `traverse` is \
optional and may list several hops; `order_by` is optional and its `alias` must name a projected \
`as_name` or a bound pattern alias. \
An Intent without `traverse` is valid and returns matching nodes whether or not they have edges. \
Traverse `direction` may be `out` (from `from_class` to `to_class`), `in` (from `to_class` to \
`from_class`), or `both` (validated against the current class).

";

pub(crate) const QUERY_HELP_UNLINKED_INTRO: &str = "\
Intent without traverse (returns nodes with or without edges):

";

pub(crate) const EXPORT_METADATA_HELP: &str = "\
priora export-metadata — export snapshot metadata as DCAT, Croissant JSON-LD, or PROV-O

Usage: priora export-metadata --format <dcat|croissant|prov> <BUNDLE_DIR> [--out <FILE>] [--base-url <URL>]

Reads BUNDLE_DIR locally with no network access and emits deterministic metadata using the \
vocabulary mappings declared in ontology/lineage.linkml.yaml:
  dcat       W3C DCAT (dcat:Catalog, dcat:Dataset, dcat:Distribution) in Turtle
  croissant  MLCommons Croissant 1.0 JSON-LD describing the snapshot's Parquet tables
  prov       W3C PROV-O (prov:Entity, prov:Activity, prov:wasDerivedFrom, prov:wasGeneratedBy, prov:used) in Turtle

When --out <FILE> is omitted, writes the export to stdout. When --base-url <URL> is given for DCAT, \
emits snapshot-level dcat:accessURL entries under that base URL. Flags may appear before or after BUNDLE_DIR.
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
    "export-metadata",
    "snapshot-stats",
    "demo-check",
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
       priora ask-evaluations [--json --model <MODEL_ID> --robot <ROBOT_ID>] <BUNDLE_DIR>
       priora ask-hardware-validations <BUNDLE_DIR>
       priora live-search <OUT_DIR>
       priora ask-search <PARQUET_DIR>
       priora ask-search [--offline] [--base-url URL] [--cache-dir DIR]
       priora bundle <PARQUET_DIR> <BUNDLE_DIR> <SNAPSHOT_ID>
       priora publish-layout <BUNDLE_DIR> <OUT_DIR>
       priora publish-upload-plan <TREE_DIR>
       priora compare [--format json|text] <OLD_BUNDLE> <NEW_BUNDLE>
       priora collect-search <PARQUET_DIR|live|scheduled> <BUNDLE_DIR> <SNAPSHOT_ID> [--definition <PATH>]
       priora preflight [--runtime-json] <BUNDLE_DIR> <OVERLAY.json>
       priora schema
       priora query <PARQUET_DIR> <INTENT.json>
       priora query [--offline] [--base-url URL] [--cache-dir DIR] [--explain] <INTENT.json>
       priora export-metadata --format <dcat|croissant|prov> <BUNDLE_DIR> [--out <FILE>]
       priora snapshot-stats <BUNDLE_DIR> [--require-large]
       priora demo-check <BUNDLE_DIR> [DEMO_INTENT_DIR]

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
  ask-evaluations [--json --model <MODEL_ID> --robot <ROBOT_ID>] <BUNDLE_DIR>
                                        Answer recorded simulation evaluations (see ask-evaluations --help)
  ask-hardware-validations <BUNDLE_DIR> Answer real-hardware validation and absence intents
  live-search <OUT_DIR>                 Fetch metadata only, live and unauthenticated, per the
                                        named committed public search, widening the pinned
                                        sources' slice, write OUT_DIR's three Parquet tables and
                                        optional skipped.parquet, then print the answer `ask-search`
                                        prints, including `Skipped during collection` when skips exist
  ask-search <PARQUET_DIR>              No network: load the directory's three Parquet tables and
                                        optional skipped.parquet; append `Skipped during collection`
                                        with sorted ids and fixed reason codes when skips exist. Load
                                        the tables into the in-memory Relate engine with the recorded conflicts
                                        as Conflict nodes, answer the committed linked and
                                        unlinked-with-conflict intents, and print each link's
                                        asserting source, the unlinked-but-named-SO-101 rows,
                                        and the unresolved conflicts; with no positional, answer
                                        from the verified published snapshot (see ask-search --help)
  bundle <PARQUET_DIR> <BUNDLE_DIR> <SNAPSHOT_ID>
                                        Package recorded tables as a versioned static bundle
  publish-layout <BUNDLE_DIR> <OUT_DIR>  Publish an immutable v1 snapshot and latest pointer;
                                        run `priora publish-layout --help` for the manifest layout
  publish-upload-plan <TREE_DIR>          Print a deterministic dry-run object upload plan;
                                        run `priora publish-upload-plan --help` for plan options
  compare [--format json|text] <OLD_BUNDLE> <NEW_BUNDLE>
                                        Compare two static bundles (local directories or
                                        static HTTP URLs) in-process with no query server
  collect-search <PARQUET_DIR|live|scheduled> <BUNDLE_DIR> <SNAPSHOT_ID> [--definition <PATH>]
                                        Emit a versioned static bundle from recorded tables or live search;
                                        scheduled runs searches/so101-scheduled.json with PRIORA_GITHUB_TOKEN and a 950-request, 15-minute budget;
                                        --definition <PATH> selects another validated scheduled search definition
  preflight <BUNDLE_DIR> <OVERLAY.json>
                                        Join a bundle with a local overlay in-process and print
                                        affected public assets, models, evaluation links, and
                                        conflicts; when the overlay states scene conditions
                                        (fps, camera keys, action and state names), append a
                                        per-dataset matched / mismatched / unconfirmed report
                                        (run `priora preflight --help` for the overlay format)
  schema                                Print the committed ontology's node kinds, edge kinds, and
                                        properties as JSON (deterministic; matches schema.json)
  query <PARQUET_DIR> <INTENT.json>     Compile a caller-supplied Intent JSON against the committed
                                        ontology, execute it in-process on Relate over local Parquet
                                        tables, or use one INTENT.json to query the cached latest
                                        published snapshot (see `priora query --help`)
  export-metadata --format <dcat|croissant|prov> <BUNDLE_DIR> [--out <FILE>]
                                        Export snapshot metadata as W3C DCAT Turtle, MLCommons
                                        Croissant JSON-LD, or W3C PROV-O Turtle using the mappings
                                        declared in ontology/lineage.linkml.yaml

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
            Some("compare") => return COMPARE_HELP.to_owned(),
            Some("preflight") => return PREFLIGHT_HELP.to_owned(),
            Some("publish-layout") => return PUBLISH_LAYOUT_HELP.to_owned(),
            Some("publish-upload-plan") => return PUBLISH_UPLOAD_PLAN_HELP.to_owned(),
            Some("query") => return query_help_text(),
            Some("ask-evaluations") => return ASK_EVALUATIONS_HELP.to_owned(),
            Some("ask-search") => return ASK_SEARCH_HELP.to_owned(),
            Some("export-metadata") => return EXPORT_METADATA_HELP.to_owned(),
            _ => {}
        }
    }
    usage_text()
}

fn set_robot_option<'a>(
    slot: &mut Option<&'a str>,
    value: &'a str,
    help: &str,
) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!(
            "error: '--robot' value must not be empty\n\n{help}"
        ));
    }
    if slot.replace(value).is_some() {
        return Err(format!("error: duplicate '--robot' option\n\n{help}"));
    }
    Ok(())
}

fn run_query(args: &[String]) -> Result<String, String> {
    let mut explain = false;
    let mut offline = false;
    let mut base_url = None;
    let mut cache_dir = None;
    let mut robot_id = None;
    let mut published_option = false;
    let mut positionals = Vec::new();
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--explain" => explain = true,
            "--offline" => {
                offline = true;
                published_option = true;
            }
            "--robot" => {
                index += 1;
                let value = args.get(index).ok_or_else(|| {
                    format!("error: '--robot' needs a value\n\n{}", query_help_text())
                })?;
                set_robot_option(&mut robot_id, value.as_str(), &query_help_text())?;
            }
            arg if arg.starts_with("--robot=") => {
                let value = &arg["--robot=".len()..];
                set_robot_option(&mut robot_id, value, &query_help_text())?;
            }
            "--base-url" | "--cache-dir" => {
                let option = args[index].as_str();
                index += 1;
                let value = args.get(index).ok_or_else(|| {
                    format!("error: '{option}' needs a value\n\n{}", query_help_text())
                })?;
                published_option = true;
                if option == "--base-url" {
                    base_url = Some(value.as_str());
                } else {
                    cache_dir = Some(value.as_str());
                }
            }
            option if option.starts_with('-') => {
                return Err(format!(
                    "error: unexpected query option '{option}'\n\n{}",
                    query_help_text()
                ));
            }
            _ => positionals.push(args[index].as_str()),
        }
        index += 1;
    }

    match positionals.as_slice() {
        [intent] => {
            if explain {
                return explain_parquet_dir_for_robot("", intent, robot_id);
            }
            let dir = published_snapshot_dir(PublishedOptions {
                offline,
                base_url,
                cache_dir,
            })?;
            query_parquet_dir_for_robot(&dir.to_string_lossy(), intent, robot_id)
        }
        [dir, intent] => {
            if published_option {
                return Err(
                    "error: --offline, --base-url and --cache-dir require exactly one INTENT.json; the two-positional query is local-only\n"
                        .to_owned(),
                );
            }
            if explain {
                explain_parquet_dir_for_robot(dir, intent, robot_id)
            } else {
                query_parquet_dir_for_robot(dir, intent, robot_id)
            }
        }
        _ => Err(format!(
            "error: 'query' needs a Parquet directory and an intent JSON file for a local query, or exactly one intent JSON file for a published query\n\n{}",
            query_help_text()
        )),
    }
}

fn run_ask_evaluations(args: &[String]) -> Result<String, String> {
    let mut json = false;
    let mut model: Option<&str> = None;
    let mut robot: Option<&str> = None;
    let mut positionals = Vec::new();
    let mut index = 1;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--json" {
            json = true;
            index += 1;
        } else if arg == "--model" || arg == "--robot" {
            let value = args
                .get(index + 1)
                .ok_or_else(|| format!("error: '{arg}' needs a value\n\n{ASK_EVALUATIONS_HELP}"))?;
            if value.is_empty() {
                return Err(format!(
                    "error: '{arg}' value must not be empty\n\n{ASK_EVALUATIONS_HELP}"
                ));
            }
            let slot = if arg == "--model" {
                &mut model
            } else {
                &mut robot
            };
            if slot.replace(value.as_str()).is_some() {
                return Err(format!(
                    "error: duplicate '{arg}' option\n\n{ASK_EVALUATIONS_HELP}"
                ));
            }
            index += 2;
        } else if let Some(value) = arg.strip_prefix("--model=") {
            if value.is_empty() {
                return Err(format!(
                    "error: '--model' value must not be empty\n\n{ASK_EVALUATIONS_HELP}"
                ));
            }
            if model.replace(value).is_some() {
                return Err(format!(
                    "error: duplicate '--model' option\n\n{ASK_EVALUATIONS_HELP}"
                ));
            }
            index += 1;
        } else if let Some(value) = arg.strip_prefix("--robot=") {
            if value.is_empty() {
                return Err(format!(
                    "error: '--robot' value must not be empty\n\n{ASK_EVALUATIONS_HELP}"
                ));
            }
            if robot.replace(value).is_some() {
                return Err(format!(
                    "error: duplicate '--robot' option\n\n{ASK_EVALUATIONS_HELP}"
                ));
            }
            index += 1;
        } else if arg.starts_with('-') {
            return Err(format!(
                "error: unexpected ask-evaluations option '{arg}'\n\n{ASK_EVALUATIONS_HELP}"
            ));
        } else {
            positionals.push(arg);
            index += 1;
        }
    }

    let [bundle_dir] = positionals.as_slice() else {
        return Err(format!(
            "error: 'ask-evaluations' needs exactly one argument: a bundle directory\n\n{ASK_EVALUATIONS_HELP}"
        ));
    };

    if json {
        let model_id = model.ok_or_else(|| {
            format!(
                "error: 'ask-evaluations --json' requires '--model <MODEL_ID>' and '--robot <ROBOT_ID>'\n\n{ASK_EVALUATIONS_HELP}"
            )
        })?;
        let robot_id = robot.ok_or_else(|| {
            format!(
                "error: 'ask-evaluations --json' requires '--model <MODEL_ID>' and '--robot <ROBOT_ID>'\n\n{ASK_EVALUATIONS_HELP}"
            )
        })?;
        ask_evaluations_report(bundle_dir, model_id, robot_id)
    } else if model.is_some() || robot.is_some() {
        Err(format!(
            "error: '--model' and '--robot' require '--json'\n\n{ASK_EVALUATIONS_HELP}"
        ))
    } else {
        ask_evaluations(bundle_dir)
    }
}

fn run_ask(args: &[String]) -> Result<String, String> {
    let mut robot_id = None;
    let mut positionals = Vec::new();
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--robot" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| format!("error: '--robot' needs a value\n\n{USAGE}"))?;
                set_robot_option(&mut robot_id, value.as_str(), USAGE)?;
            }
            arg if arg.starts_with("--robot=") => {
                let value = &arg["--robot=".len()..];
                set_robot_option(&mut robot_id, value, USAGE)?;
            }
            option if option.starts_with('-') => {
                return Err(format!(
                    "error: unexpected ask option '{option}'\n\n{USAGE}"
                ));
            }
            _ => positionals.push(args[index].as_str()),
        }
        index += 1;
    }
    let [dir] = positionals.as_slice() else {
        return Err(format!(
            "error: 'ask' needs exactly one argument: a Parquet directory\n\n{USAGE}"
        ));
    };
    ask_parquet_dir_for_robot(dir, robot_id)
}

fn run_ask_search(args: &[String]) -> Result<String, String> {
    let mut offline = false;
    let mut base_url = None;
    let mut cache_dir = None;
    let mut robot_id = None;
    let mut published_option = false;
    let mut positionals = Vec::new();
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--offline" => {
                offline = true;
                published_option = true;
            }
            "--robot" => {
                index += 1;
                let value = args.get(index).ok_or_else(|| {
                    format!("error: '--robot' needs a value\n\n{ASK_SEARCH_HELP}")
                })?;
                set_robot_option(&mut robot_id, value.as_str(), ASK_SEARCH_HELP)?;
            }
            arg if arg.starts_with("--robot=") => {
                let value = &arg["--robot=".len()..];
                set_robot_option(&mut robot_id, value, ASK_SEARCH_HELP)?;
            }
            "--base-url" | "--cache-dir" => {
                let option = args[index].as_str();
                index += 1;
                let value = args.get(index).ok_or_else(|| {
                    format!("error: '{option}' needs a value\n\n{ASK_SEARCH_HELP}")
                })?;
                published_option = true;
                if option == "--base-url" {
                    base_url = Some(value.as_str());
                } else {
                    cache_dir = Some(value.as_str());
                }
            }
            option if option.starts_with('-') => {
                return Err(format!(
                    "error: unexpected ask-search option '{option}'\n\n{ASK_SEARCH_HELP}"
                ));
            }
            _ => positionals.push(args[index].as_str()),
        }
        index += 1;
    }
    match positionals.as_slice() {
        [] => {
            let options = PublishedOptions {
                offline,
                base_url,
                cache_dir,
            };
            if robot_id.is_some() {
                let dir = published_snapshot_dir(options)?;
                ask_search_parquet_dir_for_robot(&dir.to_string_lossy(), robot_id)
            } else {
                ask_search_published(options)
            }
        }
        [_] if published_option => Err(
            "error: --offline, --base-url and --cache-dir cannot be used with a positional Parquet directory; the one-positional ask-search is local-only\n"
                .to_owned(),
        ),
        [dir] => ask_search_parquet_dir_for_robot(dir, robot_id),
        _ => Err(format!(
            "error: 'ask-search' needs exactly one argument for the local form, or no positional for a published search\n\n{ASK_SEARCH_HELP}"
        )),
    }
}

fn compare_format(value: &str) -> Result<CompareFormat, String> {
    match value {
        "json" => Ok(CompareFormat::Json),
        "text" => Ok(CompareFormat::Text),
        _ => Err(format!(
            "error: unknown compare --format '{value}'; allowed values are 'json' and 'text'\n"
        )),
    }
}

fn run_preflight(args: &[String]) -> Result<String, String> {
    let mut format = PreflightFormat::Text;
    let mut robot_id = None;
    let mut paths = Vec::new();
    let mut index = 1;
    while index < args.len() {
        let argument = args[index].as_str();
        if argument == "--runtime-json" {
            format = PreflightFormat::RuntimeJson;
            index += 1;
        } else if argument == "--robot" {
            let value = args
                .get(index + 1)
                .ok_or_else(|| format!("error: '--robot' needs a value\n\n{PREFLIGHT_HELP}"))?;
            set_robot_option(&mut robot_id, value.as_str(), PREFLIGHT_HELP)?;
            index += 2;
        } else if let Some(value) = argument.strip_prefix("--robot=") {
            set_robot_option(&mut robot_id, value, PREFLIGHT_HELP)?;
            index += 1;
        } else {
            paths.push(argument);
            index += 1;
        }
    }
    if paths.len() != 2 {
        return Err(format!(
            "error: 'preflight' needs exactly two arguments: a bundle directory and an overlay JSON file\n\n{USAGE}"
        ));
    }
    preflight_bundle_with_options(paths[0], paths[1], format, robot_id)
}

fn run_compare(args: &[String]) -> Result<String, String> {
    let mut format = CompareFormat::Text;
    let mut sources = Vec::new();
    let mut index = 1;
    while index < args.len() {
        let argument = &args[index];
        if argument == "--format" {
            let value = args.get(index + 1).ok_or_else(|| {
                "error: compare --format needs a value; allowed values are 'json' and 'text'\n"
                    .to_owned()
            })?;
            format = compare_format(value)?;
            index += 2;
        } else if let Some(value) = argument.strip_prefix("--format=") {
            format = compare_format(value)?;
            index += 1;
        } else {
            sources.push(argument);
            index += 1;
        }
    }
    if sources.len() != 2 {
        return Err(format!(
            "error: 'compare' needs exactly two arguments: an old bundle directory or HTTP URL and a new bundle directory or HTTP URL\n\n{USAGE}"
        ));
    }
    compare_bundle_sources(sources[0], sources[1], format)
}

fn run_export_metadata(args: &[String]) -> Result<String, String> {
    let mut format: Option<MetadataFormat> = None;
    let mut out_path: Option<&str> = None;
    let mut base_url: Option<&str> = None;
    let mut bundles: Vec<&str> = Vec::new();
    let mut index = 1;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--format" {
            let value = args.get(index + 1).ok_or_else(|| {
                format!("error: '--format' needs a value\n\n{EXPORT_METADATA_HELP}")
            })?;
            if format.replace(MetadataFormat::parse(value)?).is_some() {
                return Err(format!(
                    "error: duplicate '--format' option\n\n{EXPORT_METADATA_HELP}"
                ));
            }
            index += 2;
        } else if let Some(value) = arg.strip_prefix("--format=") {
            if format.replace(MetadataFormat::parse(value)?).is_some() {
                return Err(format!(
                    "error: duplicate '--format' option\n\n{EXPORT_METADATA_HELP}"
                ));
            }
            index += 1;
        } else if arg == "--out" {
            let value = args.get(index + 1).ok_or_else(|| {
                format!("error: '--out' needs a file path\n\n{EXPORT_METADATA_HELP}")
            })?;
            if out_path.replace(value.as_str()).is_some() {
                return Err(format!(
                    "error: duplicate '--out' option\n\n{EXPORT_METADATA_HELP}"
                ));
            }
            index += 2;
        } else if let Some(value) = arg.strip_prefix("--out=") {
            if out_path.replace(value).is_some() {
                return Err(format!(
                    "error: duplicate '--out' option\n\n{EXPORT_METADATA_HELP}"
                ));
            }
            index += 1;
        } else if arg == "--base-url" {
            let value = args.get(index + 1).ok_or_else(|| {
                format!("error: '--base-url' needs a URL\n\n{EXPORT_METADATA_HELP}")
            })?;
            if base_url.replace(value.as_str()).is_some() {
                return Err(format!(
                    "error: duplicate '--base-url' option\n\n{EXPORT_METADATA_HELP}"
                ));
            }
            index += 2;
        } else if let Some(value) = arg.strip_prefix("--base-url=") {
            if base_url.replace(value).is_some() {
                return Err(format!(
                    "error: duplicate '--base-url' option\n\n{EXPORT_METADATA_HELP}"
                ));
            }
            index += 1;
        } else if arg.starts_with('-') {
            return Err(format!(
                "error: unknown option '{arg}'\n\n{EXPORT_METADATA_HELP}"
            ));
        } else {
            bundles.push(arg);
            index += 1;
        }
    }
    let Some(format) = format else {
        return Err(format!(
            "error: 'export-metadata' requires '--format <dcat|croissant|prov>'\n\n{EXPORT_METADATA_HELP}"
        ));
    };
    if bundles.len() != 1 {
        return Err(format!(
            "error: 'export-metadata' needs exactly one bundle directory\n\n{EXPORT_METADATA_HELP}"
        ));
    }
    export_metadata(bundles[0], format, out_path, base_url)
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
        Some("ask") => run_ask(args),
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
        Some("ask-evaluations") => run_ask_evaluations(args),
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
        Some("ask-search") => run_ask_search(args),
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
        Some("compare") => run_compare(args),
        Some("collect-search") => collect_search(args),
        Some("preflight") => run_preflight(args),
        Some("schema") => {
            if args.len() != 1 {
                return Err(format!(
                    "error: 'schema' takes no arguments\n\n{}",
                    SCHEMA_HELP
                ));
            }
            print_committed_lineage_schema()
        }
        Some("query") => run_query(args),
        Some("export-metadata") => run_export_metadata(args),
        Some("snapshot-stats") => crate::snapshot_stats::snapshot_stats_cli(args),
        Some("demo-check") => crate::demo_check::demo_check_cli(args),
        Some(other) => Err(format!("error: unexpected argument '{other}'\n\n{USAGE}")),
    }
}
