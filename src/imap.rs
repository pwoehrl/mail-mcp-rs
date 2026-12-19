//! IMAP access to the Proton Mail Bridge.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::{Context, anyhow, bail};
use async_imap::types::{Fetch, Flag, NameAttribute};
use futures::TryStreamExt;
use serde::Serialize;
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;

use crate::bridge::{self, MailboxKind};
use crate::config::{Config, TlsMode};
use crate::message::{self, FullMessage, MessageSummary};
use crate::monitor::{ConnState, Hub, tap::Tap};
use crate::query::{self, SearchCriteria};
use crate::tls;

type Session = async_imap::Session<Tap<TlsStream<TcpStream>>>;

const SUMMARY_FETCH: &str = "(UID FLAGS BODY.PEEK[HEADER] BODY.PEEK[TEXT]<0.4096>)";
const HEADER_FETCH: &str = "(UID FLAGS BODY.PEEK[HEADER])";

#[derive(Debug, Clone, Serialize)]
pub struct MailboxInfo {
    pub name: String,
    pub kind: MailboxKind,
    pub total: Option<u32>,
    pub unread: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchResult {
    pub mailbox: String,
    /// Pass this back with UIDs to mutating tools; it changes when the
    /// Bridge renumbers the mailbox.
    pub uidvalidity: Option<u32>,
    /// Number of messages matching, before `limit`.
    pub total_matches: usize,
    pub messages: Vec<MessageSummary>,
}

struct Conn {
    session: Session,
    has_move: bool,
    has_uidplus: bool,
}

pub struct Mail {
    cfg: Config,
    password: String,
    conn: Mutex<Option<Conn>>,
    hub: Arc<Hub>,
    /// Decoded name → name as the server sent it in LIST. Lets names the
    /// server did not encode as strict modified UTF-7 (e.g. a raw `&`)
    /// round-trip unchanged.
    wire_names: StdMutex<HashMap<String, String>>,
}

fn flag_str(f: &Flag<'_>) -> String {
    match f {
        Flag::Seen => "\\Seen".into(),
        Flag::Answered => "\\Answered".into(),
        Flag::Flagged => "\\Flagged".into(),
        Flag::Deleted => "\\Deleted".into(),
        Flag::Draft => "\\Draft".into(),
        Flag::Recent => "\\Recent".into(),
        Flag::MayCreate => "\\*".into(),
        Flag::Custom(c) => c.to_string(),
    }
}

fn is_connection_error(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        matches!(
            c.downcast_ref::<async_imap::error::Error>(),
            Some(async_imap::error::Error::Io(_) | async_imap::error::Error::ConnectionLost)
        ) || c.downcast_ref::<std::io::Error>().is_some()
    })
}

impl Mail {
    pub fn new(cfg: Config, password: String, hub: Arc<Hub>) -> Self {
        hub.update_status(|s| {
            s.host = cfg.host.clone();
            s.port = cfg.port;
            s.tls = match cfg.tls {
                TlsMode::Starttls => "STARTTLS".into(),
                TlsMode::Tls => "TLS".into(),
            };
            s.pinned = cfg.cert_path.is_some();
            s.account = cfg.username.clone();
        });
        Self {
            cfg,
            password,
            conn: Mutex::new(None),
            hub,
            wire_names: StdMutex::new(HashMap::new()),
        }
    }

    pub fn hub(&self) -> &Arc<Hub> {
        &self.hub
    }

    fn mark_disconnected(&self, why: &str) {
        self.hub.update_status(|s| {
            s.state = ConnState::Disconnected;
            s.last_error = Some(why.to_string());
        });
        self.hub.log("warn", why);
    }

    /// The name to send for `name`: as last listed by the server, else
    /// encoded as modified UTF-7.
    fn wire_name(&self, name: &str) -> String {
        self.wire_names
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .unwrap_or_else(|| bridge::encode_mailbox(name))
    }

    pub fn username(&self) -> &str {
        &self.cfg.username
    }

    pub fn max_results(&self) -> usize {
        self.cfg.max_results
    }

