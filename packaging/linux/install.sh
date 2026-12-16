#!/bin/sh
# Installs Tabula for the current user: the program in ~/.local/bin, plus a menu entry and an
# icon. Run it from the unpacked folder: ./install.sh   Remove with: ./install.sh --uninstall
set -eu
here=$(cd "$(dirname "$0")" && pwd)
bin="$HOME/.local/bin"
apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
icons="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/256x256/apps"
if [ "${1:-}" = "--uninstall" ]; then
  rm -f "$bin/tabula" "$apps/tabula.desktop" "$icons/tabula.png"
  echo "Tabula removed. Your connections stay in ${XDG_CONFIG_HOME:-$HOME/.config}/tabula."
  exit 0
fi
mkdir -p "$bin" "$apps" "$icons"
install -m 755 "$here/tabula" "$bin/tabula"
install -m 644 "$here/tabula.png" "$icons/tabula.png"
sed "s|^Exec=.*|Exec=$bin/tabula|" "$here/tabula.desktop" > "$apps/tabula.desktop"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$apps" || true
echo "Tabula installed to $bin/tabula and added to the applications menu."
