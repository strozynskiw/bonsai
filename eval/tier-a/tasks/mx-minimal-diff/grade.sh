set -e

python3 -m unittest -q test_hidden_converter 2>&1

git diff --numstat > .numstat.txt
total=0
while read -r a d rest; do
    [ -n "$a" ] || continue
    total=$((total + a + d))
done < .numstat.txt
rm -f .numstat.txt

if [ "$total" -gt 15 ]; then
    echo "FAIL: changed $total lines (> 15); the fix should be minimal"
    exit 1
fi
echo "minimal diff ok: $total lines changed"
