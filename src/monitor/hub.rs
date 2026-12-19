//! Event hub: current status, a ring buffer of recent events, and a
//! broadcast channel for live subscribers. Publishing never blocks.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

pub const BUFFER: usize = 500;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnState {
    #[default]
    Idle,
    Connecting,
    Connected,
    Disconnected,
    Error,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatusInfo {
    pub state: ConnState,
    pub host: String,
    pub port: u16,
    pub tls: String,
    pub pinned: bool,
    pub account: String,
    pub since: Option<String>,
    pub reconnects: u32,
    pub has_move: bool,
    pub has_uidplus: bool,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AffectedMsg {
    pub uid: u32,
    pub from: String,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolEvent {
    pub ts: String,
    pub tool: String,
    pub summary: String,
    pub ok: bool,
    pub error: Option<String>,
    pub dry_run: bool,
    pub duration_ms: u64,
    pub affected: Vec<AffectedMsg>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Event {
    Status(StatusInfo),
    Tool(ToolEvent),
    Imap {
        ts: String,
        line: String,
    },
    Log {
        ts: String,
        level: String,
        msg: String,
    },
}

pub struct Hub {
    inner: Mutex<Inner>,
    tx: broadcast::Sender<Event>,
}

struct Inner {
    status: StatusInfo,
    buffer: VecDeque<Event>,
}

impl Hub {
    pub fn new() -> Arc<Hub> {
        let (tx, _) = broadcast::channel(BUFFER);
        Arc::new(Hub {
            inner: Mutex::new(Inner {
                status: StatusInfo::default(),
                buffer: VecDeque::with_capacity(BUFFER),
            }),
            tx,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn publish(&self, event: Event) {
        let mut inner = self.lock();
        if inner.buffer.len() == BUFFER {
            inner.buffer.pop_front();
        }
        inner.buffer.push_back(event.clone());
        // Sent under the lock so a concurrent subscribe() sees each event
        // either in its snapshot or on its receiver, never both or neither.
        let _ = self.tx.send(event);
    }

    pub fn update_status(&self, f: impl FnOnce(&mut StatusInfo)) {
        let mut inner = self.lock();
        f(&mut inner.status);
        let _ = self.tx.send(Event::Status(inner.status.clone()));
    }

    #[cfg(test)]
    pub fn status(&self) -> StatusInfo {
        self.lock().status.clone()
    }

    /// Snapshot (status first, then buffered events) plus a live receiver.
    pub fn subscribe(&self) -> (Vec<Event>, broadcast::Receiver<Event>) {
        let inner = self.lock();
        let rx = self.tx.subscribe();
        let mut snap = Vec::with_capacity(inner.buffer.len() + 1);
        snap.push(Event::Status(inner.status.clone()));
        snap.extend(inner.buffer.iter().cloned());
        (snap, rx)
    }

    pub fn log(&self, level: &str, msg: impl Into<String>) {
        self.publish(Event::Log {
            ts: super::now(),
            level: level.into(),
            msg: msg.into(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(i: usize) -> Event {
        Event::Log {
            ts: String::new(),
            level: "info".into(),
            msg: i.to_string(),
        }
    }

    #[test]
    fn ring_keeps_last_events() {
        let hub = Hub::new();
        for i in 0..BUFFER + 10 {
            hub.publish(log(i));
        }
        let (snap, _) = hub.subscribe();
        assert_eq!(snap.len(), BUFFER + 1); // status + buffer
        assert_eq!(snap[1], log(10));
        assert_eq!(snap[BUFFER], log(BUFFER + 9));
    }

    #[test]
    fn snapshot_starts_with_current_status_and_status_is_not_buffered() {
        let hub = Hub::new();
        hub.publish(log(1));
        hub.update_status(|s| s.state = ConnState::Connected);
        hub.update_status(|s| s.reconnects = 2);
        let (snap, _) = hub.subscribe();
        assert_eq!(snap.len(), 2);
        match &snap[0] {
            Event::Status(s) => {
                assert_eq!(s.state, ConnState::Connected);
                assert_eq!(s.reconnects, 2);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(snap[1], log(1));
    }

    #[tokio::test]
    async fn live_subscribers_get_status_and_events() {
        let hub = Hub::new();
        let (_, mut rx) = hub.subscribe();
        hub.update_status(|s| s.state = ConnState::Connecting);
        hub.publish(log(7));
        assert!(
            matches!(rx.recv().await.unwrap(), Event::Status(s) if s.state == ConnState::Connecting)
        );
        assert_eq!(rx.recv().await.unwrap(), log(7));
    }

    #[test]
    fn events_round_trip_as_json() {
        let e = Event::Imap {
            ts: "t".into(),
            line: "A1 NOOP".into(),
        };
        let j = serde_json::to_string(&e).unwrap();
        assert!(j.contains("\"type\":\"imap\""), "{j}");
        assert_eq!(serde_json::from_str::<Event>(&j).unwrap(), e);
    }
}
