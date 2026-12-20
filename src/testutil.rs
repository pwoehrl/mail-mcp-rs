//! Test helpers: a scripted fake IMAP server (STARTTLS, self-signed cert)
//! standing in for the Bridge. It checks the client's wire behaviour, not
//! the Bridge's semantics.

use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

use crate::config::Config;

pub(crate) const HEADER: &str = "From: a@example.com\r\nSubject: Hi\r\nMessage-ID: <m5@x>\r\n\r\n";

pub(crate) struct Fake {
    pub port: u16,
    pub cert_pem: String,
    pub log: Arc<StdMutex<Vec<String>>>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Opts {
    /// Close the first connection after this many post-login commands
    /// (simulates a Bridge restart).
    pub drop_first_after: Option<usize>,
    /// First connection stops answering once a command starts with this.
    pub hang_first_on: Option<&'static str>,
    /// LOGIN is refused (wrong password).
    pub reject_login: bool,
}

pub(crate) async fn fake_server(drop_first_after: Option<usize>) -> Fake {
    fake_server_with(Opts {
        drop_first_after,
        ..Default::default()
    })
    .await
}

pub(crate) async fn fake_server_with(opts: Opts) -> Fake {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let cert_pem = cert.pem();
    #[allow(deprecated)]
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let server_cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
        )
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Arc::new(StdMutex::new(Vec::new()));
    let log2 = log.clone();
    tokio::spawn(async move {
        let mut conn_no = 0;
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            conn_no += 1;
            let first = if conn_no == 1 {
                opts
            } else {
                Opts {
                    reject_login: opts.reject_login,
                    ..Opts::default()
                }
            };
            let acceptor = acceptor.clone();
            let log = log2.clone();
            tokio::spawn(async move {
                let _ = serve(tcp, acceptor, log, first).await;
            });
        }
    });
    Fake {
        port,
        cert_pem,
        log,
    }
}

async fn serve(
    tcp: TcpStream,
    acceptor: TlsAcceptor,
    log: Arc<StdMutex<Vec<String>>>,
    opts: Opts,
) -> std::io::Result<()> {
    let limit = opts.drop_first_after;
    let mut plain = BufReader::new(tcp);
    plain
        .get_mut()
        .write_all(b"* OK fake bridge ready\r\n")
        .await?;
    let mut line = String::new();
    plain.read_line(&mut line).await?;
    let tag = line.split_whitespace().next().unwrap_or("*").to_string();
    assert!(line.to_ascii_uppercase().contains("STARTTLS"), "{line}");
    plain
        .get_mut()
        .write_all(format!("{tag} OK begin TLS\r\n").as_bytes())
        .await?;
    let tls = acceptor.accept(plain.into_inner()).await?;
    let mut s = BufReader::new(tls);
    let mut after_login = 0usize;
    loop {
        let mut line = String::new();
        if s.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let line = line.trim_end().to_string();
        let (tag, cmd) = line.split_once(' ').unwrap_or((&line, ""));
        let (tag, cmd) = (tag.to_string(), cmd.to_string());
        let upper = cmd.to_ascii_uppercase();
        log.lock().unwrap().push(cmd.clone());
        if opts.hang_first_on.is_some_and(|h| upper.starts_with(h)) {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }
        if !upper.starts_with("LOGIN") && !upper.starts_with("CAPABILITY") {
            after_login += 1;
            if limit.is_some_and(|l| after_login > l) {
                return Ok(()); // drop the connection
            }
        }
        let reply = if upper.starts_with("LOGIN") && opts.reject_login {
            format!("{tag} NO [AUTHENTICATIONFAILED] invalid\r\n")
        } else if upper.starts_with("LOGIN") {
            format!("{tag} OK logged in\r\n")
        } else if upper.starts_with("CAPABILITY") {
            format!("* CAPABILITY IMAP4rev1 MOVE UIDPLUS\r\n{tag} OK done\r\n")
        } else if upper.starts_with("LIST") {
            format!(
                "* LIST (\\Noselect) \"/\" \"Labels\"\r\n\
                 * LIST () \"/\" \"INBOX\"\r\n\
                 * LIST () \"/\" \"Labels/B&APw-cher\"\r\n\
                 * LIST () \"/\" \"Folders/Tom&Jerry\"\r\n{tag} OK done\r\n"
            )
        } else if upper.starts_with("STATUS") {
            let name = cmd.split('"').nth(1).unwrap_or("").to_string();
            format!("* STATUS \"{name}\" (MESSAGES 3 UNSEEN 1)\r\n{tag} OK done\r\n")
        } else if upper.starts_with("SELECT") || upper.starts_with("EXAMINE") {
            format!("* 1 EXISTS\r\n* OK [UIDVALIDITY 1] ok\r\n{tag} OK [READ-WRITE] done\r\n")
        } else if upper.starts_with("UID SEARCH") {
            // A Message-ID lookup (label mapping) finds UID 7, anything else UID 5.
            let uid = if upper.contains("HEADER MESSAGE-ID") {
                7
            } else {
                5
            };
            format!("* SEARCH {uid}\r\n{tag} OK done\r\n")
        } else if upper.starts_with("UID FETCH") {
            // Echo a single requested UID; ranges and lists answer with UID 5.
            let uid: u32 = cmd
                .split_whitespace()
                .nth(2)
                .and_then(|u| u.parse().ok())
                .unwrap_or(5);
            format!(
                "* 1 FETCH (UID {uid} FLAGS (\\Seen) BODY[HEADER] {{{}}}\r\n{HEADER})\r\n{tag} OK done\r\n",
                HEADER.len()
            )
        } else if upper.starts_with("APPEND") {
            let n: usize = cmd
                .rsplit('{')
                .next()
                .unwrap()
                .trim_end_matches('}')
                .parse()
                .unwrap();
            s.get_mut().write_all(b"+ go ahead\r\n").await?;
            let mut buf = vec![0; n];
            s.read_exact(&mut buf).await?;
            let mut rest = String::new();
            s.read_line(&mut rest).await?;
            log.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buf).into_owned());
            format!("{tag} OK appended\r\n")
        } else {
            format!("{tag} OK done\r\n")
        };
        s.get_mut().write_all(reply.as_bytes()).await?;
    }
}

/// Config for a client of `fake`, trusting `pem` (written to `dir`).
pub(crate) fn test_config(fake: &Fake, pem: &str, dir: &Path) -> Config {
    let path = dir.join("bridge.pem");
    std::fs::write(&path, pem).unwrap();
    Config::from_toml_str(&format!(
        "username = \"me@proton.me\"\nport = {}\ncert_path = {:?}\ntimeout_secs = 1",
        fake.port,
        path.to_str().unwrap()
    ))
    .unwrap()
}

pub(crate) mod tempdir {
    pub struct Dir(pub std::path::PathBuf);
    impl Dir {
        pub fn new() -> Self {
            use std::sync::atomic::{AtomicU32, Ordering};
            static N: AtomicU32 = AtomicU32::new(0);
            let p = std::env::temp_dir().join(format!(
                "mail-mcp-test-{}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
