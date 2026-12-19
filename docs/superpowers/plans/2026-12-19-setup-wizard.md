# Einrichtungsassistent Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `mail-mcp-rs setup` (interaktiv: Bridge finden, Zertifikat pinnen, Login testen, Config schreiben, in Claude eintragen) und `mail-mcp-rs check` (Diagnose, Exitcode 0/1).

**Architecture:** Neues Modul `src/setup.rs` mit einem testbaren Ablauf hinter zwei Traits (`Prompter` für Ein-/Ausgabe, `Integrations` für Claude-Aufrufe und Pfade); `src/check.rs` für die Diagnose. TLS-Hilfen (Zertifikat abholen, PEM, Fingerabdruck) in `src/tls.rs`. Der Fake-IMAP-Server aus den `imap`-Tests wird nach `src/testutil.rs` verschoben und von allen Tests genutzt.

**Tech Stack:** Rust 2024, tokio, tokio-rustls (ring), async-imap, crossterm (versteckte Eingabe), serde_json, toml, `ring` 0.17 direkt (SHA-256).

**Spec:** `docs/superpowers/specs/2026-12-19-setup-wizard-design.md`

## Global Constraints

- Nichts schreiben, bevor die Anmeldung geklappt hat.
- Bestehende Dateien nie ohne Rückfrage überschreiben; vorher Sicherung `<datei>.bak`.
- Claude-Desktop-JSON: fremde Einträge bleiben; unlesbare JSON → abbrechen, nichts schreiben.
- `accept_invalid_certs` wird vom Assistenten nie gesetzt; Passwort nie in `config.toml`.
- Passwort nie auf stdout/stderr ausgeben (auch nicht im Ersatzbefehl – dort `<bridge-passwort>`).
- Assistent und `check` plattformneutral: kein `libc`, kein `cfg(unix)` nötig.
- Servername in Claude: `proton-mail`. Zertifikat: `<config-dir>/bridge.pem`.
- Ausgaben auf Deutsch, auf stderr (stdout bleibt frei).
- CI-Gates: `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`.

## Review Focus

1. Bridge läuft nicht → verständliche Meldung („läuft die Bridge?“), keine Datei geschrieben. → Test in Task 4.
2. Falsches Passwort → Fehlermeldung, weder Config noch Zertifikat geschrieben. → Test in Task 4.
3. Config existiert, Nutzer lehnt Überschreiben ab → Datei unverändert, Abbruch ohne Fehlerpanik. → Test in Task 4.
4. Claude-Desktop-JSON kaputt oder kein Objekt → Abbruch, Datei byte-gleich. → Test in Task 5.
5. Bridge hat neues Zertifikat → `check` sagt genau das und nennt `mail-mcp-rs setup`. → Test in Task 3.

---

### Task 1: Gemeinsamer Fake-IMAP-Server

**Files:**
- Create: `src/testutil.rs`
- Modify: `src/main.rs` (`#[cfg(test)] mod testutil;`), `src/imap.rs` (Testmodul nutzt testutil)

**Interfaces:**
- Produces (alles `pub(crate)`, nur `cfg(test)`): `struct Fake { port: u16, cert_pem: String, log: Arc<StdMutex<Vec<String>>> }`, `struct Opts { drop_first_after, hang_first_on }`, `async fn fake_server(Option<usize>) -> Fake`, `async fn fake_server_with(Opts) -> Fake`, `const HEADER: &str`, `fn test_config(fake: &Fake, pem: &str, dir: &Path) -> Config` (bisheriger Inhalt von `mail_for` ohne `Mail`), `mod tempdir { struct Dir }`. Neu: `Opts.reject_login: bool` – LOGIN antwortet `NO [AUTHENTICATIONFAILED] invalid`.
- `mail_for` bleibt im `imap`-Testmodul und baut auf `test_config` auf.

- [ ] **Step 1:** Code verschieben, `imap`-Tests auf `use crate::testutil::*` umstellen; `reject_login` ergänzen.
- [ ] **Step 2:** `cargo test --locked` → alle 88 Tests grün (reiner Umbau, Anzahl unverändert).
- [ ] **Step 3:** Commit „Move fake IMAP server to testutil“.

### Task 2: TLS-Hilfen

**Files:**
- Modify: `Cargo.toml` (`ring = "0.17"`), `src/tls.rs`

