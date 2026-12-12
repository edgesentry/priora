// Shared proptest configuration and generators for the property tests (issue #178).
//
// The seed, RNG algorithm, case budget, and shrink budget are set explicitly, so
// the PROPTEST_* environment variables cannot change them, and every CI run and
// local run draws the same inputs for the locked proptest version. Failure persistence is off so a run never
// writes regression files into the working tree; a shrunk counterexample is
// printed in the failure message instead.

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;
use proptest::test_runner::{Config, RngAlgorithm, RngSeed};

use crate::json::Json;

pub(super) const SEED: u64 = 178;
pub(super) const CASES: u32 = 256;
const MAX_SHRINK_ITERS: u32 = 1024;

pub(super) fn config() -> Config {
    Config {
        cases: CASES,
        rng_algorithm: RngAlgorithm::ChaCha,
        rng_seed: RngSeed::Fixed(SEED),
        failure_persistence: None,
        max_shrink_iters: MAX_SHRINK_ITERS,
        ..Config::default()
    }
}

// Characters that stress the reader and writer: quotes, backslashes, control
// characters, the JSON escape letters, and multi-byte and astral scalars.
const SPECIAL_CHARS: [char; 14] = [
    '"', '\\', '/', '\n', '\r', '\t', '\u{0}', '\u{8}', '\u{c}', '\u{1f}', '\u{7f}', 'é', '日',
    '😀',
];

pub(super) fn arb_text() -> impl Strategy<Value = String> {
    vec(
        prop_oneof![
            3 => any::<char>(),
            2 => select(SPECIAL_CHARS.to_vec()),
            2 => proptest::char::range('a', 'z'),
        ],
        0..12,
    )
    .prop_map(|chars| chars.into_iter().collect())
}

// A number token the reader accepts and the writer copies verbatim.
pub(super) fn arb_number() -> impl Strategy<Value = String> {
    "-?(0|[1-9][0-9]{0,5})(\\.[0-9]{1,4})?([eE][+-]?[0-9]{1,2})?"
}

// Object keys: the snapshot envelope and property names the checker reads, mixed with noise.
fn arb_key() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => select(vec![
            "id", "kind", "from", "to", "relation", "asserting_source", "value", "source_url",
            "evidence_kind", "status", "claims", "name", "resolution_rule", "resolved_value",
        ])
        .prop_map(str::to_owned),
        1 => arb_text(),
    ]
}

// Bounded-depth, bounded-width documents so each case stays small and fast.
pub(super) fn arb_json() -> impl Strategy<Value = Json> {
    let leaf = prop_oneof![
        Just(()).prop_map(|()| Json::Null),
        any::<bool>().prop_map(Json::Bool),
        arb_number().prop_map(Json::Num),
        arb_text().prop_map(Json::Str),
    ];
    leaf.prop_recursive(4, 40, 5, |inner| {
        prop_oneof![
            vec(inner.clone(), 0..5).prop_map(Json::Arr),
            vec((arb_key(), inner), 0..5).prop_map(Json::Obj),
        ]
    })
}
