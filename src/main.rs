//! MCP server for organizing a Proton Mail mailbox through Proton Mail Bridge.

mod bridge;
mod config;
mod imap;
mod message;
mod monitor;
mod query;
mod server;
mod tls;

use std::path::PathBuf;

use anyhow::{Context, bail};
use rmcp::{ServiceExt, transport::stdio};
use tracing_subscriber::EnvFilter;

const USAGE: &str = "\
mail-mcp-rs – MCP server for Proton Mail Bridge (stdio)

USAGE:
    mail-mcp-rs [--config <path>]     MCP server (started by Claude)
    mail-mcp-rs monitor               live view of a running server

Config default: $XDG_CONFIG_HOME/mail-mcp-rs/config.toml (or ~/.config/…)
Password: environment variable MAIL_MCP_PASSWORD (the Bridge password)";

enum Command {
    Serve(Option<PathBuf>),
    Monitor,
}

fn parse_args() -> anyhow::Result<Command> {
    let mut args = std::env::args().skip(1).peekable();
    if args.peek().map(String::as_str) == Some("monitor") {
        return Ok(Command::Monitor);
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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config_path = match parse_args()? {
        Command::Serve(p) => p,
        #[cfg(unix)]
        Command::Monitor => return monitor::tui::run(&monitor::socket::socket_path()).await,
        #[cfg(not(unix))]
        Command::Monitor => bail!("the monitor needs Unix domain sockets (Linux/macOS)"),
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
        let path = monitor::socket::socket_path();
        match monitor::socket::serve(hub.clone(), &path).await {
            Ok(_) => tracing::info!("monitor socket at {}", path.display()),
            Err(e) => tracing::warn!("monitor disabled: {e:#}"),
        }
    }
    let server = server::MailServer::new(imap::Mail::new(cfg, password, hub.clone()));
    let running = server
        .serve(stdio())
        .await
        .context("MCP server failed to start")?;
    running.waiting().await?;
    Ok(())
}
