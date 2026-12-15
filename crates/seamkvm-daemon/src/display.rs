use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;
use tracing::{debug, info};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::ConnectionExt;
use x11rb::rust_connection::RustConnection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenBounds {
    pub min_x: i32,
    pub min_y: i32,
    pub width: u32,
    pub height: u32,
}

impl ScreenBounds {
    pub fn from_size(width: u32, height: u32) -> Self {
        Self {
            min_x: 0,
            min_y: 0,
            width: width.max(1),
            height: height.max(1),
        }
    }
}

pub enum DisplayBackend {
    Hyprland(HyprlandBackend),
    X11(X11Backend),
    None,
}

impl DisplayBackend {
    pub fn detect() -> Self {
        if let Some(hypr) = HyprlandBackend::detect() {
            info!("display backend: Hyprland IPC");
            return Self::Hyprland(hypr);
        }
        if is_wayland_session() {
            info!("Wayland session detected without Hyprland IPC; skipping XWayland backend");
            return Self::None;
        }
        if let Some(x11) = X11Backend::detect() {
            info!("display backend: X11 (x11rb)");
            return Self::X11(x11);
        }
        info!("display backend: none (fallback to evdev delta estimation)");
        Self::None
    }

    pub fn has_cursor_sync(&self) -> bool {
        !matches!(self, Self::None)
    }

    pub fn detect_if_none(&mut self) -> bool {
        if !matches!(self, Self::None) {
            return false;
        }
        if let Some(hypr) = HyprlandBackend::detect() {
            info!("display backend detected: Hyprland IPC");
            *self = Self::Hyprland(hypr);
            return true;
        }
        if !is_wayland_session() {
            if let Some(x11) = X11Backend::detect() {
                info!("display backend detected: X11 (x11rb)");
                *self = Self::X11(x11);
                return true;
            }
        }
        false
    }

    pub fn screen_bounds(&mut self) -> Option<ScreenBounds> {
        match self {
            Self::Hyprland(b) => b.screen_bounds(),
            Self::X11(b) => b.screen_bounds(),
            Self::None => None,
        }
    }

    pub fn normalized_cursor(&mut self, bounds: ScreenBounds) -> Option<(f64, f64)> {
        let (x, y) = match self {
            Self::Hyprland(b) => b.cursor_pos()?,
            Self::X11(b) => b.cursor_pos()?,
            Self::None => return None,
        };
        Some((x - bounds.min_x as f64, y - bounds.min_y as f64))
    }

    pub fn move_cursor_normalized(&mut self, bounds: ScreenBounds, x: f64, y: f64) {
        let clamped_x = x.clamp(0.0, bounds.width.saturating_sub(1) as f64);
        let clamped_y = y.clamp(0.0, bounds.height.saturating_sub(1) as f64);
        let abs_x = bounds.min_x + clamped_x.round() as i32;
        let abs_y = bounds.min_y + clamped_y.round() as i32;
        match self {
            Self::Hyprland(b) => b.move_cursor(abs_x, abs_y),
            Self::X11(b) => b.move_cursor(abs_x, abs_y),
            Self::None => {}
        }
    }
}

pub struct HyprlandBackend {
    socket_path: PathBuf,
}

impl HyprlandBackend {
    fn detect() -> Option<Self> {
        let socket_path = find_hyprland_socket()?;
        Some(Self { socket_path })
    }

    fn send_cmd(&mut self, cmd: &str) -> Option<Vec<u8>> {
        if let Some(resp) = send_hyprland_cmd(&self.socket_path, cmd) {
            return Some(resp);
        }
        if let Some(new_path) = find_hyprland_socket() {
            self.socket_path = new_path;
            return send_hyprland_cmd(&self.socket_path, cmd);
        }
        None
    }

    fn screen_bounds(&mut self) -> Option<ScreenBounds> {
        let raw = self.send_cmd("j/monitors")?;
        parse_hyprland_monitors(&raw)
    }

