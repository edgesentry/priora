//! priora library (CLI binary shares this crate root).

pub mod ask;
pub mod ask_search;
pub mod attribution;
pub mod bundle;
pub(crate) mod bundle_schema_rows;
pub mod cli;
pub mod collect_search;
pub mod compare;
pub mod conditions;
pub mod conflict;
pub mod csv_import;
pub mod datapackage;
pub mod demo_check;
pub mod diff_summary;
pub mod embedded;
pub mod evaluations;
pub mod export_metadata;
pub mod front_matter;
pub mod github_readme;
pub mod hardware_validations;
pub mod http_bundle;
pub mod intent_compile;
pub mod json;
pub mod live;
pub mod metadata_mapping;
pub mod parquet;
pub(crate) mod parquet_tasks;
pub mod preflight;
pub mod publish_check;
pub mod publish_layout;
pub mod publish_upload_plan;
pub mod published;
pub use publish_layout::search_index;
pub mod query;
pub mod rebuild;
pub mod render;
pub mod robot_profile;
pub mod runtime;
pub mod scheduled;
pub mod scheduled_checkpoint;
pub mod scheduled_definition;
pub mod scheduled_fetch;
pub mod scheduled_items;
pub mod scheduled_menagerie;
pub mod scheduled_pages;
pub mod scheduled_parallel;
pub mod schema;
pub(crate) mod schema_version;
pub mod search;
pub mod sha256;
pub mod skipped;
pub mod snapshot_stats;
pub mod table_counts;
mod task_nodes;
pub mod traverse;
pub(crate) mod typed_columns;

#[cfg(test)]
mod bundle_tests;
#[cfg(test)]
mod helper_tests;
#[cfg(test)]
mod tests;
