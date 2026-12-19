# mail-mcp-rs

MCP-Server in Rust, über den ein KI-Assistent (Claude Desktop, Claude Code, …) ein
**Proton-Mail-Postfach über die Proton Mail Bridge** organisieren kann: suchen, lesen,
labeln, verschieben, archivieren, Entwürfe anlegen.

**Bewusst nicht enthalten:** Senden (nur Entwürfe, die du selbst in Proton Mail
abschickst) und endgültiges Löschen (nur Papierkorb).

## Tools

| Tool | Wirkung |
|---|---|
| `list_mailboxes` | Systemordner, `Folders/…`, `Labels/…` mit Anzahl/ungelesen |
| `search_messages` | Suche nach Absender, Empfänger, Betreff, Text, Zeitraum, ungelesen, Stern – neueste zuerst, mit Vorschau |
| `get_message` | Eine Mail als Text (HTML wird umgewandelt), Anhänge nur als Liste |
| `add_label` / `remove_label` | Proton-Label setzen/entfernen (Mail bleibt, wo sie ist) |
| `move_messages` | In Systemordner oder eigenen Ordner verschieben |
| `archive_messages` / `trash_messages` | Nach `Archive` / `Trash` |
| `set_flags` | gelesen/ungelesen, Stern |
| `create_label` / `create_folder` | Neues Label / neuen Ordner anlegen |
| `create_draft` | Entwurf in `Drafts` (optional als Antwort im Thread) |

Alle verändernden Tools haben `dry_run` und melden die betroffenen Mails (UID, Absender, Betreff).
Suchergebnisse enthalten `uidvalidity`; wird der Wert mitgegeben, verweigert der Server die
Aktion, falls die Bridge den Ordner inzwischen neu nummeriert hat (sonst träfe sie andere Mails).
Als Verschiebeziel sind nur `INBOX`, `Archive`, `Spam`, `Trash` und eigene Ordner erlaubt.
Lesende Tools setzen Mails **nicht** auf gelesen.

### Wie die Bridge Labels abbildet

Die Bridge zeigt Proton-Labels als IMAP-Ordner unter `Labels/` und eigene Ordner unter
`Folders/`. Ein Label setzen heißt technisch: Mail nach `Labels/X` **kopieren**. Ein Label
entfernen heißt: die Mail in `Labels/X` löschen – das entfernt nur das Label. Der Server
macht das mit `UID EXPUNGE` nur für genau diese UIDs und nur in `Labels/…`-Ordnern.

UIDs gelten immer pro Ordner. Für `remove_label` müssen die UIDs aus einer Suche im
Label-Ordner stammen (`search_messages` mit `mailbox = "Labels/X"`).

## Einrichtung

1. **Bridge** installieren und einloggen (braucht einen bezahlten Proton-Tarif). In der
   Bridge unter *Mailbox-Details* Benutzername und **Bridge-Passwort** notieren.
2. **Bauen:** `cargo build --release` → `target/release/mail-mcp-rs`
3. **Zertifikat der Bridge holen** (wird gepinnt):
   ```sh
   mkdir -p ~/.config/mail-mcp-rs
   openssl s_client -starttls imap -connect 127.0.0.1:1143 </dev/null 2>/dev/null \
     | openssl x509 > ~/.config/mail-mcp-rs/bridge.pem
   ```
   Alternativ den Export in den erweiterten Einstellungen der Bridge nutzen.
   Erzeugt die Bridge ein neues Zertifikat, muss es neu exportiert werden.
4. **Konfiguration:** `config.example.toml` nach `~/.config/mail-mcp-rs/config.toml`
   kopieren und anpassen.

### Claude Code

```sh
claude mcp add proton-mail -e MAIL_MCP_PASSWORD='<bridge-passwort>' -- /pfad/zu/mail-mcp-rs
```

### Claude Desktop (`claude_desktop_config.json`)

```json
{
  "mcpServers": {
    "proton-mail": {
      "command": "/pfad/zu/mail-mcp-rs",
      "args": ["--config", "/home/du/.config/mail-mcp-rs/config.toml"],
      "env": { "MAIL_MCP_PASSWORD": "<bridge-passwort>" }
    }
  }
}
```

