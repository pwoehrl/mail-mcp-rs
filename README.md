# mail-mcp-rs

Ein MCP-Server in Rust, mit dem ein KI-Assistent wie Claude Desktop oder Claude Code dein
**Proton-Mail-Postfach über die Proton Mail Bridge** aufräumen kann: suchen, lesen, Labels
setzen, verschieben, archivieren und Antwortentwürfe anlegen. Dazu gibt es eine
Terminal-Oberfläche im Stil von htop, in der du live siehst, was der Server tut.

```
Du ──▶ Claude ──(MCP, stdio)──▶ mail-mcp-rs ──(IMAP, STARTTLS)──▶ Proton Mail Bridge ──▶ Proton
                                     │
                                     └──(Unix-Socket)──▶ mail-mcp-rs monitor   (optional)
```

## Was er kann und was bewusst nicht

| Kann | Kann bewusst **nicht** |
|---|---|
| Ordner und Labels auflisten, mit Anzahl und ungelesenen Mails | Mails **senden**: Entwürfe schickst du selbst in Proton Mail ab |
| Suchen nach Absender, Empfänger, Betreff, Text, Zeitraum, gelesen/ungelesen, Stern | Mails **endgültig löschen**: es geht nur in den Papierkorb |
| Mails als Text lesen (ohne sie als gelesen zu markieren) | Anhänge herunterladen: sie werden nur aufgelistet |
| Labels setzen/entfernen, Labels und Ordner anlegen | Proton-Filterregeln ändern: die Bridge bietet keinen Zugriff darauf |
| Verschieben, archivieren, in den Papierkorb legen, als gelesen markieren, Stern setzen | |
| Antwortentwürfe direkt im richtigen Thread anlegen | |

Jede verändernde Aktion kennt einen **Probelauf** (`dry_run`) und meldet, welche Mails sie
betrifft.

## Schnellstart

Voraussetzungen: Proton Mail Bridge läuft und ist eingeloggt (dafür ist ein bezahlter
Proton-Tarif nötig), außerdem Rust ≥ 1.88 und OpenSSL (für den Zertifikats-Export).

```sh
# 1. Bauen
cargo build --release
sudo cp target/release/mail-mcp-rs /usr/local/bin/      # oder ein anderer Ort im PATH

# 2. Zertifikat der Bridge holen und Config anlegen
mkdir -p ~/.config/mail-mcp-rs
openssl s_client -starttls imap -connect 127.0.0.1:1143 </dev/null 2>/dev/null \
  | openssl x509 > ~/.config/mail-mcp-rs/bridge.pem
cp config.example.toml ~/.config/mail-mcp-rs/config.toml
$EDITOR ~/.config/mail-mcp-rs/config.toml               # username + cert_path eintragen

# 3. In Claude Code eintragen (Bridge-Passwort aus der Bridge-App, nicht dein Proton-Passwort)
claude mcp add --scope user proton-mail -e MAIL_MCP_PASSWORD='<bridge-passwort>' -- mail-mcp-rs

# 4. Optional: in einem zweiten Terminal zusehen
mail-mcp-rs monitor
```

Danach kannst du Claude zum Beispiel fragen: *„Wie viele ungelesene Mails habe ich, und von wem
sind die meisten?“*

**Die ausführliche Anleitung mit allen Schritten, Claude Desktop, Beispiel-Aufträgen,
Sicherheitsmechanismen und Fehlerbehebung steht in [docs/ANLEITUNG.md](docs/ANLEITUNG.md).**

## Wichtig zum Datenschutz

Proton verschlüsselt deine Mails Ende-zu-Ende. Alles, was die KI über diesen Server liest, geht
jedoch **entschlüsselt an das Sprachmodell**, bei Claude also an die Server von Anthropic.
Suchergebnisse enthalten deshalb standardmäßig nur Kopfzeilen und eine kurze Vorschau
(`snippet_chars`, mit `0` abschaltbar). Den vollständigen Text liefert nur der ausdrückliche
Abruf einer einzelnen Mail. Entscheide bewusst, welche Postfächer und Ordner du der KI
überlässt.

## Stand und Grenzen

- Getestet mit 64 automatischen Tests, darunter Tests gegen einen nachgebauten IMAP-Server
  (STARTTLS, Zertifikats-Pinning, Neuverbindung, Timeouts), sowie mit einem Durchlauf des
  echten Programms samt Monitor.
- **Noch nicht gegen eine echte Proton Bridge geprüft.** Die Annahmen darüber, wie die Bridge
  Ordner, Labels und das Verschieben behandelt, stehen als Checkliste in der
  [Anleitung](docs/ANLEITUNG.md#checkliste-für-den-ersten-einsatz). Nutze beim ersten Einsatz
  Probeläufe und eine Test-Mail.
- Der Monitor läuft nur unter Linux und macOS. Der Server selbst ist für Windows nicht getestet.

## Entwicklung

```sh
cargo test                   # Unit-Tests + Tests gegen den Fake-IMAP-Server
cargo clippy --all-targets
RUST_LOG=debug mail-mcp-rs   # mehr Logs (gehen auf stderr; stdout ist der MCP-Kanal)
```

Aufbau: `config` (Einstellungen), `bridge` (Label/Ordner-Logik), `query` (Suche → IMAP),
`message` (Parsen, Entwürfe), `imap` + `tls` (Verbindung), `server` (MCP-Tools),
`monitor/` (Ereignisse, Socket, Terminal-Oberfläche). Design und Pläne liegen unter
`docs/superpowers/`.

## Lizenz

Siehe [LICENSE](LICENSE).
