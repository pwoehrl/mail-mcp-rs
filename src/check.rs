//! `mail-mcp-rs check`: step-by-step diagnosis of the setup.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use crate::config::Config;
use crate::imap::Mail;
use crate::monitor::Hub;
use crate::tls;

/// Runs the checks in order, one line each, and stops at the first failure.
/// Returns whether everything passed.
pub async fn run_check(
    path: Option<&Path>,
    env_password: Option<String>,
    out: &mut dyn Write,
) -> bool {
    let mut ok = |msg: String| {
        let _ = writeln!(out, "✓ {msg}");
    };
    let shown = path
        .map(Path::to_path_buf)
        .or_else(Config::default_path)
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let cfg = match Config::load(path) {
        Ok(c) => c,
        Err(e) => return fail(out, format!("{e:#}")),
    };
    ok(format!("Konfiguration gelesen: {shown}"));
    let password = match cfg.resolve_password_from(env_password) {
        Ok(p) => p,
        Err(e) => return fail(out, format!("{e:#}")),
    };
    ok("Passwort vorhanden".into());

    let timeout = Duration::from_secs(cfg.timeout_secs);
    match &cfg.cert_path {
        Some(cert_path) => {
            let pinned = match std::fs::read(cert_path)
                .map_err(anyhow::Error::from)
                .and_then(|pem| tls::load_pem_certs(&pem))
            {
                Ok(c) => c,
                Err(e) => {
                    return fail(
                        out,
                        format!("Zertifikatsdatei {}: {e:#}", cert_path.display()),
                    );
                }
            };
            ok(format!("Zertifikatsdatei {}", cert_path.display()));
            let current = match tls::fetch_server_cert(&cfg.host, cfg.port, cfg.tls, timeout).await
            {
                Ok(c) => c,
                Err(e) => return fail(out, format!("{e:#}")),
            };
            if !pinned.contains(&current) {
                return fail(
                    out,
                    format!(
                        "Die Bridge hat ein neues Zertifikat ({}) – `mail-mcp-rs setup` erneut ausführen",
                        tls::fingerprint(&current)
                    ),
                );
            }
            ok(format!(
                "Bridge-Zertifikat stimmt ({})",
                tls::fingerprint(&current)
            ));
        }
        None => {
            let _ = writeln!(
                out,
                "! Zertifikat wird nicht geprüft (accept_invalid_certs)"
            );
        }
    }

    let mail = Mail::new(cfg, password, Hub::new());
    match mail.list_mailboxes().await {
        Ok(boxes) => {
            let _ = writeln!(out, "✓ Anmeldung ok – {} Ordner/Labels", boxes.len());
            true
        }
        Err(e) => fail(out, format!("{e:#}")),
    }
}

fn fail(out: &mut dyn Write, msg: String) -> bool {
    let _ = writeln!(out, "✗ {msg}");
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use std::path::PathBuf;

    /// Writes a config for `fake` that pins `pem`; returns its path.
    fn write_config(fake: &Fake, pem: &str, dir: &tempdir::Dir) -> PathBuf {
        let cert = dir.0.join("bridge.pem");
        std::fs::write(&cert, pem).unwrap();
        let path = dir.0.join("config.toml");
        std::fs::write(
            &path,
            format!(
                "username = \"me@proton.me\"\nport = {}\ncert_path = {:?}\ntimeout_secs = 2\n",
                fake.port,
                cert.to_str().unwrap()
            ),
        )
        .unwrap();
        path
    }

    async fn check(path: &std::path::Path, pw: Option<&str>) -> (bool, String) {
        let mut out = Vec::new();
        let ok = run_check(Some(path), pw.map(str::to_string), &mut out).await;
        (ok, String::from_utf8(out).unwrap())
    }

    #[tokio::test]
    async fn all_good() {
        let fake = fake_server(None).await;
        let dir = tempdir::Dir::new();
        let path = write_config(&fake, &fake.cert_pem, &dir);
        let (ok, out) = check(&path, Some("pw")).await;
        assert!(ok, "{out}");
        assert!(out.contains('✓'), "{out}");
        assert!(out.contains("3 Ordner/Labels"), "{out}");
        assert!(!out.contains('✗'), "{out}");
    }

    #[tokio::test]
    async fn missing_password() {
        let fake = fake_server(None).await;
        let dir = tempdir::Dir::new();
        let path = write_config(&fake, &fake.cert_pem, &dir);
        let (ok, out) = check(&path, None).await;
        assert!(!ok);
        let line = out.lines().find(|l| l.starts_with('✗')).expect(&out);
        assert!(line.contains("MAIL_MCP_PASSWORD"), "{out}");
    }

    #[tokio::test]
    async fn changed_bridge_cert() {
        let fake = fake_server(None).await;
        let dir = tempdir::Dir::new();
        let key = rcgen::KeyPair::generate().unwrap();
        let other = rcgen::CertificateParams::new(vec!["127.0.0.1".into()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let path = write_config(&fake, &other.pem(), &dir);
        let (ok, out) = check(&path, Some("pw")).await;
        assert!(!ok);
        assert!(out.contains("neues Zertifikat"), "{out}");
        assert!(out.contains("mail-mcp-rs setup"), "{out}");
        let log = fake.log.lock().unwrap().clone();
        assert!(!log.iter().any(|c| c.starts_with("LOGIN")), "{log:?}");
    }

    #[tokio::test]
    async fn wrong_password() {
        let fake = fake_server_with(Opts {
            reject_login: true,
            ..Default::default()
        })
        .await;
        let dir = tempdir::Dir::new();
        let path = write_config(&fake, &fake.cert_pem, &dir);
        let (ok, out) = check(&path, Some("falsch")).await;
        assert!(!ok);
        assert!(out.contains("Bridge password"), "{out}");
    }

    #[tokio::test]
    async fn unreadable_config() {
        let dir = tempdir::Dir::new();
        let (ok, out) = check(&dir.0.join("nope.toml"), Some("pw")).await;
        assert!(!ok);
        assert!(out.starts_with('✗'), "{out}");
    }
}
