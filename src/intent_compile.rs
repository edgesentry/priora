use std::collections::BTreeMap;

use ontographia_core::com::{CanonicalOntology, Datatype};
use ontographia_core::emit::{emit_query, Dialect};
use ontographia_core::intent::{Direction, FilterOp, Intent, TraverseStep};
use ontographia_core::validate::{build_ast, validate_intent, ValidatedIntent};
use relate::Value;

use crate::ask::relate_param_value;
use crate::embedded::load_committed_ontology;
use crate::schema::looks_like_datetime;

pub(crate) const FILTER_OPERATORS_HELP: &str = "\
Filter operators (string comparisons are case-sensitive): eq, neq, lt, lte, gt, gte, in, contains. \
The in operator takes a JSON array of values. contains is a substring match on strings.\
";

pub(crate) const REVERSE_TRAVERSE_HELP: &str = "\
Reverse relationship hops are not supported yet: traverse direction in or both cannot start from the \
relationship range (to_class); use direction out from the from_class.\
";

pub(crate) struct CompiledQuery {
    pub(crate) intent: serde_json::Value,
    pub(crate) query: String,
    pub(crate) params: BTreeMap<String, Value>,
}

fn intent_compile_error(intent_path: &str, error: &dyn std::fmt::Display) -> String {
    format!(
        "error: cannot compile intent '{intent_path}': {error}\n\
         Hint: run `priora schema` for allowed node kinds, edge kinds, and properties.\n\
         {FILTER_OPERATORS_HELP}"
    )
}

fn json_string(value: &serde_json::Value) -> Option<&str> {
    value.as_str()
}

fn scalar_filter_violation(value: &serde_json::Value, datatype: &Datatype) -> Option<String> {
    match datatype {
        Datatype::String => {
            if json_string(value).is_none() {
                return Some("expected a string value".into());
            }
        }
        Datatype::Integer => {
            let Some(number) = value.as_i64() else {
                return Some("expected an integer value".into());
            };
            let _ = number;
        }
        Datatype::Float => {
            if value.as_f64().is_none() && value.as_i64().is_none() {
                return Some("expected a numeric value".into());
            }
        }
        Datatype::Boolean => {
            if !value.is_boolean() {
                return Some("expected a boolean value".into());
            }
        }
        Datatype::Date => {
            let Some(text) = json_string(value) else {
                return Some("expected a string value".into());
            };
            if !text.chars().all(|c| c.is_ascii_digit() || c == '-') || text.len() != 10 {
                return Some("expected an ISO-8601 date (YYYY-MM-DD)".into());
            }
        }
        Datatype::DateTime => {
            let Some(text) = json_string(value) else {
                return Some("expected a string value".into());
            };
            if !looks_like_datetime(text) {
                return Some("expected an ISO-8601 datetime".into());
            }
        }
        Datatype::Iri => {
            let Some(text) = json_string(value) else {
                return Some("expected a string value".into());
            };
            if !(text.starts_with("https://") || text.starts_with("http://")) {
                return Some("expected an http(s) IRI string".into());
            }
        }
    }
    None
}

fn filter_value_violation(
    value: &serde_json::Value,
    datatype: &Datatype,
    op: FilterOp,
) -> Option<String> {
    if op == FilterOp::In {
        let Some(items) = value.as_array() else {
            return Some("in expects a JSON array value".into());
        };
        if items.is_empty() {
            return Some("in expects a non-empty JSON array".into());
        }
        for item in items {
            if let Some(msg) = scalar_filter_violation(item, datatype) {
                return Some(format!("in array element: {msg}"));
            }
        }
        return None;
    }
    scalar_filter_violation(value, datatype)
}

