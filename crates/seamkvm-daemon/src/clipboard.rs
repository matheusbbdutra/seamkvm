use crate::net::SharedState;
use seamkvm_core::protocol::WireMessage;
use sha2::{Digest, Sha256};
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tracing::{info, warn};

#[derive(Default)]
pub struct ClipboardTracker {
    last_hash: Option<String>,
}

impl ClipboardTracker {
    pub fn should_send(&mut self, text: &str) -> bool {
        if text.is_empty() || text.len() > 512 * 1024 {
            return false;
        }
        let h = hash_text(text);
        if self.last_hash.as_deref() == Some(h.as_str()) {
            return false;
        }
        self.last_hash = Some(h);
        true
    }

    pub fn mark_received(&mut self, text: &str) {
        self.last_hash = Some(hash_text(text));
    }
}

fn hash_text(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hex::encode(hasher.finalize())
}

/// Nome do display Wayland para passar a wl-paste/wl-copy.
///
/// Sob systemd o daemon nasce sem WAYLAND_DISPLAY no ambiente (a unit
/// não importa o ambiente da sessão gráfica); nesse caso varremos
/// $XDG_RUNTIME_DIR atrás do socket wayland-*, como find_hyprland_socket
/// já faz para o socket do Hyprland, preferindo o primeiro que aceite
/// conexão (socket arquivo pode ser resto de compositor morto).
fn wayland_display_name_from(
    env_display: Option<&OsStr>,
    runtime_dir: Option<&Path>,
) -> Option<OsString> {
    // Valor explícito do ambiente é estado de sessão; confiamos nele como veio.
    if let Some(v) = env_display {
        if !v.is_empty() {
            return Some(v.to_os_string());
        }
    }
    let runtime = runtime_dir?;
    let mut candidates: Vec<(SystemTime, OsString)> = Vec::new();
    for entry in std::fs::read_dir(runtime).ok()?.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        let Some(n) = s.strip_prefix("wayland-") else {
            continue;
        };
        if n.parse::<u32>().is_err() {
            continue;
        }
        let is_socket = entry.file_type().map(|t| t.is_socket()).unwrap_or(false);
        if !is_socket {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        candidates.push((mtime, name));
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    if let Some((_, name)) = candidates
        .iter()
        .find(|(_, name)| UnixStream::connect(runtime.join(name)).is_ok())
    {
        return Some(name.clone());
    }
    candidates.into_iter().next().map(|(_, name)| name)
}

fn wayland_display_name() -> Option<OsString> {
    let env_display = std::env::var_os("WAYLAND_DISPLAY");
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    wayland_display_name_from(env_display.as_deref(), runtime_dir.as_deref())
}

fn wl_paste_command(display: &OsStr) -> Command {
    let mut cmd = Command::new("wl-paste");
    cmd.env("WAYLAND_DISPLAY", display)
        .args(["--no-newline", "--type", "text/plain"]);
    cmd
}

fn wl_copy_command(display: &OsStr) -> Command {
    let mut cmd = Command::new("wl-copy");
    cmd.env("WAYLAND_DISPLAY", display)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

static WL_PASTE_SPAWN_WARNED: AtomicBool = AtomicBool::new(false);

pub fn read_clipboard_text() -> Option<String> {
    if let Some(display) = wayland_display_name() {
        match wl_paste_command(&display).output() {
            Ok(out) if out.status.success() => {
                return String::from_utf8(out.stdout).ok();
            }
            Ok(_) => {}
            Err(e) => {
                if !WL_PASTE_SPAWN_WARNED.swap(true, Ordering::Relaxed) {
                    warn!("wl-paste não pôde ser executado: {e}");
                }
            }
        }
    }
    if let Ok(out) = Command::new("xclip")
        .args(["-o", "-selection", "clipboard"])
        .output()
    {
        if out.status.success() {
            return String::from_utf8(out.stdout).ok();
        }
    }
    None
}

pub fn write_clipboard_text(text: &str) {
    if let Some(display) = wayland_display_name() {
        match wl_copy_command(&display).spawn() {
            Ok(mut child) => {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(text.as_bytes());
                }
                let _ = child.wait();
                return;
            }
            Err(e) => warn!("wl-copy falhou ({e}); tentando xclip"),
        }
    }
    match Command::new("xclip")
        .args(["-i", "-selection", "clipboard"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
        Err(e) => warn!("clipboard: sem wl-copy utilizável e xclip falhou: {e}"),
    }
}

pub async fn run_clipboard_loop(state: Arc<SharedState>) {
    let mut interval = tokio::time::interval(Duration::from_millis(400));
    loop {
        interval.tick().await;
        let active =
            *state.connected.lock().unwrap() && state.config.lock().unwrap().clipboard_enabled;
        if !active {
            continue;
        }
        let Some(text) = read_clipboard_text() else {
            continue;
        };
        let send = state.clipboard_tracker.lock().unwrap().should_send(&text);
        if send {
            info!(
                "clipboard: texto local enviado ao peer ({} bytes)",
                text.len()
            );
            state.send_msg(WireMessage::ClipboardText(text));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn received_clipboard_is_not_echoed_back() {
        let mut tracker = ClipboardTracker::default();
        tracker.mark_received("hello from peer");
        assert!(!tracker.should_send("hello from peer"));
        assert!(tracker.should_send("new local copy"));
        assert!(!tracker.should_send("new local copy"));
    }

    fn clipboard_temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("seamkvm-clip-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn wayland_display_prefers_connectable_socket_over_newer_stale_one() {
        use std::os::unix::net::UnixListener;
        let dir = clipboard_temp_dir("live");
        let live = UnixListener::bind(dir.join("wayland-7")).unwrap();

        let stale_path = dir.join("wayland-8");
        let mut stale_is_newer = false;
        for _ in 0..200 {
            let _ = std::fs::remove_file(&stale_path);
            drop(UnixListener::bind(&stale_path).unwrap());
            let live_mtime = std::fs::metadata(dir.join("wayland-7"))
                .unwrap()
                .modified()
                .unwrap();
            let stale_mtime = std::fs::metadata(&stale_path).unwrap().modified().unwrap();
            if stale_mtime > live_mtime {
                stale_is_newer = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(stale_is_newer, "wayland-8 should be newer than wayland-7");

        std::fs::create_dir(dir.join("wayland-6")).unwrap();
        std::fs::write(dir.join("wayland-8.lock"), b"").unwrap();

        let from_scan = wayland_display_name_from(None, Some(&dir));
        let from_empty_env = wayland_display_name_from(Some(OsStr::new("")), Some(&dir));
        let from_env = wayland_display_name_from(Some(OsStr::new("wayland-9")), Some(&dir));
        let from_no_env = wayland_display_name_from(None, None);

        drop(live);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(from_scan.as_deref(), Some(OsStr::new("wayland-7")));
        assert_eq!(from_empty_env.as_deref(), Some(OsStr::new("wayland-7")));
        assert_eq!(from_env.as_deref(), Some(OsStr::new("wayland-9")));
        assert_eq!(from_no_env, None);
    }

    #[test]
    fn wayland_display_falls_back_to_newest_when_none_connect() {
        use std::os::unix::net::UnixListener;
        let dir = clipboard_temp_dir("stale");
        drop(UnixListener::bind(dir.join("wayland-3")).unwrap());

        let resolved = wayland_display_name_from(None, Some(&dir));

        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(resolved.as_deref(), Some(OsStr::new("wayland-3")));
    }

    #[test]
    fn wl_commands_receive_wayland_display_env() {
        let paste = wl_paste_command(OsStr::new("wayland-7"));
        let copy = wl_copy_command(OsStr::new("wayland-7"));

        assert!(
            paste
                .get_envs()
                .any(|(k, v)| k == OsStr::new("WAYLAND_DISPLAY")
                    && v == Some(OsStr::new("wayland-7")))
        );
        assert!(
            copy.get_envs()
                .any(|(k, v)| k == OsStr::new("WAYLAND_DISPLAY")
                    && v == Some(OsStr::new("wayland-7")))
        );
    }
}
