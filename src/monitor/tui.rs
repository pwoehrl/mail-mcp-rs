//! `mail-mcp-rs monitor`: htop-style live view of a running server.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ratatui::{
    Frame,
    crossterm::event::{self, Event as TermEvent, KeyCode, KeyEventKind, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use super::{ConnState, Event, StatusInfo, ToolEvent};

const MAX_ENTRIES: usize = 2000;

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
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

#[derive(Debug, Default)]
pub struct AppState {
    pub socket: PathBuf,
    /// Whether the monitor is connected to a running server.
    pub attached: bool,
    pub status: StatusInfo,
    pub entries: Vec<Entry>,
    pub calls: usize,
    pub changes: usize,
    pub errors: usize,
    pub show_imap: bool,
    /// Index into `visible()`; `None` follows the newest entry.
    pub selected: Option<usize>,
    pub detail: bool,
    /// Why the socket directory was not trusted, if it was not.
    pub refused: Option<String>,
}

impl AppState {
    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            ..Default::default()
        }
    }

    /// A (re)connected server replays its buffer, so start from scratch.
    pub fn attach(&mut self) {
        *self = Self {
            socket: std::mem::take(&mut self.socket),
            show_imap: self.show_imap,
            ..Default::default()
        };
        self.attached = true;
    }

    pub fn detach(&mut self) {
        self.attached = false;
        self.detail = false;
    }

    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Status(s) => self.status = s,
            Event::Tool(t) => {
                self.calls += 1;
                if !t.ok {
                    self.errors += 1;
                } else if !t.dry_run && is_mutation(&t.tool) && !t.affected.is_empty() {
                    self.changes += 1;
                }
                self.push(Entry::Tool(t));
            }
            Event::Imap { ts, line } => self.push(Entry::Imap { ts, line }),
            Event::Log { ts, level, msg } => self.push(Entry::Log { ts, level, msg }),
        }
    }

    fn push(&mut self, e: Entry) {
        self.entries.push(e);
        if self.entries.len() > MAX_ENTRIES {
            let drop = self.entries.len() - MAX_ENTRIES;
            // `selected` indexes the visible list, so only visible dropped
            // entries shift it.
            let show_imap = self.show_imap;
            let dropped_visible = self.entries[..drop]
                .iter()
                .filter(|e| show_imap || !matches!(e, Entry::Imap { .. }))
                .count();
            self.entries.drain(..drop);
            if let Some(sel) = self.selected.as_mut() {
                *sel = sel.saturating_sub(dropped_visible);
            }
        }
    }

    pub fn visible(&self) -> Vec<&Entry> {
        self.entries
            .iter()
            .filter(|e| self.show_imap || !matches!(e, Entry::Imap { .. }))
            .collect()
    }

    fn current(&self, len: usize) -> Option<usize> {
        if len == 0 {
            None
        } else {
            Some(self.selected.unwrap_or(len - 1).min(len - 1))
        }
    }

    pub fn move_by(&mut self, delta: isize) {
        let len = self.visible().len();
        let Some(cur) = self.current(len) else { return };
        let next = (cur as isize + delta).clamp(0, len as isize - 1) as usize;
        self.selected = if next == len - 1 { None } else { Some(next) };
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        let v = self.visible();
        self.current(v.len()).map(|i| v[i])
    }

    /// Handles a key; returns false to quit.
    pub fn key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        match code {
            KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => return false,
            KeyCode::Char('q') => return false,
            KeyCode::Esc if self.detail => self.detail = false,
            KeyCode::Esc => return false,
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::PageUp => self.move_by(-15),
            KeyCode::PageDown => self.move_by(15),
            KeyCode::Home | KeyCode::Char('g') => self.selected = Some(0),
            KeyCode::End | KeyCode::Char('G') => self.selected = None,
            KeyCode::Enter => {
                if self.detail {
                    self.detail = false;
                } else if let Some(cur) = self.current(self.visible().len()) {
                    // Pin the entry so new events do not replace the popup.
                    self.selected = Some(cur);
                    self.detail = true;
                }
            }
            KeyCode::Char('i') => {
                self.show_imap = !self.show_imap;
                self.selected = None;
            }
            _ => {}
        }
        true
    }
}

fn is_mutation(tool: &str) -> bool {
    !matches!(tool, "list_mailboxes" | "search_messages" | "get_message")
}

/// `HH:MM:SS` from an RFC 3339 timestamp.
fn clock(ts: &str) -> &str {
    ts.get(11..19).unwrap_or(ts)
}