**Interfaces:**
- Produces:
  - `pub fn to_pem(der: &[u8]) -> String` – `-----BEGIN CERTIFICATE-----`, Base64 in 64er-Zeilen, `-----END CERTIFICATE-----\n`. Base64 selbst geschrieben (Standardalphabet, `=`-Padding).
  - `pub fn fingerprint(der: &[u8]) -> String` – SHA-256 (`ring::digest`), Großbuchstaben-Hex, mit `:` getrennt (95 Zeichen).
  - `pub async fn fetch_server_cert(host: &str, port: u16, mode: TlsMode, timeout: Duration) -> anyhow::Result<CertificateDer<'static>>` – TCP, bei STARTTLS Greeting lesen, `a1 STARTTLS\r\n`, `a1 OK` erwarten, dann Handshake mit einem `CaptureVerifier`, der jedes End-Zertifikat annimmt und speichert, Handshake-Signaturen aber prüft (wie `PinnedVerifier`). Nur für diesen Abruf. Fehler beim Verbinden: „cannot connect to {host}:{port} – is Proton Mail Bridge running?“. Gesamter Abruf unter `timeout`.

- [ ] **Step 1: Tests schreiben** in `tls::tests`:
  - `pem_round_trips`: `load_pem_certs(to_pem(der).as_bytes())[0] == der` für das rcgen-Zertifikat; Base64-Vektoren: `"M"→"TQ=="`, `"Ma"→"TWE="`, `"Man"→"TWFu"` (über eine private `fn base64(&[u8]) -> String`).
  - `fingerprint_format`: `fingerprint(b"abc")` beginnt mit `"BA:78:16:BF"`, Länge 95.
  - `fetches_cert_over_starttls` (tokio): gegen `fake_server(None)`; Ergebnis == DER aus `fake.cert_pem`.
  - `fetch_reports_missing_bridge`: Port 1 → Fehlertext enthält „Bridge running“.
- [ ] **Step 2:** `cargo test --locked tls::` → FAIL (Funktionen fehlen).
- [ ] **Step 3:** Implementieren.
- [ ] **Step 4:** `cargo test --locked` → grün; `cargo clippy --all-targets --locked -- -D warnings` sauber.
- [ ] **Step 5:** Commit „Add TLS helpers for setup“.

### Task 3: `mail-mcp-rs check`

**Files:**
- Create: `src/check.rs`
- Modify: `src/config.rs`, `src/main.rs`

**Interfaces:**
- Consumes: `tls::fetch_server_cert`, `tls::load_pem_certs`, `imap::Mail::list_mailboxes`, `monitor::Hub::new`.
- Produces:
  - `Config::resolve_password_from(&self, env: Option<String>) -> anyhow::Result<String>`; `resolve_password` ruft sie mit `std::env::var(PASSWORD_ENV).ok()` auf.
  - `pub async fn run_check(path: Option<&Path>, env_password: Option<String>, out: &mut dyn Write) -> bool` – schreibt je Prüfung eine Zeile `✓ …`/`✗ …`, bricht nach dem ersten `✗` ab, gibt `true` nur wenn alles `✓`. Reihenfolge: Config, Passwort, Zertifikatsdatei (bei `accept_invalid_certs`: Zeile `! Zertifikat wird nicht geprüft (accept_invalid_certs)`, zählt nicht als Fehler), Bridge-Zertifikat == gepinntes, Anmeldung + „{n} Ordner/Labels“.
  - Text bei Zertifikatswechsel enthält „neues Zertifikat“ und „mail-mcp-rs setup“.
  - `Command::Check(Option<PathBuf>)`, Aufruf `mail-mcp-rs check [--config <pfad>]`; Exitcode 1 bei `false`. USAGE ergänzen.

- [ ] **Step 1: Tests** in `check::tests` (gegen Fake, Config via `testutil::test_config` in Tempdir geschrieben):
  - `all_good`: → `true`, Ausgabe enthält `✓` und „3 Ordner/Labels“.
  - `missing_password`: `env_password = None`, keine `password` in Config → `false`, Zeile `✗` erwähnt `MAIL_MCP_PASSWORD`.
  - `changed_bridge_cert`: `cert_path` zeigt auf ein anderes rcgen-Zertifikat → `false`, enthält „neues Zertifikat“ und „mail-mcp-rs setup“; Fake-Log enthält kein `LOGIN`.
  - `wrong_password`: Fake mit `reject_login` → `false`, enthält „Bridge password“.
  - `main.rs`: `parse(&["check","--config","/x.toml"])` → `Command::Check(Some(..))`.
- [ ] **Step 2:** → FAIL.
- [ ] **Step 3:** Implementieren.
- [ ] **Step 4:** Alle Gates grün.
- [ ] **Step 5:** Commit „Add check command“.

