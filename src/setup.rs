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

/// Everything outside the config directory: the `claude` CLI, Claude
/// Desktop's config file and our own executable path.
pub trait Integrations {
    fn exe(&self) -> PathBuf;
    fn claude_code_available(&self) -> bool;
    /// Runs `claude` with `args`; the error carries its output.
    fn claude_mcp_add(&self, args: &[String]) -> anyhow::Result<()>;
    /// Claude Desktop's config file, if it exists.
    fn desktop_config(&self) -> Option<PathBuf>;
}

/// The real system.
pub struct System;

impl Integrations for System {
    fn exe(&self) -> PathBuf {
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("mail-mcp-rs"))
    }

    fn claude_code_available(&self) -> bool {
        std::process::Command::new("claude")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    fn claude_mcp_add(&self, args: &[String]) -> anyhow::Result<()> {
        let out = std::process::Command::new("claude")
            .args(args)
            .output()
            .context("cannot run `claude`")?;
        if !out.status.success() {
            let mut msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if msg.is_empty() {
                msg = String::from_utf8_lossy(&out.stdout).trim().to_string();
            }
            bail!("`claude mcp add` failed: {msg}");
        }
        Ok(())
    }

    fn desktop_config(&self) -> Option<PathBuf> {
        let path = if cfg!(target_os = "macos") {
            PathBuf::from(std::env::var_os("HOME")?)
                .join("Library/Application Support/Claude/claude_desktop_config.json")
        } else if cfg!(windows) {
            PathBuf::from(std::env::var_os("APPDATA")?)
                .join("Claude")
                .join("claude_desktop_config.json")
        } else {
            return None;
        };
        path.exists().then_some(path)
    }
}

const SERVER_NAME: &str = "proton-mail";

/// Arguments for `claude` that register the server for all projects.
pub fn claude_code_args(exe: &Path, config: &Path, password: &str) -> Vec<String> {
    let mut v: Vec<String> = ["mcp", "add", "--scope", "user", SERVER_NAME, "-e"]
        .map(String::from)
        .to_vec();
    v.push(format!("{}={password}", crate::config::PASSWORD_ENV));
    v.push("--".into());
    v.push(exe.to_string_lossy().into_owned());
    v.push("--config".into());
    v.push(config.to_string_lossy().into_owned());
    v
}

/// The same command for copying by hand, without the password.
fn manual_claude_command(exe: &Path, config: &Path) -> String {
    let q = |p: &Path| {
        let s = p.to_string_lossy();
        if s.contains([' ', '\'', '"']) {
            format!("'{}'", s.replace('\'', "'\\''"))
        } else {
            s.into_owned()
        }
    };
    format!(
        "claude mcp add --scope user {SERVER_NAME} -e {}='<bridge-passwort>' -- {} --config {}",
        crate::config::PASSWORD_ENV,
        q(exe),
        q(config)
    )
}

/// Claude Desktop's config with our server set; other content is kept.
pub fn merge_desktop_config(
    existing: &str,
    exe: &Path,
    config: &Path,
    password: &str,
) -> anyhow::Result<String> {
    let mut root: serde_json::Value = if existing.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(existing).context("Claude Desktop's config is not valid JSON")?
    };
    let obj = root
        .as_object_mut()
        .context("Claude Desktop's config is not a JSON object")?;
    let servers = obj
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context("`mcpServers` in Claude Desktop's config is not an object")?;
    servers.insert(
        SERVER_NAME.into(),
        serde_json::json!({
            "command": exe.to_string_lossy(),
            "args": ["--config", config.to_string_lossy()],
            "env": { crate::config::PASSWORD_ENV: password },
        }),
    );
    Ok(serde_json::to_string_pretty(&root)? + "\n")
}

/// Offers to register the server in Claude Code and Claude Desktop.
/// Failures are reported, not returned: the config is already written.
fn register(
    p: &mut dyn Prompter,
    integ: &dyn Integrations,
    config: &Path,
    password: &str,
) -> anyhow::Result<()> {
    let exe = integ.exe();
    let manual = manual_claude_command(&exe, config);
    if integ.claude_code_available() {
        if p.confirm("In Claude Code eintragen (für alle Projekte)?", true)? {
            match integ.claude_mcp_add(&claude_code_args(&exe, config, password)) {
                Ok(()) => p.say("In Claude Code eingetragen."),
                Err(e) => p.say(&format!(
                    "Eintragen in Claude Code fehlgeschlagen: {e:#}\n\
                     Von Hand (vorher ggf. `claude mcp remove {SERVER_NAME}`):\n  {manual}"
                )),
            }
        }
    } else {
        p.say(&format!(
            "Claude Code nicht gefunden. Zum Eintragen später:\n  {manual}"
        ));
    }
    if let Some(desk) = integ.desktop_config()
        && p.confirm("In Claude Desktop eintragen?", true)?
    {
        let merged = std::fs::read_to_string(&desk)
            .map_err(anyhow::Error::from)
            .and_then(|text| merge_desktop_config(&text, &exe, config, password));
        match merged.and_then(|m| write_with_backup(&desk, &m)) {
            Ok(_) => p.say("In Claude Desktop eingetragen – Claude Desktop neu starten."),
            Err(e) => p.say(&format!("{e:#}\n{} wurde nicht geändert.", desk.display())),
        }
    }
    Ok(())
}

