#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
DIST_DIR="$REPO_ROOT/dist"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "$WORK_DIR"' EXIT

mkdir -p "$DIST_DIR"

cp "$REPO_ROOT/packaging/arch/PKGBUILD" "$WORK_DIR/"
cp "$REPO_ROOT/packaging/arch/seamkvm.install" "$WORK_DIR/"
cp "$REPO_ROOT/target/release/seamkvmd" "$WORK_DIR/"
cp "$REPO_ROOT/target/release/seamkvm" "$WORK_DIR/"
cp "$REPO_ROOT/target/release/seamkvm-ui" "$WORK_DIR/"
cp "$REPO_ROOT/assets/seamkvm.svg" "$WORK_DIR/"
cp "$REPO_ROOT/assets/dev.seamkvm.ui.desktop" "$WORK_DIR/"
cp "$REPO_ROOT/packaging/common/99-seamkvm.rules" "$WORK_DIR/"
cp "$REPO_ROOT/packaging/common/seamkvm-uinput.conf" "$WORK_DIR/"
cp "$REPO_ROOT/packaging/common/seamkvmd.service" "$WORK_DIR/"
cp "$REPO_ROOT/LICENSE-MIT" "$WORK_DIR/"

(cd "$WORK_DIR" && makepkg -f --nodeps)
mv -f "$WORK_DIR"/*.pkg.tar.zst "$DIST_DIR/"
ls -lh "$DIST_DIR"/*.pkg.tar.zst