    fn cursor_pos(&mut self) -> Option<(f64, f64)> {
        let raw = self.send_cmd("cursorpos")?;
        let text = std::str::from_utf8(&raw).ok()?;
        parse_hyprland_cursorpos(text)
    }

    fn move_cursor(&mut self, x: i32, y: i32) {
        let cmd = format!("dispatch movecursor {x} {y}");
        let _ = self.send_cmd(&cmd);
    }
}

fn send_hyprland_cmd(path: &PathBuf, cmd: &str) -> Option<Vec<u8>> {
    let mut stream = UnixStream::connect(path).ok()?;
    let timeout = Some(Duration::from_millis(100));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);
    stream.write_all(cmd.as_bytes()).ok()?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn find_hyprland_socket() -> Option<PathBuf> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/user/1000"));
    let hypr_dir = runtime_dir.join("hypr");

    if let Ok(sig) = std::env::var("HYPRLAND_INSTANCE_SIGNATURE") {
        let sock = hypr_dir.join(sig).join(".socket.sock");
        if UnixStream::connect(&sock).is_ok() {
            return Some(sock);
        }
    }

    let entries = std::fs::read_dir(&hypr_dir).ok()?;
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let sock = entry.path().join(".socket.sock");
        if sock.exists() {
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            candidates.push((mtime, sock));
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates
        .into_iter()
        .map(|(_, p)| p)
        .find(|p| UnixStream::connect(p).is_ok())
}

pub fn parse_hyprland_monitors(raw: &[u8]) -> Option<ScreenBounds> {
    let json: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let arr = json.as_array()?;

    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    let mut found = false;

    for mon in arr {
        if mon
            .get("disabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            continue;
        }
        let raw_w = mon.get("width").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let raw_h = mon.get("height").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if raw_w <= 0.0 || raw_h <= 0.0 {
            continue;
        }
        let transform = mon.get("transform").and_then(|v| v.as_u64()).unwrap_or(0);
        let (phys_w, phys_h) = if transform % 2 == 1 {
            (raw_h, raw_w)
        } else {
            (raw_w, raw_h)
        };
        let scale = mon
            .get("scale")
            .and_then(|v| v.as_f64())
            .filter(|&s| s > 0.0)
            .unwrap_or(1.0);
        let logical_w = (phys_w / scale).round() as i32;
        let logical_h = (phys_h / scale).round() as i32;
        if logical_w <= 0 || logical_h <= 0 {
            continue;
        }
        let x = mon.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let y = mon.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;

        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x + logical_w);
        max_y = max_y.max(y + logical_h);
        found = true;
    }

    if !found || max_x <= min_x || max_y <= min_y {
        return None;
    }

    Some(ScreenBounds {
        min_x,
        min_y,
        width: (max_x - min_x) as u32,
        height: (max_y - min_y) as u32,
    })
}

pub fn parse_hyprland_cursorpos(text: &str) -> Option<(f64, f64)> {
    let (x_str, y_str) = text.trim().split_once(',')?;
    let x = x_str.trim().parse::<f64>().ok()?;
    let y = y_str.trim().parse::<f64>().ok()?;
    Some((x, y))
}

pub struct X11Backend {
    conn: Option<(RustConnection, u32)>,
}

impl X11Backend {
    fn detect() -> Option<Self> {
        let conn = connect_x11()?;
        Some(Self { conn: Some(conn) })
    }

    fn ensure_conn(&mut self) -> Option<&(RustConnection, u32)> {
        if self.conn.is_none() {
            self.conn = connect_x11();
        }
        self.conn.as_ref()
    }