### Task 4: Setup-Ablauf (ohne Claude-Eintrag)

**Files:**
- Create: `src/setup.rs`
- Modify: `src/main.rs` (`mod setup;`)

**Interfaces:**
- Produces:
  ```rust
  pub trait Prompter {
      fn say(&mut self, msg: &str);
      fn line(&mut self, question: &str, default: Option<&str>) -> anyhow::Result<String>;
      fn secret(&mut self, question: &str) -> anyhow::Result<String>;
      fn confirm(&mut self, question: &str, default: bool) -> anyhow::Result<bool>;
  }
  pub struct SetupPaths { pub config: PathBuf, pub cert: PathBuf }
  impl SetupPaths { pub fn for_config(config: PathBuf) -> Self } // cert = Geschwister bridge.pem
  pub struct Answers { pub host: String, pub port: u16, pub tls: TlsMode, pub username: String, pub password: String }
  pub fn render_config(a: &Answers, cert: &Path) -> String  // via toml::Table; Schlüssel username, host, port, tls ("starttls"/"tls"), cert_path
  pub fn write_with_backup(path: &Path, content: &str) -> anyhow::Result<Option<PathBuf>> // legt Elternverzeichnis an; vorhandene Datei → <name>.bak
  pub async fn run_setup(p: &mut dyn Prompter, paths: &SetupPaths, default_port: u16) -> anyhow::Result<Option<Answers>>
  ```
  `main` ruft mit `default_port = 1143`; Tests mit `1`, damit der erste Versuch scheitert und die Antworten den Fake-Port liefern. Rückgabe `Some(answers)` nach dem Schreiben der Config, `None` bei Abbruch durch den Nutzer. Task 5 ergänzt den Parameter `integ`.
- Ablauf: (1) existiert `paths.config` → `confirm("… überschreiben?", false)`, nein → `None`. (2) `fetch_server_cert("127.0.0.1", default_port, Starttls)`; Fehler → Meldung, `line("Port", Some("1143"))`, `line("Verbindung starttls/tls", Some("starttls"))`, ein zweiter Versuch, Fehler → `Err`. (3) Fingerabdruck ausgeben. (4) `line("Benutzername (aus der Bridge-App)", None)`, `secret("Bridge-Passwort")`. (5) Zertifikat in eine temporäre Datei neben `paths.cert` schreiben, Login über `Mail::list_mailboxes` mit `cert_path` = temporäre Datei; Fehler → temporäre Datei löschen, `Err`. (6) temporäre Datei nach `paths.cert` (mit Sicherung), Config mit `write_with_backup`, Ausgabe „Anmeldung ok – n Ordner/Labels“.
- Test-Prompter `Scripted { answers: VecDeque<String>, out: Vec<String> }` in `setup::tests` (`secret` und `line` nehmen die nächste Antwort, `confirm` wertet „j“/„n“ aus).

- [ ] **Step 1: Tests** (`setup::tests`, Fake + Tempdir):
  - `render_config_parses_back`: `Config::from_toml_str(&render_config(..))` liefert gleiche Werte, `password` ist `None`, `accept_invalid_certs == false`.
  - `write_with_backup_keeps_old`: zweite Schreibung → `.bak` hat alten Inhalt.
  - `happy_path_writes_config_and_cert`: Default-Port 1 (schlägt fehl) → Antworten Fake-Port, „starttls“, „me@proton.me“, „pw“ → Config und `bridge.pem` existieren, `check`-tauglich (`Config::load` ok, `cert_path` == `paths.cert`); keine Ausgabezeile enthält „pw“ als ganzes Wort nach „Passwort“.
  - `bridge_missing_writes_nothing` (Review 1): beide Versuche Port 1 → `Err` mit „Bridge running“; Verzeichnis leer.
  - `wrong_password_writes_nothing` (Review 2): Fake `reject_login` → `Err`; weder `config.toml` noch `bridge.pem` noch temporäre Datei vorhanden.
  - `existing_config_declined_is_untouched` (Review 3): vorhandene Config, Antwort „n“ → `Ok(None)`, Inhalt byte-gleich, Fake-Log leer.
- [ ] **Step 2:** → FAIL.
- [ ] **Step 3:** Implementieren.
- [ ] **Step 4:** Gates grün.
- [ ] **Step 5:** Commit „Add setup flow“.

### Task 5: In Claude eintragen, Terminal-Prompter, Befehl `setup`

**Files:**
- Modify: `src/setup.rs`, `src/main.rs`

