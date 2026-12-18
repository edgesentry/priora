use std::collections::{BTreeMap, BTreeSet};

use crate::json::{obj, string_value, Json};
use crate::sha256::hex_digest;

pub(crate) const MAX_EXPANDED_TASKS_PER_DATASET: usize = 50;

pub(crate) fn normalize_task_label(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub(crate) fn shared_task_node_id(normalized: &str) -> String {
    let digest = hex_digest(normalized.as_bytes());
    let short = digest.get(..16).unwrap_or(&digest);
    format!("task:{short}")
}

struct SharedTaskEntry {
    label: String,
    source_url: String,
    retrieved_at: String,
    owner_dataset: String,
    owner_task_index: usize,
}

#[derive(Default)]
pub(crate) struct SharedTaskRegistry {
    tasks: BTreeMap<String, SharedTaskEntry>,
}

impl SharedTaskRegistry {
    pub(crate) fn record_dataset_tasks(
        &mut self,
        dataset_id: &str,
        tasks_url: &str,
        retrieved_at: &str,
        mut tasks: Vec<(usize, String)>,
        edges: &mut Vec<Json>,
    ) -> bool {
        tasks.sort_by_key(|(task_index, _)| *task_index);
        let mut seen = BTreeSet::new();
        let mut distinct = Vec::new();
        for (task_index, raw_label) in tasks {
            let normalized = normalize_task_label(&raw_label);
            if normalized.is_empty() || !seen.insert(normalized.clone()) {
                continue;
            }
            let label: String = raw_label.trim().chars().take(256).collect();
            distinct.push((task_index, shared_task_node_id(&normalized), label));
        }

        if distinct.len() > MAX_EXPANDED_TASKS_PER_DATASET {
            return true;
        }

        for (task_index, task_id, label) in distinct {
            let replace = match self.tasks.get(&task_id) {
                Some(existing) => {
                    dataset_id < existing.owner_dataset.as_str()
                        || (dataset_id == existing.owner_dataset
                            && task_index < existing.owner_task_index)
                }
                None => true,
            };
            if replace {
                self.tasks.insert(
                    task_id.clone(),
                    SharedTaskEntry {
                        label,
                        source_url: tasks_url.to_owned(),
                        retrieved_at: retrieved_at.to_owned(),
                        owner_dataset: dataset_id.to_owned(),
                        owner_task_index: task_index,
                    },
                );
            }
            edges.push(obj(vec![
                ("from", string_value(dataset_id)),
                ("to", string_value(&task_id)),
                ("relation", string_value("has_task")),
                ("asserting_source", string_value(tasks_url)),
                ("retrieved_at", string_value(retrieved_at)),
            ]));
        }
        false
    }

    pub(crate) fn into_nodes(self) -> Vec<Json> {
        self.tasks
            .into_iter()
            .map(|(task_id, entry)| {
                obj(vec![
                    ("id", string_value(&task_id)),
                    ("label", string_value(&entry.label)),
                    ("kind", string_value("Task")),
                    ("source_url", string_value(&entry.source_url)),
                    ("retrieved_at", string_value(&entry.retrieved_at)),
                ])
            })
            .collect()
    }
}
