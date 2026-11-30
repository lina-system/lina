#!/usr/bin/env bash
# Run from the checkout root. An unexpected pass, skip, or unrelated error fails this check.
set -euo pipefail
: "${TMPDIR:?set TMPDIR to the disposable run directory}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
export PATH="$CARGO_TARGET_DIR/debug:$PATH"
scratch=$(mktemp -d "$TMPDIR/store-reader-mutations.XXXXXX")
file=
restore() {
    if [[ -n $file ]]; then
        cp "$scratch/original" "$file"
        cmp "$scratch/original" "$file"
    fi
}
cleanup() {
    restore
    # A restored source also needs a restored binary on the next production call.
    if [[ -n ${rust_changed:-} ]]; then
        cargo build --locked -p lina-store-reader
    fi
    rm -rf -- "$scratch"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

for mutation in scope ordering fallback write prefix; do
    case $mutation in
        scope) target=crates/lina-store-reader/src/main.rs; reason='ordered UID/excerpt mismatch' ;;
        ordering) target=crates/lina-store-reader/src/search.rs; reason='ordered UID/content hash mismatch' ;;
        fallback) target=plugins/memory/lina/search.py; reason='Rust request reached the Python lexical reader' ;;
        write) target=crates/lina-store-reader/src/main.rs; reason='the reads changed the store' ;;
        prefix) target=agent/turn_context.py; reason='changed the system message' ;;
    esac
    cp "$target" "$scratch/original"
    file=$target
    python3 - "$mutation" "$file" <<'PY'
import sys
from pathlib import Path

mutation, filename = sys.argv[1:]
path = Path(filename)
source = path.read_text()
if mutation == "scope":
    # In serve mode skip binding after the first transaction. The previous
    # transaction's LOCAL setting expires, so the next role loses its own rows.
    marker = "    let client = match connection {"
    start = "    transaction\n        .query_one("
    end = "    let rows = query("
    assert all(source.count(s) == 1 for s in (marker, start, end))
    source = source.replace(marker, '    let bind = connection.is_none() || env::args().nth(1).as_deref() != Some("serve");\n' + marker)
    source = source.replace(start, "    if bind {\n" + start).replace(end, "    }\n" + end)
elif mutation == "ordering":
    assert source.count("ORDER BY score DESC, at DESC") == 1
    source = source.replace("ORDER BY score DESC, at DESC", "ORDER BY score DESC, at ASC")
elif mutation == "write":
    # The same values, written back: only the row versions change.
    marker = "    let rows = query("
    assert source.count(marker) == 1 and source.count("SET TRANSACTION READ ONLY") == 1
    source = source.replace("SET TRANSACTION READ ONLY", "SET TRANSACTION READ WRITE")
    update = '    transaction.execute("UPDATE memory.messages SET content = content", &[]).map_err(|_| Error::Read)?;\n'
    source = source.replace(marker, update + marker)
elif mutation == "prefix":
    marker = "    if agent.ephemeral_system_prompt:\n        effective_system ="
    assert source.count(marker) == 1
    leak = ("    from plugins.memory.lina import store_reader\n"
            '    effective_system = f"{effective_system}\\n{store_reader.backend()}"\n')
    source = source.replace(marker, leak + marker)
else:
    selector = 'store_reader.backend() == "python"'
    assert source.count(selector) == 1
    source = source.replace(selector, "True")
path.write_text(source)
PY
    if [[ $target == *.rs ]]; then
        rust_changed=1
        cargo build --locked -p lina-store-reader
    fi
    log="$scratch/$mutation.log"
    if scripts/run_tests.sh -j 1 --file-retries 0 tests/hermes_state/store_reader_parity/ -- \
        -p tests.hermes_state.store_reader_parity.zone --reader-zone=UTC --tb=short \
        -o "cache_dir=$TMPDIR/pytest-cache" --junitxml="$scratch/$mutation.xml" \
        -o junit_family=legacy > "$log" 2>&1; then
        echo "Expected $mutation to fail. See $log" >&2
        exit 1
    fi
    grep -Fq "$reason" "$log" || { echo "Failure did not identify $mutation" >&2; exit 1; }
    restore
    file=
    if [[ -n ${rust_changed:-} ]]; then
        cargo build --locked -p lina-store-reader
        unset rust_changed
    fi
    echo "$mutation detected and source restored"
done
