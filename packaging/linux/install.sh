#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

BIN_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/256x256/apps"

if [[ -x "${SCRIPT_DIR}/lyra" && -x "${SCRIPT_DIR}/lyra-login" ]]; then
  LYRA_BIN="${SCRIPT_DIR}/lyra"
  LOGIN_BIN="${SCRIPT_DIR}/lyra-login"
  DESKTOP_SRC="${SCRIPT_DIR}/lyra.desktop"
  ICON_SRC="${SCRIPT_DIR}/lyra.png"
elif [[ -x "${REPO_ROOT}/target/release/lyra" && -x "${REPO_ROOT}/target/release/lyra-login" ]]; then
  LYRA_BIN="${REPO_ROOT}/target/release/lyra"
  LOGIN_BIN="${REPO_ROOT}/target/release/lyra-login"
  DESKTOP_SRC="${SCRIPT_DIR}/lyra.desktop"
  ICON_SRC="${REPO_ROOT}/packaging/icons/lyra_256.png"
else
  echo "Error: Release binaries not found. Run 'cargo build --workspace --release' first or run from an extracted release archive." >&2
  exit 1
fi

mkdir -p "${BIN_DIR}" "${APP_DIR}" "${ICON_DIR}"

install -Dm755 "${LYRA_BIN}" "${BIN_DIR}/lyra"
install -Dm755 "${LOGIN_BIN}" "${BIN_DIR}/lyra-login"
install -Dm644 "${DESKTOP_SRC}" "${APP_DIR}/lyra.desktop"
if [[ -f "${ICON_SRC}" ]]; then
  install -Dm644 "${ICON_SRC}" "${ICON_DIR}/lyra.png"
fi

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "${APP_DIR}" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -f -t "${HOME}/.local/share/icons/hicolor" >/dev/null 2>&1 || true
fi

echo "Installed Lyra to ${BIN_DIR}/lyra (with isolated login helper ${BIN_DIR}/lyra-login)."
case ":${PATH}:" in
  *":${BIN_DIR}:"*) ;;
  *) echo "Note: Add ${BIN_DIR} to your PATH to launch 'lyra' from the terminal." ;;
esac
