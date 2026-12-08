#!/usr/bin/env bash
set -euo pipefail

if [[ "$EUID" -ne 0 ]]; then
  echo "Execute com sudo: sudo ./scripts/install-ubuntu.sh"
  exit 1
fi

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET_USER="${SUDO_USER:-$(id -un)}"

apt-get update
apt-get install -y build-essential pkg-config libgtk-4-dev libadwaita-1-dev wl-clipboard xclip acl

sudo -H -u "$TARGET_USER" env PATH="/home/$TARGET_USER/.cargo/bin:$PATH" \
  bash -c "cd '$REPO_ROOT' && cargo build --release --workspace"

install -m 755 "$REPO_ROOT/target/release/seamkvmd" /usr/local/bin/seamkvmd
install -m 755 "$REPO_ROOT/target/release/seamkvm" /usr/local/bin/seamkvm
install -m 755 "$REPO_ROOT/target/release/seamkvm-ui" /usr/local/bin/seamkvm-ui
install -Dm 644 "$REPO_ROOT/assets/seamkvm.svg" /usr/share/icons/hicolor/scalable/apps/seamkvm.svg
install -Dm 644 "$REPO_ROOT/assets/dev.seamkvm.ui.desktop" /usr/share/applications/dev.seamkvm.ui.desktop

groupadd -f input
groupadd -f uinput
usermod -aG input,uinput "$TARGET_USER"
modprobe uinput || true
echo "uinput" > /etc/modules-load.d/uinput.conf

chmod 0660 /dev/uinput || true
setfacl -m "u:$TARGET_USER:rw" /dev/uinput || true
for dev in /dev/input/event*; do
  setfacl -m "u:$TARGET_USER:rw" "$dev" || true
done

if command -v ufw &>/dev/null; then
  ufw allow 24810/tcp || true
  ufw allow 5353/udp || true
fi

echo "seamkvm instalado no Ubuntu! Abra seamkvm-ui na sua sessão."