fn yes_no(v: bool) -> Span<'static> {
    if v {
        Span::styled("✓", Style::new().fg(Color::Green))
    } else {
        Span::styled("✗", Style::new().fg(Color::Red))
    }
}

fn header(state: &AppState) -> Vec<Line<'static>> {
    if !state.attached {
        if let Some(why) = &state.refused {
            return vec![
                Line::from(Span::styled(
                    "✗ Socket-Verzeichnis nicht vertrauenswürdig – Monitor verbindet sich nicht",
                    Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
                )),
                Line::from(why.clone()),
                Line::from(format!("Socket: {}", state.socket.display())),
            ];
        }
        return vec![
            Line::from(Span::styled(
                "○ kein Server – warte auf mail-mcp-rs …",
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            )),
            Line::from(format!("Socket: {}", state.socket.display())),
            Line::from(
                "Der Server wird von Claude gestartet; der Monitor verbindet sich automatisch.",
            ),
        ];
    }
    let s = &state.status;
    let (dot, label, color) = match s.state {
        ConnState::Connected => ("●", "verbunden", Color::Green),
        ConnState::Connecting => ("◌", "verbinde …", Color::Yellow),
        ConnState::Disconnected => ("○", "getrennt", Color::Yellow),
        ConnState::Error => ("✗", "Fehler", Color::Red),
        ConnState::Idle => (
            "○",
            "noch keine Verbindung (erster Tool-Aufruf verbindet)",
            Color::Gray,
        ),
    };
    let trust = if s.pinned {
        "Zertifikat gepinnt"
    } else {
        "Zertifikat NICHT geprüft"
    };
    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                format!("{dot} {label}"),
                Style::new().fg(color).add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!("   {}:{}   {}   {trust}", s.host, s.port, s.tls)),
        ]),
        Line::from(vec![
            Span::raw(format!(
                "Konto: {}   seit {}   Reconnects: {}   MOVE ",
                s.account,
                s.since.as_deref().map(clock).unwrap_or("–"),
                s.reconnects
            )),
            yes_no(s.has_move),
            Span::raw("  UIDPLUS "),
            yes_no(s.has_uidplus),
        ]),
        Line::from(vec![
            Span::raw(format!(
                "Tool-Aufrufe: {}   Änderungen: {}   ",
                state.calls, state.changes
            )),
            Span::styled(
                format!("Fehler: {}", state.errors),
                if state.errors > 0 {
                    Style::new().fg(Color::Red)
                } else {
                    Style::new()
                },
            ),
        ]),
    ];
    if let Some(e) = &s.last_error {
        lines.push(Line::from(Span::styled(
            format!("Letzter Fehler: {e}"),
            Style::new().fg(Color::Red),
        )));
    }
    lines
}

fn entry_line(e: &Entry) -> Line<'static> {
    match e {
        Entry::Tool(t) => {
            let (mark, style) = if !t.ok {
                ("✗", Style::new().fg(Color::Red))
            } else if t.dry_run {
                ("(dry_run)", Style::new().fg(Color::Cyan))
            } else {
                ("✓", Style::new().fg(Color::Green))
            };
            let mut spans = vec![
                Span::styled(
                    format!("{}  ", clock(&t.ts)),
                    Style::new().fg(Color::DarkGray),
                ),
                Span::styled(
                    format!("{:<17}", t.tool),
                    Style::new().add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("{}  ", t.summary)),
                Span::styled(mark.to_string(), style),
            ];
            if let Some(err) = &t.error {
                spans.push(Span::styled(format!(" {err}"), Style::new().fg(Color::Red)));
            }
            spans.push(Span::styled(
                format!("  {} ms", t.duration_ms),
                Style::new().fg(Color::DarkGray),
            ));
            Line::from(spans)
        }
        Entry::Imap { ts, line } => Line::from(vec![
            Span::styled(format!("{}  ", clock(ts)), Style::new().fg(Color::DarkGray)),
            Span::styled(format!("  » {line}"), Style::new().fg(Color::DarkGray)),
        ]),
        Entry::Log { ts, level, msg } => {
            let style = match level.as_str() {
                "error" => Style::new().fg(Color::Red),
                "warn" => Style::new().fg(Color::Yellow),
                _ => Style::new(),
            };
            Line::from(vec![
                Span::styled(format!("{}  ", clock(ts)), Style::new().fg(Color::DarkGray)),
                Span::styled(format!("⚠ {msg}"), style),
            ])
        }
    }
}

