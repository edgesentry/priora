#!/usr/bin/env bash
# Run Miri on a bounded subset of priora's pure-logic unit tests.
# Filesystem isolation is disabled because some schema/intent tests read
# committed fixture files; proptest cases are bounded to keep runtime under 5m.
set -euo pipefail

export MIRIFLAGS="${MIRIFLAGS:--Zmiri-disable-isolation}"
export PROPTEST_CASES="${PROPTEST_CASES:-4}"

TESTS=(
  "conflict::tests"
  "diff_summary::tests"
  "sha256::tests::nist_vectors"
  "conditions::tests::a_conditions_object_parses_and_a_missing_one_is_none"
  "conditions::tests::normalization_folds_case_and_punctuation_but_not_edits"
  "tests::proptest_conflict"
  "tests::check_schema"
)

for filter in "${TESTS[@]}"; do
  echo "==> Miri: ${filter}"
  cargo +nightly miri test --lib "${filter}"
done
