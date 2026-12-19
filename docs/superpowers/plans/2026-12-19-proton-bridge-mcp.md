# Proton-Bridge-MCP-Server Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** stdio-MCP-Server, der über IMAP (STARTTLS) mit der Proton Mail Bridge spricht und Lese-, Organisations- und Entwurfs-Tools anbietet.

**Architecture:** Reine, unit-getestete Logik (`bridge`, `query`, `message`, `config`) getrennt von der IMAP-Schicht (`imap`) und der MCP-Schicht (`server`). Eine IMAP-Session hinter `tokio::sync::Mutex`, Reconnect beim nächsten Aufruf nach Fehler.

**Tech Stack:** Rust 2024, rmcp 3.16 (stdio, macros, schemars), async-imap 0.12 (tokio), tokio-rustls 0.26 (ring), mail-parser 0.11 (1.x braucht rustc 1.98), mail-builder 2, utf7-imap 0.3, toml, serde.

**Spec:** `docs/superpowers/specs/2026-12-19-proton-bridge-mcp-design.md`

## Global Constraints
- Kein SMTP, kein Versand. Entwürfe nur per APPEND nach `Drafts` mit `(\Draft \Seen)`.
- Kein EXPUNGE außer `UID EXPUNGE <uids>` in einer `Labels/…`-Mailbox (Label entfernen).
- Defaults: host `127.0.0.1`, port `1143`, STARTTLS.
- `accept_invalid_certs = true` nur erlaubt, wenn host `127.0.0.1`, `::1` oder `localhost` ist.
- Passwort nur aus Env `MAIL_MCP_PASSWORD` (Fallback: `password` in Config mit Warnung auf stderr).
- Alle Mutationen über UIDs; mutierende Tools haben `dry_run: bool` (Default false).
- Logging nur auf stderr (stdout ist der MCP-Kanal).

