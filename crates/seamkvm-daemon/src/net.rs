use crate::clipboard::{write_clipboard_text, ClipboardTracker};
use crate::display::{DisplayBackend, ScreenBounds};
use crate::input::VirtualInput;
use crate::tls::{build_client_config, TrustStore};
use anyhow::Result;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use seamkvm_core::config::{Config, Edge, Role};
use seamkvm_core::edge::EdgeDetector;
use seamkvm_core::ipc::DiscoveredPeer;
use seamkvm_core::protocol::{read_frame, write_frame, NetInputEvent, WireMessage};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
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
    pub peer_has_cursor_sync: Mutex<bool>,
    pub rtt_ms: Mutex<Option<u64>>,
    pub outbound_tx: Mutex<Option<mpsc::Sender<WireMessage>>>,
    pub control_tx: Mutex<Option<mpsc::UnboundedSender<WireMessage>>>,
    pub display: Mutex<DisplayBackend>,
    pub screen_bounds: Mutex<ScreenBounds>,
    pub edge_detector: Mutex<EdgeDetector>,
    pub remote_edge: Mutex<EdgeDetector>,
    pub discovered_peers: Mutex<Vec<DiscoveredPeer>>,
    pub clipboard_tracker: Mutex<ClipboardTracker>,
    pub session_id: std::sync::atomic::AtomicU64,
    pub grab_notify: Notify,
    pub shutdown: Notify,
}

impl SharedState {
    pub fn set_forwarding(&self, active: bool) {
        *self.forwarding.lock().unwrap() = active;
        self.grab_notify.notify_waiters();
    }

    pub fn send_msg(&self, msg: WireMessage) {
        // Movimento relativo pode ser perdido sob carga (é contínuo); o resto
        // (Enter/Leave/ReleaseAll/teclas/botões) precisa de entrega garantida.
        let is_rel_move = matches!(msg, WireMessage::Input(NetInputEvent::RelMove { .. }));
        if is_rel_move {
            if let Some(tx) = self.outbound_tx.lock().unwrap().as_ref() {
                let _ = tx.try_send(msg);
            }
        } else if let Some(tx) = self.control_tx.lock().unwrap().as_ref() {
            let _ = tx.send(msg);
        }
    }

