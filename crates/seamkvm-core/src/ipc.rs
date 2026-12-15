use crate::config::{Edge, EdgeConfig, Role};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingPairing {
    pub fingerprint: String,
    pub pin: String,
    pub address: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredPeer {
    pub device_id: String,
    pub name: String,
    pub address: String,
    pub port: u16,
    pub screen_width: u32,
    pub screen_height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub device_name: String,
    pub role: Role,
    pub port: u16,
    pub tls_enabled: bool,
    pub discovery_enabled: bool,
    pub auto_reconnect: bool,
    pub local_pin: String,
    pub trusted_count: usize,
    pub local_ip: Option<String>,
    pub locked: bool,
    pub clipboard_enabled: bool,
    pub connected: bool,
    pub forwarding: bool,
    pub peer_address: Option<String>,
    pub peer_name: Option<String>,
    pub peer_position: Edge,
    pub peer_screen_width: Option<u32>,
    pub peer_screen_height: Option<u32>,
    pub rtt_ms: Option<u64>,
    pub screen_width: u32,
    pub screen_height: u32,
    pub edge: EdgeConfig,
    pub pending_pairings: Vec<PendingPairing>,
    pub discovered_peers: Vec<DiscoveredPeer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    Status,
    Connect {
        address: String,
    },
    Disconnect,
    SetLocked {
        locked: bool,
    },
    SetClipboard {
        enabled: bool,
    },
    SetRole {
        role: Role,
    },
    SetPosition {
        position: Edge,
    },
    SetEdge {
        edge: EdgeConfig,
    },
    SetNetwork {
        port: u16,
        tls_enabled: bool,
        discovery_enabled: bool,
        auto_reconnect: bool,
    },
    ClearTrusted,
    SwitchScreen,
    ApprovePairing {
        pin_or_prefix: String,
    },
    RejectPairing {
        pin_or_prefix: String,
    },
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IpcResponse {
    Ok { message: String },
    Status(DaemonStatus),
    Error { message: String },
}

pub fn socket_path() -> std::io::Result<PathBuf> {
    // Sem XDG_RUNTIME_DIR o socket cairia em /tmp, onde outro usuário pode
    // pré-criar o diretório e controlar o endpoint do daemon.
    let base = dirs::runtime_dir().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "XDG_RUNTIME_DIR não definido: inicie o seamkvmd em uma sessão de usuário (systemd --user)",
        )
    })?;
    Ok(base.join("seamkvm").join("daemon.sock"))
}
