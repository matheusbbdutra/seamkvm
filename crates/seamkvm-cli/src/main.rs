use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use seamkvm_core::config::{Edge, EdgeConfig, Role};
use seamkvm_core::ipc::{socket_path, IpcRequest, IpcResponse};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

#[derive(Parser)]
#[command(name = "seamkvm", version, about = "CLI para controlar o seamkvmd")]
struct Cli {
    #[command(subcommand)]
    cmd: Commands,
}

#[derive(Clone, ValueEnum)]
enum RoleArg {
    Controller,
    Receiver,
    Both,
}

impl From<RoleArg> for Role {
    fn from(r: RoleArg) -> Self {
        match r {
            RoleArg::Controller => Role::Controller,
            RoleArg::Receiver => Role::Receiver,
            RoleArg::Both => Role::Both,
        }
    }
}

#[derive(Clone, ValueEnum)]
enum EdgeArg {
    Left,
    Right,
    Top,
    Bottom,
}

impl From<EdgeArg> for Edge {
    fn from(e: EdgeArg) -> Self {
        match e {
            EdgeArg::Left => Edge::Left,
            EdgeArg::Right => Edge::Right,
            EdgeArg::Top => Edge::Top,
            EdgeArg::Bottom => Edge::Bottom,
        }
    }
}

#[derive(Clone, ValueEnum)]
enum ToggleArg {
    On,
    Off,
}

#[derive(Subcommand)]
enum Commands {
    Status {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        waybar: bool,
    },
    Connect {
        address: String,
    },
    Disconnect,
    Lock,
    Unlock,
    Clipboard {
        state: ToggleArg,
    },
    Role {
        role: RoleArg,
    },
    Position {
        edge: EdgeArg,
    },
    Pairings,
    Approve {
        pin_or_prefix: String,
    },
    Reject {
        pin_or_prefix: String,
    },
    Edge {
        #[arg(long)]
        delay: Option<u32>,
        #[arg(long)]
        cooldown: Option<u32>,
        #[arg(long)]
        margin: Option<u32>,
        #[arg(long)]
        deadzone: Option<u32>,
        #[arg(long)]
        velocity: Option<u32>,
    },
    Switch,
    ClearTrusted,
    Network {
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        tls: Option<ToggleArg>,
        #[arg(long)]
        discovery: Option<ToggleArg>,
        #[arg(long)]
        auto_reconnect: Option<ToggleArg>,
    },
    Shutdown,
}

