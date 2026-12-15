// Deterministic property tests for the untrusted preflight overlay boundary (issue #184).

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, RngSeed};
use serde_json::json;

use super::*;

const CASES: u32 = 128;
const MAX_SHRINK_ITERS: u32 = 1024;
static TEMP_OVERLAY_SEQ: AtomicU64 = AtomicU64::new(0);

fn config() -> Config {
    Config {
        cases: CASES,
        rng_algorithm: RngAlgorithm::ChaCha,
        rng_seed: RngSeed::Fixed(184),
        failure_persistence: None,
        max_shrink_iters: MAX_SHRINK_ITERS,
        ..Config::default()
    }
}

struct TempOverlayGuard(PathBuf);

impl Drop for TempOverlayGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn write_overlay(test_name: &str, text: &str) -> (String, TempOverlayGuard) {
    let seq = TEMP_OVERLAY_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "priora-{test_name}-{}-{seq}.json",
        std::process::id()
    ));
    fs::write(&path, text).expect("write overlay temp file");
    (
        path.to_str().expect("UTF-8 temp path").to_owned(),
        TempOverlayGuard(path),
    )
}

fn valid_document(overlay_id: &str, commit: &str, source_tail: &str) -> serde_json::Value {
    json!({
        "format": OVERLAY_FORMAT,
        "format_version": "1",
        "overlay_id": overlay_id,
        "pin": {
            "asset": "dataset-one",
            "commit": commit,
            "source_url": format!("https://example.test/{source_tail}"),
        },
    })
}

fn invalid_document(variant: usize, noise: &str) -> serde_json::Value {
    let valid_id = "overlay-one";
    let valid_commit = "0123456789abcdef0123456789abcdef01234567";
    if variant == 0 {
        return json!([noise]);
    }
    let mut doc = valid_document(valid_id, valid_commit, "source");
    match variant {
        1 => {
            doc.as_object_mut()
                .expect("object")
                .insert(format!("unknown_top_{noise}"), json!(noise));
        }
        2 => {
            doc.get_mut("pin")
                .and_then(serde_json::Value::as_object_mut)
                .expect("pin object")
                .insert(format!("unknown_pin_{noise}"), json!(noise));
        }
        3 => doc["format"] = json!(format!("wrong-{noise}")),
        4 => doc["format_version"] = json!(format!("wrong-{noise}")),
        5 => doc["overlay_id"] = json!(format!("bad id {noise}")),
        6 => doc["overlay_id"] = json!(""),
        7 => doc["pin"]["commit"] = json!("0123456789abcdef0123456789abcdef0123456"),
        8 => doc["pin"]["commit"] = json!("0123456789abcdef0123456789abcdef012345678"),
        9 => doc["pin"]["commit"] = json!("0123456789ABCDEF0123456789abcdef01234567"),
        10 => doc["pin"]["commit"] = json!("0123456789abcdef0123456789abcdef0123456z"),
        11 => doc["pin"]["source_url"] = json!(format!("http://example.test/{noise}")),
        12 => doc["format"] = json!(7),
        13 => doc["format_version"] = json!(1),
        14 => doc["overlay_id"] = json!(42),
        15 => doc["pin"] = json!(null),
        16 => doc["pin"] = json!(3),
        17 => doc["pin"]["asset"] = json!(9),
        18 => doc["pin"]["commit"] = json!(40),
        _ => doc["pin"]["source_url"] = json!(8),
    }
    doc
}

fn overlay_id_strategy() -> impl Strategy<Value = String> {
    vec(
        prop_oneof![
            4 => proptest::char::range('a', 'z'),
            2 => proptest::char::range('0', '9'),
            1 => proptest::sample::select(vec!['.', '_', '-']),
        ],
        1..13,
    )
    .prop_map(|chars| chars.into_iter().collect())
}

fn noise_strategy() -> impl Strategy<Value = String> {
    "[a-z0-9]{0,12}"
}

fn invalid_shape_is_rejected(test_name: &str, variant: usize, noise: &str) -> bool {
    let text = serde_json::to_string(&invalid_document(variant, noise)).expect("serialize overlay");
    let (path, _guard) = write_overlay(test_name, &text);
    read_overlay(&path).is_err()
}

#[test]
fn overlay_invalid_shape_catalog_is_covered() {
    for variant in 0..20 {
        let text =
            serde_json::to_string(&invalid_document(variant, "fixed")).expect("serialize overlay");
        let (path, _guard) = write_overlay("overlay_invalid_shape_catalog", &text);
        assert!(
            read_overlay(&path).is_err(),
            "variant {variant} must be rejected"
        );
    }
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn overlay_arbitrary_text_never_panics(chars in vec(any::<char>(), 0..300)) {
        let text: String = chars.into_iter().collect();
        let (path, _guard) = write_overlay("overlay_arbitrary_text_never_panics", &text);
        let _ = read_overlay(&path);
    }

    #[test]
    fn overlay_invalid_shapes_are_rejected(
        variant in 0usize..20,
        noise in noise_strategy(),
    ) {
        prop_assert!(
            invalid_shape_is_rejected("overlay_invalid_shapes_are_rejected", variant, &noise),
            "variant {variant} must be rejected"
        );
    }

    #[test]
    fn overlay_valid_shapes_are_accepted(
        overlay_id in overlay_id_strategy(),
        commit in "[0-9a-f]{40}",
        source_tail in "[a-z0-9/_-]{0,20}",
    ) {
        let text = serde_json::to_string(&valid_document(&overlay_id, &commit, &source_tail))
            .expect("serialize overlay");
        let (path, _guard) = write_overlay("overlay_valid_shapes_are_accepted", &text);
        let parsed = read_overlay(&path);
        prop_assert!(
            parsed.is_ok(),
            "valid overlay rejected: {:?}",
            parsed.as_ref().err()
        );
        let overlay = parsed.expect("checked valid overlay");
        prop_assert_eq!(overlay.overlay_id, overlay_id);
        prop_assert_eq!(overlay.pin.commit, commit);
    }
}
