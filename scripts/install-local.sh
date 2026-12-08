#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_DIR="$HOME/.local/bin"
ICON_DIR="$HOME/.local/share/icons/hicolor/scalable/apps"
APP_DIR="$HOME/.local/share/applications"

mkdir -p "$BIN_DIR" "$ICON_DIR" "$APP_DIR"

cp -f "$REPO_ROOT/target/release/seamkvmd" "$BIN_DIR/"
cp -f "$REPO_ROOT/target/release/seamkvm" "$BIN_DIR/"
cp -f "$REPO_ROOT/target/release/seamkvm-ui" "$BIN_DIR/"
cp -f "$REPO_ROOT/assets/seamkvm.svg" "$ICON_DIR/seamkvm.svg"
cp -f "$REPO_ROOT/assets/dev.seamkvm.ui.desktop" "$APP_DIR/dev.seamkvm.ui.desktop"

echo "Instalado em $BIN_DIR, ícone em $ICON_DIR e atalho em $APP_DIR."