fn detail_lines(e: &Entry) -> Vec<Line<'static>> {
    match e {
        Entry::Tool(t) => {
            let mut l = vec![
                Line::from(format!(
                    "{} {}  ({} ms)",
                    clock(&t.ts),
                    t.tool,
                    t.duration_ms
                )),
                Line::from(t.summary.clone()),
                Line::from(""),
            ];
            if let Some(err) = &t.error {
                l.push(Line::from(Span::styled(
                    format!("Fehler: {err}"),
                    Style::new().fg(Color::Red),
                )));
            }
            if t.dry_run {
                l.push(Line::from("Nur Probelauf (dry_run) – nichts geändert."));
            }
            if !t.affected.is_empty() {
                l.push(Line::from(format!(
                    "Betroffene Mails ({}):",
                    t.affected.len()
                )));
                for m in &t.affected {
                    l.push(Line::from(format!(
                        "  UID {:<7} {:<30} {}",
                        m.uid, m.from, m.subject
                    )));
                }
            }
            l
        }
        Entry::Imap { ts, line } => vec![Line::from(format!("{} {line}", clock(ts)))],
        Entry::Log { ts, level, msg } => vec![Line::from(format!("{} [{level}] {msg}", clock(ts)))],
    }
}

fn centered(area: Rect, pct_w: u16, pct_h: u16) -> Rect {
    // u32 math: width * percent overflows u16 from about 820 columns.
    let w = (u32::from(area.width) * u32::from(pct_w) / 100) as u16;
    let h = (u32::from(area.height) * u32::from(pct_h) / 100) as u16;
    Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    }
}

pub fn render(state: &AppState, f: &mut Frame) {
    let head = header(state);
    let [top, mid, bottom] = Layout::vertical([
        Constraint::Length(head.len() as u16 + 2),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(f.area());

    let title = format!(" mail-mcp-rs monitor {} ", env!("CARGO_PKG_VERSION"));
    f.render_widget(
        Paragraph::new(head).block(Block::default().borders(Borders::ALL).title(title)),
        top,
    );

    let visible = state.visible();
    let items: Vec<ListItem> = visible
        .iter()
        .map(|e| ListItem::new(entry_line(e)))
        .collect();
    let mut list_state = ListState::default().with_selected(state.current(visible.len()));
    let log_title = if state.show_imap {
        " Protokoll (mit IMAP-Befehlen) "
    } else {
        " Protokoll "
    };
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(log_title))
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    f.render_stateful_widget(list, mid, &mut list_state);

    let follow = if state.selected.is_none() {
        "folgt"
    } else {
        "angehalten (End = folgen)"
    };
    f.render_widget(
        Paragraph::new(format!(
            " q Beenden  ↑↓ Scrollen  Enter Details  i IMAP-Befehle {}  │ {follow}",
            if state.show_imap { "aus" } else { "ein" }
        ))
        .style(Style::new().fg(Color::Black).bg(Color::Gray)),
        bottom,
    );

    if state.detail
        && let Some(e) = state.selected_entry()
    {
        let area = centered(f.area(), 80, 60);
        f.render_widget(Clear, area);
        f.render_widget(
            Paragraph::new(detail_lines(e))
                .wrap(Wrap { trim: false })
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(" Details (Esc schließt) "),
                ),
            area,
        );
    }
}

enum Msg {
    Quit,
    Key(KeyCode, KeyModifiers),
    Refused(String),
    Attached,
    Detached,
    Event(Box<Event>),
    Resize,
}

