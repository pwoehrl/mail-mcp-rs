//! `mail-mcp-rs setup`: interactive first-time setup.
//!
//! Nothing is written until a real login with the pinned certificate has
//! worked; existing files are only replaced after asking, with a `.bak`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};

use crate::config::{Config, TlsMode};
use crate::imap::Mail;
use crate::monitor::Hub;
use crate::tls;

/// Questions and messages; the terminal in production, a script in tests.
pub trait Prompter {
    fn say(&mut self, msg: &str);
    fn line(&mut self, question: &str, default: Option<&str>) -> anyhow::Result<String>;
    fn secret(&mut self, question: &str) -> anyhow::Result<String>;
    fn confirm(&mut self, question: &str, default: bool) -> anyhow::Result<bool>;
}

pub struct SetupPaths {
    pub config: PathBuf,
    pub cert: PathBuf,
}

impl SetupPaths {
    /// The certificate lives next to the config as `bridge.pem`.
    pub fn for_config(config: PathBuf) -> Self {
        let cert = config
            .parent()
            .map(|d| d.join("bridge.pem"))
            .unwrap_or_else(|| PathBuf::from("bridge.pem"));
        SetupPaths { config, cert }
    }
}

pub struct Answers {
    pub host: String,
    pub port: u16,
    pub tls: TlsMode,
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for Answers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Answers")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("tls", &self.tls)
            .field("username", &self.username)
            .field("password", &"***")
            .finish()
    }
}

const HOST: &str = "127.0.0.1";
const TIMEOUT: Duration = Duration::from_secs(10);

/// The config file for `a`; the password is never written.
pub fn render_config(a: &Answers, cert: &Path) -> String {
    let mut t = toml::Table::new();
    t.insert("username".into(), a.username.clone().into());
    t.insert("host".into(), a.host.clone().into());
    t.insert("port".into(), i64::from(a.port).into());
    let tls = match a.tls {
        TlsMode::Starttls => "starttls",
        TlsMode::Tls => "tls",
    };
    t.insert("tls".into(), tls.into());
    t.insert(
        "cert_path".into(),
        cert.to_string_lossy().into_owned().into(),
    );
    format!(
        "# Written by `mail-mcp-rs setup`. The Bridge password goes into the\n\
         # MAIL_MCP_PASSWORD environment variable, not here.\n{}",
        toml::to_string(&t).expect("a plain table serializes")
    )
}

/// Writes `content` to `path`, creating its directory. An existing file is
/// first copied to `<name>.bak`, whose path is returned.
pub fn write_with_backup(path: &Path, content: &str) -> anyhow::Result<Option<PathBuf>> {
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let backup = if path.exists() {
        let mut name = path.as_os_str().to_owned();
        name.push(".bak");
        let bak = PathBuf::from(name);
        std::fs::copy(path, &bak).with_context(|| format!("cannot back up {}", path.display()))?;
        Some(bak)
    } else {
        None
    };
    std::fs::write(path, content).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(backup)
}

fn parse_tls(s: &str) -> anyhow::Result<TlsMode> {
    match s.trim().to_ascii_lowercase().as_str() {
        "starttls" => Ok(TlsMode::Starttls),
        "tls" | "ssl" => Ok(TlsMode::Tls),
        other => bail!("unknown connection type {other:?}: use starttls or tls"),
    }
}

/// Finds the Bridge: first on `default_port` with STARTTLS, then once more
/// with the port and mode the user enters.
async fn find_bridge(
    p: &mut dyn Prompter,
    default_port: u16,
) -> anyhow::Result<(
    u16,
    TlsMode,
    tokio_rustls::rustls::pki_types::CertificateDer<'static>,
)> {
    match tls::fetch_server_cert(HOST, default_port, TlsMode::Starttls, TIMEOUT).await {
        Ok(cert) => {
            p.say(&format!(
                "Bridge unter {HOST}:{default_port} gefunden (STARTTLS)."
            ));
            return Ok((default_port, TlsMode::Starttls, cert));
        }
        Err(e) => p.say(&format!(
            "Keine Bridge unter {HOST}:{default_port}: {e:#}\n\
             Port und Verbindungsart stehen in der Bridge-App bei den IMAP-Einstellungen."
        )),
    }
    let port: u16 = p
        .line("IMAP-Port", Some("1143"))?
        .trim()
        .parse()
        .context("the port must be a number")?;
    let mode = parse_tls(&p.line("Verbindung (starttls/tls)", Some("starttls"))?)?;
    let cert = tls::fetch_server_cert(HOST, port, mode, TIMEOUT).await?;
    p.say(&format!("Bridge unter {HOST}:{port} gefunden."));
    Ok((port, mode, cert))
}

