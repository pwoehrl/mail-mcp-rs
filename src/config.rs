use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::Deserialize;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TlsMode {
    #[default]
    Starttls,
    Tls,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub username: String,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub tls: TlsMode,
    #[serde(default)]
    pub cert_path: Option<PathBuf>,
    #[serde(default)]
    pub accept_invalid_certs: bool,
    #[serde(default = "default_snippet_chars")]
    pub snippet_chars: usize,
    #[serde(default = "default_max_results")]
    pub max_results: usize,
    /// Seconds to wait for connect, login and liveness checks; a single
    /// operation may take four times as long.
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    /// Serve live events for `mail-mcp-rs monitor` on a local Unix socket.
    #[serde(default = "default_true")]
    pub monitor: bool,
    /// Socket path for the monitor; default `$XDG_RUNTIME_DIR/mail-mcp-rs/monitor.sock`.
    #[serde(default)]
    pub monitor_socket: Option<PathBuf>,
}

fn default_host() -> String {
    "127.0.0.1".into()
}
fn default_port() -> u16 {
    1143
}
fn default_snippet_chars() -> usize {
    200
}
fn default_max_results() -> usize {
    50
}
fn default_true() -> bool {
    true
}
fn default_timeout_secs() -> u64 {
    30
}

pub const PASSWORD_ENV: &str = "MAIL_MCP_PASSWORD";

impl Config {
    pub fn from_toml_str(s: &str) -> anyhow::Result<Config> {
        let cfg: Config = toml::from_str(s).context("invalid config file")?;
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> anyhow::Result<()> {
        if self.username.trim().is_empty() {
            bail!("`username` must not be empty");
        }
        if self.accept_invalid_certs && !is_loopback(&self.host) {
            bail!(
                "`accept_invalid_certs` is only allowed for a local Bridge \
                 (127.0.0.1, ::1, localhost); use `cert_path` for host `{}`",
                self.host
            );
        }
        if self.timeout_secs == 0 {
            bail!("`timeout_secs` must be at least 1");
        }
        if self.max_results == 0 {
            bail!("`max_results` must be at least 1");
        }
        Ok(())
    }

    /// Default location: `$XDG_CONFIG_HOME/mail-mcp-rs/config.toml`,
    /// falling back to `~/.config/mail-mcp-rs/config.toml`.
    pub fn default_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("mail-mcp-rs").join("config.toml"))
    }

    pub fn load(path: Option<&Path>) -> anyhow::Result<Config> {
        let path = match path {
            Some(p) => p.to_path_buf(),
            None => Self::default_path().context("cannot determine config path; pass --config")?,
        };
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read config file {}", path.display()))?;
        Self::from_toml_str(&text).with_context(|| format!("in {}", path.display()))
    }

    pub fn resolve_password(&self) -> anyhow::Result<String> {
        self.resolve_password_from(std::env::var(PASSWORD_ENV).ok())
    }

    /// Like `resolve_password`, with the environment value passed in.
    pub fn resolve_password_from(&self, env: Option<String>) -> anyhow::Result<String> {
        if let Some(p) = env
            && !p.is_empty()
        {
            return Ok(p);
        }
        if let Some(p) = &self.password {
            tracing::warn!(
                "using password from config file; prefer the {PASSWORD_ENV} environment variable"
            );
            return Ok(p.clone());
        }
        bail!("no password: set {PASSWORD_ENV} to the Bridge password (not your Proton password)")
    }
}

fn is_loopback(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost")
        || h.parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_config_uses_bridge_defaults() {
        let c = Config::from_toml_str(r#"username = "me@proton.me""#).unwrap();
        assert_eq!(c.host, "127.0.0.1");
        assert_eq!(c.port, 1143);
        assert_eq!(c.tls, TlsMode::Starttls);
        assert!(!c.accept_invalid_certs);
        assert_eq!(c.snippet_chars, 200);
        assert_eq!(c.max_results, 50);
    }

    #[test]
    fn monitor_socket_path_is_configurable() {
        let c =
            Config::from_toml_str("username = \"me\"\nmonitor_socket = \"/run/x/m.sock\"").unwrap();
        assert_eq!(
            c.monitor_socket.as_deref(),
            Some(Path::new("/run/x/m.sock"))
        );
        assert!(
            Config::from_toml_str("username = \"me\"")
                .unwrap()
                .monitor_socket
                .is_none()
        );
    }

    #[test]
    fn invalid_certs_rejected_for_remote_host() {
        let r = Config::from_toml_str(
            "username = \"me\"\nhost = \"mail.example.com\"\naccept_invalid_certs = true",
        );
        assert!(r.is_err());
    }

    #[test]
    fn invalid_certs_allowed_for_localhost() {
        for h in ["127.0.0.1", "localhost", "::1"] {
            let s = format!("username = \"me\"\nhost = \"{h}\"\naccept_invalid_certs = true");
            assert!(Config::from_toml_str(&s).is_ok(), "{h}");
        }
    }
}
