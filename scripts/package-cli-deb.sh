#!/usr/bin/env bash
# Package the exact CLI executable that passed artifact qualification.
set -euo pipefail

[[ $# -eq 3 ]] || { echo "usage: $0 BINARY VERSION OUTPUT.deb" >&2; exit 2; }
root="$(cd "$(dirname "$0")/.." && pwd)"
binary="$1"
version="$2"
output="$3"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$ ]]
export BONSAI_DOTENV=0
[[ -x "$binary" && "$("$binary" --version)" == "bonsai $version" ]] ||
  { echo "CLI does not match the package version" >&2; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
pkg="$work/pkg"
install -Dm755 "$binary" "$pkg/usr/bin/bonsai"
install -Dm644 "$root/LICENSE" "$pkg/usr/share/doc/bonsai-cli/copyright"
completion() {
  "$binary" completions "$1" > "$work/completion"
  test -s "$work/completion"
  install -Dm644 "$work/completion" "$pkg/usr/share/$2"
}
completion bash bash-completion/completions/bonsai
completion zsh zsh/vendor-completions/_bonsai
completion fish fish/vendor_completions.d/bonsai.fish

mkdir -p "$pkg/DEBIAN" "$work/debian"
touch "$work/debian/control"
deps="$(cd "$work" && dpkg-shlibdeps -O pkg/usr/bin/bonsai)"
[[ "$deps" == shlibs:Depends=?* ]]
cat > "$pkg/DEBIAN/control" <<CONTROL
Package: bonsai-cli
Version: ${version/-/\~}
Architecture: $(dpkg --print-architecture)
Section: devel
Priority: optional
Maintainer: Bonsai maintainers <strozynskiw@users.noreply.github.com>
Homepage: https://github.com/strozynskiw/bonsai
Installed-Size: $(du -sk "$pkg/usr" | cut -f1)
Depends: ${deps#shlibs:Depends=}, ca-certificates
Recommends: git, bubblewrap
Description: Bonsai coding agent for terminals, browsers and editors
 Work on local projects from the terminal, run automated tasks or
 serve the built-in web interface. Includes shell completions.
CONTROL
dpkg-deb --root-owner-group --build "$pkg" "$output"
