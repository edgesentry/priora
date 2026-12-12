// Nesting depth limit of the recursive JSON reader (issue #181).

use crate::json::{serialize_snapshot, Json, Parser, MAX_NESTING_DEPTH};

fn parse(text: &str) -> Result<Json, String> {
    Parser::new(text).parse()
}

fn nested_arrays(depth: usize) -> String {
    format!("{}{}", "[".repeat(depth), "]".repeat(depth))
}

fn nested_objects(depth: usize) -> String {
    format!("{}0{}", "{\"a\":".repeat(depth), "}".repeat(depth))
}

// Alternates array and object levels: [{"a":[{"a": ... }]}]
fn nested_mixed(depth: usize) -> String {
    let mut open = String::new();
    let mut close = String::new();
    for level in 0..depth {
        if level % 2 == 0 {
            open.push('[');
            close.insert(0, ']');
        } else {
            open.push_str("{\"a\":");
            close.insert(0, '}');
        }
    }
    format!("{open}0{close}")
}

fn too_deep(byte: usize) -> String {
    format!("JSON nesting exceeds the maximum depth of {MAX_NESTING_DEPTH} at byte {byte}")
}

#[test]
fn depth_limit_is_128() {
    assert_eq!(MAX_NESTING_DEPTH, 128);
}

#[test]
fn arrays_objects_and_mixed_nesting_at_the_limit_parse() {
    for text in [
        nested_arrays(MAX_NESTING_DEPTH),
        nested_objects(MAX_NESTING_DEPTH),
        nested_mixed(MAX_NESTING_DEPTH),
    ] {
        let doc = parse(&text).unwrap_or_else(|error| panic!("{error}: {text}"));
        // Writing and dropping a value at the limit must not overflow either.
        let written = serialize_snapshot(&doc);
        assert!(parse(&written).is_ok());
    }
}

#[test]
fn arrays_objects_and_mixed_nesting_one_past_the_limit_fail_cleanly() {
    let over = MAX_NESTING_DEPTH + 1;
    let cases = [
        (nested_arrays(over), MAX_NESTING_DEPTH),
        (nested_objects(over), "{\"a\":".len() * MAX_NESTING_DEPTH),
        (
            nested_mixed(over),
            (0..MAX_NESTING_DEPTH)
                .map(|level| if level % 2 == 0 { 1 } else { "{\"a\":".len() })
                .sum(),
        ),
    ];
    for (text, byte) in cases {
        assert_eq!(parse(&text).err(), Some(too_deep(byte)), "{text}");
    }
}

#[test]
fn sibling_containers_do_not_accumulate_depth() {
    let inner = nested_arrays(MAX_NESTING_DEPTH - 1);
    let siblings = format!("[{}]", vec![inner.as_str(); 50].join(","));
    assert!(parse(&siblings).is_ok());
    let objects = format!(
        "{{{}}}",
        (0..50)
            .map(|i| format!("\"k{i}\":{}", nested_objects(MAX_NESTING_DEPTH - 1)))
            .collect::<Vec<_>>()
            .join(",")
    );
    assert!(parse(&objects).is_ok());
}

#[test]
fn brackets_inside_strings_do_not_count_toward_depth() {
    let text = format!(
        "{}\"{}\"{}",
        "[".repeat(MAX_NESTING_DEPTH),
        "[{".repeat(1000),
        "]".repeat(MAX_NESTING_DEPTH)
    );
    assert!(parse(&text).is_ok());
}

#[test]
fn depth_is_released_after_a_failed_nested_container() {
    // A container that fails to close still returns its error, and a later parse is unaffected.
    assert_eq!(
        parse(&nested_arrays(MAX_NESTING_DEPTH).replace(']', "")).err(),
        Some("unterminated JSON array".to_owned())
    );
    assert!(parse(&nested_arrays(MAX_NESTING_DEPTH)).is_ok());
}

#[test]
fn two_hundred_thousand_opening_brackets_or_braces_return_an_error() {
    let arrays = "[".repeat(200_000);
    assert_eq!(parse(&arrays).err(), Some(too_deep(MAX_NESTING_DEPTH)));
    let objects = "{\"a\":".repeat(200_000);
    assert_eq!(
        parse(&objects).err(),
        Some(too_deep("{\"a\":".len() * MAX_NESTING_DEPTH))
    );
}

// The limit must hold on a small thread stack, such as the 2 MiB default of test threads.
#[test]
fn deep_input_is_rejected_on_a_small_thread_stack() {
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            assert!(parse(&nested_objects(MAX_NESTING_DEPTH)).is_ok());
            assert!(parse(&"{\"a\":".repeat(200_000)).is_err());
            assert!(parse(&"[".repeat(200_000)).is_err());
        })
        .expect("spawn thread")
        .join()
        .expect("thread must finish without a stack overflow");
}
