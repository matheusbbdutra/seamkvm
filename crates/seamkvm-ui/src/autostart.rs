use std::path::PathBuf;
use std::process::Command;

fn service_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("systemd/user/seamkvmd.service"))
}

fn autostart_desktop_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("autostart/seamkvm-ui.desktop"))
}

pub fn is_enabled() -> bool {
    service_path().map_or(false, |p| p.exists())
        && autostart_desktop_path().map_or(false, |p| p.exists())
}

pub fn set_enabled(enable: bool) {
    let Some(svc) = service_path() else { return };
    let Some(desk) = autostart_desktop_path() else { return };

    if enable {
        if let Some(p) = svc.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        if let Some(p) = desk.parent() {
            let _ = std::fs::create_dir_all(p);
        }

        let exe = std::env::current_exe().ok();
        let daemon_bin = exe
            .as_ref()
            .and_then(|p| p.parent())
            .map(|d| d.join("seamkvmd"))
            .filter(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from("seamkvmd"));
        let ui_bin = exe.unwrap_or_else(|| PathBuf::from("seamkvm-ui"));

        let unit = format!(
            "[Unit]\nDescription=seamkvm KVM daemon\nAfter=graphical-session.target network-online.target\n\n[Service]\nExecStart={}\nRestart=on-failure\nRestartSec=2\n\n[Install]\nWantedBy=default.target\n",
            daemon_bin.display()
        );
        let desktop = format!(
            "[Desktop Entry]\nType=Application\nName=seamkvm\nExec={} --minimized\nIcon=seamkvm\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
            ui_bin.display()
        );

        let _ = std::fs::write(&svc, unit);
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
