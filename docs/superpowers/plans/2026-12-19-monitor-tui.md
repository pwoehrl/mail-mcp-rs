# Monitor-TUI Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `mail-mcp-rs monitor` zeigt live Verbindungsstatus und Protokoll des laufenden MCP-Servers.
**Architecture:** Server publiziert Ereignisse in einen `Hub` (Snapshot + Ringpuffer + broadcast), der über einen Unix-Socket als JSON-Zeilen verteilt wird. Die TUI ist ein reiner Reducer (`AppState::apply`) plus ratatui-Rendering.
**Tech Stack:** ratatui 0.30, crossterm 0.29, tokio UnixListener, serde_json.
**Spec:** `docs/superpowers/specs/2026-12-19-monitor-tui-design.md`

## Global Constraints
- Nie Passwort, nie Mail-Body im Monitor; LOGIN geschwärzt, APPEND-Literal ausgelassen.
- Monitor-Fehler dürfen den MCP-Server nie stören (Publish ist nicht-blockierend, Socket-Fehler → Warnung).
- Socket-Verzeichnis 0700. Nur `cfg(unix)`.
- Ringpuffer 500 Ereignisse.

## Review Focus
1. Monitor startet vor dem Server / Server wird neu gestartet → TUI wartet und verbindet neu (Task 5).
2. Langsamer/hängender Monitor-Client → Server blockiert nicht (broadcast lagged → Client überspringt) (Task 3).
3. Stale Socket-Datei nach Absturz → wird ersetzt; laufender zweiter Server → Monitor aus, MCP läuft (Task 3).
4. Befehlszeile über mehrere `poll_write`-Aufrufe verteilt → korrekt zusammengesetzt (Task 2).
5. Sehr schmales Terminal → kein Panic beim Rendern (Task 5).

---
### Task 1: Ereignisse + Hub — `src/monitor/mod.rs`, `src/monitor/hub.rs`
Produces: `enum Event { Status(StatusInfo), Tool(ToolEvent), Imap{ts,line}, Log{ts,level,msg} }` (Serialize/Deserialize, `#[serde(tag="type")]`), `StatusInfo { state: ConnState, host, port, tls, pinned, account, since: Option<ts>, reconnects, has_move, has_uidplus }`, `ToolEvent { ts, tool, summary, ok, error: Option<String>, dry_run, duration_ms, affected: Vec<AffectedMsg{uid,from,subject}> }`; `Hub::new() -> Arc<Hub>`, `publish(Event)`, `update_status(impl FnOnce(&mut StatusInfo))`, `subscribe() -> (Vec<Event> /*status first, then buffer*/, broadcast::Receiver<Event>)`.
Tests: ring keeps last 500; subscribe returns status first then buffered events; status updates are not duplicated into the buffer.

### Task 2: Schreib-Tap — `src/monitor/tap.rs`
Produces: `LineAssembler::push(&[u8]) -> Vec<String>` (Zeilen ohne CRLF; `<tag> LOGIN …` → `<tag> LOGIN <redacted>`; nach Zeile mit `{n}` bzw. `{n+}` werden n Bytes übersprungen und als `[n bytes literal]` gemeldet); `Tap<S>` (AsyncRead+AsyncWrite durchreichend, meldet Zeilen an `Hub`).
Tests: Zeile über zwei pushes; LOGIN geschwärzt; APPEND-Literal ausgelassen, Folgezeile wieder sichtbar.

### Task 3: Socket — `src/monitor/socket.rs`
Produces: `socket_path() -> PathBuf`, `serve(hub, path) -> anyhow::Result<()>` (spawnt Listener; stale Datei entfernen; aktiver Socket → Err), Client-Handler schickt Snapshot, dann live; `Lagged` → `Log`-Hinweis und weiter.
Tests (tempdir-Pfad): Client bekommt Status + gepuffertes Ereignis, dann Live-Ereignis; stale Datei wird ersetzt; zweites `serve` auf aktivem Socket → Err.

### Task 4: Einbindung — `src/imap.rs`, `src/server.rs`, `src/main.rs`
`Mail::new(cfg, password, hub)`; Status bei connect/verloren/Fehler; Session über `Tap`. Jeder Tool-Aufruf publiziert `ToolEvent` mit Dauer.
Tests: Fake-Server-Test – nach `list_mailboxes` enthält der Hub `Imap`-Zeilen mit `LOGIN <redacted>` und kein Passwort; Status `Connected` mit `has_move`.

### Task 5: TUI — `src/monitor/tui.rs`, `main.rs` Subcommand `monitor`
`AppState::apply(Event)`, Zähler (Aufrufe, Änderungen = ok && !dry_run && affected>0, Fehler), Auswahl/Scroll/Follow, `show_imap`; `render(&AppState, &mut Frame)`; Loop: crossterm-Events + Socket-Lesen, Reconnect alle 2 s mit Anzeige „warte auf Server…“.
Tests: Reducer-Zähler; Render in `TestBackend` 100×30 enthält „verbunden“ und Toolnamen; Render 20×5 paniert nicht.