    async fn connect(&self) -> anyhow::Result<Conn> {
        let cfg = &self.cfg;
        let tls_cfg = Arc::new(tls::client_config(cfg)?);
        let connector = TlsConnector::from(tls_cfg);
        let server_name = ServerName::try_from(cfg.host.trim_matches(['[', ']']).to_string())
            .with_context(|| format!("invalid host {:?}", cfg.host))?;
        let tcp = TcpStream::connect((cfg.host.trim_matches(['[', ']']), cfg.port))
            .await
            .with_context(|| {
                format!(
                    "cannot connect to {}:{} – is Proton Mail Bridge running?",
                    cfg.host, cfg.port
                )
            })?;

        let client = match cfg.tls {
            TlsMode::Starttls => {
                let mut plain = async_imap::Client::new(tcp);
                plain
                    .read_response()
                    .await?
                    .context("server sent no greeting")?;
                plain
                    .run_command_and_check_ok("STARTTLS", None)
                    .await
                    .context("STARTTLS failed")?;
                let tcp = plain.into_inner();
                let tls = connector
                    .connect(server_name, tcp)
                    .await
                    .context("TLS handshake failed")?;
                async_imap::Client::new(Tap::new(tls, self.hub.clone()))
            }
            TlsMode::Tls => {
                let tls = connector
                    .connect(server_name, tcp)
                    .await
                    .context("TLS handshake failed")?;
                let mut c = async_imap::Client::new(Tap::new(tls, self.hub.clone()));
                c.read_response()
                    .await?
                    .context("server sent no greeting")?;
                c
            }
        };

        let mut session = client
            .login(&cfg.username, &self.password)
            .await
            .map_err(|(e, _)| anyhow!(e))
            .context("IMAP login failed – use the Bridge password, not your Proton password")?;
        let caps = session.capabilities().await?;
        let has_move = caps.has_str("MOVE");
        let has_uidplus = caps.has_str("UIDPLUS");
        tracing::info!(
            has_move,
            has_uidplus,
            "connected to {}:{}",
            cfg.host,
            cfg.port
        );
        Ok(Conn {
            session,
            has_move,
            has_uidplus,
        })
    }

    /// Runs `f` on a live connection. An existing connection is checked with
    /// NOOP first and replaced if the Bridge dropped it. `f` itself is never
    /// retried, so a mutation is applied at most once.
    async fn with_conn<T>(
        &self,
        f: impl AsyncFnOnce(&mut Conn) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        use tokio::time::timeout;
        let short = std::time::Duration::from_secs(self.cfg.timeout_secs);
        let long = short * 4;
        let mut guard = self.conn.lock().await;
        if let Some(c) = guard.as_mut() {
            let alive = matches!(timeout(short, c.session.noop()).await, Ok(Ok(())));
            if !alive {
                tracing::warn!("IMAP connection lost, reconnecting");
                self.mark_disconnected("connection to the Bridge lost, reconnecting");
                *guard = None;
            }
        }
        if guard.is_none() {
            self.hub.update_status(|s| s.state = ConnState::Connecting);
            let conn = match timeout(short, self.connect()).await {
                Ok(Ok(c)) => c,
                Ok(Err(e)) => {
                    let msg = format!("{e:#}");
                    self.hub.update_status(|s| {
                        s.state = ConnState::Error;
                        s.last_error = Some(msg.clone());
                    });
                    self.hub.log("error", msg);
                    return Err(e);
                }
                Err(_) => {
                    let msg = format!(
                        "connecting to the Bridge timed out after {}s",
                        short.as_secs()
                    );
                    self.hub.log("error", msg.clone());
                    self.hub.update_status(|s| {
                        s.state = ConnState::Error;
                        s.last_error = Some(msg.clone());
                    });
                    bail!(msg);
                }
            };
            let (has_move, has_uidplus) = (conn.has_move, conn.has_uidplus);
            self.hub.update_status(|s| {
                if s.since.is_some() {
                    s.reconnects += 1;
                }
                s.state = ConnState::Connected;
                s.since = Some(crate::monitor::now());
                s.has_move = has_move;
                s.has_uidplus = has_uidplus;
                s.last_error = None;
            });
            *guard = Some(conn);
        }
        let conn = guard.as_mut().expect("connection present");
        let result = match timeout(long, f(conn)).await {
            Ok(r) => r,
            Err(_) => {
                *guard = None;
                self.mark_disconnected("IMAP operation timed out, connection dropped");
                bail!(
                    "IMAP operation timed out after {}s; a change may or may not have been applied – check before retrying",
                    long.as_secs()
                );
            }
        };
        while conn.session.unsolicited_responses.try_recv().is_ok() {}
        if let Err(e) = &result
            && is_connection_error(e)
        {
            *guard = None;
            self.mark_disconnected("connection to the Bridge lost");
        }
        result
    }

    pub async fn list_mailboxes(&self) -> anyhow::Result<Vec<MailboxInfo>> {
        self.with_conn(async |c| {
            let names: Vec<(String, bool)> = c
                .session
                .list(Some(""), Some("*"))
                .await?
                .map_ok(|n| {
                    let noselect = n
                        .attributes()
                        .iter()
                        .any(|a| matches!(a, NameAttribute::NoSelect));
                    (n.name().to_string(), noselect)
                })
                .try_collect()
                .await?;
            {
                let mut wire = self.wire_names.lock().unwrap();
                for (raw, _) in &names {
                    let name = bridge::decode_mailbox(raw);
                    if bridge::encode_mailbox(&name) != *raw {
                        wire.insert(name, raw.clone());
                    }
                }
            }
            let mut out = Vec::new();
            for (raw, noselect) in names {
                if noselect {
                    continue;
                }
                let name = bridge::decode_mailbox(&raw);
                // A STATUS error for one mailbox only blanks its counts, but
                // a dead connection must surface (and trigger a reconnect).
                let status = match c.session.status(&raw, "(MESSAGES UNSEEN)").await {
                    Ok(st) => Some(st),
                    Err(e) => {
                        let e = anyhow::Error::from(e);
                        if is_connection_error(&e) {
                            return Err(e);
                        }
                        None
                    }
                };
                out.push(MailboxInfo {
                    kind: bridge::classify(&name),
                    total: status.as_ref().map(|s| s.exists),
                    unread: status.and_then(|s| s.unseen),
                    name,
                });
            }
            Ok(out)
        })
        .await
    }

