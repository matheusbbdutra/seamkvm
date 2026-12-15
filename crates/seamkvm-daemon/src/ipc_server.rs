use crate::net::{connect_to_peer, SharedState};
use anyhow::Result;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use seamkvm_core::config::PeerConfig;
use seamkvm_core::ipc::{socket_path, DaemonStatus, IpcRequest, IpcResponse};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tracing::{info, warn};

pub fn bind_ipc_listener() -> Result<UnixListener> {
    let sock = socket_path()?;
    prepare_ipc_dir(&sock)?;
    bind_ipc_socket(&sock)
}

fn prepare_ipc_dir(sock: &Path) -> Result<()> {
    if let Some(parent) = sock.parent() {
        std::fs::create_dir_all(parent)?;
        // Só o dono pode alcançar o socket do daemon.
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn bind_ipc_socket(sock: &Path) -> Result<UnixListener> {
    if sock.exists() {
        if std::os::unix::net::UnixStream::connect(sock).is_ok() {
            anyhow::bail!(
                "another seamkvmd instance is already running at {}",
                sock.display()
            );
        }
        let _ = std::fs::remove_file(sock);
    }

    let listener = UnixListener::bind(sock)?;
    std::fs::set_permissions(sock, std::fs::Permissions::from_mode(0o600))?;
    info!("IPC listening on {}", sock.display());
    Ok(listener)
}

pub async fn run_ipc_server(
    listener: UnixListener,
    state: Arc<SharedState>,
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        let state = state.clone();
        let certs = certs.clone();
        let key = key.clone_key();
        tokio::spawn(async move {
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let resp = match serde_json::from_str::<IpcRequest>(&line) {
                    Ok(req) => handle_request(&state, req, &certs, &key).await,
                    Err(e) => IpcResponse::Error {
                        message: format!("invalid request: {e}"),
                    },
                };
                if let Ok(json) = serde_json::to_string(&resp) {
                    let _ = writer.write_all(json.as_bytes()).await;
                    let _ = writer.write_all(b"\n").await;
                }
            }
        });
    }
}