async fn read_socket(path: PathBuf, tx: mpsc::UnboundedSender<Msg>) {
    loop {
        if let Some(dir) = path.parent()
            && path.exists()
            && let Err(e) = super::socket::check_dir(dir)
        {
            if tx.send(Msg::Refused(format!("{e:#}"))).is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }
        if let Ok(stream) = UnixStream::connect(&path).await {
            if tx.send(Msg::Attached).is_err() {
                return;
            }
            let mut lines = BufReader::new(stream).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(e) = serde_json::from_str::<Event>(&line)
                    && tx.send(Msg::Event(Box::new(e))).is_err()
                {
                    return;
                }
            }
            if tx.send(Msg::Detached).is_err() {
                return;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn read_keys(tx: mpsc::UnboundedSender<Msg>) {
    loop {
        match event::poll(Duration::from_millis(200)) {
            Ok(true) => match event::read() {
                Ok(TermEvent::Key(k)) if k.kind == KeyEventKind::Press => {
                    if tx.send(Msg::Key(k.code, k.modifiers)).is_err() {
                        return;
                    }
                }
                Ok(TermEvent::Resize(..)) => {
                    if tx.send(Msg::Resize).is_err() {
                        return;
                    }
                }
                Ok(_) => {}
                Err(_) => return,
            },
            Ok(false) => {
                if tx.is_closed() {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}

fn init_terminal() -> anyhow::Result<ratatui::DefaultTerminal> {
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal() {
        anyhow::bail!("`mail-mcp-rs monitor` needs a terminal (stdout is not a TTY)");
    }
    Ok(ratatui::try_init()?)
}

pub async fn run(path: &Path) -> anyhow::Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::spawn(read_socket(path.to_path_buf(), tx.clone()));
    let key_tx = tx.clone();
    std::thread::spawn(move || read_keys(key_tx));
    // SIGTERM/SIGHUP (closing the terminal window, `kill`) must restore the
    // terminal just like `q` does.
    let sig_tx = tx.clone();
    tokio::spawn(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut term), Ok(mut hup)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
        ) else {
            return;
        };
        tokio::select! {
            _ = term.recv() => {}
            _ = hup.recv() => {}
        }
        let _ = sig_tx.send(Msg::Quit);
    });
    drop(tx);

    let mut terminal = init_terminal()?;
    let mut state = AppState::new(path.to_path_buf());
    let result: anyhow::Result<()> = async {
        terminal.draw(|f| render(&state, f))?;
        while let Some(msg) = rx.recv().await {
            match msg {
                Msg::Quit => break,
                Msg::Key(code, mods) => {
                    if !state.key(code, mods) {
                        break;
                    }
                }
                Msg::Refused(why) => state.refused = Some(why),
                Msg::Attached => state.attach(),
                Msg::Detached => state.detach(),
                Msg::Event(e) => state.apply(*e),
                Msg::Resize => {}
            }
            // Coalesce bursts (e.g. the replayed buffer) into one redraw.
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    Msg::Quit => return Ok(()),
                    Msg::Key(code, mods) => {
                        if !state.key(code, mods) {
                            return Ok(());
                        }
                    }
                    Msg::Refused(why) => state.refused = Some(why),
                    Msg::Attached => state.attach(),
                    Msg::Detached => state.detach(),
                    Msg::Event(e) => state.apply(*e),
                    Msg::Resize => {}
                }
            }
            terminal.draw(|f| render(&state, f))?;
        }
        Ok(())
    }
    .await;
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::AffectedMsg;
    use ratatui::{Terminal, backend::TestBackend};

    fn tool(name: &str, ok: bool, dry_run: bool, affected: usize) -> Event {
        Event::Tool(ToolEvent {
            ts: "2026-12-19T18:24:15.000+01:00".into(),
            tool: name.into(),
            summary: "INBOX 3 UIDs → Labels/Rechnungen".into(),
            ok,
            error: (!ok).then(|| "UIDs not found".into()),
            dry_run,
            duration_ms: 210,
            affected: (0..affected)
                .map(|i| AffectedMsg {
                    uid: i as u32 + 1,
                    from: "shop@example.com".into(),
                    subject: format!("Rechnung {i}"),
                })
                .collect(),
        })
    }

    fn connected() -> Event {
        Event::Status(StatusInfo {
            state: ConnState::Connected,
            host: "127.0.0.1".into(),
            port: 1143,
            tls: "STARTTLS".into(),
            pinned: true,
            account: "du@proton.me".into(),
            since: Some("2026-12-19T18:22:14.000+01:00".into()),
            has_move: true,
            has_uidplus: true,
            ..Default::default()
        })
    }

    fn screen(state: &AppState, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(state, f)).unwrap();
        let buf = t.backend().buffer().clone();
        if w == 0 {
            return String::new();
        }
        buf.content
            .chunks(w as usize)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>() + "\n")
            .collect()
    }

    #[test]
    fn counters_distinguish_changes_dry_runs_and_errors() {
        let mut s = AppState::new("/s".into());
        s.attach();
        s.apply(tool("search_messages", true, false, 0));
        s.apply(tool("add_label", true, true, 3));
        s.apply(tool("add_label", true, false, 3));
        s.apply(tool("trash_messages", false, false, 0));
        s.apply(tool("get_message", true, false, 1));
        assert_eq!((s.calls, s.changes, s.errors), (5, 1, 1));
    }

    #[test]
    fn imap_lines_hidden_until_toggled() {
        let mut s = AppState::new("/s".into());
        s.apply(tool("search_messages", true, false, 0));
        s.apply(Event::Imap {
            ts: "t".into(),
            line: "A1 NOOP".into(),
        });
        assert_eq!(s.visible().len(), 1);
        s.key(KeyCode::Char('i'), KeyModifiers::NONE);
        assert_eq!(s.visible().len(), 2);
    }

    #[test]
    fn reattach_clears_replayed_history() {
        let mut s = AppState::new("/s".into());
        s.attach();
        s.apply(tool("search_messages", true, false, 0));
        s.detach();
        s.attach();
        assert!(s.entries.is_empty());
        assert_eq!(s.calls, 0);
        assert!(s.attached);
    }

    #[test]
    fn selection_follows_and_stops() {
        let mut s = AppState::new("/s".into());
        for _ in 0..3 {
            s.apply(tool("search_messages", true, false, 0));
        }
        assert_eq!(s.selected, None);
        s.move_by(-1);
        assert_eq!(s.selected, Some(1));
        s.key(KeyCode::End, KeyModifiers::NONE);
        assert_eq!(s.selected, None);
    }

    #[test]
    fn renders_status_and_log() {
        let mut s = AppState::new("/s".into());
        s.attach();
        s.apply(connected());
        s.apply(tool("add_label", true, false, 3));
        let out = screen(&s, 110, 20);
        assert!(out.contains("● verbunden"), "{out}");
        assert!(out.contains("127.0.0.1:1143"), "{out}");
        assert!(out.contains("Zertifikat gepinnt"), "{out}");
        assert!(out.contains("add_label"), "{out}");
        assert!(out.contains("18:24:15"), "{out}");
    }

    #[test]
    fn renders_waiting_screen_when_no_server() {
        let s = AppState::new("/run/user/1000/mail-mcp-rs/monitor.sock".into());
        let out = screen(&s, 100, 12);
        assert!(out.contains("kein Server"), "{out}");
    }

    #[test]
    fn detail_popup_lists_affected_messages() {
        let mut s = AppState::new("/s".into());
        s.attach();
        s.apply(tool("add_label", true, false, 2));
        s.key(KeyCode::Enter, KeyModifiers::NONE);
        let out = screen(&s, 110, 24);
        assert!(out.contains("Rechnung 1"), "{out}");
    }

    #[test]
    fn detail_stays_on_opened_entry_while_new_events_arrive() {
        let mut s = AppState::new("/s".into());
        s.attach();
        s.apply(tool("add_label", true, false, 2));
        s.key(KeyCode::Enter, KeyModifiers::NONE);
        s.apply(tool("search_messages", true, false, 0));
        match s.selected_entry() {
            Some(Entry::Tool(t)) => assert_eq!(t.tool, "add_label"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn waiting_screen_shows_refused_socket_dir() {
        let mut s = AppState::new("/tmp/x/monitor.sock".into());
        s.refused = Some("directory is not private".into());
        let out = screen(&s, 100, 12);
        assert!(out.contains("directory is not private"), "{out}");
    }

    #[test]
    fn paused_selection_survives_trimming_with_hidden_imap_lines() {
        let mut s = AppState::new("/s".into());
        // 10 tool entries, each followed by 9 hidden IMAP lines.
        for i in 0..10 {
            s.apply(Event::Log {
                ts: String::new(),
                level: "info".into(),
                msg: format!("m{i}"),
            });
            for _ in 0..9 {
                s.apply(Event::Imap {
                    ts: String::new(),
                    line: "A NOOP".into(),
                });
            }
        }
        // Select the visible entry "m5" (index 5 of 10 visible).
        s.selected = Some(5);
        // Push enough IMAP lines to trim exactly the first 20 entries (m0, m1 + their IMAP lines).
        let extra = MAX_ENTRIES - s.entries.len() + 20;
        for _ in 0..extra {
            s.apply(Event::Imap {
                ts: String::new(),
                line: "A NOOP".into(),
            });
        }
        match s.selected_entry() {
            Some(Entry::Log { msg, .. }) => assert_eq!(msg, "m5"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn centered_popup_fits_huge_terminals() {
        let r = centered(Rect::new(0, 0, 3000, 2000), 80, 60);
        assert_eq!((r.width, r.height), (2400, 1200));
        assert_eq!((r.x, r.y), (300, 400));
    }

    #[test]
    fn terminal_init_without_tty_is_an_error_not_a_panic() {
        use std::io::IsTerminal;
        if std::io::stdout().is_terminal() {
            return; // would take over the developer's terminal
        }
        assert!(init_terminal().is_err());
    }

    #[test]
    fn tiny_terminal_does_not_panic() {
        let mut s = AppState::new("/s".into());
        s.attach();
        s.apply(connected());
        s.apply(tool("add_label", false, false, 0));
        s.key(KeyCode::Enter, KeyModifiers::NONE);
        for (w, h) in [(20, 5), (1, 1), (0, 0), (5, 30)] {
            screen(&s, w, h);
        }
    }
}
