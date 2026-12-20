#!/bin/sh
# Builds redmibudsd and installs it with the GNOME Shell extension for the
# current user (no root needed). Run from anywhere inside the repository:
#   ./linux/install.sh            install / update
#   ./linux/install.sh --remove   uninstall
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
UUID=redmibuds@jankonicek.github.io
BUS_NAME=io.github.janKonicek.RedmiBuds
BIN_DIR=${XDG_BIN_HOME:-$HOME/.local/bin}
DATA=${XDG_DATA_HOME:-$HOME/.local/share}
SERVICE_FILE=$DATA/dbus-1/services/$BUS_NAME.service
EXT_DIR=$DATA/gnome-shell/extensions/$UUID

# Stops a running helper (without D-Bus starting one just to quit it).
stop_helper() {
    if gdbus call --session -d org.freedesktop.DBus -o /org/freedesktop/DBus \
        -m org.freedesktop.DBus.NameHasOwner "$BUS_NAME" 2>/dev/null | grep -q true; then
        gdbus call --session -d "$BUS_NAME" -o /io/github/janKonicek/RedmiBuds \
            -m "$BUS_NAME.Quit" >/dev/null 2>&1 || true
    fi
}

if [ "${1:-}" = "--remove" ]; then
    gnome-extensions disable "$UUID" 2>/dev/null || true
    stop_helper
    rm -rf "$EXT_DIR" "$SERVICE_FILE" "$BIN_DIR/redmibudsd"
    echo "Removed."
    exit 0
fi

command -v cargo >/dev/null || { echo "cargo not found: install Rust from https://rustup.rs" >&2; exit 1; }
pkg-config --exists dbus-1 2>/dev/null || {
    echo "libdbus headers missing: sudo apt install build-essential pkg-config libdbus-1-dev" >&2; exit 1; }

cd "$ROOT"
cargo build --release --bin redmibudsd

stop_helper
mkdir -p "$BIN_DIR" "$(dirname "$SERVICE_FILE")" "$EXT_DIR"
install -m 755 target/release/redmibudsd "$BIN_DIR/redmibudsd"
cat > "$SERVICE_FILE" <<SVC
[D-BUS Service]
Name=$BUS_NAME
Exec=$BIN_DIR/redmibudsd
SVC
cp -r "linux/gnome-extension/$UUID/." "$EXT_DIR/"

if gnome-extensions enable "$UUID" 2>/dev/null; then
    echo "Installed and enabled. If the tile does not show up, log out and back in."
else
    echo "Installed. GNOME loads new extensions at login: log out and back in, then run"
    echo "  gnome-extensions enable $UUID"
fi
