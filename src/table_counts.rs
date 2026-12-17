use std::collections::BTreeMap;

use crate::json::{Json, Parser};
use crate::parquet::TableRow;

fn cell<'a>(row: &'a TableRow, column: &str) -> Option<&'a str> {
    row.iter()
        .find(|(key, _)| key == column)
        .and_then(|(_, value)| value.as_deref())
}

fn increment(counts: &mut BTreeMap<String, usize>, key: Option<&str>) {
    *counts
        .entry(key.unwrap_or("<missing>").to_owned())
        .or_insert(0) += 1;
}

pub(crate) fn node_counts(nodes: &[TableRow]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for row in nodes {
        increment(&mut counts, cell(row, "kind"));
    }
    counts
}

pub(crate) fn edge_counts(edges: &[TableRow]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for row in edges {
        increment(&mut counts, cell(row, "relation"));
    }
    counts
}

pub(crate) fn counts_json(counts: &BTreeMap<String, usize>) -> Json {
    Json::Obj(
        counts
            .iter()
            .map(|(name, count)| (name.clone(), Json::Num(count.to_string())))
            .collect(),
    )
}

pub(crate) fn parse_counts(
    doc: &Json,
    key: &str,
    path: &str,
) -> Result<BTreeMap<String, usize>, String> {
    let entries = doc
        .get(key)
        .and_then(Json::as_obj)
        .ok_or_else(|| format!("error: manifest '{path}' has no '{key}' object"))?;
    let mut counts = BTreeMap::new();
    for (name, value) in entries {
        let Json::Num(number) = value else {
            return Err(format!(
                "error: manifest '{path}' has a non-numeric '{key}' count for '{name}'"
            ));
        };
        let count = number.parse::<usize>().map_err(|_| {
            format!("error: manifest '{path}' has an invalid '{key}' count for '{name}'")
        })?;
        counts.insert(name.clone(), count);
    }
    Ok(counts)
}

pub(crate) type Counts = BTreeMap<String, usize>;

pub(crate) fn manifest_counts(manifest_raw: &str, path: &str) -> Result<(Counts, Counts), String> {
    let doc = Parser::new(manifest_raw)
        .parse()
        .map_err(|error| format!("error: invalid manifest '{path}': {error}"))?;
    Ok((
        parse_counts(&doc, "node_counts", path)?,
        parse_counts(&doc, "edge_counts", path)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_are_grouped_in_sorted_key_order() {
        let nodes = vec![
            vec![("kind".to_owned(), Some("Robot".to_owned()))],
            vec![("kind".to_owned(), Some("Dataset".to_owned()))],
            vec![("kind".to_owned(), Some("Robot".to_owned()))],
        ];
        let counts = node_counts(&nodes);
        assert_eq!(counts.get("Robot"), Some(&2));
        assert_eq!(counts.get("Dataset"), Some(&1));
        assert_eq!(
            counts.keys().collect::<Vec<_>>(),
            vec![&"Dataset".to_owned(), &"Robot".to_owned()]
        );
    }
}
