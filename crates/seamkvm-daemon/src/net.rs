use crate::clipboard::{write_clipboard_text, ClipboardTracker};
use crate::input::VirtualInput;
use crate::tls::{build_client_config, TrustStore};
use anyhow::Result;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use seamkvm_core::config::{Config, Edge, Role};
use seamkvm_core::edge::EdgeDetector;
use seamkvm_core::ipc::DiscoveredPeer;
use seamkvm_core::protocol::{read_frame, write_frame, NetInputEvent, WireMessage};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Notify};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tracing::{error, info, warn};

pub struct SharedState {
    pub config: Mutex<Config>,
    pub trust: TrustStore,
    pub local_pin: String,
    pub local_ip: Option<String>,
    pub connected: Mutex<bool>,
    pub forwarding: Mutex<bool>,
    pub peer_name: Mutex<Option<String>>,
    pub peer_screen: Mutex<Option<(u32, u32)>>,
    pub rtt_ms: Mutex<Option<u64>>,
    pub outbound_tx: Mutex<Option<mpsc::Sender<WireMessage>>>,
    pub edge_detector: Mutex<EdgeDetector>,
    pub remote_edge: Mutex<EdgeDetector>,
    pub discovered_peers: Mutex<Vec<DiscoveredPeer>>,
    pub clipboard_tracker: Mutex<ClipboardTracker>,
    pub grab_notify: Notify,
    pub shutdown: Notify,
}

impl SharedState {
    pub fn set_forwarding(&self, active: bool) {
        *self.forwarding.lock().unwrap() = active;
        self.grab_notify.notify_waiters();
    }

    pub fn send_msg(&self, msg: WireMessage) {
        if let Some(tx) = self.outbound_tx.lock().unwrap().as_ref() {
            let _ = tx.try_send(msg);
        }
    }

    pub fn enter_remote(&self, edge: Edge, ratio: f32) {
        let (pw, ph) = self.peer_screen.lock().unwrap().unwrap_or((1920, 1080));
        {
            let mut rem = self.remote_edge.lock().unwrap();
            rem.set_screen_size(pw, ph);
            rem.set_allowed_edge(Some(edge.opposite()));
            rem.place_at_entry(edge.opposite(), Some(ratio));
        }
        self.send_msg(WireMessage::Enter {
            from_edge: edge,
            ratio,
        });
        self.set_forwarding(true);
    }

    pub fn leave_remote(&self, return_edge: Edge, ratio: f32) {
        self.send_msg(WireMessage::Input(NetInputEvent::ReleaseAll));
        self.send_msg(WireMessage::Leave);
        self.edge_detector
            .lock()
            .unwrap()
            .place_at_entry(return_edge, Some(ratio));
        self.set_forwarding(false);
    }

