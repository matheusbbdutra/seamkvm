use ksni::blocking::TrayMethods;
use ksni::menu::StandardItem;
use ksni::{Icon, MenuItem, Tray};
use std::sync::mpsc::Sender;

#[derive(Debug, Clone)]
pub enum TrayAction {
    ShowWindow,
    ToggleLock,
    Quit,
}

pub struct SeamTray {
    pub tx: Sender<TrayAction>,
    pub locked: bool,
}

impl Tray for SeamTray {
    fn id(&self) -> String {
        "seamkvm".into()
    }

    fn title(&self) -> String {
        "seamkvm".into()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        vec![build_tray_icon()]
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayAction::ShowWindow);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let lock_label = if self.locked {
            "Destravar cursor"
        } else {
            "Travar cursor nesta tela"
        };
        vec![
            MenuItem::Standard(StandardItem {
                label: "Mostrar seamkvm".into(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.tx.send(TrayAction::ShowWindow);
                }),
                ..Default::default()
            }),
            MenuItem::Standard(StandardItem {
                label: lock_label.into(),
                activate: Box::new(|tray: &mut Self| {
                    tray.locked = !tray.locked;
                    let _ = tray.tx.send(TrayAction::ToggleLock);
                }),
                ..Default::default()
            }),
            MenuItem::Separator,
            MenuItem::Standard(StandardItem {
                label: "Sair".into(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.tx.send(TrayAction::Quit);
                }),
                ..Default::default()
            }),
        ]
    }
}

pub fn spawn_tray(tx: Sender<TrayAction>) {
    std::thread::spawn(move || {
        let tray = SeamTray { tx, locked: false };
        let _handle = match tray.spawn() {
            Ok(h) => h,
            Err(e) => {
                eprintln!("tray error: {e}");
                return;
            }
        };
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    });
}

fn build_tray_icon() -> Icon {
    let w = 24usize;
    let h = 24usize;
    let mut data = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) * 4;
            let (a, r, g, b) = if (10..=11).contains(&x) && (4..=19).contains(&y) {
                // Costura cyan central
                (255, 56, 189, 248)
            } else if (2..=9).contains(&x) && (6..=17).contains(&y) {
                // Monitor esquerdo
                (255, 100, 116, 139)
            } else if (13..=21).contains(&x) && (6..=17).contains(&y) {
                // Monitor direito
                (255, 56, 189, 248)
            } else {
                (0, 0, 0, 0)
            };
            // ARGB32 big-endian
            data[idx] = a;
            data[idx + 1] = r;
            data[idx + 2] = g;
            data[idx + 3] = b;
        }
    }
    Icon {
        width: w as i32,
        height: h as i32,
        data,
    }
}