    async fn fetch_summaries(
        session: &mut Session,
        mailbox: &str,
        uid_set: &str,
        query: &str,
        snippet_chars: usize,
    ) -> anyhow::Result<Vec<MessageSummary>> {
        let fetches: Vec<Fetch> = session
            .uid_fetch(uid_set, query)
            .await?
            .try_collect()
            .await?;
        Ok(fetches
            .iter()
            .filter_map(|f| {
                let uid = f.uid?;
                let mut raw = f.header()?.to_vec();
                if let Some(t) = f.text() {
                    raw.extend_from_slice(t);
                }
                Some(message::summarize(
                    uid,
                    mailbox,
                    &raw,
                    f.flags().map(|x| flag_str(&x)).collect(),
                    snippet_chars,
                ))
            })
            .collect())
    }

    pub async fn search(
        &self,
        mailbox: &str,
        criteria: &SearchCriteria,
        limit: usize,
    ) -> anyhow::Result<SearchResult> {
        let q = query::to_imap_search(criteria)?;
        let limit = limit.clamp(1, self.cfg.max_results);
        let snippet_chars = self.cfg.snippet_chars;
        let enc = self.wire_name(mailbox);
        self.with_conn(async |c| {
            let mb = c
                .session
                .examine(&enc)
                .await
                .with_context(|| format!("cannot open mailbox {mailbox:?}"))?;
            let mut uids: Vec<u32> = c.session.uid_search(&q).await?.into_iter().collect();
            uids.sort_unstable_by_key(|u| std::cmp::Reverse(*u));
            let total_matches = uids.len();
            uids.truncate(limit);
            let mut messages = if uids.is_empty() {
                Vec::new()
            } else {
                let set = bridge::uid_set(&uids)?;
                Self::fetch_summaries(&mut c.session, mailbox, &set, SUMMARY_FETCH, snippet_chars)
                    .await?
            };
            messages.sort_by_key(|m| std::cmp::Reverse(m.uid));
            Ok(SearchResult {
                mailbox: mailbox.to_string(),
                uidvalidity: mb.uid_validity,
                total_matches,
                messages,
            })
        })
        .await
    }

    async fn raw_message(
        session: &mut Session,
        uid: u32,
    ) -> anyhow::Result<(Vec<u8>, Vec<String>)> {
        let fetches: Vec<Fetch> = session
            .uid_fetch(uid.to_string(), "(UID FLAGS BODY.PEEK[])")
            .await?
            .try_collect()
            .await?;
        let f = fetches
            .iter()
            .find(|f| f.uid == Some(uid))
            .ok_or_else(|| anyhow!("message UID {uid} not found"))?;
        let body = f
            .body()
            .ok_or_else(|| anyhow!("server returned no body for UID {uid}"))?;
        Ok((body.to_vec(), f.flags().map(|x| flag_str(&x)).collect()))
    }

    pub async fn get_message(&self, mailbox: &str, uid: u32) -> anyhow::Result<FullMessage> {
        let enc = self.wire_name(mailbox);
        self.with_conn(async |c| {
            c.session
                .examine(&enc)
                .await
                .with_context(|| format!("cannot open mailbox {mailbox:?}"))?;
            let (raw, flags) = Self::raw_message(&mut c.session, uid).await?;
            Ok(message::parse_full(uid, mailbox, &raw, flags))
        })
        .await
    }

    /// Summaries (no snippet) of the given UIDs, used to report what a
    /// mutation touches. Errors if any UID does not exist in `mailbox`.
    async fn affected(
        session: &mut Session,
        mailbox: &str,
        uids: &[u32],
    ) -> anyhow::Result<Vec<MessageSummary>> {
        let set = bridge::uid_set(uids)?;
        let found = Self::fetch_summaries(session, mailbox, &set, HEADER_FETCH, 0).await?;
        let missing: Vec<u32> = uids
            .iter()
            .copied()
            .filter(|u| !found.iter().any(|m| m.uid == *u))
            .collect();
        if !missing.is_empty() {
            bail!("UIDs not found in {mailbox:?}: {missing:?}");
        }
        Ok(found)
    }

