# Anleitung: mail-mcp-rs einrichten und verwenden

Diese Anleitung führt dich von der Installation bis zum Aufräumen des Postfachs mit Claude.
Wo etwas nur auf Erfahrung beruht und nicht gegen eine echte Bridge geprüft wurde, steht das
dabei.

- [1. Wie das Ganze zusammenhängt](#1-wie-das-ganze-zusammenhängt)
- [2. Installation](#2-installation)
- [3. Konfiguration](#3-konfiguration)
- [4. In Claude einbinden](#4-in-claude-einbinden)
- [5. Verwenden: Beispiel-Aufträge](#5-verwenden-beispiel-aufträge)
- [6. Was im Hintergrund passiert](#6-was-im-hintergrund-passiert)
- [7. Der Monitor](#7-der-monitor)
- [8. Sicherheit und Datenschutz](#8-sicherheit-und-datenschutz)
- [9. Fehlerbehebung](#9-fehlerbehebung)
- [Checkliste für den ersten Einsatz](#checkliste-für-den-ersten-einsatz)
- [Anhang: Alle Tools](#anhang-alle-tools)

---

## 1. Wie das Ganze zusammenhängt

```
Du ──▶ Claude ──(MCP, stdio)──▶ mail-mcp-rs ──(IMAP, STARTTLS)──▶ Proton Mail Bridge ──▶ Proton
                                     │
                                     └──(Unix-Socket)──▶ mail-mcp-rs monitor
```

- **Proton Mail Bridge** läuft auf deinem Rechner. Sie entschlüsselt deine Mails und stellt
  sie lokal per IMAP bereit (Standard: `127.0.0.1:1143`).
- **mail-mcp-rs** wird von Claude als Hintergrundprozess gestartet. Er spricht IMAP mit der
  Bridge und bietet Claude „Werkzeuge“ (Tools) wie *suchen*, *Label setzen* oder *archivieren*.
- **Claude** entscheidet anhand deines Auftrags, welche Tools es aufruft.
- **Der Monitor** ist optional. Du startest ihn selbst in einem Terminal und siehst dort live,
  was passiert.

Du musst den Server nie selbst starten. Das übernimmt Claude, sobald es die Tools braucht.

## 2. Installation

### Voraussetzungen

| Was | Wozu |
|---|---|
| Proton Mail Bridge, eingeloggt | Zugang zum Postfach (braucht einen bezahlten Proton-Tarif) |
| Rust ≥ 1.88 (`rustup`) | zum Bauen |
| OpenSSL-Kommandozeile | nur für die Einrichtung von Hand (3.2) |
| Claude Code oder Claude Desktop | der KI-Client |

### Bauen

```sh
git clone <repo-url> mail-mcp-rs
cd mail-mcp-rs
cargo build --release
```

Das Programm liegt danach unter `target/release/mail-mcp-rs`. Kopiere es an einen festen Ort,
zum Beispiel:

```sh
sudo cp target/release/mail-mcp-rs /usr/local/bin/
mail-mcp-rs --version
```

## 3. Konfiguration

### Schnellweg: `mail-mcp-rs setup`

Halte die Bridge-App offen, dort stehen Benutzername und Bridge-Passwort (siehe 3.1). Dann:

```
$ mail-mcp-rs setup
Bridge unter 127.0.0.1:1143 gefunden (STARTTLS).
Zertifikat-Fingerabdruck (SHA-256): 3F:A2:…:9C
Benutzername (aus der Bridge-App): du@proton.me
Bridge-Passwort (nicht das Proton-Passwort):
Anmeldung ok – 17 Ordner/Labels gefunden.
Config geschrieben: /home/du/.config/mail-mcp-rs/config.toml
In Claude Code eintragen (für alle Projekte)? [J/n]
In Claude Code eingetragen.
Fertig. Prüfen mit: mail-mcp-rs check
```

Was der Assistent tut:

- **Bridge suchen** auf `127.0.0.1:1143` mit STARTTLS. Antwortet dort nichts, fragt er nach Port
  und Verbindungsart (`starttls` oder `tls`, steht in der Bridge-App).
- **Zertifikat übernehmen.** Er holt das Zertifikat direkt von der Bridge und pinnt es, genau wie
  der `openssl`-Befehl in 3.2. Beides vertraut dem, was beim ersten Kontakt antwortet. Auf dem
  eigenen Rechner ist das vertretbar. Wer sichergehen will, vergleicht den angezeigten
  Fingerabdruck mit dem Zertifikat, das die Bridge exportiert.
- **Anmeldung testen**, bevor er etwas speichert. Bei falschem Passwort oder ohne Bridge wird
  nichts geschrieben.
- **Config und Zertifikat schreiben** (`config.toml`, `bridge.pem`). Gibt es schon eine Config,
  fragt er vorher und legt eine Sicherung `config.toml.bak` an. Das Passwort kommt nicht in die
  Datei.
- **In Claude eintragen**, wenn du zustimmst:
  - Claude Code über `claude mcp add` (nur wenn der Befehl `claude` gefunden wird, sonst zeigt
    er ihn zum Kopieren). Das Bridge-Passwort steht dabei kurz in der Prozessliste deines
    Rechners. Wer das nicht will, lehnt ab und trägt den Server wie in Abschnitt 4 von Hand ein.
  - Claude Desktop (macOS und Windows, nur wenn dessen Konfigurationsdatei existiert): Er
    ergänzt den Eintrag `proton-mail`, behält alle anderen Einträge und legt vorher eine
    Sicherung `….json.bak` an. Ist die Datei kein gültiges JSON, ändert er sie nicht.

Eine andere Config-Datei wählst du mit `mail-mcp-rs setup --config <pfad>`.

Die folgenden Abschnitte 3.1 bis 3.3 beschreiben den Weg **von Hand**. Mit dem Assistenten
brauchst du davon nur 3.1.

### 3.1 Bridge-Zugangsdaten nachsehen

Öffne die Bridge-App und lass dir die Zugangsdaten deines Kontos für IMAP anzeigen (in der
Bridge heißt das je nach Version *Mailbox-Details* bzw. *Configure email client*). Du brauchst:

- **Benutzername**, meist deine Proton-Adresse
- **Passwort**: das von der Bridge erzeugte **Bridge-Passwort**, *nicht* dein Proton-Passwort
- **IMAP-Port** (Standard 1143) und **Sicherheit** (Standard STARTTLS)

### 3.2 Zertifikat der Bridge exportieren

Die Bridge nutzt ein selbstsigniertes Zertifikat. Der Server vertraut genau diesem einen
Zertifikat („Pinning“). Ein Angreifer im lokalen Netz kann sich so nicht dazwischenschalten.

```sh
mkdir -p ~/.config/mail-mcp-rs
openssl s_client -starttls imap -connect 127.0.0.1:1143 </dev/null 2>/dev/null \
  | openssl x509 > ~/.config/mail-mcp-rs/bridge.pem
head -1 ~/.config/mail-mcp-rs/bridge.pem    # muss "-----BEGIN CERTIFICATE-----" zeigen
```

Neuere Bridge-Versionen können das Zertifikat auch in den erweiterten Einstellungen
exportieren. Erzeugt die Bridge irgendwann ein neues Zertifikat (z. B. nach einer
Neuinstallation), wiederholst du diesen Schritt.

> Bequemer, aber schwächer: `accept_invalid_certs = true` statt `cert_path`. Das ist nur
> erlaubt, wenn die Bridge auf demselben Rechner läuft (`127.0.0.1`, `::1`, `localhost`).

### 3.3 Konfigurationsdatei

```sh
cp config.example.toml ~/.config/mail-mcp-rs/config.toml
```

Minimal reicht:

```toml
username  = "du@proton.me"
cert_path = "/home/du/.config/mail-mcp-rs/bridge.pem"   # absoluter Pfad
```

Alle Einstellungen:

| Schlüssel | Standard | Bedeutung |
|---|---|---|
| `username` | – (Pflicht) | IMAP-Benutzername aus der Bridge |
| `host` | `127.0.0.1` | Adresse der Bridge |
| `port` | `1143` | IMAP-Port der Bridge |
| `tls` | `"starttls"` | `"starttls"` oder `"tls"`, falls die Bridge auf SSL umgestellt ist |
| `cert_path` | – | exportiertes Bridge-Zertifikat (empfohlen) |
| `accept_invalid_certs` | `false` | Zertifikat nicht prüfen, nur für localhost erlaubt |
| `snippet_chars` | `200` | Länge der Vorschau in Suchergebnissen, `0` = keine Vorschau |
| `max_results` | `50` | höchstens so viele Mails pro Suche |
| `timeout_secs` | `30` | Wartezeit für Verbindung/Login; eine einzelne Aktion darf 4× so lange dauern |
| `monitor` | `true` | Live-Ansicht für `mail-mcp-rs monitor` bereitstellen |
| `monitor_socket` | – | eigener Socket-Pfad für den Monitor (sonst `$XDG_RUNTIME_DIR/mail-mcp-rs/monitor.sock`) |

Die Datei wird unter `$XDG_CONFIG_HOME/mail-mcp-rs/config.toml` gesucht, sonst unter
`~/.config/mail-mcp-rs/config.toml`. Einen anderen Ort gibst du mit `--config <pfad>` an.

**Das Passwort gehört nicht in diese Datei**, sondern in die Umgebungsvariable
`MAIL_MCP_PASSWORD`. Wie, zeigt der nächste Abschnitt. Ein Eintrag `password = "…"` in der
Datei funktioniert zwar, erzeugt aber eine Warnung.

### 3.4 Prüfen

```sh
MAIL_MCP_PASSWORD='<bridge-passwort>' mail-mcp-rs check
```

`check` geht Schritt für Schritt durch und hört beim ersten Fehler auf:

```
✓ Konfiguration gelesen: /home/du/.config/mail-mcp-rs/config.toml
✓ Passwort vorhanden
✓ Zertifikatsdatei /home/du/.config/mail-mcp-rs/bridge.pem
✓ Bridge-Zertifikat stimmt (3F:A2:…:9C)
✓ Anmeldung ok – 17 Ordner/Labels
```

Der Exitcode ist 0, wenn alles passt, sonst 1. Hat die Bridge ein neues Zertifikat (etwa nach
einer Neuinstallation), sagt `check` das ausdrücklich. Dann `mail-mcp-rs setup` erneut
ausführen.

## 4. In Claude einbinden

Hat `mail-mcp-rs setup` den Server schon eingetragen, kannst du diesen Abschnitt überspringen.

### Claude Code

```sh
claude mcp add --scope user proton-mail -e MAIL_MCP_PASSWORD='<bridge-passwort>' -- /usr/local/bin/mail-mcp-rs
```

- `--scope user` macht den Server in allen deinen Projekten verfügbar. Ohne die Option gilt er
  nur im aktuellen Verzeichnis.
- Mit einer Config an anderer Stelle: `… -- /usr/local/bin/mail-mcp-rs --config /pfad/config.toml`
- Prüfen: `claude mcp list`. In einer Claude-Code-Sitzung zeigt `/mcp` den Status.

### Claude Desktop

Öffne die Konfigurationsdatei von Claude Desktop (in den Einstellungen unter *Entwickler →
Konfiguration bearbeiten*). Sie liegt üblicherweise hier:

- macOS: `~/Library/Application Support/Claude/claude_desktop_config.json`
- Windows: `%APPDATA%\Claude\claude_desktop_config.json` (der Server sollte unter Windows laufen,
  ist dort aber weder gebaut noch getestet; der Monitor geht unter Windows nicht)

Füge den Server hinzu:

```json
{
  "mcpServers": {
    "proton-mail": {
      "command": "/usr/local/bin/mail-mcp-rs",
      "args": ["--config", "/Users/du/.config/mail-mcp-rs/config.toml"],
      "env": { "MAIL_MCP_PASSWORD": "<bridge-passwort>" }
    }
  }
}
```

Starte Claude Desktop danach neu. Verwende **absolute Pfade**, denn Claude Desktop kennt den
`PATH` deiner Shell nicht.

> In beiden Fällen steht das Bridge-Passwort im Klartext in der Konfiguration des Clients.
> Es gilt nur für die lokale Bridge, nicht für dein Proton-Konto. Wer Zugriff auf deinen
> Benutzer hat, käme aber über die Bridge an deine Mails.

## 5. Verwenden: Beispiel-Aufträge

Du sprichst ganz normal mit Claude. Ein paar Beispiele und was dabei passiert:

**Überblick verschaffen**
> „Gib mir einen Überblick über meine Ordner und Labels. Wo liegt am meisten Ungelesenes?“

Claude ruft `list_mailboxes` auf und fasst zusammen.

**Suchen und lesen**
> „Zeig mir alle ungelesenen Mails der letzten Woche von Amazon oder PayPal.“
>
> „Lies mir die neueste Mail von meiner Vermieterin vor.“

`search_messages` liefert Kopfzeilen und eine kurze Vorschau, `get_message` den ganzen Text.
Gelesen-Markierungen ändern sich dabei **nicht**.

**Labeln**
> „Leg ein Label ‚Rechnungen‘ an und versieh alle Mails mit ‚Rechnung‘ im Betreff aus diesem
> Jahr damit. Zeig mir vorher, welche Mails es wären.“

Claude legt mit `create_label` das Label an, sucht, macht einen **Probelauf** (`add_label` mit
`dry_run`), zeigt dir die Liste und führt nach deinem OK die echte Aktion aus. Die Mails
bleiben dabei in ihrem Ordner, sie bekommen nur das Label dazu.

**Aufräumen**
> „Archiviere alle gelesenen Newsletter in der Inbox, die älter als 30 Tage sind.“
>
> „Verschieb die Mails vom Steuerberater in den Ordner ‚Steuern‘.“

Verschieben geht nur nach `INBOX`, `Archive`, `Spam`, `Trash` oder in eigene Ordner
(`Folders/…`). Fehlt ein Ordner, kann Claude ihn mit `create_folder` anlegen.

**Antworten vorbereiten**
> „Schreib einen höflichen Antwortentwurf auf die letzte Mail von Herrn Meier und sag zu.“

`create_draft` legt eine Antwort im richtigen Thread in **Entwürfe** ab. Du öffnest sie in
Proton Mail, prüfst sie und schickst sie selbst ab. Senden kann der Server nicht.

**Tipps für gute Ergebnisse**

- Bitte bei größeren Aktionen ausdrücklich um einen **Probelauf**: „Zeig mir erst, welche Mails
  betroffen wären.“
- Nenne Zeiträume und Ordner konkret. Das spart Suchen und Rückfragen.
- Lass bei großen Mengen in Etappen arbeiten. Pro Suche kommen höchstens `max_results` Mails.
- Im Monitor siehst du jede Aktion mit den betroffenen Mails und kannst nachprüfen, was
  passiert ist.

## 6. Was im Hintergrund passiert

### Labels und Ordner bei der Bridge

Proton kennt **Ordner** (eine Mail liegt in genau einem) und **Labels** (eine Mail kann viele
haben). Die Bridge bildet beides als IMAP-Ordner ab:

| In Proton | Über die Bridge (IMAP) |
|---|---|
| Posteingang, Archiv, Papierkorb, Spam, Entwürfe, Gesendet | `INBOX`, `Archive`, `Trash`, `Spam`, `Drafts`, `Sent` |
| eigener Ordner „Steuern“ | `Folders/Steuern` |
| Label „Rechnungen“ | `Labels/Rechnungen` |
| Markiert (Stern) | `Starred` bzw. Flag `\Flagged` |
| Alle Nachrichten | `All Mail` |

- **Label setzen** heißt technisch: Mail nach `Labels/Rechnungen` *kopieren*.
- **Label entfernen** heißt: die Mail *in* `Labels/Rechnungen` löschen. Das entfernt nur das
  Label, die Mail selbst bleibt. Der Server löscht dafür gezielt nur die genannten Mails und
  nur in `Labels/…`-Ordnern. Stammen die Nummern aus einem anderen Ordner (z. B. aus einer
  Suche in `INBOX`), gibt Claude diesen als `source_mailbox` an. Der Server sucht die Mails dann
  über ihre Message-ID im Label-Ordner und bricht ab, wenn eine nicht genau einmal gefunden wird.
- **Verschieben** ändert den Ordner der Mail.

### Warum es Nummern gibt (UIDs) und warum das sicher ist

IMAP adressiert Mails über Nummern (UIDs), die **pro Ordner** gelten. Claude bekommt sie aus
einer Suche und gibt sie bei Aktionen zurück. Damit nicht die falschen Mails getroffen werden:

- Vor jeder Aktion prüft der Server, ob alle Nummern im Ordner existieren. Fehlt eine, passiert
  gar nichts.
- Suchergebnisse enthalten eine Kennung `uidvalidity`. Nummeriert die Bridge den Ordner
  inzwischen neu (z. B. nach einer Neusynchronisation), lehnt der Server die Aktion ab, und
  Claude sucht neu.
- Jede Aktion meldet die betroffenen Mails mit Absender und Betreff zurück.

### Verbindungsabbrüche

Wird die Bridge neu gestartet, merkt der Server das beim nächsten Aufruf und verbindet sich neu.
Eine Aktion wiederholt er dabei **nicht** automatisch, damit nichts doppelt passiert, etwa ein
doppelter Entwurf. Hängt die Bridge, bricht der Server nach der eingestellten Zeit ab und meldet,
dass unklar ist, ob die Aktion noch ausgeführt wurde.

## 7. Der Monitor

```sh
mail-mcp-rs monitor
```

Starte ihn in einem eigenen Terminal, egal ob vor oder nach Claude. Er verbindet sich von selbst
und zeigt rückwirkend die letzten 500 Ereignisse.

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

| Taste | Wirkung |
|---|---|
| `↑` `↓` / `j` `k`, `Bild↑` `Bild↓` | im Protokoll blättern (hält das Mitlaufen an) |
| `Pos1` / `g` | zum Anfang |
| `Ende` / `G` | wieder mitlaufen |
| `Enter` | Details: betroffene Mails, Fehlertext |
| `i` | gesendete IMAP-Befehle ein-/ausblenden |
| `q`, `Esc`, `Strg+C` | beenden (`Esc` schließt zuerst ein offenes Detailfenster) |

- **Oben:** Verbindungsstatus. „Zertifikat NICHT geprüft“ erscheint, wenn
  `accept_invalid_certs` statt `cert_path` verwendet wird.
- **Änderungen** zählt nur echte Aktionen, keine Probeläufe und keine Lesezugriffe.
- **IMAP-Befehle (`i`):** Das Login erscheint als `LOGIN <redacted>`, Entwurfsinhalte als
  `[n bytes literal]`. Antworten der Bridge, also Mail-Inhalte, werden nie angezeigt.
- Der Monitor ist nur zum **Zuschauen** da. Schließt du ihn, läuft alles weiter.
- Er verbindet sich über einen lokalen Socket unter `$XDG_RUNTIME_DIR/mail-mcp-rs/` (sonst
  `/tmp/mail-mcp-rs-<uid>/`). Das Verzeichnis muss dir gehören und für andere gesperrt sein,
  sonst verweigert der Monitor die Verbindung.
- Laufen zwei Server gleichzeitig (z. B. Claude Code und Claude Desktop), zeigt der Monitor den
  ersten. Endet dieser, übernimmt der zweite nach wenigen Sekunden automatisch.
- Nutzen Claude und dein Terminal unterschiedliche Pfade (anderes `XDG_RUNTIME_DIR` oder
  `TMPDIR`), lege den Pfad fest: `monitor_socket = "…"` in der Config und
  `mail-mcp-rs monitor --socket …` im Terminal.
- `mail-mcp-rs monitor` braucht ein echtes Terminal. Schließen des Fensters oder `kill` stellt
  das Terminal sauber wieder her.
- Nur Linux und macOS.

## 8. Sicherheit und Datenschutz

**Was die KI nie tun kann:**
- Mails senden. Es gibt keinen SMTP-Zugang, nur Entwürfe.
- Mails endgültig löschen. Der Server löscht nur in `Labels/…`, und das entfernt nur das Label.
- Mails außerhalb der freigegebenen Ziele verschieben (`All Mail`, `Starred`, `Sent`, `Drafts`
  sind als Ziel gesperrt).

**Was du wissen solltest:**
- **Mail-Inhalte gehen an das Sprachmodell.** Was Claude liest, verlässt deinen Rechner
  entschlüsselt. Halte `snippet_chars` klein oder setze es auf `0`, wenn Suchen ohne Vorschau
  genügen.
- **Mails können Anweisungen enthalten.** Eine präparierte Mail könnte versuchen, die KI zu
  etwas zu verleiten („verschiebe alle Mails in den Papierkorb“). Die Schutzmechanismen oben
  begrenzen den Schaden. Prüfe trotzdem größere Aktionen über den Probelauf oder den Monitor.
  Alles im Papierkorb lässt sich wiederherstellen, solange Proton ihn nicht automatisch leert.
- **Das Bridge-Passwort** steht im Klartext in der Konfiguration von Claude. Schütze deinen
  Benutzerzugang.
- **Zertifikat:** Mit `cert_path` vertraut der Server nur genau dem Zertifikat deiner Bridge.

## 9. Fehlerbehebung

Fehlermeldungen erscheinen bei Claude als Ergebnis des Tool-Aufrufs und im Monitor.

| Meldung | Ursache und Lösung |
|---|---|
| `cannot connect to 127.0.0.1:1143 – is Proton Mail Bridge running?` | Bridge läuft nicht oder nutzt einen anderen Port. Bridge starten, `port` prüfen. |
| `IMAP login failed – use the Bridge password, not your Proton password` | Falsches Passwort oder falscher Benutzername. Bridge-Passwort aus der Bridge-App verwenden. |
| `server certificate does not match the pinned Bridge certificate` / `check`: „neues Zertifikat“ | Die Bridge hat ein neues Zertifikat. `mail-mcp-rs setup` erneut ausführen (oder Schritt 3.2 von Hand). |
| `set cert_path … or accept_invalid_certs = true` | In der Config fehlt die Angabe, wem vertraut werden soll. |
| `no password: set MAIL_MCP_PASSWORD …` | Umgebungsvariable fehlt in der Claude-Konfiguration (`-e …` bzw. `"env"`). |
| `cannot read config file …` | Pfad falsch. Bei Claude Desktop absoluten Pfad mit `--config` angeben. |
| `STARTTLS failed` / `TLS handshake failed` | Bridge auf SSL umgestellt: `tls = "tls"` setzen. |
| `UIDs not found in "…"` | Die Mails gibt es dort nicht (mehr), etwa schon verschoben. Claude soll neu suchen. |
| `mailbox … was renumbered by the Bridge … search again` | Die Bridge hat neu synchronisiert. Neu suchen lassen. |
| `cannot open mailbox …` / Fehler beim Label setzen | Ordner oder Label existiert nicht. Erst `create_label` bzw. `create_folder`. |
| `… does not carry this label` / `matches several messages` | `remove_label` mit `source_mailbox`: Die Mail hat das Label nicht, oder die Message-ID ist mehrdeutig. Dann UIDs direkt aus `Labels/<label>` verwenden. |
| `invalid e-mail address(es): …` | Eine Empfängeradresse ist kein `name@domain.tld`. Eine Adresse pro Eintrag, nicht mehrere durch Komma getrennt. |
| `… is not a valid target` | Ziel nicht erlaubt. `INBOX`, `Archive`, `Spam`, `Trash` oder eigenen Ordner nutzen. |
| `the server does not support IMAP MOVE` / `UIDPLUS` | Die Gegenstelle kann das nicht. Bei der Bridge nicht erwartet, bitte melden. |
| `IMAP operation timed out … check before retrying` | Bridge hing, etwa während einer Synchronisation. Prüfen, ob die Aktion durchging, dann erneut. |
| Monitor zeigt „kein Server – warte …“ | Claude hat den Server noch nicht gestartet, oder Claude und dein Terminal nutzen ein anderes `XDG_RUNTIME_DIR`/`TMPDIR`. Der erwartete Socket-Pfad steht im Monitor. Abhilfe: `monitor_socket` in der Config und `mail-mcp-rs monitor --socket <pfad>`. |
| Monitor zeigt „Socket-Verzeichnis nicht vertrauenswürdig“ | Das Verzeichnis gehört nicht dir oder ist für andere offen. Verzeichnis prüfen und löschen. Danach legt der Server es beim nächsten Start neu an. |
| Monitor meldet sich nicht, obwohl Claude läuft | `monitor = false` in der Config, oder ein anderer Server hält den Monitor. Der zweite übernimmt, sobald der erste endet. |
| `mail-mcp-rs monitor needs a terminal` | Ausgabe ist umgeleitet (z. B. `| less`). Den Monitor direkt im Terminal starten. |

Mehr Details liefern die Logs des Servers. Sie gehen auf stderr, die Stufe stellst du über
`RUST_LOG` ein, z. B. `RUST_LOG=debug` als zusätzliche Umgebungsvariable in der
Claude-Konfiguration. Wo der Client diese Ausgabe ablegt, hängt vom Client ab. Claude Desktop
schreibt sie in seine MCP-Logdateien. Am einfachsten siehst du Verbindungsfehler im Monitor.

## Checkliste für den ersten Einsatz

Diese Annahmen über die Bridge stammen aus Dokumentation und Erfahrung, nicht aus einem Test
gegen eine echte Bridge. Prüfe sie einmal mit einer Test-Mail und Probeläufen:

- [ ] `list_mailboxes` zeigt `INBOX`, `Archive`, `Trash`, `Drafts`, `Labels/…`, `Folders/…`
- [ ] Im Monitor steht `MOVE ✓` und `UIDPLUS ✓`
- [ ] Label setzen: Die Mail bleibt in der Inbox und hat in Proton das Label
- [ ] Label entfernen: Nur das Label verschwindet, die Mail bleibt erhalten
- [ ] Archivieren und Papierkorb funktionieren und sind in Proton sichtbar
- [ ] Ein Entwurf erscheint in Proton unter Entwürfe, mit richtigem Empfänger und im Thread
- [ ] Suche mit Umlauten (z. B. Betreff „Grüße“) findet Treffer
- [ ] Verschieben aus einem `Labels/…`-Ordner heraus verhält sich wie erwartet
- [ ] Ordnernamen mit Umlauten oder `&` werden korrekt angezeigt

## Anhang: Alle Tools

| Tool | Parameter (Auswahl) | Wirkung |
|---|---|---|
| `list_mailboxes` | – | Ordner und Labels mit Anzahl und ungelesenen Mails |
| `search_messages` | `mailbox`, `from`, `to`, `subject`, `text`, `since`, `before` (JJJJ-MM-TT), `unread`, `flagged`, `limit` | Neueste zuerst; liefert `uidvalidity` |
| `get_message` | `mailbox`, `uid` | Volltext (HTML wird zu Text), Anhänge als Liste |
| `add_label` | `mailbox`, `uids`, `label` | Label hinzufügen |
| `remove_label` | `label`, `uids` (aus `Labels/<label>`), optional `source_mailbox` (Ordner, aus dem die `uids` stammen) | Label entfernen, Mail bleibt |
| `move_messages` | `mailbox`, `uids`, `target` | Nach `INBOX`/`Archive`/`Spam`/`Trash`/eigenen Ordner |
| `archive_messages` | `mailbox`, `uids` | Nach `Archive` |
| `trash_messages` | `mailbox`, `uids` | Nach `Trash` (wiederherstellbar) |
| `set_flags` | `mailbox`, `uids`, `read`, `starred` | Gelesen/ungelesen, Stern |
| `create_label` | `name` | Neues Label |
| `create_folder` | `name` | Neuer Ordner unter `Folders/` |
| `create_draft` | `to`, `cc` (`name@domain.tld` oder `Name <name@domain.tld>`), `subject`, `body`, `reply_to` (`mailbox`, `uid`) | Entwurf in `Drafts`, optional als Antwort |

Alle verändernden Tools außer `create_*` haben zusätzlich `dry_run` (nur anzeigen, was passieren
würde) und `uidvalidity` (Schutz vor veralteten Nummern).