fn validate_filters_in_json(
    ontology: &CanonicalOntology,
    intent_path: &str,
    intent: &Intent,
    rel_aliases: &[(String, String)],
) -> Result<(), String> {
    let check = |alias: &str,
                 property: &str,
                 op: FilterOp,
                 value: &serde_json::Value,
                 place: &str| {
        let rel_name = rel_aliases
            .iter()
            .find(|(a, _)| a == alias)
            .map(|(_, rel)| rel.as_str());
        let datatype = if let Some(rel) = rel_name {
            ontology
                .resolve_relationship_property(rel, property)
                .map(|p| &p.datatype)
        } else {
            let class = find_class_for_alias(intent, alias).map_err(|error| {
                format!("error: cannot compile intent '{intent_path}': {error}\n\
                         Hint: run `priora schema` for allowed node kinds, edge kinds, and properties.")
            })?;
            ontology
                .resolve_property(&class, property)
                .map(|p| &p.datatype)
        }
        .ok_or_else(|| {
            format!(
                "error: cannot compile intent '{intent_path}': unknown property '{property}' on {place}"
            )
        })?;
        if let Some(msg) = filter_value_violation(value, datatype, op) {
            return Err(format!(
                "error: cannot compile intent '{intent_path}': filter on {place}.{property} \
                 has {msg} for datatype {:?}\n\
                 Hint: run `priora schema` for allowed node kinds, edge kinds, and properties.",
                datatype
            ));
        }
        Ok(())
    };

    for filter in &intent.filter {
        check(
            &filter.alias,
            &filter.property,
            filter.op,
            &filter.value,
            &format!("'{}'", filter.alias),
        )?;
    }
    for (index, sub) in intent.not_exists.iter().enumerate() {
        for filter in &sub.filter {
            check(
                &filter.alias,
                &filter.property,
                filter.op,
                &filter.value,
                &format!("not_exists[{index}] alias '{}'", filter.alias),
            )?;
        }
    }
    Ok(())
}

fn find_class_for_alias(intent: &Intent, alias: &str) -> Result<String, String> {
    if intent.start.alias == alias {
        return Ok(intent.start.class.clone());
    }
    for step in &intent.traverse {
        if step.to.alias == alias {
            return Ok(step.to.class.clone());
        }
    }
    for sub in &intent.not_exists {
        if sub.start.alias == alias {
            return Ok(sub.start.class.clone());
        }
        for step in &sub.traverse {
            if step.to.alias == alias {
                return Ok(step.to.class.clone());
            }
        }
    }
    Err(format!("alias not found: {alias}"))
}

fn collect_rel_aliases(intent: &Intent) -> Vec<(String, String)> {
    intent
        .traverse
        .iter()
        .filter_map(|step| {
            step.alias
                .as_ref()
                .map(|alias| (alias.clone(), step.relationship.clone()))
        })
        .collect()
}

fn prev_class_matches_range(
    ontology: &CanonicalOntology,
    prev_class: &str,
    to_class: &str,
) -> bool {
    prev_class == to_class || ontology.is_subclass_of(prev_class, to_class)
}

fn reverse_traverse_violation(
    ontology: &CanonicalOntology,
    step: &TraverseStep,
    prev_class: &str,
) -> Option<(String, String)> {
    if !matches!(step.direction, Direction::In | Direction::Both) {
        return None;
    }
    let rel = ontology.resolve_relationship(&step.relationship)?;
    let from_class = rel.from_class.clone()?;
    let to_class = rel.to_class.clone()?;
    if prev_class_matches_range(ontology, prev_class, &to_class) {
        return Some((from_class, to_class));
    }
    None
}

fn reverse_traverse_error_message(
    intent_path: &str,
    relationship: &str,
    from_class: &str,
    to_class: &str,
) -> String {
    format!(
        "error: cannot compile intent '{intent_path}': relationship '{relationship}' \
         (from_class '{from_class}', to_class '{to_class}'): reverse traverse hops are not supported yet\n\
         Hint: use direction out starting at '{from_class}', or run `priora schema`.\n\
         {REVERSE_TRAVERSE_HELP}\n\
         {FILTER_OPERATORS_HELP}"
    )
}

fn validate_no_reverse_traverse(
    ontology: &CanonicalOntology,
    intent_path: &str,
    intent: &Intent,
) -> Result<(), String> {
    let check_steps = |start_class: &str, steps: &[TraverseStep]| -> Result<(), String> {
        let mut prev = start_class.to_string();
        for step in steps {
            if let Some((from_class, to_class)) = reverse_traverse_violation(ontology, step, &prev)
            {
                return Err(reverse_traverse_error_message(
                    intent_path,
                    &step.relationship,
                    &from_class,
                    &to_class,
                ));
            }
            prev = step.to.class.clone();
        }
        Ok(())
    };
    check_steps(&intent.start.class, &intent.traverse)?;
    for sub in &intent.not_exists {
        check_steps(&sub.start.class, &sub.traverse)?;
    }
    Ok(())
}

