#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
DIST_DIR="$REPO_ROOT/dist"
VERSION="0.3.2"
PKG_NAME="seamkvm_${VERSION}_amd64"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "$WORK_DIR"' EXIT

if [[ "${1:-}" != "--skip-build" ]]; then
  (cd "$REPO_ROOT" && cargo build --release --workspace)
fi

mkdir -p "$DIST_DIR"
ROOT="$WORK_DIR/$PKG_NAME"
mkdir -p "$ROOT/DEBIAN" \
  "$ROOT/usr/bin" \
  "$ROOT/usr/share/icons/hicolor/scalable/apps" \
  "$ROOT/usr/share/applications" \
  "$ROOT/usr/lib/udev/rules.d" \
  "$ROOT/usr/lib/modules-load.d" \
  "$ROOT/usr/lib/systemd/user" \
  "$ROOT/usr/share/doc/seamkvm"

install -m 755 "$REPO_ROOT/target/release/seamkvmd" "$ROOT/usr/bin/seamkvmd"
install -m 755 "$REPO_ROOT/target/release/seamkvm" "$ROOT/usr/bin/seamkvm"
install -m 755 "$REPO_ROOT/target/release/seamkvm-ui" "$ROOT/usr/bin/seamkvm-ui"
install -m 644 "$REPO_ROOT/assets/seamkvm.svg" "$ROOT/usr/share/icons/hicolor/scalable/apps/seamkvm.svg"
install -m 644 "$REPO_ROOT/assets/dev.seamkvm.ui.desktop" "$ROOT/usr/share/applications/dev.seamkvm.ui.desktop"
install -m 644 "$REPO_ROOT/packaging/common/99-seamkvm.rules" "$ROOT/usr/lib/udev/rules.d/99-seamkvm.rules"
install -m 644 "$REPO_ROOT/packaging/common/seamkvm-uinput.conf" "$ROOT/usr/lib/modules-load.d/seamkvm-uinput.conf"
install -m 644 "$REPO_ROOT/packaging/common/seamkvmd.service" "$ROOT/usr/lib/systemd/user/seamkvmd.service"
install -m 644 "$REPO_ROOT/LICENSE-MIT" "$ROOT/usr/share/doc/seamkvm/copyright"

cat > "$ROOT/DEBIAN/control" <<EOF
Package: seamkvm
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: amd64
Depends: libgtk-4-1 (>= 4.14), libadwaita-1-0 (>= 1.5), wl-clipboard | xclip, acl
Maintainer: Matheus Dutra <matheusdutra@localhost>
Description: Minimalist Rust software KVM for Linux
 Software KVM using kernel evdev/uinput, TLS 1.3 with PIN pairing,
 mDNS discovery, text clipboard sync, and a native GTK4/libadwaita UI.
EOF

cat > "$ROOT/DEBIAN/postinst" <<'EOF'
#!/usr/bin/env bash
set -e

TARGET_USER="${SUDO_USER:-$(loginctl list-users --no-legend 2>/dev/null | awk '$1 >= 1000 {print $2; exit}')}"
groupadd -f input || true
if [[ -n "$TARGET_USER" ]]; then
  usermod -aG input "$TARGET_USER" || true
fi

modprobe uinput 2>/dev/null || true
udevadm control --reload-rules 2>/dev/null || true
udevadm trigger --subsystem-match=input 2>/dev/null || true
udevadm trigger --subsystem-match=misc 2>/dev/null || true

if [[ -n "$TARGET_USER" ]]; then
  setfacl -m "u:${TARGET_USER}:rw" /dev/uinput 2>/dev/null || true
  for dev in /dev/input/event*; do
    setfacl -m "u:${TARGET_USER}:rw" "$dev" 2>/dev/null || true
  done
fi

if command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q "Status: active"; then
  ufw allow 24810/tcp >/dev/null 2>&1 || true
  ufw allow 5353/udp >/dev/null 2>&1 || true
fi
EOF
chmod 755 "$ROOT/DEBIAN/postinst"

dpkg-deb --build --root-owner-group "$ROOT" "$DIST_DIR/${PKG_NAME}.deb"
ls -lh "$DIST_DIR/${PKG_NAME}.deb"
