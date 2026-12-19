//! Live monitor: the MCP server publishes events, `mail-mcp-rs monitor`
//! shows them in a terminal UI.

pub mod hub;
#[cfg(unix)]
pub mod socket;
pub mod tap;
#[cfg(unix)]
pub mod tui;

pub use hub::{AffectedMsg, ConnState, Event, Hub, StatusInfo, ToolEvent};

/// Local time as RFC 3339, used for all event timestamps.
pub fn now() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false)
}