pub struct SetupPaths {
    pub config: PathBuf,
    pub cert: PathBuf,
}

impl SetupPaths {
    /// The certificate lives next to the config as `bridge.pem`. Paths are
    /// made absolute: Claude starts the server from another directory.
    pub fn for_config(config: PathBuf) -> Self {
        let config = std::path::absolute(&config).unwrap_or(config);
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

/// The config file for `a`; the password is never written. Settings of an
/// `existing` config that setup does not ask about are kept (its comments
/// are not).
pub fn render_config(a: &Answers, cert: &Path, existing: Option<&str>) -> String {
    let mut t: toml::Table = existing.and_then(|e| e.parse().ok()).unwrap_or_default();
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
        // Never overwrite an earlier backup: .bak, .bak.2, .bak.3, …
        let bak = (1..)
            .map(|n| {
                let mut name = path.as_os_str().to_owned();
                name.push(if n == 1 {
                    ".bak".to_string()
                } else {
                    format!(".bak.{n}")
                });
                PathBuf::from(name)
            })
            .find(|b| !b.exists())
            .expect("an unused backup name exists");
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
    integ: &dyn Integrations,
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
        let cfg = Config::from_toml_str(&render_config(&answers, &tmp, None))?;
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
    let existing = std::fs::read_to_string(&paths.config).ok();
    let config_text = render_config(&answers, &paths.cert, existing.as_deref());
    if let Some(bak) = write_with_backup(&paths.config, &config_text)? {
        p.say(&format!(
            "Alte Config gesichert: {} (übrige Einstellungen übernommen, Kommentare nur noch dort)",
            bak.display()
        ));
    }
    p.say(&format!("Config geschrieben: {}", paths.config.display()));
    register(p, integ, &paths.config, &answers.password)?;
    p.say("Fertig. Prüfen mit: mail-mcp-rs check");
    Ok(Some(answers))
}

/// Questions on stderr, answers from stdin; the password without echo.
pub struct Terminal;

impl Terminal {
    fn read_line() -> anyhow::Result<String> {
        let mut s = String::new();
        if std::io::stdin().read_line(&mut s)? == 0 {
            bail!("aborted");
        }
        Ok(s.trim_end_matches(['\r', '\n']).to_string())
    }
}

impl Prompter for Terminal {
    fn say(&mut self, msg: &str) {
        eprintln!("{msg}");
    }

    fn line(&mut self, question: &str, default: Option<&str>) -> anyhow::Result<String> {
        match default {
            Some(d) => eprint!("{question} [{d}]: "),
            None => eprint!("{question}: "),
        }
        let a = Self::read_line()?;
        Ok(match (a.trim().is_empty(), default) {
            (true, Some(d)) => d.to_string(),
            _ => a,
        })
    }

    fn secret(&mut self, question: &str) -> anyhow::Result<String> {
        use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, read};
        use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

        struct Raw;
        impl Drop for Raw {
            fn drop(&mut self) {
                let _ = disable_raw_mode();
            }
        }

        eprint!("{question}: ");
        enable_raw_mode().context("cannot switch the terminal to password input")?;
        let raw = Raw;
        let mut pw = String::new();
        let result = loop {
            match read()? {
                Event::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                    KeyCode::Enter => break Ok(pw),
                    KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        break Err(anyhow::anyhow!("aborted"));
                    }
                    KeyCode::Char(c) => pw.push(c),
                    KeyCode::Backspace => {
                        pw.pop();
                    }
                    _ => {}
                },
                Event::Paste(s) => pw.push_str(&s),
                _ => {}
            }
        };
        drop(raw);
        eprintln!();
        result
    }

    fn confirm(&mut self, question: &str, default: bool) -> anyhow::Result<bool> {
        let hint = if default { "J/n" } else { "j/N" };
        loop {
            eprint!("{question} [{hint}]: ");
            match Self::read_line()?.trim().to_lowercase().as_str() {
                "" => return Ok(default),
                "j" | "ja" | "y" | "yes" => return Ok(true),
                "n" | "nein" | "no" => return Ok(false),
                _ => eprintln!("Bitte j oder n eingeben."),
            }
        }
    }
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
        let text = render_config(&a, std::path::Path::new("/x/bridge.pem"), None);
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
        let answers = run_setup(&mut p, &paths, 1, &FakeInteg::none())
            .await
            .unwrap()
            .unwrap();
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
        let err = run_setup(&mut p, &paths, 1, &FakeInteg::none())
            .await
            .unwrap_err();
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
        let err = run_setup(&mut p, &paths, 1, &FakeInteg::none())
            .await
            .unwrap_err();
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
        let r = run_setup(&mut p, &paths, fake.port, &FakeInteg::none())
            .await
            .unwrap();
        assert!(r.is_none());
        assert_eq!(
            std::fs::read_to_string(&paths.config).unwrap(),
            "username = \"alt\"\n"
        );
        assert_eq!(files(&dir), ["config.toml"]);
        assert!(fake.log.lock().unwrap().is_empty());
    }

    struct FakeInteg {
        available: bool,
        add_error: Option<&'static str>,
        desktop: Option<PathBuf>,
        calls: std::sync::Mutex<Vec<Vec<String>>>,
    }

    impl FakeInteg {
        fn none() -> Self {
            FakeInteg {
                available: false,
                add_error: None,
                desktop: None,
                calls: Default::default(),
            }
        }
    }

    impl Integrations for FakeInteg {
        fn exe(&self) -> PathBuf {
            PathBuf::from("/opt/bin/mail-mcp-rs")
        }
        fn claude_code_available(&self) -> bool {
            self.available
        }
        fn claude_mcp_add(&self, args: &[String]) -> anyhow::Result<()> {
            self.calls.lock().unwrap().push(args.to_vec());
            match self.add_error {
                Some(e) => anyhow::bail!("{e}"),
                None => Ok(()),
            }
        }
        fn desktop_config(&self) -> Option<PathBuf> {
            self.desktop.clone()
        }
    }

    #[test]
    fn claude_args_exact() {
        let args = claude_code_args(
            std::path::Path::new("/opt/bin/mail-mcp-rs"),
            std::path::Path::new("/c/config.toml"),
            PW,
        );
        assert_eq!(
            args,
            [
                "mcp",
                "add",
                "--scope",
                "user",
                "proton-mail",
                "-e",
                "MAIL_MCP_PASSWORD=geheim-123",
                "--",
                "/opt/bin/mail-mcp-rs",
                "--config",
                "/c/config.toml"
            ]
        );
    }

    #[test]
    fn merge_keeps_other_servers() {
        let out = merge_desktop_config(
            r#"{"mcpServers":{"x":{"command":"y"}},"theme":"dark"}"#,
            std::path::Path::new("/opt/bin/mail-mcp-rs"),
            std::path::Path::new("/c/config.toml"),
            PW,
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["mcpServers"]["x"]["command"], "y");
        let me = &v["mcpServers"]["proton-mail"];
        assert_eq!(me["command"], "/opt/bin/mail-mcp-rs");
        assert_eq!(
            me["args"],
            serde_json::json!(["--config", "/c/config.toml"])
        );
        assert_eq!(me["env"]["MAIL_MCP_PASSWORD"], PW);
        // empty file counts as {}
        let v: serde_json::Value = serde_json::from_str(
            &merge_desktop_config(
                "",
                std::path::Path::new("/e"),
                std::path::Path::new("/c"),
                PW,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(v["mcpServers"]["proton-mail"]["command"], "/e");
    }

    #[test]
    fn merge_rejects_garbage() {
        let e = std::path::Path::new("/e");
        assert!(merge_desktop_config("{kaputt", e, e, PW).is_err());
        assert!(merge_desktop_config("[1]", e, e, PW).is_err());
        assert!(merge_desktop_config(r#"{"mcpServers":[]}"#, e, e, PW).is_err());
    }

    async fn run_happy(integ: &FakeInteg, extra: &[&str]) -> (Scripted, tempdir::Dir) {
        let fake = fake_server(None).await;
        let dir = tempdir::Dir::new();
        let paths = SetupPaths::for_config(dir.0.join("config.toml"));
        let port = fake.port.to_string();
        let mut answers = vec![port.as_str(), "starttls", "me@proton.me", PW];
        answers.extend_from_slice(extra);
        let mut p = Scripted::new(&answers);
        run_setup(&mut p, &paths, 1, integ).await.unwrap().unwrap();
        (p, dir)
    }

    #[tokio::test]
    async fn setup_registers_in_claude_code() {
        let integ = FakeInteg {
            available: true,
            ..FakeInteg::none()
        };
        let (p, dir) = run_happy(&integ, &["j"]).await;
        let calls = integ.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            [claude_code_args(
                &integ.exe(),
                &dir.0.join("config.toml"),
                PW
            )]
        );
        assert!(!p.text().contains(PW), "{}", p.text());
    }

    #[tokio::test]
    async fn without_claude_code_the_command_is_shown() {
        let (p, _dir) = run_happy(&FakeInteg::none(), &[]).await;
        assert!(p.text().contains("claude mcp add"), "{}", p.text());
        assert!(p.text().contains("<bridge-passwort>"), "{}", p.text());
        assert!(!p.text().contains(PW), "{}", p.text());
    }

    #[tokio::test]
    async fn failed_registration_prints_placeholder() {
        let integ = FakeInteg {
            available: true,
            add_error: Some("already exists"),
            ..FakeInteg::none()
        };
        let (p, _dir) = run_happy(&integ, &["j"]).await;
        assert!(p.text().contains("already exists"), "{}", p.text());
        assert!(p.text().contains("<bridge-passwort>"), "{}", p.text());
        assert!(!p.text().contains(PW), "{}", p.text());
    }

    #[tokio::test]
    async fn setup_registers_in_claude_desktop() {
        let d = tempdir::Dir::new();
        let desk = d.0.join("claude_desktop_config.json");
        std::fs::write(&desk, r#"{"mcpServers":{"x":{"command":"y"}}}"#).unwrap();
        let integ = FakeInteg {
            desktop: Some(desk.clone()),
            ..FakeInteg::none()
        };
        let (p, _dir) = run_happy(&integ, &["j"]).await;
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&desk).unwrap()).unwrap();
        assert_eq!(v["mcpServers"]["x"]["command"], "y");
        assert_eq!(
            v["mcpServers"]["proton-mail"]["env"]["MAIL_MCP_PASSWORD"],
            PW
        );
        assert!(d.0.join("claude_desktop_config.json.bak").exists());
        assert!(p.text().contains("neu starten"), "{}", p.text());
    }

    #[tokio::test]
    async fn broken_desktop_config_is_left_alone() {
        let d = tempdir::Dir::new();
        let desk = d.0.join("claude_desktop_config.json");
        std::fs::write(&desk, "{kaputt").unwrap();
        let integ = FakeInteg {
            desktop: Some(desk.clone()),
            ..FakeInteg::none()
        };
        let (p, dir) = run_happy(&integ, &["j"]).await;
        assert_eq!(std::fs::read_to_string(&desk).unwrap(), "{kaputt");
        assert!(!d.0.join("claude_desktop_config.json.bak").exists());
        // the mail-mcp-rs config itself was still written
        assert!(dir.0.join("config.toml").exists());
        assert!(p.text().contains("nicht geändert"), "{}", p.text());
    }

    #[test]
    fn backups_are_not_overwritten() {
        let dir = tempdir::Dir::new();
        let p = dir.0.join("f.toml");
        write_with_backup(&p, "eins").unwrap();
        let b1 = write_with_backup(&p, "zwei").unwrap().unwrap();
        let b2 = write_with_backup(&p, "drei").unwrap().unwrap();
        assert_ne!(b1, b2);
        assert_eq!(std::fs::read_to_string(&b1).unwrap(), "eins");
        assert_eq!(std::fs::read_to_string(&b2).unwrap(), "zwei");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "drei");
    }

    #[test]
    fn relative_config_path_is_made_absolute() {
        let paths = SetupPaths::for_config(PathBuf::from("my.toml"));
        assert!(paths.config.is_absolute(), "{:?}", paths.config);
        assert!(paths.cert.is_absolute(), "{:?}", paths.cert);
        assert_eq!(paths.cert.parent(), paths.config.parent());
    }

    #[tokio::test]
    async fn rerun_keeps_other_settings() {
        let fake = fake_server(None).await;
        let dir = tempdir::Dir::new();
        let paths = SetupPaths::for_config(dir.0.join("config.toml"));
        std::fs::write(
            &paths.config,
            "username = \"alt@proton.me\"\nport = 1\ntimeout_secs = 7\nmonitor = false\nmax_results = 10\n",
        )
        .unwrap();
        let port = fake.port.to_string();
        let mut p = Scripted::new(&["j", &port, "starttls", "neu@proton.me", PW]);
        run_setup(&mut p, &paths, 1, &FakeInteg::none())
            .await
            .unwrap()
            .unwrap();
        let cfg = Config::load(Some(&paths.config)).unwrap();
        assert_eq!(cfg.username, "neu@proton.me");
        assert_eq!(cfg.port, fake.port);
        assert_eq!(cfg.timeout_secs, 7);
        assert!(!cfg.monitor);
        assert_eq!(cfg.max_results, 10);
        assert_eq!(cfg.cert_path.as_deref(), Some(paths.cert.as_path()));
    }
}
