# Proton-Bridge-MCP-Server (Rust) – Design

## Zweck
Ein lokaler MCP-Server, über den ein KI-Client (Claude Desktop / Claude Code) ein
Postfach hinter der Proton Mail Bridge organisieren kann: lesen, suchen, labeln,
verschieben, archivieren, Entwürfe anlegen.

## Ziele
- Bridge-Semantik als erstklassige Werkzeuge: Labels (`Labels/…`) vs. Ordner (`Folders/…`).
- Massenaktionen mit `dry_run`.
- Standardmäßig datensparsam: Listen liefern Header + kurzen Auszug, Volltext nur auf Anfrage.

## Nicht-Ziele
- Kein Versand. Antworten/neue Mails landen nur als Entwurf in `Drafts`
  (IMAP APPEND mit `\Draft`). Damit entfällt SMTP komplett.
- Kein endgültiges Löschen (kein EXPUNGE außerhalb von MOVE), nur Papierkorb.
- Keine Proton-Filterregeln (über die Bridge nicht erreichbar).
- Kein Multi-User / kein HTTP-Transport (nur stdio).

## Anti-Ziele
- Unbeabsichtigtes Senden oder Datenverlust.
- Zugangsdaten im Klartext in der Config.

## Ansätze
1. **rmcp (offizielles Rust-SDK) + async-imap + tokio-rustls** – gewählt. Async passt zu rmcp,
   rustls erlaubt gezieltes Vertrauen in das selbstsignierte Bridge-Zertifikat.
2. Sync-`imap`-Crate in `spawn_blocking` – einfacher, aber `imap` 3.x ist seit Jahren Alpha.
3. Generischer IMAP-MCP ohne Bridge-Spezifika – verwirft den Grund des Projekts.

## Aufbau
- `config`: TOML (`~/.config/mail-mcp-rs/config.toml` oder `--config`), Passwort aus
  `MAIL_MCP_PASSWORD`. Defaults: Host 127.0.0.1, Port 1143, STARTTLS.
  TLS-Vertrauen: `cert_path` (exportiertes Bridge-Zertifikat, bevorzugt) oder
  `accept_invalid_certs = true` (nur für localhost erlaubt).
- `imap`: Verbindungsaufbau (STARTTLS), eine Session hinter Mutex, Reconnect bei Fehler.
  Alle Operationen über UIDs.
- `bridge`: reine Logik für Mailbox-Namen (Label vs. Ordner, Archiv/Papierkorb/Drafts-Namen).
- `query`: Übersetzung strukturierter Suchparameter in IMAP-SEARCH-Strings (mit Quoting).
- `message`: Parsing (mail-parser) → Zusammenfassung / Volltext; Entwurf bauen (mail-builder).
- `server`: rmcp-Tools.

## Tools
| Tool | Wirkung |
|---|---|
| `list_mailboxes` | Ordner, Labels, Systemordner mit Anzahl/ungelesen |
| `search_messages` | mailbox, from, to, subject, text, since, before, unread, flagged, limit → Header-Liste |
| `get_message` | Volltext (Text, sonst HTML→Text), Anhänge nur als Liste |
| `add_label` / `remove_label` | COPY nach `Labels/X` bzw. Entfernen dort |
| `move_messages` | MOVE in Ordner / Archive / Inbox |
| `archive_messages`, `trash_messages` | MOVE nach `Archive` / `Trash` |
| `set_flags` | gelesen/ungelesen, Stern |
| `create_label`, `create_folder` | CREATE `Labels/X` / `Folders/X` |
| `create_draft` | APPEND nach `Drafts` (optional als Antwort mit In-Reply-To/References) |

Mutierende Tools nehmen `dry_run` und melden betroffene UIDs + Betreff.

## Dem Umsetzer überlassen
Fehlertexte, genaue Ausgabeform (JSON-Text), Größenlimits für Auszüge.

## Ungeprüfte Annahmen (nur Trainingswissen)
Bridge-Mailboxnamen, MOVE-Unterstützung, Label-Entfernung via Löschen in `Labels/X`.
Ohne laufende Bridge hier nicht verifizierbar → in README als Testpunkte.