Beide Varianten legen das Bridge-Passwort im Klartext in der Client-Konfiguration ab.
Das Bridge-Passwort gilt nur lokal für die Bridge, nicht für dein Proton-Konto.

## Monitor (Terminal-Oberfläche)

Während Claude den Server benutzt, kannst du in einem beliebigen Terminal zusehen:

```sh
mail-mcp-rs monitor
```

```
┌ mail-mcp-rs monitor 0.1.0 ───────────────────────────────────────────────────────┐
│● verbunden   127.0.0.1:1143   STARTTLS   Zertifikat gepinnt                       │
│Konto: du@proton.me   seit 18:22:14   Reconnects: 1   MOVE ✓  UIDPLUS ✓            │
│Tool-Aufrufe: 23   Änderungen: 4   Fehler: 1                                       │
└──────────────────────────────────────────────────────────────────────────────────┘
┌ Protokoll ───────────────────────────────────────────────────────────────────────┐
│18:24:02  search_messages  INBOX from="amazon" → 12 Treffer  ✓  140 ms             │
│18:24:09  add_label        INBOX 3 UIDs → Labels/Rechnungen → 3 Mail(s)  (dry_run) │
│18:24:15  add_label        INBOX 3 UIDs → Labels/Rechnungen → 3 Mail(s)  ✓  210 ms │
│18:25:40  ⚠ connection to the Bridge lost, reconnecting                            │
└──────────────────────────────────────────────────────────────────────────────────┘
 q Beenden  ↑↓ Scrollen  Enter Details  i IMAP-Befehle ein  │ folgt
```

- **Enter** zeigt Details zu einem Eintrag (betroffene Mails mit Absender und Betreff, Fehlertext).
- **i** blendet die gesendeten IMAP-Befehle ein. Das Login wird als `LOGIN <redacted>` angezeigt,
  Entwurfsinhalte als `[n bytes literal]`. Antworten des Servers (also Mail-Inhalte) erscheinen nie.
- Der Monitor kann vor oder nach dem Server gestartet werden und verbindet sich selbst neu.
  Er zeigt die letzten 500 Ereignisse rückwirkend.
- Er liest über einen lokalen Unix-Socket (`$XDG_RUNTIME_DIR/mail-mcp-rs/monitor.sock`, sonst
  `/tmp/mail-mcp-rs-<uid>/`, Verzeichnisrechte 0700). Nur Linux/macOS.
  Abschalten mit `monitor = false` in der Config.
- Laufen zwei Server gleichzeitig, bekommt nur der erste den Monitor.

## Datenschutz

Proton verschlüsselt Ende-zu-Ende. Alles, was die KI über diesen Server liest, geht
**entschlüsselt an das Sprachmodell** (bei Claude also an Anthropics Server). Suchergebnisse
enthalten standardmäßig nur Header und einen kurzen Vorschautext (`snippet_chars`,
`0` = aus); den vollständigen Text liefert nur `get_message`.

## Noch nicht gegen eine echte Bridge geprüft

Die Tests laufen gegen einen nachgebauten IMAP-Server. Folgende Annahmen über die
Bridge stammen aus der Doku bzw. Erfahrung und sollten beim ersten Einsatz geprüft
werden (am besten mit `dry_run` und einer Test-Mail):

- [ ] Mailbox-Namen `Archive`, `Trash`, `Drafts`, `Labels/…`, `Folders/…`
- [ ] Die Bridge kann `MOVE` und `UIDPLUS` (sonst verweigert der Server Verschieben bzw. Label-Entfernen)
- [ ] `UID EXPUNGE` in `Labels/X` entfernt nur das Label
- [ ] Suche mit Umlauten (`CHARSET UTF-8`)
- [ ] Verschieben aus einem `Labels/…`-Ordner heraus verhält sich wie erwartet
- [ ] Ordnernamen mit `&` werden von der Bridge korrekt (UTF-7) kodiert

## Entwicklung

```sh
cargo test     # Unit-Tests + Tests gegen einen Fake-IMAP-Server (STARTTLS, Pinning, Reconnect)
cargo clippy --all-targets
```

Logs gehen auf stderr (`RUST_LOG=debug` für mehr), stdout ist der MCP-Kanal.
