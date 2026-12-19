//! Unix socket that streams hub events as JSON lines to monitor clients.

use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, bail};
use tokio::io::AsyncWriteExt;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast::error::RecvError;

use super::{Event, Hub};

/// `$XDG_RUNTIME_DIR/mail-mcp-rs/monitor.sock`, else
/// `/tmp/mail-mcp-rs-<uid>/monitor.sock`.
pub fn socket_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir).join("mail-mcp-rs").join("monitor.sock");
    }
    let uid = std::env::var_os("HOME")
        .and_then(|h| std::fs::metadata(h).ok())
        .map(|m| m.uid().to_string())
        .unwrap_or_else(|| "user".into());
    std::env::temp_dir().join(format!("mail-mcp-rs-{uid}")).join("monitor.sock")
}

/// Binds the socket and serves clients in the background.
pub async fn serve(hub: Arc<Hub>, path: &Path) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    let dir = path.parent().context("socket path has no parent directory")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("cannot create {}", dir.display()))?;
    let meta = std::fs::metadata(dir)?;
    if meta.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("cannot restrict permissions of {}", dir.display()))?;
    }
    if path.exists() {
        if UnixStream::connect(path).await.is_ok() {
            bail!("another mail-mcp-rs instance already serves the monitor at {}", path.display());
        }
        std::fs::remove_file(path).with_context(|| format!("cannot remove stale {}", path.display()))?;
    }
    let listener = UnixListener::bind(path).with_context(|| format!("cannot bind {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    tokio::spawn(client(hub.clone(), stream));
                }
                Err(e) => {
                    tracing::warn!("monitor socket accept failed: {e}");
                    return;
                }
            }
        }
    }))
}

async fn send(stream: &mut UnixStream, event: &Event) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(event).map_err(std::io::Error::other)?;
    line.push(b'\n');
    stream.write_all(&line).await
}

async fn client(hub: Arc<Hub>, mut stream: UnixStream) {
    let (snapshot, mut rx) = hub.subscribe();
    for e in &snapshot {
        if send(&mut stream, e).await.is_err() {
            return;
        }
    }
    loop {
        let event = match rx.recv().await {
            Ok(e) => e,
            Err(RecvError::Lagged(n)) => Event::Log {
                ts: super::now(),
                level: "warn".into(),
                msg: format!("monitor fell behind, {n} events skipped"),
            },
            Err(RecvError::Closed) => return,
        };
        if send(&mut stream, &event).await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, BufReader};

    fn temp_sock() -> PathBuf {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("mmcp-{}-{n}", std::process::id())).join("m.sock")
    }

    async fn read_event(r: &mut BufReader<UnixStream>) -> Event {
        let mut line = String::new();
        tokio::time::timeout(std::time::Duration::from_secs(5), r.read_line(&mut line)).await.unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[tokio::test]
    async fn client_gets_snapshot_then_live_events() {
        let path = temp_sock();
        let hub = Hub::new();
        hub.log("info", "before");
        serve(hub.clone(), &path).await.unwrap();
        let mut r = BufReader::new(UnixStream::connect(&path).await.unwrap());
        assert!(matches!(read_event(&mut r).await, Event::Status(_)));
        assert!(matches!(read_event(&mut r).await, Event::Log { msg, .. } if msg == "before"));
        hub.log("info", "after");
        assert!(matches!(read_event(&mut r).await, Event::Log { msg, .. } if msg == "after"));
        let mode = std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[tokio::test]
    async fn stale_socket_file_is_replaced() {
        let path = temp_sock();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap()); // leaves a dead socket file
        assert!(path.exists());
        serve(Hub::new(), &path).await.unwrap();
        assert!(UnixStream::connect(&path).await.is_ok());
    }

    #[tokio::test]
    async fn second_server_on_live_socket_is_refused() {
        let path = temp_sock();
        serve(Hub::new(), &path).await.unwrap();
        assert!(serve(Hub::new(), &path).await.is_err());
    }
}
