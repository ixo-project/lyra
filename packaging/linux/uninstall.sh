#!/usr/bin/env bash
set -euo pipefail

rm -f \
  "${HOME}/.local/bin/lyra" \
  "${HOME}/.local/bin/lyra-login" \
  "${HOME}/.local/share/applications/lyra.desktop" \
  "${HOME}/.local/share/icons/hicolor/256x256/apps/lyra.png"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "${HOME}/.local/share/applications" >/dev/null 2>&1 || true
fi

echo "Uninstalled Lyra binaries and desktop entry (user config in ~/.config/lyra kept intact)."
