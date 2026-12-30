#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:-0.1.0}"
ARCH="${2:-x86_64}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
OUT_DIR="${REPO_ROOT}/dist"
APPDIR="${OUT_DIR}/Lyra.AppDir"

rm -rf "${APPDIR}"
mkdir -p \
  "${APPDIR}/usr/bin" \
  "${APPDIR}/usr/share/applications" \
  "${APPDIR}/usr/share/icons/hicolor/256x256/apps"

install -Dm755 "${REPO_ROOT}/target/release/lyra" "${APPDIR}/usr/bin/lyra"
install -Dm755 "${REPO_ROOT}/target/release/lyra-login" "${APPDIR}/usr/bin/lyra-login"
install -Dm644 "${SCRIPT_DIR}/lyra.desktop" "${APPDIR}/lyra.desktop"
install -Dm644 "${SCRIPT_DIR}/lyra.desktop" "${APPDIR}/usr/share/applications/lyra.desktop"
install -Dm644 "${REPO_ROOT}/packaging/icons/lyra_256.png" "${APPDIR}/lyra.png"
install -Dm644 "${REPO_ROOT}/packaging/icons/lyra_256.png" "${APPDIR}/usr/share/icons/hicolor/256x256/apps/lyra.png"
ln -sf "lyra.png" "${APPDIR}/.DirIcon"

cat > "${APPDIR}/AppRun" <<'EOF'
#!/usr/bin/env bash
HERE="$(dirname "$(readlink -f "${0}")")"
export PATH="${HERE}/usr/bin:${PATH}"
exec "${HERE}/usr/bin/lyra" "$@"
EOF
chmod +x "${APPDIR}/AppRun"

TOOL="${APPIMAGETOOL:-appimagetool}"
if ! command -v "${TOOL}" >/dev/null 2>&1; then
  echo "Error: appimagetool not found in PATH (set APPIMAGETOOL=/path/to/appimagetool)." >&2
  exit 1
fi

mkdir -p "${OUT_DIR}"
OUT_APPIMAGE="${OUT_DIR}/lyra-${VERSION}-${ARCH}.AppImage"
ARCH="${ARCH}" "${TOOL}" --no-appstream "${APPDIR}" "${OUT_APPIMAGE}"
rm -rf "${APPDIR}"
echo "Built ${OUT_APPIMAGE}"