/// Runs the setup. Returns `None` if the user stopped it.
pub async fn run_setup(
    p: &mut dyn Prompter,
    paths: &SetupPaths,
    default_port: u16,
) -> anyhow::Result<Option<Answers>> {
    if paths.config.exists()
        && !p.confirm(
            &format!(
                "{} existiert schon. Überschreiben (mit Sicherung)?",
                paths.config.display()
            ),
            false,
        )?
    {
        p.say("Abgebrochen, nichts geändert.");
        return Ok(None);
    }

    let (port, tls_mode, cert) = find_bridge(p, default_port).await?;
    p.say(&format!(
        "Zertifikat-Fingerabdruck (SHA-256): {}",
        tls::fingerprint(&cert)
    ));

    let username = p
        .line("Benutzername (aus der Bridge-App)", None)?
        .trim()
        .to_string();
    if username.is_empty() {
        bail!("a user name is needed");
    }
    let password = p.secret("Bridge-Passwort (nicht das Proton-Passwort)")?;
    if password.is_empty() {
        bail!("a password is needed");
    }
    let answers = Answers {
        host: HOST.into(),
        port,
        tls: tls_mode,
        username,
        password,
    };

    // Log in with the certificate pinned from a temporary file; only on
    // success does anything become permanent.
    let dir = paths.cert.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let mut tmp_name = paths.cert.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    std::fs::write(&tmp, tls::to_pem(&cert))
        .with_context(|| format!("cannot write {}", tmp.display()))?;
    let login = async {
        let cfg = Config::from_toml_str(&render_config(&answers, &tmp))?;
        Mail::new(cfg, answers.password.clone(), Hub::new())
            .list_mailboxes()
            .await
    }
    .await;
    let boxes = match login {
        Ok(b) => b,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    };
    p.say(&format!(
        "Anmeldung ok – {} Ordner/Labels gefunden.",
        boxes.len()
    ));

    let pem = std::fs::read_to_string(&tmp)?;
    let _ = std::fs::remove_file(&tmp);
    if let Some(bak) = write_with_backup(&paths.cert, &pem)? {
        p.say(&format!("Altes Zertifikat gesichert: {}", bak.display()));
    }
    if let Some(bak) = write_with_backup(&paths.config, &render_config(&answers, &paths.cert))? {
        p.say(&format!("Alte Config gesichert: {}", bak.display()));
    }
    p.say(&format!("Config geschrieben: {}", paths.config.display()));
    Ok(Some(answers))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::testutil::*;
    use std::collections::VecDeque;

    #[derive(Default)]
    struct Scripted {
        answers: VecDeque<String>,
        out: Vec<String>,
    }

    impl Scripted {
        fn new(answers: &[&str]) -> Self {
            Scripted {
                answers: answers.iter().map(|a| a.to_string()).collect(),
                out: Vec::new(),
            }
        }
        fn next(&mut self, q: &str) -> String {
            self.out.push(q.to_string());
            self.answers
                .pop_front()
                .unwrap_or_else(|| panic!("no answer left for {q:?}; output: {:?}", self.out))
        }
        fn text(&self) -> String {
            self.out.join("\n")
        }
    }

    impl Prompter for Scripted {
        fn say(&mut self, msg: &str) {
            self.out.push(msg.to_string());
        }
        fn line(&mut self, q: &str, default: Option<&str>) -> anyhow::Result<String> {
            let a = self.next(q);
            Ok(if a.is_empty() {
                default.unwrap_or_default().to_string()
            } else {
                a
            })
        }
        fn secret(&mut self, q: &str) -> anyhow::Result<String> {
            Ok(self.next(q))
        }
        fn confirm(&mut self, q: &str, default: bool) -> anyhow::Result<bool> {
            Ok(match self.next(q).as_str() {
                "j" => true,
                "n" => false,
                _ => default,
            })
        }
    }

    const PW: &str = "geheim-123";

    fn files(dir: &tempdir::Dir) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&dir.0)
            .map(|r| {
                r.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    #[test]
    fn render_config_parses_back() {
        let a = Answers {
            host: "127.0.0.1".into(),
            port: 1144,
            tls: TlsMode::Tls,
            username: "du@proton.me".into(),
            password: PW.into(),
        };
        let text = render_config(&a, std::path::Path::new("/x/bridge.pem"));
        assert!(!text.contains(PW), "{text}");
        let cfg = Config::from_toml_str(&text).unwrap();
        assert_eq!(cfg.username, "du@proton.me");
        assert_eq!(cfg.port, 1144);
        assert_eq!(cfg.tls, TlsMode::Tls);
        assert_eq!(
            cfg.cert_path.as_deref(),
            Some(std::path::Path::new("/x/bridge.pem"))
        );
        assert!(cfg.password.is_none());
        assert!(!cfg.accept_invalid_certs);
    }

    #[test]
    fn write_with_backup_keeps_old() {
        let dir = tempdir::Dir::new();
        let p = dir.0.join("sub").join("f.toml");
        assert_eq!(write_with_backup(&p, "eins").unwrap(), None);
        let bak = write_with_backup(&p, "zwei").unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "zwei");
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), "eins");
        assert_eq!(bak, dir.0.join("sub").join("f.toml.bak"));
    }

    #[tokio::test]
    async fn happy_path_writes_config_and_cert() {
        let fake = fake_server(None).await;
        let dir = tempdir::Dir::new();
        let paths = SetupPaths::for_config(dir.0.join("config.toml"));
        let port = fake.port.to_string();
        let mut p = Scripted::new(&[&port, "starttls", "me@proton.me", PW]);
        let answers = run_setup(&mut p, &paths, 1).await.unwrap().unwrap();
        assert_eq!(answers.port, fake.port);
        assert_eq!(paths.cert, dir.0.join("bridge.pem"));
        assert_eq!(files(&dir), ["bridge.pem", "config.toml"]);
        let cfg = Config::load(Some(&paths.config)).unwrap();
        assert_eq!(cfg.cert_path.as_deref(), Some(paths.cert.as_path()));
        assert_eq!(cfg.port, fake.port);
        let pinned = crate::tls::load_pem_certs(&std::fs::read(&paths.cert).unwrap()).unwrap();
        assert_eq!(
            pinned,
            crate::tls::load_pem_certs(fake.cert_pem.as_bytes()).unwrap()
        );
        assert!(p.text().contains("3 Ordner/Labels"), "{}", p.text());
        assert!(p.text().contains(':'), "fingerprint shown: {}", p.text());
        assert!(!p.text().contains(PW), "{}", p.text());
    }

    #[tokio::test]
    async fn bridge_missing_writes_nothing() {
        let dir = tempdir::Dir::new();
        let paths = SetupPaths::for_config(dir.0.join("config.toml"));
        let mut p = Scripted::new(&["1", "starttls"]);
        let err = run_setup(&mut p, &paths, 1).await.unwrap_err();
        assert!(format!("{err:#}").contains("Bridge running"), "{err:#}");
        assert!(files(&dir).is_empty(), "{:?}", files(&dir));
    }

    #[tokio::test]
    async fn wrong_password_writes_nothing() {
        let fake = fake_server_with(Opts {
            reject_login: true,
            ..Default::default()
        })
        .await;
        let dir = tempdir::Dir::new();
        let paths = SetupPaths::for_config(dir.0.join("config.toml"));
        let port = fake.port.to_string();
        let mut p = Scripted::new(&[&port, "starttls", "me@proton.me", PW]);
        let err = run_setup(&mut p, &paths, 1).await.unwrap_err();
        assert!(format!("{err:#}").contains("Bridge password"), "{err:#}");
        assert!(files(&dir).is_empty(), "{:?}", files(&dir));
    }

    #[tokio::test]
    async fn existing_config_declined_is_untouched() {
        let fake = fake_server(None).await;
        let dir = tempdir::Dir::new();
        let paths = SetupPaths::for_config(dir.0.join("config.toml"));
        std::fs::write(&paths.config, "username = \"alt\"\n").unwrap();
        let mut p = Scripted::new(&["n"]);
        let r = run_setup(&mut p, &paths, fake.port).await.unwrap();
        assert!(r.is_none());
        assert_eq!(
            std::fs::read_to_string(&paths.config).unwrap(),
            "username = \"alt\"\n"
        );
        assert_eq!(files(&dir), ["config.toml"]);
        assert!(fake.log.lock().unwrap().is_empty());
    }
}
