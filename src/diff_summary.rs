use serde_json::{Map, Value};

/// One raw edge addition, including the old source when a single source changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffEdge {
    pub from: String,
    pub to: String,
    pub relation: String,
    pub asserting_source: String,
    pub old_asserting_source: Option<String>,
}

/// One conflict claim, with its source published under the shared field name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffClaim {
    pub value: String,
    pub asserting_source: String,
}

/// One introduced or changed unresolved conflict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffConflict {
    pub id: String,
    pub subject: String,
    pub claims: Vec<DiffClaim>,
}

/// The three-list summary shared by compare and the future preflight JSON output.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffSummary {
    pub added_edges: Vec<DiffEdge>,
    pub removed_edges: Vec<DiffEdge>,
    pub new_or_changed_conflicts: Vec<DiffConflict>,
}

fn edge_json(edge: &DiffEdge) -> Value {
    let mut object = Map::new();
    object.insert("from".to_owned(), Value::String(edge.from.clone()));
    object.insert("to".to_owned(), Value::String(edge.to.clone()));
    object.insert("relation".to_owned(), Value::String(edge.relation.clone()));
    object.insert(
        "asserting_source".to_owned(),
        Value::String(edge.asserting_source.clone()),
    );
    if let Some(source) = &edge.old_asserting_source {
        object.insert(
            "old_asserting_source".to_owned(),
            Value::String(source.clone()),
        );
    }
    Value::Object(object)
}

fn edge_order(left: &DiffEdge, right: &DiffEdge) -> std::cmp::Ordering {
    (
        &left.from,
        &left.to,
        &left.relation,
        &left.asserting_source,
        &left.old_asserting_source,
    )
        .cmp(&(
            &right.from,
            &right.to,
            &right.relation,
            &right.asserting_source,
            &right.old_asserting_source,
        ))
}

impl DiffSummary {
    /// Convert to the stable three-key JSON shape, sorting every list and claim set.
    pub fn to_json(&self) -> Value {
        let mut added_edges: Vec<&DiffEdge> = self.added_edges.iter().collect();
        let mut removed_edges: Vec<&DiffEdge> = self.removed_edges.iter().collect();
        added_edges.sort_by(|left, right| edge_order(left, right));
        removed_edges.sort_by(|left, right| edge_order(left, right));

        let mut conflicts: Vec<&DiffConflict> = self.new_or_changed_conflicts.iter().collect();
        conflicts
            .sort_by(|left, right| (&left.id, &left.subject).cmp(&(&right.id, &right.subject)));
        let conflicts = conflicts
            .into_iter()
            .map(|conflict| {
                let mut claims: Vec<&DiffClaim> = conflict.claims.iter().collect();
                claims.sort_by(|left, right| {
                    (&left.value, &left.asserting_source)
                        .cmp(&(&right.value, &right.asserting_source))
                });
                let claims = claims
                    .into_iter()
                    .map(|claim| {
                        let mut object = Map::new();
                        object.insert("value".to_owned(), Value::String(claim.value.clone()));
                        object.insert(
                            "asserting_source".to_owned(),
                            Value::String(claim.asserting_source.clone()),
                        );
                        Value::Object(object)
                    })
                    .collect();
                let mut object = Map::new();
                object.insert("id".to_owned(), Value::String(conflict.id.clone()));
                object.insert(
                    "subject".to_owned(),
                    Value::String(conflict.subject.clone()),
                );
                object.insert("claims".to_owned(), Value::Array(claims));
                Value::Object(object)
            })
            .collect();

        let mut object = Map::new();
        object.insert(
            "added_edges".to_owned(),
            Value::Array(added_edges.into_iter().map(edge_json).collect()),
        );
        object.insert(
            "removed_edges".to_owned(),
            Value::Array(removed_edges.into_iter().map(edge_json).collect()),
        );
        object.insert(
            "new_or_changed_conflicts".to_owned(),
            Value::Array(conflicts),
        );
        Value::Object(object)
    }

    /// Serialize one compact JSON value; callers choose the surrounding newline.
    pub fn to_json_string(&self) -> Result<String, String> {
        serde_json::to_string(&self.to_json())
            .map_err(|error| format!("error: cannot serialize diff summary JSON: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializer_has_only_the_three_lists_and_sorts_claims() {
        let summary = DiffSummary {
            added_edges: Vec::new(),
            removed_edges: Vec::new(),
            new_or_changed_conflicts: vec![DiffConflict {
                id: "conflict".to_owned(),
                subject: "subject".to_owned(),
                claims: vec![
                    DiffClaim {
                        value: "z".to_owned(),
                        asserting_source: "https://example.org/z".to_owned(),
                    },
                    DiffClaim {
                        value: "a".to_owned(),
                        asserting_source: "https://example.org/a".to_owned(),
                    },
                ],
            }],
        };
        let value = summary.to_json();
        let object = value.as_object().expect("summary object");
        assert_eq!(object.len(), 3);
        let claims = object["new_or_changed_conflicts"][0]["claims"]
            .as_array()
            .expect("claims");
        assert_eq!(claims[0]["value"], "a");
        assert_eq!(claims[1]["value"], "z");
    }

    #[test]
    fn serializer_renders_edges_and_to_json_string_matches_value() {
        let summary = DiffSummary {
            added_edges: vec![DiffEdge {
                from: "a".to_owned(),
                to: "b".to_owned(),
                relation: "uses".to_owned(),
                asserting_source: "https://example.org/new".to_owned(),
                old_asserting_source: Some("https://example.org/old".to_owned()),
            }],
            removed_edges: vec![DiffEdge {
                from: "c".to_owned(),
                to: "d".to_owned(),
                relation: "describes".to_owned(),
                asserting_source: "https://example.org/removed".to_owned(),
                old_asserting_source: None,
            }],
            new_or_changed_conflicts: Vec::new(),
        };
        let value = summary.to_json();
        let added = value["added_edges"].as_array().expect("added_edges");
        assert_eq!(added.len(), 1);
        assert_eq!(added[0]["from"], "a");
        assert_eq!(added[0]["old_asserting_source"], "https://example.org/old");
        let removed = value["removed_edges"].as_array().expect("removed_edges");
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0]["to"], "d");

        let json_string = summary.to_json_string().expect("serialize diff summary");
        let reparsed: Value = serde_json::from_str(&json_string).expect("valid JSON");
        assert_eq!(reparsed, value);
    }
}
