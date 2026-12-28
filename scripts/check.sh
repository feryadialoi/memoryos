#!/bin/sh
# The checks CI runs: `scripts/check.sh` for all, or `lint` or `test` for one. Needs jq, and Docker for
# the integration tests.
#
# `cargo test` runs one test program after another, and most of them wait for a database or a server.
# Here they are built once and then run a few at a time.
set -eu
cd "$(dirname "$0")/.."

# Not --all-features: that enables integration-local, which downloads a 481 MB model.
FEATURES=memoryos-store/integration,memoryos-store/integration-sqlite
FEATURES=$FEATURES,memoryos-ingest/integration,memoryos-ingest/integration-sqlite
FEATURES=$FEATURES,memoryos-retrieve/integration,memoryos-retrieve/integration-sqlite
FEATURES=$FEATURES,memoryos-server/integration,memoryos-server/integration-sqlite
FEATURES=$FEATURES,memoryos-eval/integration,memoryos-hooks/integration

lint() {
    cargo fmt --all --check
    # A folder of its own, because cargo lets only one build at a time use a folder. The two share no
    # compiled code: clippy only checks.
    cargo clippy --workspace --all-targets --all-features --locked --target-dir target/lint \
        -- -D warnings
}

# Both at once. The output of lint is kept back, so it does not mix with that of the tests.
all() {
    lint_log=$(mktemp)
    lint > "$lint_log" 2>&1 &
    lint_job=$!
    # In a shell of its own, so its clean-up on exit runs there.
    (tests) && tested=0 || tested=1
    wait "$lint_job" && linted=0 || linted=1
    if [ "$linted" = 0 ]; then echo "lint: ok"; else cat "$lint_log"; echo "FAILED lint"; fi
    rm -f "$lint_log"
    [ "$tested$linted" = 00 ]
}

tests() {
    out=$(mktemp -d)
    trap 'rm -rf "$out"' EXIT
    cargo test --workspace --locked --features "$FEATURES" --no-run \
        --message-format=json-render-diagnostics > "$out/build.json"
    jq -r 'select(.reason == "compiler-artifact" and .executable != null and .profile.test)
        | [(.manifest_path | rtrimstr("/Cargo.toml")), .executable, .target.name] | @tsv' \
        "$out/build.json" > "$out/programs"
    MEMORYOS_TEST_BINARY=$(jq -r 'select(.reason == "compiler-artifact" and .executable != null
        and (.profile.test | not) and .target.name == "memoryos") | .executable' "$out/build.json")
    export MEMORYOS_TEST_BINARY
    [ -x "$MEMORYOS_TEST_BINARY" ] || { echo "the memoryos program was not built" >&2; exit 1; }

    # The slowest programs first, or one of them would run alone at the end.
    awk -F '\t' '{ slow = $1 ~ /(hooks|eval|server|store)$/ && $3 ~ /^(integration|harness)$/
        print (slow ? 0 : 1) "\t" $0 }' "$out/programs" | sort -s -n -k 1,1 | cut -f 2- > "$out/order"
    # Not all at once: each program runs a test per processor already, and some tests check time limits.
    export OUT="$out"
    failed=0
    # shellcheck disable=SC2016
    tr '\n' '\0' < "$out/order" | xargs -0 -n 1 -P "${CHECK_JOBS:-3}" sh -c '
        folder=$(printf %s "$1" | cut -f 1)
        program=$(printf %s "$1" | cut -f 2)
        name="$(basename "$folder") $(printf %s "$1" | cut -f 3)"
        log="$OUT/$(basename "$program").log"
        if (cd "$folder" && "$program" > "$log" 2>&1); then
            echo "$name: $(grep "^test result" "$log")"
        else
            echo "FAILED $name"
            cat "$log"
            exit 1
        fi' check || failed=1
    # Only the SDK has examples in its documentation.
    cargo test --locked --doc -p memoryos-sdk > "$out/doc.log" 2>&1 && doc=0 || doc=$?
    [ "$doc" = 0 ] || { failed=1; cat "$out/doc.log"; }
    return "$failed"
}

case "${1:-all}" in
    lint) lint ;;
    test) tests ;;
    all) all ;;
    *) echo "usage: scripts/check.sh [lint|test]" >&2; exit 2 ;;
esac