## Review Focus
1. Mailbox-Namen mit Umlauten (`Labels/Bücher`) → modified UTF-7 auf dem Draht, UTF-8 in Ausgaben (Task 2).
2. Suchtexte mit `"`, `\` oder Zeilenumbruch → korrekt gequotet bzw. abgelehnt, nie IMAP-Injection (Task 3).
3. Leere UID-Liste bei Mutation → klarer Fehler statt `UID STORE  …` (Task 2).
4. HTML-only-Mail → `get_message` liefert lesbaren Text (Task 4).
5. Verbindung von der Bridge getrennt (Bridge-Neustart) → nächster Aufruf verbindet neu (Task 5).

---

### Task 1: Config
**Files:** Create `src/config.rs` (Tests inline).
**Produces:** `Config { host: String, port: u16, username: String, password: Option<String>, tls: TlsMode, cert_path: Option<PathBuf>, accept_invalid_certs: bool, snippet_chars: usize (Default 200), max_results: usize (Default 50) }`, `enum TlsMode { Starttls, Tls }` (serde lowercase, Default Starttls), `Config::from_toml_str(&str) -> anyhow::Result<Config>` (validiert), `Config::load(path: Option<&Path>) -> anyhow::Result<Config>` (Default-Pfad `$XDG_CONFIG_HOME|~/.config/mail-mcp-rs/config.toml`), `Config::resolve_password(&self) -> anyhow::Result<String>`.
- [ ] Tests: `minimal_config_uses_bridge_defaults` (nur username → 127.0.0.1:1143, Starttls); `invalid_certs_rejected_for_remote_host` (host `mail.example.com` + accept_invalid_certs → Err); `invalid_certs_allowed_for_localhost`.
- [ ] Implementieren, `cargo test config` grün, commit.

### Task 2: Bridge-Semantik + UID-Sets
**Files:** Create `src/bridge.rs`.
**Produces:** `const INBOX="INBOX", ARCHIVE="Archive", TRASH="Trash", DRAFTS="Drafts", ALL_MAIL="All Mail", LABEL_PREFIX="Labels/", FOLDER_PREFIX="Folders/"`; `enum MailboxKind { System, Folder, Label }`; `classify(name:&str)->MailboxKind`; `label_mailbox(label:&str)->anyhow::Result<String>` (akzeptiert `X` oder `Labels/X`, lehnt leer und `/` im Labelnamen ab); `folder_mailbox(folder:&str)->anyhow::Result<String>` (Systemordner unverändert, sonst `Folders/` voranstellen, falls nicht vorhanden); `encode_mailbox(&str)->String` / `decode_mailbox(&str)->String` (modified UTF-7); `uid_set(&[u32])->anyhow::Result<String>` (sortiert, dedupliziert, Bereiche komprimiert).
- [ ] Tests: `uid_set(&[5,1,2,3,9,9])=="1:3,5,9"`; `uid_set(&[])` → Err; `label_mailbox("Rechnungen")=="Labels/Rechnungen"`; `label_mailbox("Labels/X")=="Labels/X"`; `label_mailbox("a/b")` Err; `folder_mailbox("Archive")=="Archive"`; `folder_mailbox("Projekte")=="Folders/Projekte"`; `encode_mailbox("Labels/Bücher")=="Labels/B&APw-cher"` und Roundtrip; `classify("Labels/X")==Label`.
- [ ] Implementieren, Tests grün, commit.

### Task 3: Suchanfragen
**Files:** Create `src/query.rs`.
**Produces:** `struct SearchCriteria { from, to, subject, text: Option<String>, since, before: Option<String> /* YYYY-MM-DD */, unread, flagged: Option<bool> }` (Deserialize + JsonSchema); `to_imap_search(&SearchCriteria)->anyhow::Result<String>`.
- [ ] Tests: leer → `"ALL"`; `{from:"bob", unread:true}` → `FROM "bob" UNSEEN`; `since:"2026-03-05"` → `SINCE 05-Mar-2026`; `subject:"a\"b\\c"` → `SUBJECT "a\"b\\c"`; Text mit `\n` → Err; ungültiges Datum → Err; `unread:false` → `SEEN`, `flagged:true` → `FLAGGED`.
- [ ] Implementieren, Tests grün, commit.

### Task 4: Nachrichten parsen & Entwürfe bauen
**Files:** Create `src/message.rs`.
**Produces:** `struct MessageSummary { uid:u32, mailbox:String, date:Option<String>, from:String, to:String, subject:String, flags:Vec<String>, snippet:Option<String> }` (Serialize); `summarize(uid,mailbox,&[u8] raw_header_or_full, flags:Vec<String>, snippet_chars:usize)->MessageSummary`; `struct FullMessage { summary fields…, cc, message_id:Option<String>, body:String, attachments:Vec<AttachmentInfo{name,content_type,size}> }`; `parse_full(uid,mailbox,&[u8],flags)->FullMessage` (Body: `body_text(0)`, mail-parser wandelt HTML in Text); `struct DraftRequest { to:Vec<String>, cc:Vec<String>, subject:String, body:String }`; `build_draft(from:&str, &DraftRequest, reply_to:Option<&[u8]>)->anyhow::Result<Vec<u8>>` (bei Antwort: `In-Reply-To`, `References`, Betreff `Re: ` falls nicht vorhanden).
- [ ] Tests: `summarize` aus Fixture-Mail (From/Subject/Date/Snippet gekürzt auf N Zeichen); `parse_full` einer HTML-only-Mail enthält Text ohne `<p>`; Anhang wird gelistet; `build_draft` Antwort setzt `In-Reply-To: <id@x>` und `Subject: Re: Hallo`, kein doppeltes `Re:`.
- [ ] Implementieren, Tests grün, commit.

### Task 5: IMAP-Client
**Files:** Create `src/imap.rs`.
**Consumes:** Config, bridge, query, message.
**Produces:** `struct Mail { cfg: Config, session: tokio::sync::Mutex<Option<Session>> }` mit `async fn`s: `list_mailboxes()->Vec<MailboxInfo{name,kind,total,unread}>`, `search(mailbox,&SearchCriteria,limit)->Vec<MessageSummary>` (neueste zuerst, FETCH `(UID FLAGS BODY.PEEK[HEADER] BODY.PEEK[TEXT]<0.2048>)`), `get_message(mailbox,uid)->FullMessage` (`BODY.PEEK[]`, setzt nicht gelesen), `copy(mailbox,uids,target)`, `move_(mailbox,uids,target)`, `remove_from_label(label_mailbox,uids)` (STORE +FLAGS \Deleted, UID EXPUNGE), `store_flags(mailbox,uids,add:&[&str],remove:&[&str])`, `create_mailbox(name)`, `append_draft(bytes)`, `summaries(mailbox,uids)` (für dry_run). Jede Operation: `with_session(|s| …)`; bei IO-/Verbindungsfehler Session verwerfen, einmal neu verbinden und wiederholen.
- TLS: rustls `ClientConfig` mit RootStore aus `cert_path`, oder bei `accept_invalid_certs` ein Verifier, der alles akzeptiert (nur localhost, siehe Config).
- [ ] Kompiliert; Test mit Fake-Server (tokio `TcpListener`, Klartext, nur Greeting+LOGIN+LIST) ist optional – ohne Bridge nicht end-to-end testbar, dokumentiert in README.
- [ ] commit.

### Task 6: MCP-Server, main, README
**Files:** Create `src/server.rs`, Modify `src/main.rs`, `README.md`, `config.example.toml`.
**Produces:** Tools gemäß Spec-Tabelle: `list_mailboxes`, `search_messages`, `get_message`, `add_label`, `remove_label`, `move_messages`, `archive_messages`, `trash_messages`, `set_flags`, `create_label`, `create_folder`, `create_draft`. Rückgabe: JSON-Text, Fehler als Tool-Fehler-String. `main`: `--config <path>`, tracing auf stderr, `MailServer::new(cfg).serve(stdio())`.
- [ ] Test: `tools_are_registered` – `MailServer::tool_router().list_all()` enthält alle 12 Namen.
- [ ] README: Bridge-Setup, Zertifikat exportieren, Claude-Desktop-/Claude-Code-Config, Datenschutzhinweis, ungeprüfte Annahmen als Checkliste.
- [ ] `cargo test`, `cargo clippy`, commit, push.
