# seamkvm

Software KVM minimalista em Rust para Linux (Wayland / X11) via `evdev` + `/dev/uinput`, com transporte TLS 1.3, pareamento por PIN de 6 dígitos, transição de borda configurável até 0–10ms e interface nativa GTK4 + libadwaita.

## Arquitetura (v0.1)

- `seamkvm-core`: configuração (`~/.config/seamkvm/config.toml`), protocolo binário (`bincode`), detector de borda com margem/cooldown configuráveis e esquema IPC.
- `seamkvm-daemon` (`seamkvmd`): captura `evdev` (`EVIOCGRAB`), injeção `/dev/uinput` com `ReleaseAll` automático, TLS 1.3 com pareamento por PIN, detecção de resolução no Hyprland e servidor IPC Unix socket.
- `seamkvm-cli` (`seamkvm`): CLI para `status` (`--json`, `--waybar`), `connect`, `disconnect`, `pairings`, `approve`, `reject`, `edge`, `position`, `switch`, `lock`/`unlock`, `clipboard`, `role`, `network`, `clear-trusted`, `shutdown`.
- `seamkvm-ui` (`seamkvm-ui`): janela única compacta em GTK4 (`v4_14`) + libadwaita (`v1_5`).

## Dependências de build

### CachyOS / Arch Linux
```bash
sudo pacman -S gtk4 libadwaita rust
```

### Ubuntu 24.04 (Noble)
```bash
sudo apt update
sudo apt install -y build-essential pkg-config libgtk-4-dev libadwaita-1-dev
```

## Build e testes
```bash
cargo test --workspace
cargo build --release --workspace
```

Binários gerados em `target/release/`: `seamkvmd`, `seamkvm`, `seamkvm-ui`.
A UI aceita `--minimized` (usado pelo autostart) e `seamkvm --version` imprime a versão.
Porta padrão: `24810/tcp` (mDNS em `5353/udp`).
Atalho de emergência local durante grab: `Ctrl+Alt+Escape`.

## Empacotamento (Release)

### Arch Linux / CachyOS (`.pkg.tar.zst`)
```bash
./packaging/arch/build-arch.sh
sudo pacman -U dist/seamkvm-0.5.0-1-x86_64.pkg.tar.zst
```

### Ubuntu 24.04 / Debian (`.deb`)
```bash
./packaging/deb/build-deb.sh
sudo apt install ./dist/seamkvm_0.5.0_amd64.deb
```