    fn screen_bounds(&mut self) -> Option<ScreenBounds> {
        for attempt in 0..2 {
            let (conn, root) = self.ensure_conn()?;
            if let Ok(cookie) = conn.get_geometry(*root) {
                if let Ok(geom) = cookie.reply() {
                    return Some(ScreenBounds {
                        min_x: 0,
                        min_y: 0,
                        width: (geom.width as u32).max(1),
                        height: (geom.height as u32).max(1),
                    });
                }
            }
            if attempt == 0 {
                self.conn = None;
            }
        }
        None
    }

    fn cursor_pos(&mut self) -> Option<(f64, f64)> {
        for attempt in 0..2 {
            let (conn, root) = self.ensure_conn()?;
            if let Ok(cookie) = conn.query_pointer(*root) {
                if let Ok(reply) = cookie.reply() {
                    return Some((reply.root_x as f64, reply.root_y as f64));
                }
            }
            if attempt == 0 {
                self.conn = None;
            }
        }
        None
    }

    fn move_cursor(&mut self, x: i32, y: i32) {
        let Some((conn, root)) = self.ensure_conn() else {
            return;
        };
        let x16 = x.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        let y16 = y.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        if conn
            .warp_pointer(x11rb::NONE, *root, 0, 0, 0, 0, x16, y16)
            .is_err()
            || conn.flush().is_err()
        {
            debug!("X11 warp_pointer failed, resetting connection");
            self.conn = None;
        }
    }
}

fn is_wayland_session() -> bool {
    let session_type = std::env::var("XDG_SESSION_TYPE").ok();
    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    is_wayland_env(session_type.as_deref(), wayland_display.as_deref())
}

fn is_wayland_env(session_type: Option<&str>, wayland_display: Option<&str>) -> bool {
    session_type.is_some_and(|s| s.eq_ignore_ascii_case("wayland"))
        || wayland_display.is_some_and(|d| !d.trim().is_empty())
}

fn connect_x11() -> Option<(RustConnection, u32)> {
    let mut displays: Vec<Option<&str>> = vec![None];
    if std::env::var_os("DISPLAY").is_none() {
        displays.push(Some(":0"));
        displays.push(Some(":1"));
    }
    for disp in displays {
        if let Ok((conn, screen_num)) = RustConnection::connect(disp) {
            if let Some(root) = conn.setup().roots.get(screen_num).map(|s| s.root) {
                return Some((conn, root));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hyprland_monitors_handles_scale_rotation_and_disabled() {
        let json = br#"[
            {"x": 0, "y": 0, "width": 2560, "height": 1440, "scale": 1.25, "transform": 0, "disabled": false},
            {"x": -1080, "y": 0, "width": 1920, "height": 1080, "scale": 1.0, "transform": 1, "disabled": false},
            {"x": 5000, "y": 0, "width": 1920, "height": 1080, "scale": 1.0, "transform": 0, "disabled": true}
        ]"#;
        let bounds = parse_hyprland_monitors(json).unwrap();
        // 2560/1.25 = 2048, 1440/1.25 = 1152; rotated second monitor: 1080x1920 at x=-1080
        assert_eq!(
            bounds,
            ScreenBounds {
                min_x: -1080,
                min_y: 0,
                width: 3128,
                height: 1920,
            }
        );
    }

    #[test]
    fn parse_hyprland_cursorpos_parses_positive_and_negative() {
        assert_eq!(
            parse_hyprland_cursorpos("1234, 567\n"),
            Some((1234.0, 567.0))
        );
        assert_eq!(
            parse_hyprland_cursorpos(" -50 , 120 "),
            Some((-50.0, 120.0))
        );
        assert_eq!(parse_hyprland_cursorpos("invalid"), None);
    }

    #[test]
    fn wayland_guard_skips_xwayland_sessions() {
        assert!(is_wayland_env(Some("wayland"), None));
        assert!(is_wayland_env(Some("Wayland"), None));
        assert!(!is_wayland_env(Some("x11"), None));
        assert!(is_wayland_env(None, Some("wayland-0")));
        assert!(!is_wayland_env(None, Some("")));
        assert!(!is_wayland_env(None, None));
    }
}
