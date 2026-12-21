#!/usr/bin/env bash
# Build the native Debian package from the same executable pair as a local install.
set -euo pipefail

[[ $# -eq 4 ]] || { echo "usage: $0 APP AGENT VERSION OUTPUT.deb" >&2; exit 2; }
root="$(cd "$(dirname "$0")/.." && pwd)"
app="$1"
agent="$2"
version="$3"
output="$4"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$ ]]
[[ -x "$app" && "$(BONSAI_DOTENV=0 "$agent" --version)" == "bonsai $version" ]]
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
pkg="$work/pkg"
install -Dm755 "$app" "$pkg/usr/bin/bonsai-desktop"
install -Dm755 "$agent" "$pkg/usr/lib/bonsai-desktop/bonsai-agent"
install -Dm644 "$root/desktop/linux/dev.bonsai.desktop.metainfo.xml" \
  "$pkg/usr/share/metainfo/dev.bonsai.desktop.metainfo.xml"
install -Dm644 "$root/LICENSE" "$pkg/usr/share/doc/bonsai-desktop/copyright"
for size in 32 128; do
  install -Dm644 "$root/desktop/icons/${size}x${size}.png" \
    "$pkg/usr/share/icons/hicolor/${size}x${size}/apps/dev.bonsai.desktop.png"
done
mkdir -p "$pkg/usr/share/applications" "$pkg/DEBIAN" "$work/debian"
cat > "$pkg/usr/share/applications/dev.bonsai.desktop.desktop" <<'ENTRY'
[Desktop Entry]
Type=Application
Name=Bonsai
Comment=Work on local projects with the Bonsai coding agent
Exec=bonsai-desktop %f
Icon=dev.bonsai.desktop
Terminal=false
Categories=Development;
ENTRY
desktop-file-validate "$pkg/usr/share/applications/dev.bonsai.desktop.desktop"
# Resolve the libraries actually linked by both binaries on this build host.
touch "$work/debian/control"
deps="$(cd "$work" && dpkg-shlibdeps -O pkg/usr/bin/bonsai-desktop pkg/usr/lib/bonsai-desktop/bonsai-agent)"
[[ "$deps" == shlibs:Depends=?* ]]
cat > "$pkg/DEBIAN/control" <<CONTROL
Package: bonsai-desktop
Version: ${version/-/\~}
Architecture: $(dpkg --print-architecture)
Section: devel
Priority: optional
Maintainer: Bonsai maintainers <strozynskiw@users.noreply.github.com>
Homepage: https://github.com/strozynskiw/bonsai
Installed-Size: $(du -sk "$pkg/usr" | cut -f1)
Depends: ${deps#shlibs:Depends=}, ca-certificates, libayatana-appindicator3-1, librsvg2-2
Recommends: git, bubblewrap
Description: Bonsai Desktop with its own local coding agent
 Open projects, run tasks and review changes in a native desktop app.
CONTROL
dpkg-deb --root-owner-group --build "$pkg" "$output"
