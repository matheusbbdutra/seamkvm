use anyhow::{Context, Result};
use seamkvm_core::ipc::{socket_path, IpcRequest, IpcResponse};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

pub fn send_ipc(req: &IpcRequest) -> Result<IpcResponse> {
    let sock = socket_path()?;
    let mut stream = UnixStream::connect(&sock)
        .with_context(|| format!("daemon offline ({})", sock.display()))?;
    stream.set_read_timeout(Some(Duration::from_millis(800)))?;
    stream.set_write_timeout(Some(Duration::from_millis(800)))?;

    let payload = serde_json::to_string(req)?;
    stream.write_all(payload.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    Ok(serde_json::from_str(&line)?)
}
