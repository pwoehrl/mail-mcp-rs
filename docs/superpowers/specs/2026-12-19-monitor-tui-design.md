# Monitor-TUI – Design (kurz)

## Zweck
Live sehen, was der MCP-Server tut: Verbindung zur Bridge und Protokoll der Tool-Aufrufe,
in einer htop-artigen Terminal-Oberfläche.

## Entscheidungen (mit dem Nutzer abgestimmt)
- **Getrennter Monitor** (`mail-mcp-rs monitor`), weil der MCP-Server von Claude ohne Terminal
  gestartet wird und stdout der MCP-Kanal ist.
- **Nur zuschauen**, kein Bestätigen/Not-Aus.
- Anzeige: Kopf mit Verbindungsstatus (Host, TLS, Pinning, seit, Reconnects, MOVE/UIDPLUS,
  Zähler), darunter Protokoll; Enter zeigt betroffene Mails; `i` blendet IMAP-Befehle ein.
- Nie Passwort, nie Mail-Inhalte; nur Betreff/Absender betroffener Mails.

## Ansätze
1. Unix-Socket + separater Monitor – gewählt (Claude-Setup bleibt gleich, Monitor optional).
2. Server mit eigener TUI, Claude per HTTP – verworfen (Server muss manuell laufen, HTTP-Port).
3. Logdatei + tail – verworfen (keine Oberfläche).

## Aufbau
- `monitor::Hub`: Status-Snapshot + Ringpuffer (500 Ereignisse) + `tokio::broadcast`.
  Ereignisse als JSON-Zeilen: `status`, `tool`, `imap`, `log`.
- Socket: `$XDG_RUNTIME_DIR/mail-mcp-rs/monitor.sock`, sonst `/tmp/mail-mcp-rs-<uid>/monitor.sock`;
  Verzeichnis 0700. Neuer Client bekommt Snapshot + Puffer, dann live.
  Läuft schon ein Server am Socket, bleibt der Monitor für die zweite Instanz aus (Warnung).
- IMAP-Befehle: Tap um den TLS-Stream, der nur **gesendete** Zeilen meldet; `LOGIN` wird
  geschwärzt, APPEND-Literale (Entwurfsinhalt) werden ausgelassen.
- TUI: ratatui + crossterm, deutsch beschriftet; wartet und verbindet neu, wenn kein Server läuft.

## Nicht-Ziele
Windows (kein Unix-Socket) – Monitor dort deaktiviert. Eingreifen. Historie über Neustarts.
