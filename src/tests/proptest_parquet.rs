// Deterministic property tests for untrusted Parquet bytes (issue #184).

use std::sync::OnceLock;

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed};

use super::proptest_support::config as support_config;
use crate::parquet::{
    read_table_bytes, read_table_column_names_bytes, table_with_production_columns_named,
    write_table_bytes, TableRow,
};

fn config() -> Config {
    Config {
        cases: 96,
        rng_seed: RngSeed::Fixed(184),
        ..support_config()
    }
}

fn valid_rows() -> Vec<TableRow> {
    vec![
        vec![
            ("id".to_owned(), Some("asset-one".to_owned())),
            ("kind".to_owned(), Some("Dataset".to_owned())),
            ("label".to_owned(), Some("first asset".to_owned())),
        ],
        vec![
            ("id".to_owned(), Some("asset-two".to_owned())),
            ("kind".to_owned(), Some("SimulationAsset".to_owned())),
            ("label".to_owned(), None),
        ],
    ]
}

fn valid_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let rows = valid_rows();
        let present: Vec<String> = rows[0].iter().map(|(name, _)| name.clone()).collect();
        let table = table_with_production_columns_named("nodes.parquet", &present, &rows)
            .expect("production table");
        write_table_bytes(&table, "proptest nodes.parquet").expect("write valid parquet bytes")
    })
}

#[test]
fn parquet_valid_writer_bytes_read_back_ok() {
    let bytes = valid_bytes();
    let rows = read_table_bytes(bytes, "valid proptest bytes").expect("valid rows must read");
    let names = read_table_column_names_bytes(bytes, "valid proptest bytes")
        .expect("valid column names must read");
    assert_eq!(rows.len(), 2);
    assert_eq!(names, vec!["id", "kind", "label"]);
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn parquet_arbitrary_bytes_never_panic(bytes in vec(any::<u8>(), 0..512)) {
        let _ = read_table_bytes(&bytes, "arbitrary proptest bytes");
        let _ = read_table_column_names_bytes(&bytes, "arbitrary proptest bytes");
    }

    #[test]
    fn parquet_truncated_valid_bytes_return_error(len in 0usize..valid_bytes().len()) {
        let truncated = &valid_bytes()[..len];
        prop_assert!(truncated.len() < valid_bytes().len());
        let rows = read_table_bytes(truncated, "truncated proptest bytes");
        let names = read_table_column_names_bytes(truncated, "truncated proptest bytes");
        prop_assert!(rows.is_err(), "truncated rows unexpectedly read: {rows:?}");
        prop_assert!(names.is_err(), "truncated columns unexpectedly read: {names:?}");
        prop_assert!(read_table_bytes(valid_bytes(), "untouched proptest bytes").is_ok());
    }

    #[test]
    fn parquet_corrupted_bytes_never_panic(
        flip in any::<prop::sample::Index>(),
        bit in 0u8..8,
    ) {
        let mut corrupted = valid_bytes().to_vec();
        let at = flip.index(corrupted.len());
        corrupted[at] ^= 1 << bit;
        let _ = read_table_bytes(&corrupted, "corrupted proptest bytes");
        let _ = read_table_column_names_bytes(&corrupted, "corrupted proptest bytes");
        prop_assert!(read_table_bytes(valid_bytes(), "untouched proptest bytes").is_ok());
        prop_assert!(read_table_column_names_bytes(valid_bytes(), "untouched proptest bytes").is_ok());
    }
}