    /// Opens `mailbox` read-write, checks the UIDs and, unless `dry_run`,
    /// runs `op` with the UID set. Returns the affected messages.
    async fn mutate(
        &self,
        mailbox: &str,
        uids: &[u32],
        uidvalidity: Option<u32>,
        dry_run: bool,
        op: impl AsyncFnOnce(&mut Conn, String) -> anyhow::Result<()>,
    ) -> anyhow::Result<Vec<MessageSummary>> {
        let set = bridge::uid_set(uids)?;
        let enc = self.wire_name(mailbox);
        self.with_conn(async |c| {
            let mb = c.session.select(&enc).await.with_context(|| format!("cannot open mailbox {mailbox:?}"))?;
            if let Some(expected) = uidvalidity
                && mb.uid_validity != Some(expected)
            {
                bail!(
                    "mailbox {mailbox:?} was renumbered by the Bridge (UIDVALIDITY {expected} → {:?}); \
                     the UIDs are stale – search again",
                    mb.uid_validity
                );
            }
            let affected = Self::affected(&mut c.session, mailbox, uids).await?;
            if !dry_run {
                op(c, set).await?;
            }
            Ok(affected)
        })
        .await
    }

    pub async fn copy(
        &self,
        mailbox: &str,
        uids: &[u32],
        target: &str,
        uidvalidity: Option<u32>,
        dry_run: bool,
    ) -> anyhow::Result<Vec<MessageSummary>> {
        let target = self.wire_name(target);
        self.mutate(mailbox, uids, uidvalidity, dry_run, async |c, set| {
            c.session.uid_copy(&set, &target).await?;
            Ok(())
        })
        .await
    }

    pub async fn move_to(
        &self,
        mailbox: &str,
        uids: &[u32],
        target: &str,
        uidvalidity: Option<u32>,
        dry_run: bool,
    ) -> anyhow::Result<Vec<MessageSummary>> {
        if bridge::same_mailbox(mailbox, target) {
            bail!("source and target mailbox are both {mailbox:?}");
        }
        let target = self.wire_name(target);
        self.mutate(mailbox, uids, uidvalidity, dry_run, async |c, set| {
            if c.has_move {
                c.session.uid_mv(&set, &target).await?;
                Ok(())
            } else {
                bail!("the server does not support IMAP MOVE; refusing to emulate it with EXPUNGE")
            }
        })
        .await
    }

    /// Removes a Proton label: in a `Labels/…` mailbox, deleting a message
    /// only removes that label (the message itself stays).
    pub async fn remove_from_label(
        &self,
        label_mailbox: &str,
        uids: &[u32],
        uidvalidity: Option<u32>,
        source: Option<&str>,
        dry_run: bool,
    ) -> anyhow::Result<Vec<MessageSummary>> {
        if bridge::classify(label_mailbox) != MailboxKind::Label {
            bail!("{label_mailbox:?} is not a label mailbox");
        }
        let (uids, uidvalidity) = match source {
            Some(src) if !bridge::same_mailbox(src, label_mailbox) => {
                let (mapped, label_validity) = self
                    .map_uids_by_message_id(src, uids, uidvalidity, label_mailbox)
                    .await?;
                (mapped, label_validity)
            }
            _ => (uids.to_vec(), uidvalidity),
        };
        self.mutate(
            label_mailbox,
            &uids,
            uidvalidity,
            dry_run,
            async |c, set| {
                if !c.has_uidplus {
                    bail!("the server does not support UIDPLUS; refusing a plain EXPUNGE");
                }
                c.session
                    .uid_store(&set, "+FLAGS.SILENT (\\Deleted)")
                    .await?
                    .try_collect::<Vec<_>>()
                    .await?;
                c.session
                    .uid_expunge(&set)
                    .await?
                    .try_collect::<Vec<_>>()
                    .await?;
                Ok(())
            },
        )
        .await
    }

    /// Translates UIDs of `source` into UIDs of `target` by Message-ID.
    /// Also returns `target`'s UIDVALIDITY so the follow-up mutation can
    /// detect a renumbering in between.
    async fn map_uids_by_message_id(
        &self,
        source: &str,
        uids: &[u32],
        uidvalidity: Option<u32>,
        target: &str,
    ) -> anyhow::Result<(Vec<u32>, Option<u32>)> {
        let set = bridge::uid_set(uids)?;
        let src_enc = self.wire_name(source);
        let dst_enc = self.wire_name(target);
        self.with_conn(async |c| {
            let mb = c
                .session
                .examine(&src_enc)
                .await
                .with_context(|| format!("cannot open mailbox {source:?}"))?;
            if let Some(expected) = uidvalidity
                && mb.uid_validity != Some(expected)
            {
                bail!(
                    "mailbox {source:?} was renumbered by the Bridge (UIDVALIDITY {expected} → {:?}); \
                     the UIDs are stale – search again",
                    mb.uid_validity
                );
            }
            let found = Self::fetch_summaries(&mut c.session, source, &set, HEADER_FETCH, 0).await?;
            let mut ids = Vec::new();
            let mut problems = Vec::new();
            for uid in uids {
                match found.iter().find(|m| m.uid == *uid) {
                    None => problems.push(format!("UID {uid} not found in {source:?}")),
                    Some(m) => match &m.message_id {
                        Some(id) => ids.push((*uid, id.clone())),
                        None => problems.push(format!("UID {uid} has no Message-ID")),
                    },
                }
            }
            let dst = c
                .session
                .examine(&dst_enc)
                .await
                .with_context(|| format!("cannot open mailbox {target:?}"))?;
            let mut mapped = Vec::new();
            for (uid, id) in ids {
                let q = format!("HEADER Message-ID {}", query::quote(&format!("<{id}>"))?);
                let hits: Vec<u32> = c.session.uid_search(&q).await?.into_iter().collect();
                match hits.as_slice() {
                    [one] => mapped.push(*one),
                    [] => problems.push(format!("UID {uid} of {source:?} does not carry this label")),
                    _ => problems.push(format!(
                        "UID {uid} of {source:?} matches several messages in {target:?}; use their UIDs there"
                    )),
                }
            }
            if !problems.is_empty() {
                bail!("{}", problems.join("; "));
            }
            Ok((mapped, dst.uid_validity))
        })
        .await
    }

