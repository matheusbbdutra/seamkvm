mod autostart;
mod canvas;
mod ipc_client;
mod tray;

use adw::prelude::*;
use canvas::{build_canvas, CanvasState};
use gtk4::glib;
use ipc_client::send_ipc;
use libadwaita as adw;
use seamkvm_core::config::{EdgeConfig, Role};
use seamkvm_core::ipc::{DaemonStatus, DiscoveredPeer, IpcRequest, IpcResponse};
use std::cell::{Cell, RefCell};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;
use tray::{spawn_tray, TrayAction};

const APP_CSS: &str = r#"
.status-pill {
    padding: 4px 10px;
    border-radius: 999px;
    font-size: 12px;
    font-weight: 600;
}
.status-ok {
    background-color: alpha(#2ec27e, 0.20);
    color: #57e389;
}
.status-active {
    background-color: alpha(#3584e4, 0.25);
    color: #99c1f1;
}
.status-off {
    background-color: alpha(#9a9996, 0.18);
    color: #c0bfbc;
}
"#;

fn main() -> glib::ExitCode {
    let app = adw::Application::builder()
        .application_id("dev.seamkvm.ui")
        .build();

    app.add_main_option(
        "minimized",
        glib::Char::from(b'm'),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "Iniciar minimizado na bandeja do sistema",
        None,
    );

    let start_minimized = Rc::new(Cell::new(false));
    {
        let min_c = start_minimized.clone();
        app.connect_handle_local_options(move |_, opts| {
            if opts.contains("minimized") {
                min_c.set(true);
            }
            std::ops::ControlFlow::Continue(())
        });
    }

    app.connect_startup(|_| {
        let provider = gtk4::CssProvider::new();
        provider.load_from_string(APP_CSS);
        if let Some(display) = gtk4::gdk::Display::default() {
            gtk4::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });

    app.connect_activate(move |app| {
        if let Some(win) = app.windows().into_iter().next() {
            win.present();
            return;
        }
        build_ui(app, start_minimized.get());
    });
    app.run()
}

fn spawn_daemon_sibling() {
    if Command::new("systemctl")
        .args(["--user", "start", "seamkvmd.service"])
        .status()
        .map_or(false, |s| s.success())
    {
        return;
    }

    let exe = std::env::current_exe().ok();
    let daemon = exe
        .as_ref()
        .and_then(|p| p.parent())
        .map(|d| d.join("seamkvmd"))
        .filter(|p| p.exists())
        .unwrap_or_else(|| std::path::PathBuf::from("seamkvmd"));

    let _ = Command::new(daemon)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn build_ui(app: &adw::Application, minimized: bool) {
    let status_pill = gtk4::Label::new(Some("Daemon offline"));
    status_pill.add_css_class("status-pill");
    status_pill.add_css_class("status-off");

    let lock_btn = gtk4::ToggleButton::with_label("Travar");
    lock_btn.set_tooltip_text(Some("Travar cursor nesta tela"));

    let settings_btn = gtk4::Button::from_icon_name("emblem-system-symbolic");
    settings_btn.set_tooltip_text(Some("Ajustes de borda, papel e clipboard"));

    let header = adw::HeaderBar::new();
    header.pack_start(&status_pill);
    header.pack_end(&settings_btn);
    header.pack_end(&lock_btn);

    // Canvas arrastável
    let canvas_state = Rc::new(RefCell::new(CanvasState::default()));
    let canvas = build_canvas(canvas_state.clone(), |edge| {
        let _ = send_ipc(&IpcRequest::SetPosition { position: edge });
    });

    let local_info = gtk4::Label::new(Some("Arraste o monitor do peer para posicionar · IP local: —"));
    local_info.add_css_class("caption");
    local_info.add_css_class("dim-label");

    let canvas_card = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    canvas_card.add_css_class("card");
    canvas_card.set_margin_top(4);
    canvas_card.append(&canvas);
    canvas_card.append(&local_info);

    // Banners condicionais
    let daemon_banner = adw::Banner::new("seamkvmd não está rodando");
    daemon_banner.set_button_label(Some("Iniciar daemon"));
    daemon_banner.set_revealed(false);
    daemon_banner.connect_button_clicked(|_| spawn_daemon_sibling());

    let pairing_banner = adw::Banner::new("Pareamento pendente");
    pairing_banner.set_button_label(Some("Aprovar PIN"));
    pairing_banner.set_revealed(false);
    let pending_pin = Rc::new(RefCell::new(String::new()));
    {
        let pin_ref = pending_pin.clone();
        pairing_banner.connect_button_clicked(move |_| {
            let pin = pin_ref.borrow().clone();
            if !pin.is_empty() {
                let _ = send_ipc(&IpcRequest::ApprovePairing { pin_or_prefix: pin });
            }
        });
    }

    // Grupo: Máquinas na rede (mDNS + fallback IP)
    let peers_group = adw::PreferencesGroup::new();
    peers_group.set_title("Máquinas na rede");

    let addr_row = adw::EntryRow::builder()
        .title("Conectar por IP (manual)")
        .build();
    let connect_btn = gtk4::Button::with_label("Conectar");
    connect_btn.add_css_class("suggested-action");
    connect_btn.set_valign(gtk4::Align::Center);
    {
        let addr_c = addr_row.clone();
        connect_btn.connect_clicked(move |_| {
            let addr = addr_c.text().to_string();
            if !addr.trim().is_empty() {
                let _ = send_ipc(&IpcRequest::Connect { address: addr });
            }
        });
    }
    addr_row.add_suffix(&connect_btn);
    peers_group.add(&addr_row);

    let dynamic_rows: Rc<RefCell<Vec<adw::ActionRow>>> = Rc::new(RefCell::new(Vec::new()));
    let last_peers_key = Rc::new(RefCell::new(String::new()));

    lock_btn.connect_toggled(|btn| {
        let _ = send_ipc(&IpcRequest::SetLocked {
            locked: btn.is_active(),
        });
    });

    let last_status: Rc<RefCell<Option<DaemonStatus>>> = Rc::new(RefCell::new(None));

    let content = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
    content.set_margin_top(12);
    content.set_margin_bottom(16);
    content.set_margin_start(16);
    content.set_margin_end(16);
    content.append(&canvas_card);
    content.append(&peers_group);

    let clamp = adw::Clamp::new();
    clamp.set_maximum_size(540);
    clamp.set_child(Some(&content));

    let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    root_box.append(&daemon_banner);
    root_box.append(&pairing_banner);
    root_box.append(&clamp);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&root_box));

    let win = adw::ApplicationWindow::builder()
        .application(app)
        .title("seamkvm")
        .default_width(540)
        .default_height(520)
        .content(&toolbar)
        .build();

    // Diálogo de Ajustes
    {
        let win_c = win.clone();
        let st_c = last_status.clone();
        settings_btn.connect_clicked(move |_| {
            open_settings_dialog(&win_c, st_c.borrow().as_ref());
        });
    }

    // Minimizar para bandeja ao fechar janela
    win.connect_close_request(|w| {
        w.set_visible(false);
        glib::Propagation::Stop
    });

    // System tray (ksni)
    let (tray_tx, tray_rx) = mpsc::channel::<TrayAction>();
    spawn_tray(tray_tx);
    {
        let win_c = win.clone();
        let app_c = app.clone();
        let lock_c = lock_btn.clone();
        glib::timeout_add_local(Duration::from_millis(200), move || {
            while let Ok(act) = tray_rx.try_recv() {
                match act {
                    TrayAction::ShowWindow => win_c.present(),
                    TrayAction::ToggleLock => lock_c.set_active(!lock_c.is_active()),
                    TrayAction::Quit => app_c.quit(),
                }
            }
            glib::ControlFlow::Continue
        });
    }

    // Poll periódico do daemon (500ms)
    let first_sync = Rc::new(RefCell::new(true));
    glib::timeout_add_local(Duration::from_millis(500), move || {
        match send_ipc(&IpcRequest::Status) {
            Ok(IpcResponse::Status(s)) => {
                daemon_banner.set_revealed(false);
                *last_status.borrow_mut() = Some(s.clone());
                update_main_ui(
                    &s,
                    &status_pill,
                    &lock_btn,
                    &local_info,
                    &addr_row,
                    &pairing_banner,
                    &pending_pin,
                    &canvas_state,
                    &canvas,
                    &peers_group,
                    &dynamic_rows,
                    &last_peers_key,
                    &first_sync,
                );
            }
            _ => {
                daemon_banner.set_revealed(true);
                pairing_banner.set_revealed(false);
                set_pill(&status_pill, "Daemon offline", "status-off");
            }
        }
        glib::ControlFlow::Continue
    });

    if !minimized {
        win.present();
    }
}

fn set_pill(label: &gtk4::Label, text: &str, class: &str) {
    label.set_text(text);
    for c in ["status-ok", "status-active", "status-off"] {
        label.remove_css_class(c);
    }
    label.add_css_class(class);
}

#[allow(clippy::too_many_arguments)]
fn update_main_ui(
    s: &DaemonStatus,
    status_pill: &gtk4::Label,
    lock_btn: &gtk4::ToggleButton,
    local_info: &gtk4::Label,
    addr_row: &adw::EntryRow,
    pairing_banner: &adw::Banner,
    pending_pin: &Rc<RefCell<String>>,
    canvas_state: &Rc<RefCell<CanvasState>>,
    canvas: &gtk4::DrawingArea,
    peers_group: &adw::PreferencesGroup,
    dynamic_rows: &Rc<RefCell<Vec<adw::ActionRow>>>,
    last_peers_key: &Rc<RefCell<String>>,
    first_sync: &Rc<RefCell<bool>>,
) {
    let rtt = s.rtt_ms.map(|r| format!(" · {r}ms")).unwrap_or_default();
    if s.forwarding {
        set_pill(status_pill, &format!("Controlando peer{rtt}"), "status-active");
    } else if s.connected {
        set_pill(status_pill, &format!("Conectado{rtt}"), "status-ok");
    } else {
        set_pill(status_pill, &format!("Pronto (:{})", s.port), "status-off");
    }

    let ip = s.local_ip.as_deref().unwrap_or("—");
    local_info.set_text(&format!(
        "Arraste o monitor para posicionar · Seu IP: {ip}:{}",
        s.port
    ));

    if *first_sync.borrow() {
        *first_sync.borrow_mut() = false;
        lock_btn.set_active(s.locked);
        if let Some(addr) = &s.peer_address {
            addr_row.set_text(addr);
        }
    }

    {
        let mut st = canvas_state.borrow_mut();
        st.position = s.peer_position;
        st.local_name = s.device_name.clone();
        st.local_res = (s.screen_width, s.screen_height);
        st.peer_name = s.peer_name.clone().unwrap_or_else(|| "Peer".into());
        st.peer_res = (
            s.peer_screen_width.unwrap_or(1920),
            s.peer_screen_height.unwrap_or(1080),
        );
        st.connected = s.connected;
        st.forwarding = s.forwarding;
    }
    canvas.queue_draw();

    if let Some(p) = s.pending_pairings.first() {
        *pending_pin.borrow_mut() = p.pin.clone();
        pairing_banner.set_title(&format!("Pareamento pendente ({}) — PIN: {}", p.address, p.pin));
        pairing_banner.set_revealed(true);
    } else {
        pending_pin.borrow_mut().clear();
        pairing_banner.set_revealed(false);
    }

    rebuild_discovered_rows(s, peers_group, dynamic_rows, last_peers_key);
}

fn rebuild_discovered_rows(
    s: &DaemonStatus,
    peers_group: &adw::PreferencesGroup,
    dynamic_rows: &Rc<RefCell<Vec<adw::ActionRow>>>,
    last_peers_key: &Rc<RefCell<String>>,
) {
    let key: String = s
        .discovered_peers
        .iter()
        .map(|p| format!("{}:{}:{}", p.device_id, p.address, p.port))
        .collect::<Vec<_>>()
        .join("|")
        + &format!(
            "|conn={}|peer={}",
            s.connected,
            s.peer_address.as_deref().unwrap_or("")
        );

    if *last_peers_key.borrow() == key {
        return;
    }
    *last_peers_key.borrow_mut() = key;

    for row in dynamic_rows.borrow_mut().drain(..) {
        peers_group.remove(&row);
    }

    for p in &s.discovered_peers {
        let row = make_peer_row(p, s.connected, s.peer_address.as_deref());
        peers_group.add(&row);
        dynamic_rows.borrow_mut().push(row);
    }
}

fn make_peer_row(
    p: &DiscoveredPeer,
    connected: bool,
    connected_peer_addr: Option<&str>,
) -> adw::ActionRow {
    let target = format!("{}:{}", p.address, p.port);
    let is_this_connected = connected && connected_peer_addr == Some(target.as_str());
    let row = adw::ActionRow::builder()
        .title(&p.name)
        .subtitle(&format!("{target} · {}×{}", p.screen_width, p.screen_height))
        .build();

    let btn = gtk4::Button::with_label(if is_this_connected {
        "Desconectar"
    } else {
        "Conectar"
    });
    btn.set_valign(gtk4::Align::Center);
    if !is_this_connected {
        btn.add_css_class("suggested-action");
    }
    btn.connect_clicked(move |_| {
        if is_this_connected {
            let _ = send_ipc(&IpcRequest::Disconnect);
        } else {
            let _ = send_ipc(&IpcRequest::Connect {
                address: target.clone(),
            });
        }
    });
    row.add_suffix(&btn);
    row
}

fn open_settings_dialog(parent: &adw::ApplicationWindow, status: Option<&DaemonStatus>) {
    let page = adw::PreferencesPage::new();

    let general = adw::PreferencesGroup::builder().title("Geral").build();
    let roles = gtk4::StringList::new(&["Controller", "Receiver", "Ambos"]);
    let role_idx = match status.map(|s| s.role).unwrap_or(Role::Both) {
        Role::Controller => 0,
        Role::Receiver => 1,
        Role::Both => 2,
    };
    let role_row = adw::ComboRow::builder()
        .title("Papel deste computador")
        .model(&roles)
        .selected(role_idx)
        .build();
    role_row.connect_selected_notify(|row| {
        let role = match row.selected() {
            0 => Role::Controller,
            1 => Role::Receiver,
            _ => Role::Both,
        };
        let _ = send_ipc(&IpcRequest::SetRole { role });
    });

    let clip_row = adw::SwitchRow::builder()
        .title("Sincronizar clipboard (texto)")
        .active(status.map(|s| s.clipboard_enabled).unwrap_or(true))
        .build();
    clip_row.connect_active_notify(|row| {
        let _ = send_ipc(&IpcRequest::SetClipboard {
            enabled: row.is_active(),
        });
    });

    let autostart_row = adw::SwitchRow::builder()
        .title("Iniciar com o sistema")
        .subtitle("Ativa seamkvmd no systemd --user e bandeja")
        .active(autostart::is_enabled())
        .build();
    autostart_row.connect_active_notify(|row| {
        autostart::set_enabled(row.is_active());
    });

    general.add(&role_row);
    general.add(&clip_row);
    general.add(&autostart_row);

    let net_group = adw::PreferencesGroup::builder()
        .title("Rede & Segurança")
        .description("Alterar porta ou mDNS requer reiniciar o daemon")
        .build();

    let port_row = adw::SpinRow::with_range(1024.0, 65535.0, 1.0);
    port_row.set_title("Porta TCP");
    port_row.set_value(status.map(|s| s.port as f64).unwrap_or(24810.0));

    let tls_row = adw::SwitchRow::builder()
        .title("Criptografia TLS 1.3")
        .active(status.map(|s| s.tls_enabled).unwrap_or(true))
        .build();

    let mdns_row = adw::SwitchRow::builder()
        .title("Descoberta automática (mDNS)")
        .active(status.map(|s| s.discovery_enabled).unwrap_or(true))
        .build();

    let reconnect_row = adw::SwitchRow::builder()
        .title("Reconexão automática")
        .active(status.map(|s| s.auto_reconnect).unwrap_or(true))
        .build();

    let save_net_btn = gtk4::Button::with_label("Salvar rede");
    save_net_btn.add_css_class("suggested-action");
    save_net_btn.set_halign(gtk4::Align::End);
    save_net_btn.set_margin_top(6);
    {
        let p = port_row.clone();
        let t = tls_row.clone();
        let m = mdns_row.clone();
        let r = reconnect_row.clone();
        save_net_btn.connect_clicked(move |_| {
            let _ = send_ipc(&IpcRequest::SetNetwork {
                port: p.value() as u16,
                tls_enabled: t.is_active(),
                discovery_enabled: m.is_active(),
                auto_reconnect: r.is_active(),
            });
        });
    }

    let pin_txt = status.map(|s| s.local_pin.as_str()).unwrap_or("—");
    let trusted_n = status.map(|s| s.trusted_count).unwrap_or(0);
    let pin_row = adw::ActionRow::builder()
        .title(&format!("Seu PIN local: {pin_txt}"))
        .subtitle(&format!("Peers confiáveis salvos: {trusted_n}"))
        .build();
    let clear_btn = gtk4::Button::with_label("Limpar confiáveis");
    clear_btn.add_css_class("destructive-action");
    clear_btn.set_valign(gtk4::Align::Center);
    clear_btn.connect_clicked(|_| {
        let _ = send_ipc(&IpcRequest::ClearTrusted);
    });
    pin_row.add_suffix(&clear_btn);

    net_group.add(&port_row);
    net_group.add(&tls_row);
    net_group.add(&mdns_row);
    net_group.add(&reconnect_row);
    net_group.add(&pin_row);
    net_group.add(&save_net_btn);

    let edge_group = adw::PreferencesGroup::builder()
        .title("Sensibilidade de borda")
        .description("0 ms = transição instantânea")
        .build();

    let edge = status.map(|s| s.edge.clone()).unwrap_or_default();

    let delay_row = adw::SpinRow::with_range(0.0, 500.0, 5.0);
    delay_row.set_title("Atraso na borda (ms)");
    delay_row.set_value(edge.switch_delay_ms as f64);

    let cooldown_row = adw::SpinRow::with_range(0.0, 1000.0, 10.0);
    cooldown_row.set_title("Cooldown pós-entrada (ms)");
    cooldown_row.set_value(edge.entry_cooldown_ms as f64);

    let margin_row = adw::SpinRow::with_range(2.0, 200.0, 1.0);
    margin_row.set_title("Margem de entrada (px)");
    margin_row.set_value(edge.entry_margin_px as f64);

    let vel_row = adw::SpinRow::with_range(0.0, 50.0, 1.0);
    vel_row.set_title("Velocidade mínima");
    vel_row.set_value(edge.velocity_threshold as f64);

    let apply_btn = gtk4::Button::with_label("Aplicar");
    apply_btn.add_css_class("suggested-action");
    apply_btn.set_halign(gtk4::Align::End);
    apply_btn.set_margin_top(8);
    {
        let d = delay_row.clone();
        let c = cooldown_row.clone();
        let m = margin_row.clone();
        let v = vel_row.clone();
        apply_btn.connect_clicked(move |_| {
            let _ = send_ipc(&IpcRequest::SetEdge {
                edge: EdgeConfig {
                    switch_delay_ms: d.value() as u32,
                    entry_cooldown_ms: c.value() as u32,
                    entry_margin_px: m.value() as u32,
                    corner_deadzone_px: 40,
                    velocity_threshold: v.value() as u32,
                },
            });
        });
    }

    edge_group.add(&delay_row);
    edge_group.add(&cooldown_row);
    edge_group.add(&margin_row);
    edge_group.add(&vel_row);
    edge_group.add(&apply_btn);

    page.add(&general);
    page.add(&net_group);
    page.add(&edge_group);

    let dialog = adw::PreferencesDialog::new();
    dialog.set_title("Ajustes");
    dialog.add(&page);
    dialog.present(Some(parent));
}
