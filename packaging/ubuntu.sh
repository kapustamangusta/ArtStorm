#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "$0")/.."
version=${VERSION:-0.1.0}
binary=${ARTSTORM_BINARY:-target/release/artstorm}
mkdir -p dist
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT

install -Dm755 "$binary" "$stage/usr/bin/artstorm"
install -Dm644 packaging/artstorm.desktop "$stage/usr/share/applications/artstorm.desktop"
mkdir -p "$stage/DEBIAN" "$stage/debian"
cat > "$stage/debian/control" <<'EOF'
Source: artstorm
Section: editors
Priority: optional
Maintainer: ArtStorm contributors

Package: artstorm
Architecture: any
Description: Native code editor
EOF
deps=$(cd -- "$stage" && dpkg-shlibdeps -O -eusr/bin/artstorm)
cat > "$stage/DEBIAN/control" <<EOF
Package: artstorm
Version: $version
Architecture: amd64
Section: editors
Priority: optional
Maintainer: ArtStorm contributors
Depends: ${deps#shlibs:Depends=}, libvulkan1, fonts-dejavu-core, fonts-dejavu-mono
Recommends: mesa-vulkan-drivers, xdg-desktop-portal, xdg-desktop-portal-gtk | xdg-desktop-portal-gnome
Description: Native code editor with Rust support
 Install rust-analyzer separately to enable language server features.
EOF
rm -r -- "$stage/debian"
dpkg-deb --root-owner-group --build "$stage" "dist/artstorm_${version}_amd64.deb"
