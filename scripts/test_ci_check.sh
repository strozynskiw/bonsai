#!/bin/sh
# Exercise the CI driver without compiling, contacting providers or starting evals.
set -eu

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cat > "$work/cargo" <<'STUB'
#!/bin/sh
echo "$1" >> "$steps"
if [ "$1" = test ]; then exit "$test_status"; fi
STUB
chmod +x "$work/cargo"
ln -s cargo "$work/python3"
export PATH="$work:$PATH" steps="$work/steps"

status=0
test_status=101 sh scripts/ci-check.sh > "$work/failure" 2>&1 || status=$?
if [ "$status" -ne 101 ] || [ "$(tail -1 "$steps")" != test ] || grep -q 'all checks passed' "$work/failure"; then
    cat "$work/failure"
    echo "Expected the first failing test to stop CI with its exit code." >&2
    exit 1
fi

test_status=0 sh scripts/ci-check.sh > "$work/success"
grep -q 'all checks passed' "$work/success"
