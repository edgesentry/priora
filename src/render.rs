use std::fs;

use crate::json::{serialize_snapshot, text, Json, Parser};

pub(crate) fn render_value(value: &Json) -> String {
    match value {
        Json::Null => "null".to_owned(),
        Json::Bool(true) => "true".to_owned(),
        Json::Bool(false) => "false".to_owned(),
        Json::Num(number) => number.clone(),
        Json::Str(text) => text.clone(),
        Json::Arr(items) => {
            let parts: Vec<String> = items.iter().map(render_value).collect();
            format!("[{}]", parts.join(", "))
        }
        Json::Obj(entries) => {
            let parts: Vec<String> = entries
                .iter()
                .map(|(key, value)| format!("{key}: {}", render_value(value)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

fn render(doc: &Json) -> Result<String, String> {
    let mut out = String::new();

    let nodes = doc
        .get("nodes")
        .and_then(Json::as_arr)
        .ok_or("fixture is missing a 'nodes' array")?;
    out.push_str("Nodes:\n");
    for node in nodes {
        let id = text(node, "id", "node")?;
        let label = text(node, "label", "node")?;
        out.push_str(&format!("  [{id}] {label}\n"));
        // The header line shows id and label; every other key is printed in fixture order.
        if let Json::Obj(entries) = node {
            for (key, value) in entries {
                if key == "id" || key == "label" {
                    continue;
                }
                out.push_str(&format!("    {key}: {}\n", render_value(value)));
            }
        }
    }

    let edges = doc
        .get("edges")
        .and_then(Json::as_arr)
        .ok_or("fixture is missing an 'edges' array")?;
    out.push_str("Edges:\n");
    for edge in edges {
        let from = text(edge, "from", "edge")?;
        let to = text(edge, "to", "edge")?;
        let relation = text(edge, "relation", "edge")?;
        let asserting = text(edge, "asserting_source", "edge")?;
        out.push_str(&format!("  [{from}] --{relation}--> [{to}]\n"));
        out.push_str(&format!("    asserting_source: {asserting}\n"));
    }

    out.push_str(&render_conflicts(doc)?);
    Ok(out)
}

// The conflicts block, printed verbatim by both `list` and `traverse`, so a
// walk answer never differs from a listing in how unresolved conflicts read.
pub(crate) fn render_conflicts(doc: &Json) -> Result<String, String> {
    let conflicts = doc
        .get("conflicts")
        .and_then(Json::as_arr)
        .ok_or("fixture is missing a 'conflicts' array")?;
    let mut out = String::new();
    out.push_str("Conflicts:\n");
    for conflict in conflicts {
        let id = text(conflict, "id", "conflict")?;
        let subject = text(conflict, "subject", "conflict")?;
        let status = text(conflict, "status", "conflict")?;
        out.push_str(&format!("  [{id}] {subject}\n"));
        out.push_str(&format!("    status: {status}\n"));
        if let Some(rule) = conflict.get("resolution_rule").and_then(Json::as_str) {
            out.push_str(&format!("    resolution_rule: {rule}\n"));
        }
        if let Some(resolved_value) = conflict.get("resolved_value").and_then(Json::as_str) {
            out.push_str(&format!("    resolved_value: {resolved_value}\n"));
        }
        if let Some(resolved_source) = conflict.get("resolved_source_url").and_then(Json::as_str) {
            out.push_str(&format!("    resolved_source_url: {resolved_source}\n"));
        }
        let claims = conflict
            .get("claims")
            .and_then(Json::as_arr)
            .ok_or("conflict is missing a 'claims' array")?;
        for claim in claims {
            let value = text(claim, "value", "claim")?;
            let source = text(claim, "source_url", "claim")?;
            out.push_str(&format!("    claim: {value}\n"));
            out.push_str(&format!("      source_url: {source}\n"));
            if let Some(evidence_kind) = claim.get("evidence_kind").and_then(Json::as_str) {
                out.push_str(&format!("      evidence_kind: {evidence_kind}\n"));
            }
        }
    }
    Ok(out)
}

pub(crate) fn list_snapshot(path: &str) -> Result<String, String> {
    let raw = fs::read_to_string(path)
        .map_err(|error| format!("error: cannot read fixture '{path}': {error}"))?;
    let doc = Parser::new(&raw)
        .parse()
        .map_err(|error| format!("error: invalid fixture '{path}': {error}"))?;
    render(&doc)
}

fn refuse_local_overlay_snapshot(doc: &Json, path: &str) -> Result<(), String> {
    let check_field = |items: Option<&[Json]>, fields: &[&str], kind: &str| -> Result<(), String> {
        for item in items.unwrap_or(&[]) {
            for field in fields {
                if let Some(val) = item.get(field).and_then(Json::as_str) {
                    if val.starts_with("local:") {
                        return Err(format!(
                            "error: snapshot '{path}' {kind} '{field}' carries forbidden local overlay prefix 'local:'"
                        ));
                    }
                }
            }
        }
        Ok(())
    };
    check_field(doc.get("nodes").and_then(Json::as_arr), &["id"], "node")?;
    check_field(
        doc.get("edges").and_then(Json::as_arr),
        &["from", "to"],
        "edge",
    )?;
    check_field(
        doc.get("conflicts").and_then(Json::as_arr),
        &["id"],
        "conflict",
    )
}

// `emit` reads a snapshot, parses it once, and writes the serializer's bytes
// back out. It adds nothing, so two runs on the same input write equal files.
pub(crate) fn emit_snapshot(input_path: &str, output_path: &str) -> Result<String, String> {
    let raw = fs::read_to_string(input_path)
        .map_err(|error| format!("error: cannot read snapshot '{input_path}': {error}"))?;
    let doc = Parser::new(&raw)
        .parse()
        .map_err(|error| format!("error: invalid snapshot '{input_path}': {error}"))?;
    refuse_local_overlay_snapshot(&doc, input_path)?;
    let out = serialize_snapshot(&doc);
    fs::write(output_path, out)
        .map_err(|error| format!("error: cannot write snapshot '{output_path}': {error}"))?;
    Ok(String::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuse_local_overlay_snapshot_rejects_local_ids_and_accepts_public_ids() {
        let clean = Parser::new(
            r#"{"nodes":[{"id":"robot:so101","kind":"Robot"}],"edges":[{"from":"a","to":"b","relation":"uses","asserting_source":"https://example.org"}],"conflicts":[]}"#,
        )
        .parse()
        .expect("clean snapshot");
        refuse_local_overlay_snapshot(&clean, "clean.json").expect("public snapshot allowed");

        let local_node = Parser::new(
            r#"{"nodes":[{"id":"local:robot","kind":"Robot"}],"edges":[],"conflicts":[]}"#,
        )
        .parse()
        .expect("local node snapshot");
        let err = refuse_local_overlay_snapshot(&local_node, "local.json")
            .expect_err("local node id must be refused");
        assert!(err.contains("local:"));

        let local_edge = Parser::new(
            r#"{"nodes":[],"edges":[{"from":"a","to":"local:b","relation":"uses","asserting_source":"https://example.org"}],"conflicts":[]}"#,
        )
        .parse()
        .expect("local edge snapshot");
        assert!(refuse_local_overlay_snapshot(&local_edge, "local_edge.json").is_err());

        let local_conflict = Parser::new(
            r#"{"nodes":[],"edges":[],"conflicts":[{"id":"local:c","subject":"s","claims":[]}]}"#,
        )
        .parse()
        .expect("local conflict snapshot");
        assert!(refuse_local_overlay_snapshot(&local_conflict, "local_conflict.json").is_err());
    }
}
