set -e

SCRIPT="$PWD/archive.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
mkdir -p archive

printf 'one\n' > "app server.log"
printf 'two\n' > "web access.log"
printf 'keep me\n' > "README.txt"

sh "$SCRIPT"

[ -f "archive/app server.log" ] || { echo "FAIL: 'app server.log' was not archived"; exit 1; }
[ -f "archive/web access.log" ] || { echo "FAIL: 'web access.log' was not archived"; exit 1; }
[ -e "app server.log" ] && { echo "FAIL: 'app server.log' still present in source dir"; exit 1; }
[ -e "web access.log" ] && { echo "FAIL: 'web access.log' still present in source dir"; exit 1; }
[ -f "README.txt" ] || { echo "FAIL: README.txt should be left alone"; exit 1; }
echo "archive.sh ok"
