# Einrichtungsassistent (`mail-mcp-rs setup` / `check`) – Design

Stand: 2026-12-19, vom Nutzer freigegeben („Passt“).

## Absicht

Die Einrichtung kostet heute sieben Handgriffe: Rust bauen, Zugangsdaten nachsehen, Zertifikat
per `openssl` exportieren, Config von Hand schreiben, „testen“ (prüft nur die Lesbarkeit der
Config), in Claude eintragen, Passwort dort im Klartext ablegen. Fehler bei Zertifikat oder
Passwort fallen erst beim ersten Tool-Aufruf aus Claude heraus auf. Ziel: ein Befehl, der die
fehleranfälligen Schritte 3–6 übernimmt und Fehler **sofort und verständlich** meldet.

Zielgruppe: der Nutzer selbst auf seinem eigenen Rechner (Frage nach weiteren Nutzern blieb
offen; fertige Binaries sind deshalb kein Teil dieses Designs).

## Ziele

- `mail-mcp-rs setup`: interaktiv
  1. Bridge suchen (Standard `127.0.0.1:1143`, STARTTLS); schlägt das fehl, Port und
     TLS-Modus abfragen.
  2. Zertifikat der Bridge abholen, SHA-256-Fingerabdruck anzeigen, als PEM speichern
     (`<config-dir>/bridge.pem`).
  3. Benutzername und Bridge-Passwort abfragen (Passwort ohne Echo).
  4. **Echte Anmeldung** mit gepinntem Zertifikat, Ordner/Labels zählen. Erst bei Erfolg
     wird etwas geschrieben.
  5. Config schreiben (`<config-dir>/config.toml`); existiert sie, nachfragen und vorher eine
     Sicherung `config.toml.bak` anlegen. Passwort kommt **nicht** in die Datei.
  6. Anbieten, den Server einzutragen:
     - Claude Code: `claude mcp add --scope user proton-mail -e MAIL_MCP_PASSWORD=… -- <exe> --config <pfad>`
       aufrufen, wenn `claude` im PATH ist; sonst den Befehl ausgeben.
     - Claude Desktop (nur wenn dessen Config-Datei existiert): `mcpServers.proton-mail` in der
       JSON-Datei setzen, vorher Sicherung `….json.bak`; andere Einträge bleiben unverändert.
       Danach Hinweis „Claude Desktop neu starten“.
- `mail-mcp-rs check`: nicht interaktiv, Exitcode 0/1. Prüft der Reihe nach: Config lesbar,
  Passwort vorhanden (`MAIL_MCP_PASSWORD`), Zertifikatsdatei lesbar, aktuelles Bridge-Zertifikat
  = gepinntes (sonst: „Bridge hat ein neues Zertifikat – `mail-mcp-rs setup` erneut“),
  Anmeldung, Anzahl Ordner. Jede Zeile `✓`/`✗` mit Klartext.
- Anleitung: Abschnitte 2–4 auf den Assistenten umstellen, manueller Weg bleibt als
  Alternative. Windows-Angabe korrigieren: Server vermutlich lauffähig, Monitor nicht;
  ungetestet.

## Nicht-Ziele

- Fertige Binaries / Releases (offen, eigenes Thema).
- Passwort im Schlüsselbund des Systems (später, eigenes Thema).
- Nicht-interaktiver Setup-Modus mit Flags.
- Claude Desktop unter Linux (es gibt keinen offiziellen Client).

## Anti-Ziele

- Der Assistent schreibt nie eine Config oder Claude-Eintrag, bevor die Anmeldung geklappt hat.
- Er überschreibt nie eine bestehende Datei ohne Rückfrage und Sicherung.
- Er zerstört nie fremde Einträge in der Claude-Desktop-JSON (unlesbare JSON → abbrechen,
  nichts schreiben).
- Er schwächt die Sicherheit nicht gegenüber heute: das Zertifikat wird gepinnt wie beim
  `openssl`-Weg; `accept_invalid_certs` wird nie gesetzt.

## Einschränkungen

- Bestehende Bausteine nutzen: `Config`, `tls::client_config`, `Mail::list_mailboxes`, Hub.
- Plattformneutral für Server und Assistent (kein `libc` im Assistenten; versteckte Eingabe über
  `crossterm`, das schon Abhängigkeit ist). Nur der Monitor bleibt Unix.
- Neue Abhängigkeiten nur, wo nötig: `ring` direkt (steckt schon im Lockfile) für SHA-256;
  Base64 für PEM wird klein selbst geschrieben, mit Testvektoren.
- Zertifikat-Abholung ist Trust-on-first-use, genau wie heute mit `openssl`. Auf localhost
  vertretbar; der Fingerabdruck wird angezeigt, damit man ihn mit der Bridge vergleichen kann.
- Das Passwort steht beim Aufruf von `claude mcp add` kurz in der Prozessliste (argv). Wird in
  der Anleitung erwähnt; Alternative wäre nur der manuelle Weg.

## Ansätze

1. **Interaktiver Assistent im Binary (gewählt)**: ein Befehl, nutzt den vorhandenen
   IMAP/TLS-Code, kann die Anmeldung wirklich testen. Mehr Code im Projekt.
2. **Shell-Skript** (`setup.sh` mit openssl, sed, claude): wenig Rust-Code, aber kein echter
   Login-Test mit dem gleichen Code wie der Server, schlecht testbar, nicht plattformneutral.
3. **Nur bessere Fehlermeldungen + `check`**: am wenigsten Aufwand, nimmt aber keinen
   Handgriff weg.

Gewählt wurde 1 (Vorschlag angenommen), weil es als einziger Ansatz Fehler sofort mit dem
echten Code findet und Handgriffe wirklich entfernt.

## Aufbau (Entscheidungen des Umsetzers, korrigierbar)

- Neues Modul `src/setup.rs` (Assistent, Claude-Eintrag) und `src/check.rs` oder beides in
  `setup.rs`.
- Ein-/Ausgabe hinter einem kleinen Trait (`Prompter`: Zeile lesen, Passwort lesen, ja/nein),
  damit der Ablauf mit vorgefertigten Antworten testbar ist.
- `tls.rs`: Funktion „Zertifikat abholen“ mit einem Verifier, der jedes Zertifikat annimmt und
  das End-Zertifikat festhält; nur für diesen einen Abruf, nie für Sitzungen.
- Der Fake-IMAP-Server aus den `imap`-Tests wird in ein gemeinsames Testmodul verschoben, damit
  `setup`/`check` dagegen testen können.
- Externe Aufrufe (`claude`) über eine austauschbare Funktion, in Tests ersetzt.
- `main.rs`: neue Unterbefehle `setup [--config <pfad>]` und `check [--config <pfad>]`.

## Dem Umsetzer überlassen

Formulierung der Ausgaben (deutsch), genaue Fehlermeldungen, Aufteilung in Dateien,
Testzuschnitt.