    pub fn toggle_switch_screen(&self) {
        if !*self.connected.lock().unwrap() {
            return;
        }
        let pos = self
            .config
            .lock()
            .unwrap()
            .peer
            .as_ref()
            .map(|p| p.position)
            .unwrap_or_default();
        if *self.forwarding.lock().unwrap() {
            self.leave_remote(pos, 0.5);
        } else {
            self.enter_remote(pos, 0.5);
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub async fn run_server(
    state: Arc<SharedState>,
    acceptor: TlsAcceptor,
    port: u16,
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", port)).await?;
    let tls_on = state.config.lock().unwrap().tls_enabled;
    info!(
        "seamkvmd listening on 0.0.0.0:{port} ({})",
        if tls_on { "TLS 1.3" } else { "TCP plain" }
    );

    let _ = (&certs, &key);
    loop {
        let (stream, addr) = listener.accept().await?;
        let acceptor = acceptor.clone();
        let state = state.clone();
        tokio::spawn(async move {
            let use_tls = state.config.lock().unwrap().tls_enabled;
            if use_tls {
                match acceptor.accept(stream).await {
                    Ok(tls_stream) => {
                        info!("accepted TLS peer from {addr}");
                        if let Err(e) = handle_session(state, tls_stream).await {
                            warn!("session ended ({addr}): {e}");
                        }
                    }
                    Err(e) => {
                        warn!("TLS server handshake failed from {addr}: {e}");
                    }
                }
            } else {
                info!("accepted plain TCP peer from {addr}");
                if let Err(e) = handle_session(state, stream).await {
                    warn!("session ended ({addr}): {e}");
                }
            }
        });
    }
}

pub async fn connect_to_peer(
    state: Arc<SharedState>,
    address: String,
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<()> {
    let (port, use_tls) = {
        let cfg = state.config.lock().unwrap();
        (cfg.port, cfg.tls_enabled)
    };
    let target = if address.contains(':') {
        address.clone()
    } else {
        format!("{address}:{port}")
    };

    let stream = TcpStream::connect(&target).await?;
    if use_tls {
        let client_cfg = build_client_config(certs, key, state.trust.clone(), target.clone())?;
        let connector = TlsConnector::from(client_cfg);
        let server_name = ServerName::try_from("localhost".to_string())?;
        let tls_stream = connector.connect(server_name, stream).await?;
        info!("connected to peer {target} (TLS 1.3)");

        tokio::spawn(async move {
            if let Err(e) = handle_session(state, tls_stream).await {
                warn!("outbound session ended ({target}): {e}");
            }
        });
    } else {
        info!("connected to peer {target} (TCP plain)");
        tokio::spawn(async move {
            if let Err(e) = handle_session(state, stream).await {
                warn!("outbound session ended ({target}): {e}");
            }
        });
    }
    Ok(())
}

pub async fn run_auto_reconnect_loop(
    state: Arc<SharedState>,
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) {
    let mut interval = tokio::time::interval(Duration::from_secs(4));
    loop {
        interval.tick().await;
        let (should_try, addr) = {
            let cfg = state.config.lock().unwrap();
            let connected = *state.connected.lock().unwrap();
            let addr = cfg
                .peer
                .as_ref()
                .map(|p| p.address.clone())
                .unwrap_or_default();
            (
                cfg.auto_reconnect && !connected && cfg.role != Role::Receiver && !addr.is_empty(),
                addr,
            )
        };
        if should_try {
            let _ = connect_to_peer(state.clone(), addr, certs.clone(), key.clone_key()).await;
        }
    }
}

async fn handle_session<S>(state: Arc<SharedState>, stream: S) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let (tx, mut rx) = mpsc::channel::<WireMessage>(256);

    *state.outbound_tx.lock().unwrap() = Some(tx.clone());

    let (dev_id, dev_name, sw, sh) = {
        let cfg = state.config.lock().unwrap();
        (
            cfg.device_id.clone(),
            cfg.device_name.clone(),
            cfg.screen.width,
            cfg.screen.height,
        )
    };

    let _ = tx
        .send(WireMessage::Hello {
            device_id: dev_id,
            device_name: dev_name,
            screen_width: sw,
            screen_height: sh,
        })
        .await;

    let writer_task = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if let Err(e) = write_frame(&mut writer, &msg).await {
                warn!("write_frame error: {e}");
                break;
            }
        }
    });

    let ping_tx = tx.clone();
    let ping_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        loop {
            interval.tick().await;
            if ping_tx.send(WireMessage::Ping(now_ms())).await.is_err() {
                break;
            }
        }
    });

    let mut vinput = match VirtualInput::new() {
        Ok(v) => Some(v),
        Err(e) => {
            error!("uinput unavailable (receiver disabled): {e}");
            None
        }
    };

    while let Some(msg) = read_frame(&mut reader).await? {
        match msg {
            WireMessage::Hello {
                device_name,
                screen_width,
                screen_height,
                ..
            } => {
                *state.connected.lock().unwrap() = true;
                *state.peer_name.lock().unwrap() = Some(device_name);
                *state.peer_screen.lock().unwrap() = Some((screen_width, screen_height));
            }
            WireMessage::ClipboardText(text) => {
                if state.config.lock().unwrap().clipboard_enabled {
                    state.clipboard_tracker.lock().unwrap().mark_received(&text);
                    write_clipboard_text(&text);
                }
            }
            WireMessage::Enter { from_edge, ratio } => {
                let entry_edge = from_edge.opposite();
                state.edge_detector.lock().unwrap().place_at_entry(entry_edge, Some(ratio));
                state.set_forwarding(false);
            }
            WireMessage::Leave => {
                if let Some(v) = vinput.as_mut() {
                    let _ = v.release_all();
                }
            }
            WireMessage::Input(ev) => {
                if let Some(v) = vinput.as_mut() {
                    if let Err(e) = v.inject(&ev) {
                        warn!("uinput inject error: {e}");
                    }
                }
            }
            WireMessage::Ping(ts) => {
                let _ = tx.try_send(WireMessage::Pong(ts));
            }
            WireMessage::Pong(ts) => {
                let rtt = now_ms().saturating_sub(ts);
                *state.rtt_ms.lock().unwrap() = Some(rtt);
            }
        }
    }

    if let Some(v) = vinput.as_mut() {
        let _ = v.release_all();
    }
    state.set_forwarding(false);
    *state.connected.lock().unwrap() = false;
    *state.outbound_tx.lock().unwrap() = None;
    *state.peer_screen.lock().unwrap() = None;
    *state.rtt_ms.lock().unwrap() = None;
    ping_task.abort();
    writer_task.abort();

    // Ensure controller doesn't stay grabbed if peer drops
    let _ = NetInputEvent::ReleaseAll;
    let _ = Edge::Left;
    Ok(())
}
