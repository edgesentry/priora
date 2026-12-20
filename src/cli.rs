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

mod help {
    include!("cli/help.txt");
}

pub(crate) use help::{
    AGENT_PATH, ASK_EVALUATIONS_HELP, ASK_SEARCH_HELP, COMPARE_HELP, EXPORT_METADATA_HELP,
    PREFLIGHT_HELP, PUBLISH_LAYOUT_HELP, PUBLISH_UPLOAD_PLAN_HELP, QUERY_HELP,
    QUERY_HELP_UNLINKED_INTRO, SCHEMA_HELP, USAGE,
};
pub use help::{QUERY_HELP_INTENT_EXAMPLE, SUBCOMMANDS};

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

fn preflight_format(value: &str) -> Result<PreflightFormat, String> {
    match value {
        "json" => Ok(PreflightFormat::Json),
        "text" => Ok(PreflightFormat::Text),
        _ => Err(format!(
            "error: unknown preflight --format '{value}'; allowed values are 'json' and 'text'\n"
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
        } else if argument == "--format" {
            let value = args.get(index + 1).ok_or_else(|| {
                "error: preflight --format needs a value; allowed values are 'json' and 'text'\n"
                    .to_owned()
            })?;
            format = preflight_format(value)?;
            index += 2;
        } else if let Some(value) = argument.strip_prefix("--format=") {
            format = preflight_format(value)?;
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
            "error: 'export-metadata' requires '--format <dcat|croissant|prov|datapackage>'\n\n{EXPORT_METADATA_HELP}"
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
