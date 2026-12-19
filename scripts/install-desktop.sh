#!/bin/sh
# Install the Goggles desktop entry and icon for the current user.
#
# Wayland compositors ignore icons set by the window itself; they find the
# icon through the .desktop file whose name matches the app id.
#
# Usage: scripts/install-desktop.sh [path-to-goggles-binary]
# Undo:  scripts/install-desktop.sh --uninstall
set -eu

repo=$(cd "$(dirname "$0")/.." && pwd)
data=${XDG_DATA_HOME:-$HOME/.local/share}
apps="$data/applications"
icons="$data/icons/hicolor/512x512/apps"

id=io.github.nascencestudio.Goggles

refresh() {
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$apps" || true
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$data/icons/hicolor" || true
    command -v kbuildsycoca6 >/dev/null 2>&1 && kbuildsycoca6 >/dev/null 2>&1 || true
}

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "$apps/$id.desktop" "$icons/$id.png" "$apps/goggles.desktop" "$icons/goggles.png"
    refresh
    echo "Removed Goggles desktop entry and icon."
    exit 0
fi

bin=${1:-}
if [ -z "$bin" ]; then
    for candidate in "$repo/target/release/goggles" "$repo/target/debug/goggles"; do
        if [ -x "$candidate" ]; then bin=$candidate; break; fi
    done
fi
if [ -z "$bin" ] || [ ! -x "$bin" ]; then
    echo "No goggles binary found; build it first (cargo build --release)" >&2
    exit 1
fi
bin=$(cd "$(dirname "$bin")" && pwd)/$(basename "$bin")

mkdir -p "$apps" "$icons"
# Entries from before the reverse-DNS app id.
rm -f "$apps/goggles.desktop" "$icons/goggles.png"
install -m 0644 "$repo/crates/goggles/assets/icon.png" "$icons/$id.png"
# Point Exec at the absolute binary path; quote it for the desktop-entry spec.
sed "s|^Exec=.*|Exec=\"$bin\"|" "$repo/packaging/$id.desktop" > "$apps/$id.desktop"
chmod 0644 "$apps/$id.desktop"
refresh
echo "Installed: $apps/$id.desktop (Exec=$bin)"
echo "Installed: $icons/$id.png"
