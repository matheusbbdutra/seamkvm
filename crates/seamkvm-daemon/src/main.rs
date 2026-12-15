mod clipboard;
mod discovery;
mod display;
mod input;
mod ipc_server;
mod net;
mod tls;

use crate::clipboard::ClipboardTracker;
use crate::discovery::{detect_local_ipv4, start_mdns};
use crate::display::{DisplayBackend, ScreenBounds};
use crate::input::{open_physical_devices, HotkeyAction, ModifierTracker};
use crate::net::SharedState;
use crate::tls::{
    build_server_config, fingerprint_sha256, load_or_generate_identity, pin_from_fingerprint,
    TrustStore,
};
use anyhow::Result;
use evdev::{EventType, InputEventKind, RelativeAxisType};
use seamkvm_core::config::{Config, Role};
use seamkvm_core::edge::EdgeDetector;
use seamkvm_core::protocol::{NetInputEvent, WireMessage};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_rustls::TlsAcceptor;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("info".parse()?))
        .init();

    let mut cfg = Config::load_or_create()?;
    let mut display = DisplayBackend::detect();
    let bounds = display
        .screen_bounds()
        .unwrap_or_else(|| ScreenBounds::from_size(cfg.screen.width, cfg.screen.height));
    let (w, h) = (bounds.width, bounds.height);
    cfg.screen.width = w;
    cfg.screen.height = h;
    let _ = cfg.save();

    let port = cfg.port;
    let ipc_listener = ipc_server::bind_ipc_listener()?;
    let tcp_listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    let dev_id = cfg.device_id.clone();
    let dev_name = cfg.device_name.clone();
    let discovery_on = cfg.discovery_enabled;
    let local_ip = detect_local_ipv4();
    let trust = TrustStore::new(cfg.trusted_fingerprints.clone());
    let (certs, key) = load_or_generate_identity(&cfg.device_name)?;
    let local_pin = certs
        .first()
        .map(|c| pin_from_fingerprint(&fingerprint_sha256(c)))
        .unwrap_or_else(|| "000000".into());
    let server_cfg = build_server_config(certs.clone(), key.clone_key(), trust.clone())?;
    let acceptor = TlsAcceptor::from(server_cfg);

    let mut detector = EdgeDetector::new(w, h, cfg.edge.clone());
    detector.set_locked(cfg.locked);
    if let Some(peer) = &cfg.peer {
        detector.set_allowed_edge(Some(peer.position));
    }
    let remote_detector = EdgeDetector::new(1920, 1080, cfg.edge.clone());

    let state = Arc::new(SharedState {
        config: std::sync::Mutex::new(cfg),
        trust,
        local_pin,
        local_ip,
        connected: std::sync::Mutex::new(false),
        forwarding: std::sync::Mutex::new(false),
        peer_name: std::sync::Mutex::new(None),
        peer_screen: std::sync::Mutex::new(None),
        peer_has_cursor_sync: std::sync::Mutex::new(false),
        rtt_ms: std::sync::Mutex::new(None),
        session_id: std::sync::atomic::AtomicU64::new(0),
        outbound_tx: std::sync::Mutex::new(None),
        control_tx: std::sync::Mutex::new(None),
        display: std::sync::Mutex::new(display),
        screen_bounds: std::sync::Mutex::new(bounds),
        edge_detector: std::sync::Mutex::new(detector),
        remote_edge: std::sync::Mutex::new(remote_detector),
        discovered_peers: std::sync::Mutex::new(Vec::new()),
        clipboard_tracker: std::sync::Mutex::new(ClipboardTracker::default()),
        grab_notify: tokio::sync::Notify::new(),
        shutdown: tokio::sync::Notify::new(),
    });

    if discovery_on {
        start_mdns(state.clone(), dev_id, dev_name, port, w, h);
    }

    // Spawn auto-reconnect loop
    let rec_state = state.clone();
    let rec_certs = certs.clone();
    let rec_key = key.clone_key();
    tokio::spawn(async move {
        net::run_auto_reconnect_loop(rec_state, rec_certs, rec_key).await;
    });

    // Spawn clipboard loop
    let clip_state = state.clone();
    tokio::spawn(async move {
        clipboard::run_clipboard_loop(clip_state).await;
    });

    // Spawn TLS server
    let srv_state = state.clone();
    let srv_certs = certs.clone();
    let srv_key = key.clone_key();
    tokio::spawn(async move {
        if let Err(e) =
            net::run_server(tcp_listener, srv_state, acceptor, port, srv_certs, srv_key).await
        {
            tracing::error!("TLS server error: {e}");
        }
    });

    // Spawn IPC server
    let ipc_state = state.clone();
    let ipc_certs = certs.clone();
    let ipc_key = key.clone_key();
    tokio::spawn(async move {
        if let Err(e) =
            ipc_server::run_ipc_server(ipc_listener, ipc_state, ipc_certs, ipc_key).await
        {
            tracing::error!("IPC server error: {e}");
        }
    });

    // Spawn evdev capture loop
    let cap_state = state.clone();
    tokio::spawn(async move {
        run_capture_loop(cap_state).await;
    });

    info!("seamkvmd ready");
    state.shutdown.notified().await;
    Ok(())
}