**Interfaces:**
- Produces:
  ```rust
  pub trait Integrations {
      fn exe(&self) -> PathBuf;                        // std::env::current_exe
      fn claude_code_available(&self) -> bool;         // `claude --version` läuft
      fn claude_mcp_add(&self, args: &[String]) -> anyhow::Result<()>; // `claude` mit args; Fehler enthält stderr
      fn desktop_config(&self) -> Option<PathBuf>;     // nur wenn Datei existiert: macOS ~/Library/Application Support/Claude/claude_desktop_config.json, Windows %APPDATA%\Claude\claude_desktop_config.json
  }
  pub struct System; impl Integrations for System
  pub fn claude_code_args(exe: &Path, config: &Path, password: &str) -> Vec<String>
      // ["mcp","add","--scope","user","proton-mail","-e","MAIL_MCP_PASSWORD=<pw>","--",exe,"--config",config]
  pub fn merge_desktop_config(existing: &str, exe: &Path, config: &Path, password: &str) -> anyhow::Result<String>
      // leerer Text → {}; kein JSON-Objekt / kein Objekt unter mcpServers → Err; setzt mcpServers["proton-mail"] = {command, args:["--config",config], env:{MAIL_MCP_PASSWORD}}; Ausgabe pretty
  pub struct Terminal; impl Prompter for Terminal // stderr-Ausgabe, stdin-Zeilen; secret über crossterm Raw-Mode (Enter beendet, Backspace löscht, Strg+C → Err "abgebrochen"), Raw-Mode immer zurücksetzen
  ```
- Signatur wird `run_setup(p: &mut dyn Prompter, paths: &SetupPaths, default_port: u16, integ: &dyn Integrations)`; `run_setup` hängt an: Claude Code verfügbar → `confirm("In Claude Code eintragen?", true)` → `claude_mcp_add`; Fehler → Hinweis + Ersatzbefehl mit `<bridge-passwort>`. Nicht verfügbar → Ersatzbefehl ausgeben. `desktop_config()` → `confirm("In Claude Desktop eintragen?", true)` → merge, `write_with_backup`, Hinweis „Claude Desktop neu starten“. Schlussatz: „Prüfen mit: mail-mcp-rs check“.
- `Command::Setup(Option<PathBuf>)`; stdin kein Terminal → Fehler „setup is interactive – run it in a terminal“. USAGE ergänzen.

- [ ] **Step 1: Tests:**
  - `claude_args_exact`: Vektor wie oben.
  - `merge_keeps_other_servers`: `{"mcpServers":{"x":{"command":"y"}},"theme":"dark"}` → `x` und `theme` erhalten, `proton-mail.env.MAIL_MCP_PASSWORD == "pw"`.
  - `merge_rejects_garbage` (Review 4): `"{kaputt"` und `"[1]"` → `Err`; im Ablauftest mit Fake-`Integrations` bleibt die Datei byte-gleich, keine `.bak`.
  - `setup_registers_in_claude_code`: Fake-`Integrations` (`available = true`) zeichnet Args auf; nach Happy Path genau ein Aufruf mit `claude_code_args(..)`.
  - `failed_registration_prints_placeholder`: `claude_mcp_add` → `Err("already exists")`; `Ok(Some(_))`, Ausgabe enthält „<bridge-passwort>“ und nicht das Passwort.
  - `main.rs`: `parse(&["setup"])` → `Command::Setup(None)`.
- [ ] **Step 2:** → FAIL.
- [ ] **Step 3:** Implementieren.
- [ ] **Step 4:** Gates grün; manuell im Pseudo-Terminal (`script`) gegen den Fake bzw. Port 1: Passwort-Echo bleibt aus, Strg+C setzt das Terminal zurück.
- [ ] **Step 5:** Commit „Register in Claude from setup“.

### Task 6: Dokumentation

**Files:**
- Modify: `docs/ANLEITUNG.md`, `README.md`

- [ ] **Step 1:** ANLEITUNG Abschnitt 3/4: „Schnellweg: `mail-mcp-rs setup`“ zuerst (Ablauf, Beispielausgabe, Hinweis Trust-on-first-use + Fingerabdruck vergleichen, Passwort kurz in der Prozessliste bei `claude mcp add`), manueller Weg als „Von Hand“ darunter; `check` in 3.4 und Fehlerbehebung (Zertifikatswechsel → `setup` erneut). Voraussetzungen: OpenSSL nur noch für den Handweg.
- [ ] **Step 2:** Windows korrigieren: Server vermutlich lauffähig, Monitor nicht; ungetestet. README-Schnellstart auf `setup` umstellen.
- [ ] **Step 3:** Commit „Document setup and check“.
