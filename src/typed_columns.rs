// Columns the tables carry as typed 64-bit integers rather than UTF-8 strings:
// the nodes writer emits them as optional Parquet INT64 parsed from the stored
// integer text, and every reader renders the INT64 back to base-10 text.
pub(crate) const TYPED_INTEGER_COLUMNS: [&str; 6] = [
    "total_episodes",
    "total_tasks",
    "action_names_count",
    "action_names_bytes",
    "state_names_count",
    "state_names_bytes",
];

pub(crate) const TYPED_BOOLEAN_COLUMNS: [&str; 3] = [
    "tasks_omitted",
    "action_names_omitted",
    "state_names_omitted",
];