async fn run_capture_loop(state: Arc<SharedState>) {
    let active_paths: Arc<std::sync::Mutex<HashSet<PathBuf>>> =
        Arc::new(std::sync::Mutex::new(HashSet::new()));

    loop {
        let devices = open_physical_devices();
        for (path, dev) in devices {
            {
                let mut guard = active_paths.lock().unwrap();
                if guard.contains(&path) {
                    continue;
                }
                guard.insert(path.clone());
                info!("attached input device: {}", path.display());
            }

            let state = state.clone();
            let active_c = active_paths.clone();
            tokio::spawn(async move {
                let mut grabbed = false;
                let mut mods = ModifierTracker::default();
                let mut last_cursor_sync = Instant::now();
                let mut last_bounds_refresh = Instant::now();
                let mut stream = match dev.into_event_stream() {
                    Ok(s) => s,
                    Err(e) => {
                        warn!("failed to open event stream ({}): {e}", path.display());
                        active_c.lock().unwrap().remove(&path);
                        return;
                    }
                };

                loop {
                    let want_grab = *state.forwarding.lock().unwrap()
                        && *state.connected.lock().unwrap()
                        && state.config.lock().unwrap().role != Role::Receiver;

                    if want_grab != grabbed {
                        let res = if want_grab {
                            stream.device_mut().grab()
                        } else {
                            stream.device_mut().ungrab()
                        };
                        if res.is_ok() {
                            grabbed = want_grab;
                        }
                    }

                    tokio::select! {
                        _ = state.grab_notify.notified() => {
                            continue;
                        }
                        ev = stream.next_event() => {
                            let Ok(ev) = ev else { break };
                            let role = state.config.lock().unwrap().role;
                            if role == Role::Receiver {
                                continue;
                            }

                            let forwarding = *state.forwarding.lock().unwrap();
                            let connected = *state.connected.lock().unwrap();

                            // Hotkeys locais funcionam sempre (com ou sem grab)
                            if let InputEventKind::Key(k) = ev.kind() {
                                match mods.update(k.0, ev.value()) {
                                    Some(HotkeyAction::EmergencyEscape) if forwarding => {
                                        let pos = state
                                            .config
                                            .lock()
                                            .unwrap()
                                            .peer
                                            .as_ref()
                                            .map(|p| p.position)
                                            .unwrap_or_default();
                                        state.leave_remote(pos, 0.5);
                                        continue;
                                    }
                                    Some(HotkeyAction::ToggleLock) => {
                                        let new_lock = {
                                            let mut cfg = state.config.lock().unwrap();
                                            cfg.locked = !cfg.locked;
                                            let _ = cfg.save();
                                            cfg.locked
                                        };
                                        state.edge_detector.lock().unwrap().set_locked(new_lock);
                                        if new_lock && forwarding {
                                            let pos = state
                                                .config
                                                .lock()
                                                .unwrap()
                                                .peer
                                                .as_ref()
                                                .map(|p| p.position)
                                                .unwrap_or_default();
                                            state.leave_remote(pos, 0.5);
                                        }
                                        continue;
                                    }
                                    Some(HotkeyAction::SwitchScreen) if connected => {
                                        state.toggle_switch_screen();
                                        continue;
                                    }
                                    _ => {}
                                }
                            }

                            if !forwarding {
                                if ev.event_type() == EventType::RELATIVE {
                                    let (dx, dy) = match ev.kind() {
                                        InputEventKind::RelAxis(RelativeAxisType::REL_X) => (ev.value(), 0),
                                        InputEventKind::RelAxis(RelativeAxisType::REL_Y) => (0, ev.value()),
                                        _ => (0, 0),
                                    };
                                    if (dx != 0 || dy != 0) && connected {
                                        if last_bounds_refresh.elapsed() >= Duration::from_secs(5) {
                                            state.refresh_screen_bounds();
                                            last_bounds_refresh = Instant::now();
                                        }
                                        let has_sync =
                                            state.display.lock().unwrap().has_cursor_sync();
                                        let crossed = if has_sync {
                                            if last_cursor_sync.elapsed()
                                                >= Duration::from_millis(80)
                                            {
                                                let bounds = *state.screen_bounds.lock().unwrap();
                                                if let Some((rx, ry)) = state
                                                    .display
                                                    .lock()
                                                    .unwrap()
                                                    .normalized_cursor(bounds)
                                                {
                                                    state
                                                        .edge_detector
                                                        .lock()
                                                        .unwrap()
                                                        .sync_position(rx, ry);
                                                }
                                                last_cursor_sync = Instant::now();
                                            }
                                            let candidate = state
                                                .edge_detector
                                                .lock()
                                                .unwrap()
                                                .update(dx, dy);
                                            if candidate.is_some() {
                                                let bounds = state.refresh_screen_bounds();
                                                if let Some((rx, ry)) = state
                                                    .display
                                                    .lock()
                                                    .unwrap()
                                                    .normalized_cursor(bounds)
                                                {
                                                    let mut det =
                                                        state.edge_detector.lock().unwrap();
                                                    // `update` já consumiu o switch_delay
                                                    // deste evento; reaplicá-lo mataria o
                                                    // cruzamento quando delay > 0.
                                                    det.update_with_actual(rx, ry, dx, dy, true)
                                                        .map(|e| (e, det.current_ratio(e)))
                                                } else {
                                                    None
                                                }
                                            } else {
                                                None
                                            }
                                        } else {
                                            let mut det = state.edge_detector.lock().unwrap();
                                            det.update(dx, dy).map(|e| (e, det.current_ratio(e)))
                                        };
                                        if let Some((edge, ratio)) = crossed {
                                            state.enter_remote(edge, ratio);
                                        }
                                    }
                                }
                                continue;
                            }

                            // Forwarding active: rastreia borda remota para retorno automático
                            match ev.kind() {
                                InputEventKind::Key(k) => {
                                    if k.0 >= 0x110 && k.0 <= 0x117 {
                                        state.send_msg(WireMessage::Input(NetInputEvent::Button {
                                            code: k.0,
                                            pressed: ev.value() != 0,
                                        }));
                                    } else {
                                        state.send_msg(WireMessage::Input(NetInputEvent::Key {
                                            code: k.0,
                                            value: ev.value(),
                                        }));
                                    }
                                }
                                InputEventKind::RelAxis(axis) => match axis {
                                    RelativeAxisType::REL_X => {
                                        let dx = ev.value();
                                        let peer_sync =
                                            *state.peer_has_cursor_sync.lock().unwrap();
                                        if peer_sync {
                                            state.send_msg(WireMessage::Input(
                                                NetInputEvent::RelMove { dx, dy: 0 },
                                            ));
                                        } else {
                                            let ret = {
                                                let mut rem = state.remote_edge.lock().unwrap();
                                                rem.update(dx, 0).map(|e| (e, rem.current_ratio(e)))
                                            };
                                            if let Some((ret_edge, ratio)) = ret {
                                                state.leave_remote(ret_edge.opposite(), ratio);
                                            } else {
                                                state.send_msg(WireMessage::Input(
                                                    NetInputEvent::RelMove { dx, dy: 0 },
                                                ));
                                            }
                                        }
                                    }
                                    RelativeAxisType::REL_Y => {
                                        let dy = ev.value();
                                        let peer_sync =
                                            *state.peer_has_cursor_sync.lock().unwrap();
                                        if peer_sync {
                                            state.send_msg(WireMessage::Input(
                                                NetInputEvent::RelMove { dx: 0, dy },
                                            ));
                                        } else {
                                            let ret = {
                                                let mut rem = state.remote_edge.lock().unwrap();
                                                rem.update(0, dy).map(|e| (e, rem.current_ratio(e)))
                                            };
                                            if let Some((ret_edge, ratio)) = ret {
                                                state.leave_remote(ret_edge.opposite(), ratio);
                                            } else {
                                                state.send_msg(WireMessage::Input(
                                                    NetInputEvent::RelMove { dx: 0, dy },
                                                ));
                                            }
                                        }
                                    }
                                    RelativeAxisType::REL_WHEEL => {
                                        state.send_msg(WireMessage::Input(NetInputEvent::Wheel {
                                            delta: ev.value(),
                                            horizontal: false,
                                        }));
                                    }
                                    RelativeAxisType::REL_HWHEEL => {
                                        state.send_msg(WireMessage::Input(NetInputEvent::Wheel {
                                            delta: ev.value(),
                                            horizontal: true,
                                        }));
                                    }
                                    _ => {}
                                },
                                _ => {}
                            }
                        }
                    }
                }
                active_c.lock().unwrap().remove(&path);
            });
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}
