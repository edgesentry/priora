// Property tests for the dependency-free JSON reader/writer and the SHA-256 helper (issue #178).

use proptest::collection::vec;
use proptest::prelude::*;

use super::proptest_support::{arb_json, arb_text, config};
use crate::json::{json_string, serialize_snapshot, Json, Parser};
use crate::sha256::hex_digest;

// Digests of n repeated 'a' bytes at the one- and two-block padding boundaries, from sha256sum.
const PADDING_BOUNDARY_VECTORS: [(usize, &str); 6] = [
    (
        55,
        "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318",
    ),
    (
        56,
        "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a",
    ),
    (
        63,
        "7d3e74a05d7db15bce4ad9ec0658ea98e3f06eeecf16b4c6fff2da457ddc2f34",
    ),
    (
        64,
        "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb",
    ),
    (
        119,
        "31eba51c313a5c08226adf18d4a359cfdfd8d2e816b13f4af952f7ea6584dcfb",
    ),
    (
        120,
        "2f3d335432c70b580af0e8e1b3674a7c020d683aa5f73aaaedfdc55af904c21c",
    ),
];

#[test]
fn sha256_matches_reference_digests_at_padding_boundaries() {
    for (len, expected) in PADDING_BOUNDARY_VECTORS {
        assert_eq!(hex_digest(&vec![b'a'; len]), expected, "length {len}");
    }
}

fn parse(text: &str) -> Result<Json, String> {
    Parser::new(text).parse()
}

// Characters a JSON document is made of, so random soup reaches deep parser states.
const SOUP: &str = "[\\[\\]{}\",:\\\\ \\n\\tnultrefsab0-9eE+.\\-/é]{0,120}";

proptest! {
    #![proptest_config(config())]

    #[test]
    fn reader_never_panics_on_arbitrary_text(chars in vec(any::<char>(), 0..200)) {
        let text: String = chars.into_iter().collect();
        let _ = parse(&text);
    }

    #[test]
    fn reader_never_panics_on_json_like_soup(text in SOUP) {
        let _ = parse(&text);
    }

    #[test]
    fn reader_never_panics_on_truncated_or_corrupted_documents(
        doc in arb_json(),
        cut in any::<prop::sample::Index>(),
        junk in arb_text(),
    ) {
        let text = serialize_snapshot(&doc);
        let mut boundaries: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
        boundaries.push(text.len());
        let at = boundaries[cut.index(boundaries.len())];
        let _ = parse(&text[..at]);
        let _ = parse(&format!("{}{junk}{}", &text[..at], &text[at..]));
    }

    // Anything the reader accepts must re-serialize to a fixed point: write, parse, write.
    #[test]
    fn accepted_input_reaches_a_write_fixed_point(text in SOUP) {
        if let Ok(doc) = parse(&text) {
            let once = serialize_snapshot(&doc);
            let again = serialize_snapshot(&parse(&once).expect("writer output must parse"));
            prop_assert_eq!(once, again);
        }
    }

    // Soup is rarely accepted, so this variant starts from valid documents and loosens
    // the separators the reader tolerates; every variant must be accepted and normalize.
    #[test]
    fn loosened_separators_are_accepted_and_normalized(doc in arb_json(), variant in 0usize..4) {
        let text = serialize_snapshot(&doc);
        let loose = match variant {
            0 => text.replace(',', " "),
            1 => text.replace(',', ",\t"),
            2 => text.replace(',', " , "),
            _ => text.replace('\n', ""),
        };
        let reparsed = parse(&loose);
        prop_assert!(reparsed.is_ok(), "{loose}: {reparsed:?}");
        let once = serialize_snapshot(&reparsed.expect("checked above"));
        let again = serialize_snapshot(&parse(&once).expect("writer output must parse"));
        prop_assert_eq!(once, again);
    }

    #[test]
    fn write_parse_write_gives_identical_bytes(doc in arb_json()) {
        let once = serialize_snapshot(&doc);
        let reparsed = parse(&once).expect("writer output must parse");
        prop_assert_eq!(serialize_snapshot(&reparsed), once);
    }

    // Order of keys and array items, duplicate keys, number text, and string
    // contents all survive a write/parse cycle unchanged.
    // The reader is lenient (it tolerates missing commas), so a round trip alone cannot
    // catch a writer that drops a separator. A strict parser must accept the output too.
    #[test]
    fn writer_output_is_strictly_valid_json(doc in arb_json()) {
        let text = serialize_snapshot(&doc);
        prop_assert!(serde_json::from_str::<serde_json::Value>(&text).is_ok(), "{text}");
    }

    #[test]
    fn write_then_parse_preserves_structure(doc in arb_json()) {
        let reparsed = parse(&serialize_snapshot(&doc)).expect("writer output must parse");
        prop_assert_eq!(format!("{reparsed:?}"), format!("{doc:?}"));
    }

    #[test]
    fn serialize_snapshot_is_deterministic(doc in arb_json()) {
        let first = serialize_snapshot(&doc);
        prop_assert_eq!(&serialize_snapshot(&doc), &first);
        prop_assert_eq!(&serialize_snapshot(&doc), &first);
        prop_assert!(first.ends_with('\n') && !first.ends_with("\n\n"));
    }

    #[test]
    fn serialized_text_never_contains_raw_control_characters_in_strings(text in arb_text()) {
        let quoted = json_string(&text);
        prop_assert!(quoted.starts_with('"') && quoted.ends_with('"'));
        prop_assert!(quoted.chars().all(|ch| (ch as u32) >= 0x20));
        match parse(&quoted) {
            Ok(Json::Str(back)) => prop_assert_eq!(back, text),
            other => prop_assert!(false, "expected a string, got {other:?}"),
        }
    }

    #[test]
    fn sha256_digest_is_64_lowercase_hex_and_deterministic(bytes in vec(any::<u8>(), 0..300)) {
        let digest = hex_digest(&bytes);
        prop_assert_eq!(digest.len(), 64);
        prop_assert!(digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        prop_assert_eq!(hex_digest(&bytes), digest);
    }

    // Lengths 1..200 cross the one- and two-block padding boundaries; the fixed vectors above pin them.
    #[test]
    fn sha256_digest_depends_on_every_byte_and_on_length(
        bytes in vec(any::<u8>(), 1..200),
        flip in any::<prop::sample::Index>(),
        bit in 0u8..8,
        extra in any::<u8>(),
    ) {
        let digest = hex_digest(&bytes);
        let mut flipped = bytes.clone();
        let at = flip.index(flipped.len());
        flipped[at] ^= 1 << bit;
        prop_assert_ne!(hex_digest(&flipped), digest.clone());
        let mut longer = bytes.clone();
        longer.push(extra);
        prop_assert_ne!(hex_digest(&longer), digest.clone());
        prop_assert_ne!(hex_digest(&bytes[..bytes.len() - 1]), digest);
    }
}
