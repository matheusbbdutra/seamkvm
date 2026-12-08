use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

pub const DEFAULT_PORT: u16 = 24810;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Controller,
    Receiver,
    #[default]
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    #[default]
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub fn opposite(self) -> Self {
        match self {
            Edge::Left => Edge::Right,
            Edge::Right => Edge::Left,
            Edge::Top => Edge::Bottom,
            Edge::Bottom => Edge::Top,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeConfig {
    #[serde(default)]
    pub switch_delay_ms: u32,
    #[serde(default = "default_entry_cooldown_ms")]
    pub entry_cooldown_ms: u32,
    #[serde(default = "default_entry_margin_px")]
    pub entry_margin_px: u32,
    #[serde(default = "default_corner_deadzone_px")]
    pub corner_deadzone_px: u32,
    #[serde(default)]
    pub velocity_threshold: u32,
}

fn default_entry_cooldown_ms() -> u32 {
    50
}
fn default_entry_margin_px() -> u32 {
    15
}
fn default_corner_deadzone_px() -> u32 {
    40
}

impl Default for EdgeConfig {
    fn default() -> Self {
        Self {
            switch_delay_ms: 0,
            entry_cooldown_ms: default_entry_cooldown_ms(),
            entry_margin_px: default_entry_margin_px(),
            corner_deadzone_px: default_corner_deadzone_px(),
            velocity_threshold: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenConfig {
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
}

fn default_width() -> u32 {
    1920
}
fn default_height() -> u32 {
    1080
}

impl Default for ScreenConfig {
    fn default() -> Self {
        Self {
            width: default_width(),
            height: default_height(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerConfig {
    pub address: String,
    #[serde(default)]
    pub position: Edge,
    #[serde(default)]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_device_id")]
    pub device_id: String,
    #[serde(default = "default_device_name")]
    pub device_name: String,
    #[serde(default)]
    pub role: Role,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_true")]
    pub tls_enabled: bool,
    #[serde(default = "default_true")]
    pub discovery_enabled: bool,
    #[serde(default = "default_true")]
    pub auto_reconnect: bool,
    #[serde(default)]
    pub locked: bool,
    #[serde(default = "default_true")]
    pub clipboard_enabled: bool,
    #[serde(default)]
    pub edge: EdgeConfig,
    #[serde(default)]
    pub screen: ScreenConfig,
    #[serde(default)]
    pub peer: Option<PeerConfig>,
    #[serde(default)]
    pub trusted_fingerprints: Vec<String>,
}

fn default_device_id() -> String {
    Uuid::new_v4().to_string()
}

fn default_device_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "linux-host".to_string())
}

fn default_port() -> u16 {
    DEFAULT_PORT
}

fn default_true() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            device_id: default_device_id(),
            device_name: default_device_name(),
            role: Role::Both,
            port: DEFAULT_PORT,
            tls_enabled: true,
            discovery_enabled: true,
            auto_reconnect: true,
            locked: false,
            clipboard_enabled: true,
            edge: EdgeConfig::default(),
            screen: ScreenConfig::default(),
            peer: None,
            trusted_fingerprints: Vec::new(),
        }
    }
}

impl Config {
    pub fn config_dir() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("seamkvm")
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.toml")
    }

    pub fn load_or_create() -> Result<Self> {
        let path = Self::config_path();
        if path.exists() {
            let raw = std::fs::read_to_string(&path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            let cfg: Self = toml::from_str(&raw)
                .with_context(|| format!("failed to parse {}", path.display()))?;
            Ok(cfg)
        } else {
            let cfg = Self::default();
            cfg.save()?;
            Ok(cfg)
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let raw = toml::to_string_pretty(self)?;
        std::fs::write(&path, raw)?;
        Ok(())
    }
}