    pub async fn store_flags(
        &self,
        mailbox: &str,
        uids: &[u32],
        add: &[&str],
        remove: &[&str],
        uidvalidity: Option<u32>,
        dry_run: bool,
    ) -> anyhow::Result<Vec<MessageSummary>> {
        self.mutate(mailbox, uids, uidvalidity, dry_run, async |c, set| {
            if !add.is_empty() {
                c.session
                    .uid_store(&set, format!("+FLAGS.SILENT ({})", add.join(" ")))
                    .await?
                    .try_collect::<Vec<_>>()
                    .await?;
            }
            if !remove.is_empty() {
                c.session
                    .uid_store(&set, format!("-FLAGS.SILENT ({})", remove.join(" ")))
                    .await?
                    .try_collect::<Vec<_>>()
                    .await?;
            }
            Ok(())
        })
        .await
    }

    pub async fn create_mailbox(&self, name: &str) -> anyhow::Result<()> {
        let enc = self.wire_name(name);
        self.with_conn(async |c| {
            c.session
                .create(&enc)
                .await
                .with_context(|| format!("cannot create {name:?}"))?;
            Ok(())
        })
        .await
    }

    /// Raw bytes of a message, for building a reply.
    pub async fn raw(&self, mailbox: &str, uid: u32) -> anyhow::Result<Vec<u8>> {
        let enc = self.wire_name(mailbox);
        self.with_conn(async |c| {
            c.session
                .examine(&enc)
                .await
                .with_context(|| format!("cannot open mailbox {mailbox:?}"))?;
            Ok(Self::raw_message(&mut c.session, uid).await?.0)
        })
        .await
    }