    /// Compare-and-clear dos canais da sessão. Devolve `true` quando esta
    /// sessão ainda era a dona, ou seja, quando ela pode zerar o estado global.
    pub fn release_session_slots(
        &self,
        tx: &mpsc::Sender<WireMessage>,
        control_tx: &mpsc::UnboundedSender<WireMessage>,
    ) -> bool {
        let mut owned = false;
        {
            let mut slot = self.outbound_tx.lock().unwrap();
            if slot.as_ref().is_some_and(|s| s.same_channel(tx)) {
                *slot = None;
                owned = true;
            }
        }
        {
            let mut slot = self.control_tx.lock().unwrap();
            if slot.as_ref().is_some_and(|s| s.same_channel(control_tx)) {
                *slot = None;
                owned = true;
            }
        }
        owned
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

    pub fn refresh_screen_bounds(&self) -> ScreenBounds {
        let detected = {
            let mut disp = self.display.lock().unwrap();
            disp.detect_if_none();
            disp.screen_bounds()
        };
        let current = *self.screen_bounds.lock().unwrap();
        if let Some(b) = detected {
            if b != current {
                *self.screen_bounds.lock().unwrap() = b;
                {
                    let mut cfg = self.config.lock().unwrap();
                    cfg.screen.width = b.width;
                    cfg.screen.height = b.height;
                }
                self.edge_detector
                    .lock()
                    .unwrap()
                    .set_screen_size(b.width, b.height);
            }
            return b;
        }
        current
    }

    pub fn leave_remote(&self, return_edge: Edge, ratio: f32) {
        self.send_msg(WireMessage::Input(NetInputEvent::ReleaseAll));
        self.send_msg(WireMessage::Leave);
        let bounds = self.refresh_screen_bounds();
        let (x, y) = {
            let mut det = self.edge_detector.lock().unwrap();
            det.place_at_entry(return_edge, Some(ratio));
            det.position()
        };
        self.display
            .lock()
            .unwrap()
            .move_cursor_normalized(bounds, x, y);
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
    listener: TcpListener,
    state: Arc<SharedState>,
    acceptor: TlsAcceptor,
    port: u16,
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<()> {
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

const READ_TIMEOUT: Duration = Duration::from_secs(6);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

async fn handle_session<S>(state: Arc<SharedState>, stream: S) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    handle_session_with_timeout(state, stream, READ_TIMEOUT).await
}

async fn handle_session_with_timeout<S>(
    state: Arc<SharedState>,
    stream: S,
    read_timeout: Duration,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    // Cada conexão gera um id novo. A sessão mais nova é a única ativa; as
    // antigas se encerram sozinhas em vez de virar zumbi com device uinput.
    let my_session = state
        .session_id
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        + 1;
    let (tx, mut rx) = mpsc::channel::<WireMessage>(256);
    let (control_tx, mut control_rx) = mpsc::unbounded_channel::<WireMessage>();

    *state.outbound_tx.lock().unwrap() = Some(tx.clone());
    *state.control_tx.lock().unwrap() = Some(control_tx.clone());

    let bounds = state.refresh_screen_bounds();
    let (dev_id, dev_name, has_cursor_sync) = {
        let cfg = state.config.lock().unwrap();
        let sync = state.display.lock().unwrap().has_cursor_sync();
        (cfg.device_id.clone(), cfg.device_name.clone(), sync)
    };

    // Hello sai pelo canal de controle: entrega garantida e ordem antes do input.
    let _ = control_tx.send(WireMessage::Hello {
        device_id: dev_id,
        device_name: dev_name,
        screen_width: bounds.width,
        screen_height: bounds.height,
        has_cursor_sync,
    });

    let (write_err_tx, mut write_err_rx) = tokio::sync::oneshot::channel::<()>();
    let writer_task = tokio::spawn(async move {
        let mut err_tx = Some(write_err_tx);
        loop {
            // `biased` dá prioridade ao controle: Enter precede o input seguinte.
            let msg = tokio::select! {
                biased;
                Some(msg) = control_rx.recv() => msg,
                Some(msg) = rx.recv() => msg,
                else => break,
            };
            let write = tokio::time::timeout(WRITE_TIMEOUT, write_frame(&mut writer, &msg)).await;
            let failed = match write {
                Ok(Ok(())) => false,
                Ok(Err(e)) => {
                    warn!("write_frame error: {e}");
                    true
                }
                Err(_) => {
                    warn!("timeout de escrita no peer ({}s)", WRITE_TIMEOUT.as_secs());
                    true
                }
            };
            if failed {
                if let Some(tx) = err_tx.take() {
                    let _ = tx.send(());
                }
                break;
            }
        }
    });

    let ping_state = state.clone();
    let ping_tx = control_tx.clone();
    let ping_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        let mut was_connected = false;
        loop {
            interval.tick().await;
            if heartbeat_should_stop(*ping_state.connected.lock().unwrap(), &mut was_connected) {
                break;
            }
            if ping_tx.send(WireMessage::Ping(now_ms())).is_err() {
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

    let mut receiving_edge: Option<Edge> = None;
    let mut return_detector = {
        let cfg = state.config.lock().unwrap().edge.clone();
        EdgeDetector::new(bounds.width, bounds.height, cfg)
    };
    let mut last_cursor_poll = Instant::now();

    let session_err: Option<anyhow::Error> = loop {
        let msg = tokio::select! {
            _ = &mut write_err_rx => {
                break Some(anyhow::anyhow!("peer write failed"));
            }
            res = tokio::time::timeout(read_timeout, read_frame(&mut reader)) => {
                match res {
                    Ok(Ok(Some(msg))) => msg,
                    Ok(Ok(None)) => break None,
                    Ok(Err(e)) => break Some(e),
                    Err(_) => break Some(anyhow::anyhow!(
                        "peer heartbeat timeout ({}s)",
                        read_timeout.as_secs()
                    )),
                }
            }
        };
        if state.session_id.load(std::sync::atomic::Ordering::SeqCst) != my_session {
            info!("sessão encerrada: outra sessão assumiu o peer");
            break None;
        }
        match msg {
            WireMessage::Hello {
                device_name,
                screen_width,
                screen_height,
                has_cursor_sync,
                ..
            } => {
                *state.connected.lock().unwrap() = true;
                *state.peer_name.lock().unwrap() = Some(device_name);
                *state.peer_screen.lock().unwrap() = Some((screen_width, screen_height));
                *state.peer_has_cursor_sync.lock().unwrap() = has_cursor_sync;
            }
            WireMessage::ClipboardText(text) => {
                if state.config.lock().unwrap().clipboard_enabled {
                    state.clipboard_tracker.lock().unwrap().mark_received(&text);
                    write_clipboard_text(&text);
                }
            }
            WireMessage::Enter { from_edge, ratio } => {
                let entry_edge = from_edge.opposite();
                let cur_bounds = state.refresh_screen_bounds();
                let edge_cfg = state.config.lock().unwrap().edge.clone();
                {
                    let mut det = state.edge_detector.lock().unwrap();
                    det.update_config(edge_cfg.clone());
                    det.set_screen_size(cur_bounds.width, cur_bounds.height);
                    det.place_at_entry(entry_edge, Some(ratio));
                }
                return_detector.update_config(edge_cfg);
                return_detector.set_screen_size(cur_bounds.width, cur_bounds.height);
                return_detector.set_allowed_edge(Some(entry_edge));
                return_detector.place_at_entry(entry_edge, Some(ratio));
                let (x, y) = return_detector.position();
                state
                    .display
                    .lock()
                    .unwrap()
                    .move_cursor_normalized(cur_bounds, x, y);
                receiving_edge = Some(entry_edge);
                last_cursor_poll = Instant::now();
                state.set_forwarding(false);
            }
            WireMessage::Return { edge, ratio } => {
                if *state.forwarding.lock().unwrap() {
                    state.leave_remote(edge.opposite(), ratio);
                }
            }
            WireMessage::Leave => {
                receiving_edge = None;
                if let Some(v) = vinput.as_mut() {
                    let _ = v.release_all();
                }
            }
            WireMessage::Input(ev) => {
                // Só injeta quando esta máquina é a receptora ativa: eventos em
                // voo depois de Leave não podem vazar para o desktop local.
                if receiving_edge.is_some() {
                    if let Some(v) = vinput.as_mut() {
                        if let Err(e) = v.inject(&ev) {
                            warn!("uinput inject error: {e}");
                        }
                    }
                }
                if let (Some(ret_edge), NetInputEvent::RelMove { dx, dy }) = (receiving_edge, ev) {
                    let towards_edge = match ret_edge {
                        Edge::Left => dx < 0,
                        Edge::Right => dx > 0,
                        Edge::Top => dy < 0,
                        Edge::Bottom => dy > 0,
                    };
                    if towards_edge || last_cursor_poll.elapsed() >= Duration::from_millis(40) {
                        let cur_bounds = *state.screen_bounds.lock().unwrap();
                        let real_pos = state.display.lock().unwrap().normalized_cursor(cur_bounds);
                        if let Some((rx, ry)) = real_pos {
                            last_cursor_poll = Instant::now();
                            if let Some(hit_edge) =
                                return_detector.update_with_actual(rx, ry, dx, dy, false)
                            {
                                let ratio = return_detector.current_ratio(hit_edge);
                                receiving_edge = None;
                                if let Some(v) = vinput.as_mut() {
                                    let _ = v.release_all();
                                }
                                state.send_msg(WireMessage::Return {
                                    edge: hit_edge,
                                    ratio,
                                });
                            }
                        }
                    }
                }
            }
            WireMessage::Ping(ts) => {
                state.send_msg(WireMessage::Pong(ts));
            }
            WireMessage::Pong(ts) => {
                let rtt = now_ms().saturating_sub(ts);
                *state.rtt_ms.lock().unwrap() = Some(rtt);
            }
        }
    };

    if let Some(v) = vinput.as_mut() {
        let _ = v.release_all();
    }
    // Só zera o estado se esta sessão ainda é a dona dos canais: uma sessão
    // antiga expirando não pode derrubar a sessão que está viva.
    if state.release_session_slots(&tx, &control_tx) {
        *state.connected.lock().unwrap() = false;
        state.set_forwarding(false);
        *state.peer_name.lock().unwrap() = None;
        *state.peer_screen.lock().unwrap() = None;
        *state.peer_has_cursor_sync.lock().unwrap() = false;
        *state.rtt_ms.lock().unwrap() = None;
    }
    ping_task.abort();
    writer_task.abort();

    if let Some(e) = session_err {
        Err(e)
    } else {
        Ok(())
    }
}

/// O `Disconnect` apenas marca `connected=false`; sem esta parada o heartbeat
/// mantém os dois lados vivos e o `READ_TIMEOUT` do peer nunca vence.
fn heartbeat_should_stop(connected: bool, was_connected: &mut bool) -> bool {
    if connected {
        *was_connected = true;
        false
    } else {
        *was_connected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

    fn make_test_state() -> Arc<SharedState> {
        let cfg = Config::default();
        let trust = TrustStore::new(vec![]);
        let detector = EdgeDetector::new(1920, 1080, cfg.edge.clone());
        let remote_detector = EdgeDetector::new(1920, 1080, cfg.edge.clone());
        Arc::new(SharedState {
            config: Mutex::new(cfg),
            trust,
            local_pin: "123456".into(),
            local_ip: None,
            connected: Mutex::new(true),
            forwarding: Mutex::new(true),
            peer_name: Mutex::new(Some("peer-test".into())),
            peer_screen: Mutex::new(Some((1920, 1080))),
            peer_has_cursor_sync: Mutex::new(true),
            rtt_ms: Mutex::new(Some(5)),
            session_id: std::sync::atomic::AtomicU64::new(0),
            outbound_tx: Mutex::new(None),
            control_tx: Mutex::new(None),
            display: Mutex::new(DisplayBackend::None),
            screen_bounds: Mutex::new(ScreenBounds::from_size(1920, 1080)),
            edge_detector: Mutex::new(detector),
            remote_edge: Mutex::new(remote_detector),
            discovered_peers: Mutex::new(Vec::new()),
            clipboard_tracker: Mutex::new(ClipboardTracker::default()),
            grab_notify: Notify::new(),
            shutdown: Notify::new(),
        })
    }

    struct ResetOnReadStream;

    impl AsyncRead for ResetOnReadStream {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "Connection reset by peer",
            )))
        }
    }

    impl AsyncWrite for ResetOnReadStream {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn handle_session_cleans_up_on_connection_reset() {
        let state = make_test_state();
        let notified = state.grab_notify.notified();
        tokio::pin!(notified);

        let res =
            handle_session_with_timeout(state.clone(), ResetOnReadStream, Duration::from_secs(2))
                .await;

        assert!(res.is_err());
        assert!(!*state.connected.lock().unwrap());
        assert!(!*state.forwarding.lock().unwrap());
        assert!(state.outbound_tx.lock().unwrap().is_none());
        assert!(state.peer_name.lock().unwrap().is_none());
        assert!(state.peer_screen.lock().unwrap().is_none());
        assert!(!*state.peer_has_cursor_sync.lock().unwrap());
        assert!(state.rtt_ms.lock().unwrap().is_none());
        tokio::time::timeout(Duration::from_millis(50), notified)
            .await
            .expect("grab_notify must be woken on session error");
    }

    #[tokio::test]
    async fn handle_session_cleans_up_on_heartbeat_timeout() {
        let state = make_test_state();
        let (local, _remote) = tokio::io::duplex(1024);

        let res =
            handle_session_with_timeout(state.clone(), local, Duration::from_millis(80)).await;

        let err = res.expect_err("expected heartbeat timeout");
        assert!(err.to_string().contains("timeout"), "unexpected err: {err}");
        assert!(!*state.connected.lock().unwrap());
        assert!(!*state.forwarding.lock().unwrap());
        assert!(state.outbound_tx.lock().unwrap().is_none());
        assert!(state.peer_name.lock().unwrap().is_none());
        assert!(state.peer_screen.lock().unwrap().is_none());
        assert!(state.rtt_ms.lock().unwrap().is_none());
    }

    #[test]
    fn release_session_slots_ignores_foreign_session() {
        let state = make_test_state();
        let (live_tx, _live_rx) = mpsc::channel(8);
        let (live_control, _live_control_rx) = mpsc::unbounded_channel();
        *state.outbound_tx.lock().unwrap() = Some(live_tx.clone());
        *state.control_tx.lock().unwrap() = Some(live_control.clone());

        let (stale_tx, _stale_rx) = mpsc::channel(8);
        let (stale_control, _stale_control_rx) = mpsc::unbounded_channel();
        assert!(
            !state.release_session_slots(&stale_tx, &stale_control),
            "sessão antiga não pode se declarar dona"
        );
        assert!(state.outbound_tx.lock().unwrap().is_some());
        assert!(state.control_tx.lock().unwrap().is_some());

        assert!(state.release_session_slots(&live_tx, &live_control));
        assert!(state.outbound_tx.lock().unwrap().is_none());
        assert!(state.control_tx.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn stale_session_ends_when_newer_takes_over() {
        let state = make_test_state();
        let (local, mut remote) = tokio::io::duplex(4096);
        let handle = tokio::spawn(handle_session_with_timeout(
            state.clone(),
            local,
            Duration::from_secs(30),
        ));

        tokio::time::timeout(Duration::from_secs(2), async {
            while state.outbound_tx.lock().unwrap().is_none() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("a sessão deveria instalar os canais");

        // Uma sessão mais nova assume o peer: id novo e canais novos.
        state
            .session_id
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (new_tx, _new_rx) = mpsc::channel(8);
        let (new_control, _new_control_rx) = mpsc::unbounded_channel();
        *state.outbound_tx.lock().unwrap() = Some(new_tx);
        *state.control_tx.lock().unwrap() = Some(new_control);

        // Um frame faz o loop da sessão antiga acordar e perceber a troca.
        write_frame(&mut remote, &WireMessage::Ping(1))
            .await
            .unwrap();

        let res = tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("sessão antiga deve terminar sozinha")
            .unwrap();
        assert!(res.is_ok(), "sessão substituída encerra limpa: {res:?}");
        assert!(
            state.outbound_tx.lock().unwrap().is_some(),
            "sessão antiga não pode zerar os canais da nova"
        );
        assert!(state.control_tx.lock().unwrap().is_some());
    }

    #[test]
    fn heartbeat_stops_after_disconnect() {
        let mut was_connected = false;
        assert!(
            !heartbeat_should_stop(false, &mut was_connected),
            "handshake em andamento não encerra o heartbeat"
        );
        assert!(!heartbeat_should_stop(true, &mut was_connected));
        assert!(
            heartbeat_should_stop(false, &mut was_connected),
            "Disconnect precisa encerrar o heartbeat"
        );
    }

    #[tokio::test]
    async fn control_message_survives_saturated_input_channel() {
        let state = make_test_state();
        let (input_tx, mut input_rx) = mpsc::channel::<WireMessage>(256);
        let (control_tx, mut control_rx) = mpsc::unbounded_channel::<WireMessage>();
        *state.outbound_tx.lock().unwrap() = Some(input_tx);
        *state.control_tx.lock().unwrap() = Some(control_tx);

        for _ in 0..256 {
            state.send_msg(WireMessage::Input(NetInputEvent::RelMove { dx: 1, dy: 0 }));
        }
        assert_eq!(input_rx.len(), 256, "canal de input deve estar saturado");

        // Com o canal de input cheio o próximo RelMove é descartável, mas as
        // mensagens de controle não podem se perder.
        state.send_msg(WireMessage::Input(NetInputEvent::RelMove { dx: 1, dy: 0 }));
        state.send_msg(WireMessage::Leave);

        assert!(matches!(control_rx.try_recv(), Ok(WireMessage::Leave)));
        assert!(control_rx.try_recv().is_err());

        let mut received = 0;
        while input_rx.try_recv().is_ok() {
            received += 1;
        }
        assert_eq!(
            received, 256,
            "o RelMove excedente deve ter sido descartado"
        );
    }
}
