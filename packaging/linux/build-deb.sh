#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:-0.1.0}"
ARCH="${2:-amd64}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
OUT_DIR="${REPO_ROOT}/dist"
STAGE="${OUT_DIR}/deb-stage"

rm -rf "${STAGE}"
mkdir -p \
  "${STAGE}/DEBIAN" \
  "${STAGE}/usr/bin" \
  "${STAGE}/usr/share/applications" \
  "${STAGE}/usr/share/icons/hicolor/256x256/apps"

install -Dm755 "${REPO_ROOT}/target/release/lyra" "${STAGE}/usr/bin/lyra"
install -Dm755 "${REPO_ROOT}/target/release/lyra-login" "${STAGE}/usr/bin/lyra-login"
install -Dm644 "${SCRIPT_DIR}/lyra.desktop" "${STAGE}/usr/share/applications/lyra.desktop"
install -Dm644 "${REPO_ROOT}/packaging/icons/lyra_256.png" "${STAGE}/usr/share/icons/hicolor/256x256/apps/lyra.png"

INSTALLED_KB="$(du -sk "${STAGE}/usr" | awk '{print $1}')"

cat > "${STAGE}/DEBIAN/control" <<EOF
Package: lyra
Version: ${VERSION}
Section: sound
Priority: optional
Architecture: ${ARCH}
Installed-Size: ${INSTALLED_KB}
Maintainer: ixo-project <https://github.com/ixo-project/lyra>
Depends: libasound2t64 | libasound2, libfontconfig1, libdbus-1-3
Recommends: libwebkit2gtk-4.1-0, yt-dlp, ffmpeg
Homepage: https://github.com/ixo-project/lyra
Description: Ultra-lightweight desktop YouTube Music client
 Fast, low-RAM desktop YouTube Music player written in Rust and Slint
 with streaming playback, synced lyrics, offline downloads, and Discord RPC.
EOF

mkdir -p "${OUT_DIR}"
DEB_PATH="${OUT_DIR}/lyra_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "${STAGE}" "${DEB_PATH}"
rm -rf "${STAGE}"
echo "Built ${DEB_PATH}"