    pub async fn append_draft(&self, raw: &[u8]) -> anyhow::Result<()> {
        let drafts = self.wire_name(bridge::DRAFTS);
        self.with_conn(async |c| {
            c.session
                .append(&drafts, Some("(\\Draft \\Seen)"), None, raw)
                .await
                .context("cannot save draft")?;
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    //! Scripted fake IMAP server (STARTTLS, self-signed cert) standing in
    //! for the Bridge. It checks the client's wire behaviour, not the
    //! Bridge's semantics.

    use super::*;
    use std::sync::Mutex as StdMutex;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;
    use tokio_rustls::rustls::ServerConfig;
    use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

    const HEADER: &str = "From: a@example.com\r\nSubject: Hi\r\nMessage-ID: <m5@x>\r\n\r\n";

    struct Fake {
        port: u16,
        cert_pem: String,
        log: Arc<StdMutex<Vec<String>>>,
    }

    #[derive(Clone, Copy, Default)]
    struct Opts {
        /// Close the first connection after this many post-login commands
        /// (simulates a Bridge restart).
        drop_first_after: Option<usize>,
        /// First connection stops answering once a command starts with this.
        hang_first_on: Option<&'static str>,
    }

    async fn fake_server(drop_first_after: Option<usize>) -> Fake {
        fake_server_with(Opts {
            drop_first_after,
            ..Default::default()
        })
        .await
    }

    async fn fake_server_with(opts: Opts) -> Fake {
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".into()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let cert_pem = cert.pem();
        #[allow(deprecated)]
        let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
        let server_cfg = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
            )
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(StdMutex::new(Vec::new()));
        let log2 = log.clone();
        tokio::spawn(async move {
            let mut conn_no = 0;
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                conn_no += 1;
                let first = if conn_no == 1 { opts } else { Opts::default() };
                let acceptor = acceptor.clone();
                let log = log2.clone();
                tokio::spawn(async move {
                    let _ = serve(tcp, acceptor, log, first).await;
                });
            }
        });
        Fake {
            port,
            cert_pem,
            log,
        }
    }

    async fn serve(
        tcp: TcpStream,
        acceptor: TlsAcceptor,
        log: Arc<StdMutex<Vec<String>>>,
        opts: Opts,
    ) -> std::io::Result<()> {
        let limit = opts.drop_first_after;
        let mut plain = BufReader::new(tcp);
        plain
            .get_mut()
            .write_all(b"* OK fake bridge ready\r\n")
            .await?;
        let mut line = String::new();
        plain.read_line(&mut line).await?;
        let tag = line.split_whitespace().next().unwrap_or("*").to_string();
        assert!(line.to_ascii_uppercase().contains("STARTTLS"), "{line}");
        plain
            .get_mut()
            .write_all(format!("{tag} OK begin TLS\r\n").as_bytes())
            .await?;
        let tls = acceptor.accept(plain.into_inner()).await?;
        let mut s = BufReader::new(tls);
        let mut after_login = 0usize;
        loop {
            let mut line = String::new();
            if s.read_line(&mut line).await? == 0 {
                return Ok(());
            }
            let line = line.trim_end().to_string();
            let (tag, cmd) = line.split_once(' ').unwrap_or((&line, ""));
            let (tag, cmd) = (tag.to_string(), cmd.to_string());
            let upper = cmd.to_ascii_uppercase();
            log.lock().unwrap().push(cmd.clone());
            if opts.hang_first_on.is_some_and(|h| upper.starts_with(h)) {
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            }
            if !upper.starts_with("LOGIN") && !upper.starts_with("CAPABILITY") {
                after_login += 1;
                if limit.is_some_and(|l| after_login > l) {
                    return Ok(()); // drop the connection
                }
            }
            let reply = if upper.starts_with("LOGIN") {
                format!("{tag} OK logged in\r\n")
            } else if upper.starts_with("CAPABILITY") {
                format!("* CAPABILITY IMAP4rev1 MOVE UIDPLUS\r\n{tag} OK done\r\n")
            } else if upper.starts_with("LIST") {
                format!(
                    "* LIST (\\Noselect) \"/\" \"Labels\"\r\n\
                     * LIST () \"/\" \"INBOX\"\r\n\
                     * LIST () \"/\" \"Labels/B&APw-cher\"\r\n\
                     * LIST () \"/\" \"Folders/Tom&Jerry\"\r\n{tag} OK done\r\n"
                )
            } else if upper.starts_with("STATUS") {
                let name = cmd.split('"').nth(1).unwrap_or("").to_string();
                format!("* STATUS \"{name}\" (MESSAGES 3 UNSEEN 1)\r\n{tag} OK done\r\n")
            } else if upper.starts_with("SELECT") || upper.starts_with("EXAMINE") {
                format!("* 1 EXISTS\r\n* OK [UIDVALIDITY 1] ok\r\n{tag} OK [READ-WRITE] done\r\n")
            } else if upper.starts_with("UID SEARCH") {
                // A Message-ID lookup (label mapping) finds UID 7, anything else UID 5.
                let uid = if upper.contains("HEADER MESSAGE-ID") {
                    7
                } else {
                    5
                };
                format!("* SEARCH {uid}\r\n{tag} OK done\r\n")
            } else if upper.starts_with("UID FETCH") {
                // Echo a single requested UID; ranges and lists answer with UID 5.
                let uid: u32 = cmd
                    .split_whitespace()
                    .nth(2)
                    .and_then(|u| u.parse().ok())
                    .unwrap_or(5);
                format!(
                    "* 1 FETCH (UID {uid} FLAGS (\\Seen) BODY[HEADER] {{{}}}\r\n{HEADER})\r\n{tag} OK done\r\n",
                    HEADER.len()
                )
            } else if upper.starts_with("APPEND") {
                let n: usize = cmd
                    .rsplit('{')
                    .next()
                    .unwrap()
                    .trim_end_matches('}')
                    .parse()
                    .unwrap();
                s.get_mut().write_all(b"+ go ahead\r\n").await?;
                let mut buf = vec![0; n];
                s.read_exact(&mut buf).await?;
                let mut rest = String::new();
                s.read_line(&mut rest).await?;
                log.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf).into_owned());
                format!("{tag} OK appended\r\n")
            } else {
                format!("{tag} OK done\r\n")
            };
            s.get_mut().write_all(reply.as_bytes()).await?;
        }
    }

    fn mail_for(fake: &Fake, pem: &str) -> (Mail, tempdir::Dir) {
        let dir = tempdir::Dir::new();
        let path = dir.0.join("bridge.pem");
        std::fs::write(&path, pem).unwrap();
        let cfg = Config::from_toml_str(&format!(
            "username = \"me@proton.me\"\nport = {}\ncert_path = {:?}\ntimeout_secs = 1",
            fake.port,
            path.to_str().unwrap()
        ))
        .unwrap();
        (
            Mail::new(cfg, "bridge-pw".into(), crate::monitor::Hub::new()),
            dir,
        )
    }

    mod tempdir {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                let p = std::env::temp_dir().join(format!(
                    "mail-mcp-test-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                ));
                std::fs::create_dir_all(&p).unwrap();
                Dir(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[tokio::test]
    async fn lists_mailboxes_over_starttls_with_pinned_cert() {
        let fake = fake_server(None).await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        let boxes = mail.list_mailboxes().await.unwrap();
        let names: Vec<_> = boxes.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["INBOX", "Labels/Bücher", "Folders/Tom&Jerry"]);
        assert_eq!(boxes[1].kind, MailboxKind::Label);
        assert_eq!(boxes[1].total, Some(3));
        assert_eq!(boxes[1].unread, Some(1));
        let log = fake.log.lock().unwrap().clone();
        assert!(
            log.iter().any(|c| c.contains("\"Labels/B&APw-cher\"")),
            "{log:?}"
        );
    }

    #[tokio::test]
    async fn wrong_pinned_cert_is_rejected() {
        let fake = fake_server(None).await;
        let other = fake_server(None).await;
        let (mail, _d) = mail_for(&fake, &other.cert_pem);
        let err = format!("{:#}", mail.list_mailboxes().await.unwrap_err());
        assert!(err.contains("TLS"), "{err}");
    }

    #[tokio::test]
    async fn remove_label_uses_uid_expunge_only() {
        let fake = fake_server(None).await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        let affected = mail
            .remove_from_label("Labels/Bücher", &[5], None, None, false)
            .await
            .unwrap();
        assert_eq!(affected[0].subject, "Hi");
        let log = fake.log.lock().unwrap().clone();
        assert!(
            log.iter()
                .any(|c| c.starts_with("SELECT \"Labels/B&APw-cher\"")),
            "{log:?}"
        );
        assert!(log.iter().any(|c| c == "UID EXPUNGE 5"), "{log:?}");
        assert!(!log.iter().any(|c| c == "EXPUNGE"), "{log:?}");
    }

    #[tokio::test]
    async fn dry_run_does_not_mutate() {
        let fake = fake_server(None).await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        mail.move_to("INBOX", &[5], "Archive", None, true)
            .await
            .unwrap();
        let log = fake.log.lock().unwrap().clone();
        assert!(!log.iter().any(|c| c.starts_with("UID MOVE")), "{log:?}");
    }

    #[tokio::test]
    async fn missing_uid_is_reported() {
        let fake = fake_server(None).await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        let err = mail
            .move_to("INBOX", &[5, 6], "Archive", None, false)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("[6]"), "{err}");
        let log = fake.log.lock().unwrap().clone();
        assert!(!log.iter().any(|c| c.starts_with("UID MOVE")), "{log:?}");
    }

    #[tokio::test]
    async fn draft_is_appended_with_draft_flag() {
        let fake = fake_server(None).await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        mail.append_draft(b"Subject: x\r\n\r\nbody\r\n")
            .await
            .unwrap();
        let log = fake.log.lock().unwrap().clone();
        assert!(
            log.iter()
                .any(|c| c.starts_with("APPEND \"Drafts\" (\\Draft \\Seen)")),
            "{log:?}"
        );
    }

    #[tokio::test]
    async fn remove_label_maps_uids_from_source_mailbox_via_message_id() {
        let fake = fake_server(None).await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        let affected = mail
            .remove_from_label("Labels/Bücher", &[5], Some(1), Some("INBOX"), false)
            .await
            .unwrap();
        assert_eq!(affected[0].uid, 7);
        let log = fake.log.lock().unwrap().clone();
        assert!(log.iter().any(|c| c == "EXAMINE \"INBOX\""), "{log:?}");
        assert!(
            log.iter()
                .any(|c| c == "UID SEARCH HEADER Message-ID \"<m5@x>\""),
            "{log:?}"
        );
        assert!(log.iter().any(|c| c == "UID EXPUNGE 7"), "{log:?}");
        assert!(!log.iter().any(|c| c == "UID EXPUNGE 5"), "{log:?}");
    }

    #[tokio::test]
    async fn remove_label_checks_source_uidvalidity() {
        let fake = fake_server(None).await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        let err = mail
            .remove_from_label("Labels/Bücher", &[5], Some(2), Some("INBOX"), false)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("search again"), "{err}");
        let log = fake.log.lock().unwrap().clone();
        assert!(!log.iter().any(|c| c.starts_with("UID EXPUNGE")), "{log:?}");
    }

    #[tokio::test]
    async fn move_within_same_mailbox_is_refused_regardless_of_case() {
        let fake = fake_server(None).await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        let err = mail
            .move_to("inbox", &[5], "INBOX", None, false)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("both"), "{err}");
    }

    #[tokio::test]
    async fn status_connection_error_fails_list_mailboxes() {
        let fake = fake_server(Some(2)).await; // LIST + 1 STATUS, then drop
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        assert!(mail.list_mailboxes().await.is_err());
    }

    #[tokio::test]
    async fn listed_names_with_raw_ampersand_round_trip() {
        let fake = fake_server(None).await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        mail.list_mailboxes().await.unwrap();
        mail.move_to("Folders/Tom&Jerry", &[5], "Archive", None, false)
            .await
            .unwrap();
        let log = fake.log.lock().unwrap().clone();
        assert!(
            log.iter().any(|c| c == "SELECT \"Folders/Tom&Jerry\""),
            "{log:?}"
        );
    }

    #[tokio::test]
    async fn search_sends_quoted_utf8_criteria() {
        let fake = fake_server(None).await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        let c = SearchCriteria {
            subject: Some("Gr\"üße".into()),
            ..Default::default()
        };
        mail.search("INBOX", &c, 10).await.unwrap();
        let log = fake.log.lock().unwrap().clone();
        assert!(
            log.iter()
                .any(|c| c == r#"UID SEARCH CHARSET UTF-8 SUBJECT "Gr\"üße""#),
            "{log:?}"
        );
    }

    #[tokio::test]
    async fn umlaut_source_mailbox_is_encoded_on_the_wire() {
        let fake = fake_server(None).await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        mail.move_to("Folders/Bücher", &[5], "Archive", None, false)
            .await
            .unwrap();
        let log = fake.log.lock().unwrap().clone();
        assert!(
            log.iter().any(|c| c == "SELECT \"Folders/B&APw-cher\""),
            "{log:?}"
        );
    }

    #[tokio::test]
    async fn reconnects_after_bridge_drops_connection() {
        let fake = fake_server(Some(4)).await; // LIST + 3 STATUS, then drop
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        mail.list_mailboxes().await.unwrap();
        let again = mail.list_mailboxes().await.unwrap();
        assert_eq!(again.len(), 3);
        let logins = fake
            .log
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with("LOGIN"))
            .count();
        assert_eq!(logins, 2);
    }

    #[tokio::test]
    async fn search_reports_uidvalidity() {
        let fake = fake_server(None).await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        let r = mail
            .search("INBOX", &SearchCriteria::default(), 10)
            .await
            .unwrap();
        assert_eq!(r.uidvalidity, Some(1));
    }

    #[tokio::test]
    async fn stale_uidvalidity_refuses_mutation() {
        let fake = fake_server(None).await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        let err = mail
            .move_to("INBOX", &[5], "Archive", Some(2), false)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("search again"), "{err}");
        let log = fake.log.lock().unwrap().clone();
        assert!(!log.iter().any(|c| c.starts_with("UID MOVE")), "{log:?}");
        // matching value goes through
        mail.move_to("INBOX", &[5], "Archive", Some(1), false)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn hung_bridge_times_out_and_next_call_reconnects() {
        let fake = fake_server_with(Opts {
            hang_first_on: Some("LIST"),
            ..Default::default()
        })
        .await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        let started = std::time::Instant::now();
        let err = format!("{:#}", mail.list_mailboxes().await.unwrap_err());
        assert!(err.contains("timed out"), "{err}");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        let boxes = tokio::time::timeout(std::time::Duration::from_secs(10), mail.list_mailboxes())
            .await
            .expect("lock released")
            .unwrap();
        assert_eq!(boxes.len(), 3);
    }

    #[tokio::test]
    async fn monitor_sees_status_and_redacted_commands() {
        use crate::monitor::{ConnState, Event};
        let fake = fake_server(Some(4)).await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        mail.list_mailboxes().await.unwrap();
        let st = mail.hub().status();
        assert_eq!(st.state, ConnState::Connected);
        assert!(st.has_move && st.has_uidplus && st.pinned);
        assert_eq!(st.account, "me@proton.me");
        mail.list_mailboxes().await.unwrap(); // dropped → reconnect
        assert_eq!(mail.hub().status().reconnects, 1);
        let (snap, _) = mail.hub().subscribe();
        let lines: Vec<String> = snap
            .iter()
            .filter_map(|e| match e {
                Event::Imap { line, .. } => Some(line.clone()),
                _ => None,
            })
            .collect();
        assert!(
            lines.iter().any(|l| l.ends_with("LOGIN <redacted>")),
            "{lines:?}"
        );
        assert!(lines.iter().any(|l| l.contains("LIST")), "{lines:?}");
        let all = serde_json::to_string(&snap).unwrap();
        assert!(!all.contains("bridge-pw"));
    }

    #[tokio::test]
    async fn connect_timeout_is_logged_for_the_monitor() {
        use crate::monitor::Event;
        let fake = fake_server_with(Opts {
            hang_first_on: Some("LOGIN"),
            ..Default::default()
        })
        .await;
        let (mail, _d) = mail_for(&fake, &fake.cert_pem);
        assert!(mail.list_mailboxes().await.is_err());
        let (snap, _) = mail.hub().subscribe();
        assert!(
            snap.iter().any(|e| matches!(e, Event::Log { level, msg, .. } if level == "error" && msg.contains("timed out"))),
            "{snap:?}"
        );
    }
}
