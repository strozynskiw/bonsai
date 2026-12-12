#!/usr/bin/env bash
# Check the linked entry and optimized modules, without guessing Cargo's hashed output paths.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../../../.." && pwd)"
cd "$root"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
cargo metadata --locked --no-deps --format-version=1 > "$scratch/metadata.json"
cargo check --locked --message-format=json > "$scratch/build.jsonl"
python3 - "$scratch/metadata.json" "$scratch/build.jsonl" "$scratch" <<'PY'
import json
import sys
from pathlib import Path
metadata = json.loads(Path(sys.argv[1]).read_text())
manifest = Path(metadata['workspace_root']) / 'Cargo.toml'
package = next(package['id'] for package in metadata['packages'] if Path(package['manifest_path']) == manifest)
messages = [json.loads(line) for line in Path(sys.argv[2]).read_text().splitlines() if line.startswith('{')]
build = next(message for message in reversed(messages) if message.get('reason') == 'build-script-executed' and message.get('package_id') == package)
assets = Path(build['out_dir']) / 'ui'
if not assets.is_dir():
    sys.exit('Cargo did not generate the embedded UI')
artifact = next(message for message in reversed(messages) if message.get('reason') == 'compiler-artifact' and message.get('package_id') == package and 'custom-build' in message.get('target', {}).get('kind', []))
executables = [filename for filename in artifact['filenames'] if Path(filename).suffix in ('', '.exe') and Path(filename).is_file()]
if len(executables) != 1:
    sys.exit('Cargo did not identify one UI asset compiler executable')
compiler = executables[0]
Path(sys.argv[3], 'assets').write_text(str(assets))
Path(sys.argv[3], 'compiler').write_text(compiler)
PY
assets="$(cat "$scratch/assets")"
python3 "$here/build-assets.py" "$(cat "$scratch/compiler")"
bash "$here/run.sh" "$assets"
