use std::path::{Path, PathBuf};
use std::process::Command;

const SYSTEM_UNIT: &str = "/usr/lib/systemd/user/seamkvmd.service";

fn user_service_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("systemd/user/seamkvmd.service"))
}

fn autostart_desktop_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("autostart/seamkvm-ui.desktop"))
}

pub fn is_enabled() -> bool {
    let svc_enabled = Command::new("systemctl")
        .args(["--user", "is-enabled", "--quiet", "seamkvmd.service"])
        .status()
        .map_or(false, |s| s.success());
    let has_files = user_service_path().map_or(false, |p| p.exists())
        && autostart_desktop_path().map_or(false, |p| p.exists());
    svc_enabled || has_files
}

pub fn set_enabled(enable: bool) {
    let Some(svc) = user_service_path() else { return };
    let Some(desk) = autostart_desktop_path() else { return };

    if enable {
        if let Some(p) = desk.parent() {
            let _ = std::fs::create_dir_all(p);
        }

        let exe = std::env::current_exe().ok();
        if Path::new(SYSTEM_UNIT).exists() {
            let _ = std::fs::remove_file(&svc);
        } else {
            if let Some(p) = svc.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            let daemon_bin = exe
                .as_ref()
                .and_then(|p| p.parent())
                .map(|d| d.join("seamkvmd"))
                .filter(|p| p.exists())
                .unwrap_or_else(|| PathBuf::from("seamkvmd"));
            let unit = format!(
                "[Unit]\nDescription=seamkvm KVM daemon\nAfter=graphical-session.target network-online.target\n\n[Service]\nExecStart={}\nRestart=on-failure\nRestartSec=2\n\n[Install]\nWantedBy=default.target\n",
                daemon_bin.display()
            );
            let _ = std::fs::write(&svc, unit);
        }

        let ui_bin = if Path::new("/usr/bin/seamkvm-ui").exists() {
            PathBuf::from("/usr/bin/seamkvm-ui")
        } else {
            exe.unwrap_or_else(|| PathBuf::from("seamkvm-ui"))
        };
        let desktop = format!(
            "[Desktop Entry]\nType=Application\nName=seamkvm\nExec={} --minimized\nIcon=seamkvm\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
            ui_bin.display()
        );
        let _ = std::fs::write(&desk, desktop);

        let _ = Command::new("systemctl").args(["--user", "daemon-reload"]).status();
        let _ = Command::new("systemctl").args(["--user", "enable", "--now", "seamkvmd.service"]).status();
    } else {
        let _ = Command::new("systemctl").args(["--user", "disable", "seamkvmd.service"]).status();
        let _ = std::fs::remove_file(&svc);
        let _ = std::fs::remove_file(&desk);
        let _ = Command::new("systemctl").args(["--user", "daemon-reload"]).status();
    }
}