pub(crate) fn compile_intent_value(
    intent_path: &str,
    intent_json: &serde_json::Value,
) -> Result<CompiledQuery, String> {
    let ontology = load_committed_ontology()?;
    let intent: Intent = serde_json::from_value(intent_json.clone()).map_err(|error| {
        format!("error: invalid intent '{intent_path}': {error}\n{FILTER_OPERATORS_HELP}")
    })?;
    validate_filters_in_json(
        &ontology,
        intent_path,
        &intent,
        &collect_rel_aliases(&intent),
    )?;
    validate_no_reverse_traverse(&ontology, intent_path, &intent)?;
    let validated = validate_intent(&ontology, intent)
        .map_err(|error| intent_compile_error(intent_path, &error))?;
    emit_compiled(intent_path, intent_json, &ontology, validated)
}

pub(crate) fn compile_intent_file(intent_path: &str) -> Result<CompiledQuery, String> {
    let raw = std::fs::read_to_string(intent_path)
        .map_err(|error| format!("error: cannot read intent '{intent_path}': {error}"))?;
    let intent_json: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|error| format!("error: invalid intent '{intent_path}': {error}"))?;
    compile_intent_value(intent_path, &intent_json)
}

fn emit_compiled(
    intent_path: &str,
    intent_json: &serde_json::Value,
    _ontology: &CanonicalOntology,
    validated: ValidatedIntent,
) -> Result<CompiledQuery, String> {
    let ast = build_ast(_ontology, &validated)
        .map_err(|error| intent_compile_error(intent_path, &error))?;
    let emitted = emit_query(Dialect::Cypher25, &ast, &validated.params)
        .map_err(|error| intent_compile_error(intent_path, &error))?;
    let params = emitted
        .params
        .iter()
        .map(|(name, value)| {
            let filter_op = filter_op_for_param(&validated, name);
            relate_param_value(value, filter_op).map(|value| (name.clone(), value))
        })
        .collect::<Result<BTreeMap<String, Value>, String>>()
        .map_err(|error| intent_compile_error(intent_path, &error))?;
    Ok(CompiledQuery {
        intent: intent_json.clone(),
        query: emitted.query,
        params,
    })
}

fn filter_op_for_param(validated: &ValidatedIntent, param_name: &str) -> Option<FilterOp> {
    let index = param_name.strip_prefix("param_")?.parse::<usize>().ok()?;
    let intent = &validated.intent;
    if index < intent.filter.len() {
        return Some(intent.filter[index].op);
    }
    let mut offset = intent.filter.len();
    for sub in &intent.not_exists {
        if index < offset + sub.filter.len() {
            return Some(sub.filter[index - offset].op);
        }
        offset += sub.filter.len();
    }
    None
}

pub(crate) fn explain_json(compiled: &CompiledQuery) -> Result<String, String> {
    let params_json: BTreeMap<String, serde_json::Value> = compiled
        .params
        .iter()
        .filter_map(|(name, value)| relate_value_to_json(value).map(|json| (name.clone(), json)))
        .collect();
    let doc = serde_json::json!({
        "query": compiled.query,
        "params": params_json,
    });
    serde_json::to_string_pretty(&doc)
        .map_err(|error| format!("error: cannot serialize compiled intent: {error}"))
        .map(|text| format!("{text}\n"))
}

fn relate_value_to_json(value: &Value) -> Option<serde_json::Value> {
    if let Some(text) = value.as_string() {
        return Some(serde_json::Value::String(text.to_owned()));
    }
    if let Some(flag) = value.as_bool() {
        return Some(serde_json::Value::Bool(flag));
    }
    if let Some(number) = value.as_int() {
        return Some(serde_json::Value::Number(number.into()));
    }
    if let Some(number) = value.as_number() {
        return serde_json::Number::from_f64(number).map(serde_json::Value::Number);
    }
    if let Value::List(list) = value {
        let items: Option<Vec<_>> = list.iter().map(relate_value_to_json).collect();
        return items.map(serde_json::Value::Array);
    }
    None
}
