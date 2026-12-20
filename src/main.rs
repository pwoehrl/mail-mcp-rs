//! MCP server for organizing a Proton Mail mailbox through Proton Mail Bridge.

mod bridge;
mod check;
mod config;
mod imap;
mod message;
mod monitor;
mod query;
mod server;
mod setup;
#[cfg(test)]
mod testutil;
mod tls;

use std::path::PathBuf;

use anyhow::{Context, bail};
use rmcp::{ServiceExt, transport::stdio};
use tracing_subscriber::EnvFilter;

const USAGE: &str = "\
mail-mcp-rs – MCP server for Proton Mail Bridge (stdio)

USAGE:
    mail-mcp-rs [--config <path>]     MCP server (started by Claude)
    mail-mcp-rs monitor [--socket <path>]
                                      live view of a running server
    mail-mcp-rs setup [--config <path>]
                                      interactive first-time setup
    mail-mcp-rs check [--config <path>]
                                      test config, certificate and login

Config default: $XDG_CONFIG_HOME/mail-mcp-rs/config.toml (or ~/.config/…)
Password: environment variable MAIL_MCP_PASSWORD (the Bridge password)";

enum Command {
    Serve(Option<PathBuf>),
    /// Optional `--socket` path.
    Monitor(Option<PathBuf>),
    Check(Option<PathBuf>),
    Setup(Option<PathBuf>),
}

fn parse_args_from(args: impl Iterator<Item = String>) -> anyhow::Result<Command> {
    let mut args = args.peekable();
    if args.peek().map(String::as_str) == Some("monitor") {
        args.next();
        let mut socket = None;
        while let Some(a) = args.next() {
            match a.as_str() {
                "-s" | "--socket" => {
                    socket = Some(PathBuf::from(args.next().context("--socket needs a path")?))
                }
                other => bail!("unknown argument {other:?}\n\n{USAGE}"),
            }
        }
        return Ok(Command::Monitor(socket));
    }
    let sub = args.peek().cloned();
    if matches!(sub.as_deref(), Some("check" | "setup")) {
        args.next();
        let mut config = None;
        while let Some(a) = args.next() {
            match a.as_str() {
                "-c" | "--config" => {
                    config = Some(PathBuf::from(args.next().context("--config needs a path")?))
                }
                other => bail!("unknown argument {other:?}\n\n{USAGE}"),
            }
        }
        return Ok(if sub.as_deref() == Some("check") {
            Command::Check(config)
        } else {
            Command::Setup(config)
        });
    }
    let mut config = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "-c" | "--config" => {
                config = Some(PathBuf::from(args.next().context("--config needs a path")?))
            }
            "-h" | "--help" => {
                eprintln!("{USAGE}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                eprintln!("mail-mcp-rs {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other => bail!("unknown argument {other:?}\n\n{USAGE}"),
        }
    }
    Ok(Command::Serve(config))
}

fn parse_args() -> anyhow::Result<Command> {
    parse_args_from(std::env::args().skip(1))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config_path = match parse_args()? {
        Command::Serve(p) => p,
        #[cfg(unix)]
        Command::Monitor(socket) => {
            let path = socket.unwrap_or_else(monitor::socket::socket_path);
            return monitor::tui::run(&path).await;
        }
        #[cfg(not(unix))]
        Command::Monitor(_) => bail!("the monitor needs Unix domain sockets (Linux/macOS)"),
        Command::Check(path) => {
            let env = std::env::var(config::PASSWORD_ENV).ok();
            let ok = check::run_check(path.as_deref(), env, &mut std::io::stderr()).await;
            std::process::exit(if ok { 0 } else { 1 });
        }
        Command::Setup(path) => {
            use std::io::IsTerminal;
            if !std::io::stdin().is_terminal() {
                bail!("setup is interactive – run it in a terminal");
            }
            let path = match path {
                Some(p) => p,
                None => config::Config::default_path()
                    .context("cannot determine config path; pass --config")?,
            };
            let paths = setup::SetupPaths::for_config(path);
            setup::run_setup(&mut setup::Terminal, &paths, 1143, &setup::System).await?;
            return Ok(());
        }
    };

    // stdout carries the MCP protocol; logs go to stderr.
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();

    let cfg = config::Config::load(config_path.as_deref())?;
    let password = cfg.resolve_password()?;
    // Fail on a bad TLS setup now rather than on the first tool call.
    tls::client_config(&cfg)?;

    let hub = monitor::Hub::new();
    #[cfg(unix)]
    if cfg.monitor {
        let path = cfg
            .monitor_socket
            .clone()
            .unwrap_or_else(monitor::socket::socket_path);
        monitor::socket::serve_with_takeover(hub.clone(), path, std::time::Duration::from_secs(5))
            .await;
    }
    let server = server::MailServer::new(imap::Mail::new(cfg, password, hub.clone()));
    let running = server
        .serve(stdio())
        .await
        .context("MCP server failed to start")?;
    running.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> anyhow::Result<Command> {
        parse_args_from(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn monitor_accepts_socket_option() {
        assert!(matches!(
            parse(&["monitor"]).unwrap(),
            Command::Monitor(None)
        ));
        match parse(&["monitor", "--socket", "/tmp/s.sock"]).unwrap() {
            Command::Monitor(Some(p)) => assert_eq!(p, PathBuf::from("/tmp/s.sock")),
            _ => panic!("expected monitor with socket"),
        }
        assert!(parse(&["monitor", "--socket"]).is_err());
        assert!(parse(&["monitor", "--bogus"]).is_err());
    }

    #[test]
    fn serve_accepts_config_option() {
        match parse(&["--config", "/x.toml"]).unwrap() {
            Command::Serve(Some(p)) => assert_eq!(p, PathBuf::from("/x.toml")),
            _ => panic!("expected serve"),
        }
        assert!(matches!(parse(&[]).unwrap(), Command::Serve(None)));
        match parse(&["check", "--config", "/x.toml"]).unwrap() {
            Command::Check(Some(p)) => assert_eq!(p, PathBuf::from("/x.toml")),
            _ => panic!("expected check"),
        }
        assert!(matches!(parse(&["check"]).unwrap(), Command::Check(None)));
        assert!(matches!(parse(&["setup"]).unwrap(), Command::Setup(None)));
        match parse(&["setup", "-c", "/y.toml"]).unwrap() {
            Command::Setup(Some(p)) => assert_eq!(p, PathBuf::from("/y.toml")),
            _ => panic!("expected setup"),
        }
    }
}