async fn send_req(req: &IpcRequest) -> Result<IpcResponse> {
    let sock = socket_path()?;
    let stream = UnixStream::connect(&sock).await.with_context(|| {
        format!(
            "não foi possível conectar em {} (seamkvmd está rodando?)",
            sock.display()
        )
    })?;
    let (reader, mut writer) = stream.into_split();
    let payload = serde_json::to_string(req)?;
    writer.write_all(payload.as_bytes()).await?;
    writer.write_all(b"\n").await?;

    let mut lines = BufReader::new(reader).lines();
    let line = lines
        .next_line()
        .await?
        .context("daemon fechou conexão sem resposta")?;
    Ok(serde_json::from_str(&line)?)
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let req = match &cli.cmd {
        Commands::Status { .. } | Commands::Pairings => IpcRequest::Status,
        Commands::Connect { address } => IpcRequest::Connect {
            address: address.clone(),
        },
        Commands::Disconnect => IpcRequest::Disconnect,
        Commands::Lock => IpcRequest::SetLocked { locked: true },
        Commands::Unlock => IpcRequest::SetLocked { locked: false },
        Commands::Clipboard { state } => IpcRequest::SetClipboard {
            enabled: matches!(state, ToggleArg::On),
        },
        Commands::Role { role } => IpcRequest::SetRole {
            role: role.clone().into(),
        },
        Commands::Position { edge } => IpcRequest::SetPosition {
            position: edge.clone().into(),
        },
        Commands::Approve { pin_or_prefix } => IpcRequest::ApprovePairing {
            pin_or_prefix: pin_or_prefix.clone(),
        },
        Commands::Reject { pin_or_prefix } => IpcRequest::RejectPairing {
            pin_or_prefix: pin_or_prefix.clone(),
        },
        Commands::Edge {
            delay,
            cooldown,
            margin,
            deadzone,
            velocity,
        } => {
            let cur = match send_req(&IpcRequest::Status).await? {
                IpcResponse::Status(s) => s.edge,
                _ => EdgeConfig::default(),
            };
            IpcRequest::SetEdge {
                edge: EdgeConfig {
                    switch_delay_ms: delay.unwrap_or(cur.switch_delay_ms),
                    entry_cooldown_ms: cooldown.unwrap_or(cur.entry_cooldown_ms),
                    entry_margin_px: margin.unwrap_or(cur.entry_margin_px),
                    corner_deadzone_px: deadzone.unwrap_or(cur.corner_deadzone_px),
                    velocity_threshold: velocity.unwrap_or(cur.velocity_threshold),
                },
            }
        }
        Commands::Switch => IpcRequest::SwitchScreen,
        Commands::ClearTrusted => IpcRequest::ClearTrusted,
        Commands::Network {
            port,
            tls,
            discovery,
            auto_reconnect,
        } => {
            let cur = match send_req(&IpcRequest::Status).await? {
                IpcResponse::Status(s) => s,
                _ => anyhow::bail!("não foi possível ler status atual"),
            };
            IpcRequest::SetNetwork {
                port: port.unwrap_or(cur.port),
                tls_enabled: tls
                    .as_ref()
                    .map_or(cur.tls_enabled, |v| matches!(v, ToggleArg::On)),
                discovery_enabled: discovery
                    .as_ref()
                    .map_or(cur.discovery_enabled, |v| matches!(v, ToggleArg::On)),
                auto_reconnect: auto_reconnect
                    .as_ref()
                    .map_or(cur.auto_reconnect, |v| matches!(v, ToggleArg::On)),
            }
        }
        Commands::Shutdown => IpcRequest::Shutdown,
    };

    let resp = send_req(&req).await?;
    match (&cli.cmd, resp) {
        (Commands::Status { waybar: true, .. }, IpcResponse::Status(s)) => {
            let (text, class) = if s.forwarding {
                (
                    format!("KVM: {}", s.peer_name.as_deref().unwrap_or("Peer")),
                    "forwarding",
                )
            } else if s.connected {
                ("KVM: On".to_string(), "connected")
            } else {
                ("KVM: Idle".to_string(), "idle")
            };
            let tooltip = format!(
                "{} ({}:{}) | RTT: {}ms | Lock: {}",
                s.device_name,
                s.local_ip.as_deref().unwrap_or("?"),
                s.port,
                s.rtt_ms.map_or("-".into(), |r| r.to_string()),
                s.locked
            );
            println!(
                "{}",
                serde_json::json!({ "text": text, "tooltip": tooltip, "class": class })
            );
        }
        (Commands::Status { json: true, .. }, IpcResponse::Status(s)) => {
            println!("{}", serde_json::to_string_pretty(&s)?);
        }
        (
            Commands::Status {
                json: false,
                waybar: false,
            },
            IpcResponse::Status(s),
        ) => {
            let ip = s.local_ip.as_deref().unwrap_or("?");
            println!(
                "seamkvmd: {} ({:?}, {}:{})",
                s.device_name, s.role, ip, s.port
            );
            println!(
                "Conectado: {} | Forwarding: {} | Lock: {} | Clipboard: {}",
                s.connected, s.forwarding, s.locked, s.clipboard_enabled
            );
            if let Some(addr) = s.peer_address {
                println!(
                    "Peer: {} ({:?}) | RTT: {:?} ms",
                    addr, s.peer_position, s.rtt_ms
                );
            }
            if !s.discovered_peers.is_empty() {
                println!("Descobertos na rede (mDNS):");
                for p in &s.discovered_peers {
                    println!(
                        "  • {} ({}:{}) [{}x{}]",
                        p.name, p.address, p.port, p.screen_width, p.screen_height
                    );
                }
            }
            println!(
                "Borda: delay={}ms, cooldown={}ms, margin={}px, deadzone={}px, vel={}",
                s.edge.switch_delay_ms,
                s.edge.entry_cooldown_ms,
                s.edge.entry_margin_px,
                s.edge.corner_deadzone_px,
                s.edge.velocity_threshold
            );
        }
        (Commands::Pairings, IpcResponse::Status(s)) => {
            if s.pending_pairings.is_empty() {
                println!("Nenhum pareamento pendente.");
            } else {
                for p in s.pending_pairings {
                    println!(
                        "PIN: {} | Addr: {} | FP: {}",
                        p.pin,
                        p.address,
                        &p.fingerprint[..12]
                    );
                }
            }
        }
        (_, IpcResponse::Ok { message }) => println!("{message}"),
        (_, IpcResponse::Error { message }) => {
            eprintln!("Erro: {message}");
            std::process::exit(1);
        }
        (_, IpcResponse::Status(s)) => println!("{}", serde_json::to_string_pretty(&s)?),
    }

    Ok(())
}
