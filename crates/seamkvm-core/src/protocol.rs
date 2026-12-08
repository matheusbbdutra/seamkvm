use crate::config::Edge;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const MAX_FRAME_SIZE: usize = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum NetInputEvent {
    RelMove { dx: i32, dy: i32 },
    Wheel { delta: i32, horizontal: bool },
    Button { code: u16, pressed: bool },
    Key { code: u16, value: i32 },
    ReleaseAll,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WireMessage {
    Hello {
        device_id: String,
        device_name: String,
        screen_width: u32,
        screen_height: u32,
        has_cursor_sync: bool,
    },
    Enter {
        from_edge: Edge,
        ratio: f32,
    },
    Return {
        edge: Edge,
        ratio: f32,
    },
    Leave,
    Input(NetInputEvent),
    ClipboardText(String),
    Ping(u64),
    Pong(u64),
}

pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, msg: &WireMessage) -> Result<()> {
    let payload = bincode::serialize(msg)?;
    if payload.len() > MAX_FRAME_SIZE {
        bail!("frame too large: {} bytes", payload.len());
    }
    let len = payload.len() as u32;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<WireMessage>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_SIZE {
        bail!("invalid frame length: {len}");
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    let msg: WireMessage = bincode::deserialize(&buf)?;
    Ok(Some(msg))
}
