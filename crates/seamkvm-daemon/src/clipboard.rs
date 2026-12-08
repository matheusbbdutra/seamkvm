use crate::net::SharedState;
use seamkvm_core::protocol::WireMessage;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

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

pub fn read_clipboard_text() -> Option<String> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        if let Ok(out) = Command::new("wl-paste")
            .args(["--no-newline", "--type", "text/plain"])
            .output()
        {
            if out.status.success() {
                return String::from_utf8(out.stdout).ok();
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
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        if let Ok(mut child) = Command::new("wl-copy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
            return;
        }
    }
    if let Ok(mut child) = Command::new("xclip")
        .args(["-i", "-selection", "clipboard"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let _ = child.wait();
    }
}

pub async fn run_clipboard_loop(state: Arc<SharedState>) {
    let mut interval = tokio::time::interval(Duration::from_millis(400));
    loop {
        interval.tick().await;
        let active = *state.connected.lock().unwrap()
            && state.config.lock().unwrap().clipboard_enabled;
        if !active {
            continue;
        }
        let Some(text) = read_clipboard_text() else {
            continue;
        };
        let send = state.clipboard_tracker.lock().unwrap().should_send(&text);
        if send {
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
}