async fn handle_request(
    state: &Arc<SharedState>,
    req: IpcRequest,
    certs: &[CertificateDer<'static>],
    key: &PrivateKeyDer<'static>,
) -> IpcResponse {
    match req {
        IpcRequest::Status => {
            let cfg = state.config.lock().unwrap().clone();
            let peer_screen = *state.peer_screen.lock().unwrap();
            IpcResponse::Status(DaemonStatus {
                device_name: cfg.device_name,
                role: cfg.role,
                port: cfg.port,
                tls_enabled: cfg.tls_enabled,
                discovery_enabled: cfg.discovery_enabled,
                auto_reconnect: cfg.auto_reconnect,
                local_pin: state.local_pin.clone(),
                trusted_count: state.trust.trusted_list().len(),
                local_ip: state.local_ip.clone(),
                locked: cfg.locked,
                clipboard_enabled: cfg.clipboard_enabled,
                connected: *state.connected.lock().unwrap(),
                forwarding: *state.forwarding.lock().unwrap(),
                peer_address: cfg.peer.as_ref().map(|p| p.address.clone()),
                peer_name: state.peer_name.lock().unwrap().clone(),
                peer_position: cfg.peer.as_ref().map(|p| p.position).unwrap_or_default(),
                peer_screen_width: peer_screen.map(|(w, _)| w),
                peer_screen_height: peer_screen.map(|(_, h)| h),
                rtt_ms: *state.rtt_ms.lock().unwrap(),
                screen_width: cfg.screen.width,
                screen_height: cfg.screen.height,
                edge: cfg.edge,
                pending_pairings: state.trust.pending_list(),
                discovered_peers: state.discovered_peers.lock().unwrap().clone(),
            })
        }
        IpcRequest::Connect { address } => {
            {
                let mut cfg = state.config.lock().unwrap();
                let pos = cfg.peer.as_ref().map(|p| p.position).unwrap_or_default();
                cfg.peer = Some(PeerConfig {
                    address: address.clone(),
                    position: pos,
                    fingerprint: None,
                    name: None,
                });
                let _ = cfg.save();
            }
            match connect_to_peer(
                state.clone(),
                address.clone(),
                certs.to_vec(),
                key.clone_key(),
            )
            .await
            {
                Ok(()) => IpcResponse::Ok {
                    message: format!("connected to {address}"),
                },
                Err(e) => {
                    warn!("connect failed: {e}");
                    IpcResponse::Error {
                        message: format!("connect failed: {e}"),
                    }
                }
            }
        }
        IpcRequest::Disconnect => {
            *state.outbound_tx.lock().unwrap() = None;
            // Sem zerar o canal de controle o heartbeat mantém a sessão viva.
            *state.control_tx.lock().unwrap() = None;
            *state.connected.lock().unwrap() = false;
            state.set_forwarding(false);
            // Teardown explícito: a limpeza da sessão não zera mais o estado
            // depois que os canais foram zerados aqui.
            *state.peer_name.lock().unwrap() = None;
            *state.peer_screen.lock().unwrap() = None;
            *state.peer_has_cursor_sync.lock().unwrap() = false;
            *state.rtt_ms.lock().unwrap() = None;
            IpcResponse::Ok {
                message: "disconnected".into(),
            }
        }
        IpcRequest::SetLocked { locked } => {
            {
                let mut cfg = state.config.lock().unwrap();
                cfg.locked = locked;
                let _ = cfg.save();
            }
            state.edge_detector.lock().unwrap().set_locked(locked);
            if locked {
                state.set_forwarding(false);
            }
            IpcResponse::Ok {
                message: format!("locked={locked}"),
            }
        }
        IpcRequest::SetClipboard { enabled } => {
            let mut cfg = state.config.lock().unwrap();
            cfg.clipboard_enabled = enabled;
            let _ = cfg.save();
            IpcResponse::Ok {
                message: format!("clipboard={enabled}"),
            }
        }
        IpcRequest::SetRole { role } => {
            let mut cfg = state.config.lock().unwrap();
            cfg.role = role;
            let _ = cfg.save();
            IpcResponse::Ok {
                message: format!("role={role:?}"),
            }
        }
        IpcRequest::SetPosition { position } => {
            {
                let mut cfg = state.config.lock().unwrap();
                if let Some(peer) = cfg.peer.as_mut() {
                    peer.position = position;
                } else {
                    cfg.peer = Some(PeerConfig {
                        address: String::new(),
                        position,
                        fingerprint: None,
                        name: None,
                    });
                }
                let _ = cfg.save();
            }
            state
                .edge_detector
                .lock()
                .unwrap()
                .set_allowed_edge(Some(position));
            IpcResponse::Ok {
                message: format!("position={position:?}"),
            }
        }
        IpcRequest::SetEdge { edge } => {
            {
                let mut cfg = state.config.lock().unwrap();
                cfg.edge = edge.clone();
                let _ = cfg.save();
            }
            state
                .edge_detector
                .lock()
                .unwrap()
                .update_config(edge.clone());
            state.remote_edge.lock().unwrap().update_config(edge);
            IpcResponse::Ok {
                message: "edge settings updated".into(),
            }
        }
        IpcRequest::SetNetwork {
            port,
            tls_enabled,
            discovery_enabled,
            auto_reconnect,
        } => {
            let mut cfg = state.config.lock().unwrap();
            cfg.port = port;
            cfg.tls_enabled = tls_enabled;
            cfg.discovery_enabled = discovery_enabled;
            cfg.auto_reconnect = auto_reconnect;
            let _ = cfg.save();
            IpcResponse::Ok {
                message: "network settings updated (restart daemon if port/mDNS changed)".into(),
            }
        }
        IpcRequest::ClearTrusted => {
            let mut cfg = state.config.lock().unwrap();
            cfg.trusted_fingerprints.clear();
            let _ = cfg.save();
            IpcResponse::Ok {
                message: "trusted peers cleared (restart daemon to apply)".into(),
            }
        }
        IpcRequest::SwitchScreen => {
            state.toggle_switch_screen();
            IpcResponse::Ok {
                message: "switched screen".into(),
            }
        }
        IpcRequest::ApprovePairing { pin_or_prefix } => {
            if let Some(fp) = state.trust.approve(&pin_or_prefix) {
                let mut cfg = state.config.lock().unwrap();
                cfg.trusted_fingerprints = state.trust.trusted_list();
                let _ = cfg.save();
                IpcResponse::Ok {
                    message: format!("approved peer {fp}"),
                }
            } else {
                IpcResponse::Error {
                    message: "no matching pending pairing".into(),
                }
            }
        }
        IpcRequest::RejectPairing { pin_or_prefix } => {
            if state.trust.reject(&pin_or_prefix) {
                IpcResponse::Ok {
                    message: "pairing rejected".into(),
                }
            } else {
                IpcResponse::Error {
                    message: "no matching pending pairing".into(),
                }
            }
        }
        IpcRequest::Shutdown => {
            state.set_forwarding(false);
            state.shutdown.notify_waiters();
            IpcResponse::Ok {
                message: "shutting down".into(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ipc_socket_and_dir_are_private() {
        let root = std::env::temp_dir().join(format!("seamkvm-ipc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sock = root.join("seamkvm").join("daemon.sock");

        prepare_ipc_dir(&sock).unwrap();
        let listener = bind_ipc_socket(&sock).unwrap();

        let dir_mode = std::fs::metadata(sock.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let sock_mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "diretório do IPC deve ser privado");
        assert_eq!(sock_mode, 0o600, "socket do IPC deve ser privado");

        drop(listener);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn socket_path_requires_runtime_dir() {
        // Sem XDG_RUNTIME_DIR o daemon não pode cair no fallback /tmp.
        let previous = std::env::var_os("XDG_RUNTIME_DIR");
        std::env::remove_var("XDG_RUNTIME_DIR");
        let result = socket_path();
        if let Some(value) = previous {
            std::env::set_var("XDG_RUNTIME_DIR", value);
        }
        assert!(result.is_err());
    }
}
