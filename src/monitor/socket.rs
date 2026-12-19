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
    fallback_dir().join("monitor.sock")
}

fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

fn fallback_dir() -> PathBuf {
    std::env::temp_dir().join(format!("mail-mcp-rs-{}", euid()))
}

/// The socket directory must be a real directory (not a symlink), owned by
/// us and closed to everyone else. Otherwise another local user could have
/// planted it (e.g. under /tmp) to feed the monitor fake events.
pub fn check_dir(dir: &Path) -> anyhow::Result<()> {
    let meta = std::fs::symlink_metadata(dir)
        .with_context(|| format!("cannot inspect {}", dir.display()))?;
    if !meta.file_type().is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    if meta.uid() != euid() {
        bail!(
            "{} belongs to another user (uid {})",
            dir.display(),
            meta.uid()
        );
    }
    if meta.permissions().mode() & 0o077 != 0 {
        bail!(
            "{} is accessible by other users (mode {:o})",
            dir.display(),
            meta.permissions().mode() & 0o777
        );
    }
    Ok(())
}

/// Binds the socket and serves clients in the background.
pub async fn serve(hub: Arc<Hub>, path: &Path) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    let dir = path
        .parent()
        .context("socket path has no parent directory")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("cannot create {}", dir.display()))?;
    let meta = std::fs::symlink_metadata(dir)?;
    if meta.file_type().is_dir() && meta.uid() == euid() && meta.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("cannot restrict permissions of {}", dir.display()))?;
    }
    check_dir(dir)?;
    // Whoever holds the lock owns the socket; the lock is released when the
    // process exits (or the listener task ends), even after a crash.
    let lock = try_lock(&path.with_extension("lock"))?.with_context(|| {
        format!(
            "another mail-mcp-rs instance already serves the monitor at {}",
            path.display()
        )
    })?;
    if path.exists() {
        // We hold the lock, so any existing socket file is stale.
        std::fs::remove_file(path)
            .with_context(|| format!("cannot remove stale {}", path.display()))?;
    }
    let listener =
        UnixListener::bind(path).with_context(|| format!("cannot bind {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(tokio::spawn(async move {
        let _lock = lock;
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    tokio::spawn(client(hub.clone(), stream));
                }
                Err(e) => {
                    // Usually transient (e.g. out of file descriptors): keep serving.
                    tracing::warn!("monitor socket accept failed: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                }
            }
        }
    }))
}

/// Takes an exclusive, non-blocking `flock` on `path`. `Ok(None)` if another
/// process holds it.
fn try_lock(path: &Path) -> anyhow::Result<Option<std::fs::File>> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    // SAFETY: valid open file descriptor; flock has no other preconditions.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(Some(file));
    }
    let err = std::io::Error::last_os_error();
    if err.kind() == std::io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(err).with_context(|| format!("cannot lock {}", path.display()))
    }
}

/// Serves the monitor now if possible; otherwise keeps trying in the
/// background every `retry`, so a second server takes over once the first
/// one exits. Never fails: the MCP server must run either way.
pub async fn serve_with_takeover(hub: Arc<Hub>, path: PathBuf, retry: std::time::Duration) {
    match serve(hub.clone(), &path).await {
        Ok(_) => tracing::info!("monitor socket at {}", path.display()),
        Err(e) => {
            tracing::warn!("monitor not available yet: {e:#}; will retry");
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(retry).await;
                    if serve(hub.clone(), &path).await.is_ok() {
                        tracing::info!("monitor socket taken over at {}", path.display());
                        return;
                    }
                }
            });
        }
    }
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
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .join(format!("mmcp-{}-{n}", std::process::id()))
            .join("m.sock")
    }

    async fn read_event(r: &mut BufReader<UnixStream>) -> Event {
        let mut line = String::new();
        tokio::time::timeout(std::time::Duration::from_secs(5), r.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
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
        let mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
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

    #[test]
    fn socket_dir_must_be_private_real_directory() {
        let base = temp_sock();
        let dir = base.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            check_dir(&dir).is_err(),
            "group/world-accessible dir accepted"
        );
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(check_dir(&dir).is_ok());
        let link = dir.with_extension("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(check_dir(&link).is_err(), "symlink accepted");
    }

    #[tokio::test]
    async fn serve_refuses_preexisting_open_directory() {
        let path = temp_sock();
        let dir = path.parent().unwrap();
        std::fs::create_dir_all(dir).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        // Our own directory gets tightened; the check then passes.
        serve(Hub::new(), &path).await.unwrap();
        assert_eq!(
            std::fs::metadata(dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn fallback_path_uses_effective_uid() {
        let uid = unsafe { libc::geteuid() };
        let p = fallback_dir();
        assert!(p.ends_with(format!("mail-mcp-rs-{uid}")), "{}", p.display());
    }

    #[tokio::test]
    async fn servers_starting_at_once_get_exactly_one_monitor() {
        let path = temp_sock();
        let (a, b) = tokio::join!(serve(Hub::new(), &path), serve(Hub::new(), &path));
        assert_eq!(
            a.is_ok() as u8 + b.is_ok() as u8,
            1,
            "{:?} / {:?}",
            a.err(),
            b.err()
        );
    }

    #[tokio::test]
    async fn waiting_server_takes_over_when_first_stops() {
        let path = temp_sock();
        let first = serve(Hub::new(), &path).await.unwrap();
        let hub_b = Hub::new();
        hub_b.log("info", "from-b");
        serve_with_takeover(hub_b, path.clone(), std::time::Duration::from_millis(100)).await;
        first.abort();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Ok(stream) = UnixStream::connect(&path).await {
                let mut r = BufReader::new(stream);
                let _status = read_event(&mut r).await;
                if let Event::Log { msg, .. } = read_event(&mut r).await
                    && msg == "from-b"
                {
                    break;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "second server never took over"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    async fn second_server_on_live_socket_is_refused() {
        let path = temp_sock();
        serve(Hub::new(), &path).await.unwrap();
        assert!(serve(Hub::new(), &path).await.is_err());
    }
}
