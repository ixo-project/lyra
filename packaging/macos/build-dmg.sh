#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:-0.1.1}"
ARCH="${2:-$(uname -m)}"
TARGET_DIR="${3:-}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
BIN_DIR="${TARGET_DIR:-${REPO_ROOT}/target/release}"
OUT_DIR="${REPO_ROOT}/dist"
STAGE="${OUT_DIR}/dmg-stage"
APP_BUNDLE="${STAGE}/Lyra.app"

rm -rf "${STAGE}"
mkdir -p "${APP_BUNDLE}/Contents/MacOS" "${APP_BUNDLE}/Contents/Resources"

install -m755 "${BIN_DIR}/lyra" "${APP_BUNDLE}/Contents/MacOS/lyra"
install -m755 "${BIN_DIR}/lyra-login" "${APP_BUNDLE}/Contents/MacOS/lyra-login"
sed "s/__VERSION__/${VERSION}/g" "${SCRIPT_DIR}/Info.plist" > "${APP_BUNDLE}/Contents/Info.plist"

if [[ -f "${SCRIPT_DIR}/lyra.icns" ]]; then
  install -m644 "${SCRIPT_DIR}/lyra.icns" "${APP_BUNDLE}/Contents/Resources/Lyra.icns"
elif [[ -f "${REPO_ROOT}/packaging/icons/lyra_1024.png" ]] && command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
  ICON_SRC="${REPO_ROOT}/packaging/icons/lyra_1024.png"
  ICONSET="${OUT_DIR}/Lyra.iconset"
  rm -rf "${ICONSET}"
  mkdir -p "${ICONSET}"
  for sz in 16 32 64 128 256 512; do
    sips -z "${sz}" "${sz}" "${ICON_SRC}" --out "${ICONSET}/icon_${sz}x${sz}.png" >/dev/null
    sz2=$((sz * 2))
    sips -z "${sz2}" "${sz2}" "${ICON_SRC}" --out "${ICONSET}/icon_${sz}x${sz}@2x.png" >/dev/null
  done
  iconutil -c icns "${ICONSET}" -o "${APP_BUNDLE}/Contents/Resources/Lyra.icns"
  rm -rf "${ICONSET}"
fi

ln -sf /Applications "${STAGE}/Applications"

mkdir -p "${OUT_DIR}"
DMG_PATH="${OUT_DIR}/lyra-${VERSION}-macos-${ARCH}.dmg"
rm -f "${DMG_PATH}"
hdiutil create -volname "Lyra ${VERSION}" -srcfolder "${STAGE}" -ov -format UDZO "${DMG_PATH}"
rm -rf "${STAGE}"
echo "Built ${DMG_PATH}"
