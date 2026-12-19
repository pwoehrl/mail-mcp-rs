//! MCP tools.

use std::sync::Arc;

use rmcp::{
    ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::bridge;
use crate::imap::Mail;
use crate::message::{DraftRequest, MessageSummary, build_draft};
use crate::monitor::{self, AffectedMsg, Event, ToolEvent};
use crate::query::SearchCriteria;

const INSTRUCTIONS: &str = "\
Organizes a Proton Mail mailbox through Proton Mail Bridge (IMAP).
- Labels are mailboxes named 'Labels/<name>'; a message can carry many labels. \
Folders are 'Folders/<name>'; system folders are INBOX, Archive, Sent, Drafts, Spam, Trash, Starred, All Mail. \
A message lives in exactly one folder.
- Message UIDs belong to one mailbox. Always pass the mailbox the UIDs came from. \
To remove a label, use UIDs from search_messages with mailbox 'Labels/<name>', or pass \
`source_mailbox` with UIDs from another mailbox (they are matched by Message-ID). \
Pass the search result's `uidvalidity` along with UIDs; the server refuses stale UIDs.
- Use dry_run=true first for bulk changes and show the user what would change.
- Sending is not possible. create_draft saves a draft the user reviews and sends in Proton Mail.
- Nothing is ever permanently deleted; trash_messages moves to Trash.";

fn default_inbox() -> String {
    bridge::INBOX.to_string()
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchParams {
    /// Mailbox to search, e.g. "INBOX", "All Mail", "Labels/Rechnungen", "Folders/Projekte".
    #[serde(default = "default_inbox")]
    pub mailbox: String,
    #[serde(flatten)]
    pub criteria: SearchCriteria,
    /// Maximum number of messages to return (newest first). Capped by the server's max_results.
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MessageRef {
    /// Mailbox the UID belongs to.
    pub mailbox: String,
    /// Message UID within that mailbox.
    pub uid: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MessagesParams {
    /// Mailbox the UIDs belong to.
    pub mailbox: String,
    /// Message UIDs within that mailbox.
    pub uids: Vec<u32>,
    /// Only report which messages would be affected.
    /// `uidvalidity` from the search that produced the UIDs; the call is refused if the mailbox was renumbered since.
    #[serde(default)]
    pub uidvalidity: Option<u32>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AddLabelParams {
    /// Mailbox the UIDs belong to.
    pub mailbox: String,
    pub uids: Vec<u32>,
    /// Label name, e.g. "Rechnungen" (or "Labels/Rechnungen").
    pub label: String,
    /// `uidvalidity` from the search that produced the UIDs; the call is refused if the mailbox was renumbered since.
    #[serde(default)]
    pub uidvalidity: Option<u32>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RemoveLabelParams {
    /// Label name, e.g. "Rechnungen".
    pub label: String,
    /// UIDs within the label's mailbox ('Labels/<name>'), or within `source_mailbox` if given.
    pub uids: Vec<u32>,
    /// Mailbox the UIDs came from, if not the label mailbox (e.g. "INBOX"). The messages are then
    /// found in the label mailbox by Message-ID; the call fails if one is not found exactly once.
    #[serde(default)]
    pub source_mailbox: Option<String>,
    /// `uidvalidity` from the search that produced the UIDs; the call is refused if the mailbox was renumbered since.
    #[serde(default)]
    pub uidvalidity: Option<u32>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MoveParams {
    /// Mailbox the UIDs belong to.
    pub mailbox: String,
    pub uids: Vec<u32>,
    /// Target folder: a system folder (INBOX, Archive, Spam, ...) or a custom folder name.
    pub target: String,
    /// `uidvalidity` from the search that produced the UIDs; the call is refused if the mailbox was renumbered since.
    #[serde(default)]
    pub uidvalidity: Option<u32>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FlagsParams {
    /// Mailbox the UIDs belong to.
    pub mailbox: String,
    pub uids: Vec<u32>,
    /// true: mark read, false: mark unread.
    #[serde(default)]
    pub read: Option<bool>,
    /// true: star, false: unstar.
    #[serde(default)]
    pub starred: Option<bool>,
    /// `uidvalidity` from the search that produced the UIDs; the call is refused if the mailbox was renumbered since.
    #[serde(default)]
    pub uidvalidity: Option<u32>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NameParams {
    /// Name without prefix, e.g. "Rechnungen".
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DraftParams {
    #[serde(flatten)]
    pub draft: DraftRequest,
    /// Message this draft replies to; sets threading headers and defaults recipient and subject.
    #[serde(default)]
    pub reply_to: Option<MessageRef>,
}

#[derive(Debug, Serialize)]
struct Affected {
    uid: u32,
    from: String,
    subject: String,
}

#[derive(Debug, Serialize)]
struct MutationReport {
    action: String,
    dry_run: bool,
    count: usize,
    messages: Vec<Affected>,
}

/// What a tool returns to the AI plus what the monitor shows.
struct Outcome {
    json: String,
    note: Option<String>,
    affected: Vec<AffectedMsg>,
}

impl Outcome {
    fn text(json: String) -> Self {
        Self {
            json,
            note: None,
            affected: Vec::new(),
        }
    }
    fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}

fn report(action: String, dry_run: bool, msgs: Vec<MessageSummary>) -> Result<Outcome, String> {
    let messages: Vec<Affected> = msgs
        .into_iter()
        .map(|m| Affected {
            uid: m.uid,
            from: m.from,
            subject: m.subject,
        })
        .collect();
    let affected = messages
        .iter()
        .map(|m| AffectedMsg {
            uid: m.uid,
            from: m.from.clone(),
            subject: m.subject.clone(),
        })
        .collect();
    let count = messages.len();
    let json = json(&MutationReport {
        action,
        dry_run,
        count,
        messages,
    })?;
    Ok(Outcome {
        json,
        note: Some(format!("{count} Mail(s)")),
        affected,
    })
}

fn json<T: Serialize>(v: &T) -> Result<String, String> {
    serde_json::to_string_pretty(v).map_err(|e| e.to_string())
}

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

#[derive(Clone)]
pub struct MailServer {
    mail: Arc<Mail>,
    tool_router: ToolRouter<Self>,
}

impl MailServer {
    /// Runs a tool body and publishes the call to the monitor.
    async fn track(
        &self,
        tool: &str,
        summary: String,
        dry_run: bool,
        body: impl Future<Output = Result<Outcome, String>>,
    ) -> Result<String, String> {
        let ts = monitor::now();
        let started = std::time::Instant::now();
        let result = body.await;
        let duration_ms = started.elapsed().as_millis() as u64;
        let (ok, error, summary, affected) = match &result {
            Ok(o) => {
                let s = match &o.note {
                    Some(n) => format!("{summary} → {n}"),
                    None => summary,
                };
                (true, None, s, o.affected.clone())
            }
            Err(e) => (false, Some(e.clone()), summary, Vec::new()),
        };
        self.mail.hub().publish(Event::Tool(ToolEvent {
            ts,
            tool: tool.to_string(),
            summary,
            ok,
            error,
            dry_run,
            duration_ms,
            affected,
        }));
        result.map(|o| o.json)
    }
}

fn uids_desc(mailbox: &str, uids: &[u32]) -> String {
    match uids {
        [one] => format!("{mailbox} UID {one}"),
        _ => format!("{mailbox} {} UIDs", uids.len()),
    }
}

#[tool_router]
impl MailServer {
    pub fn new(mail: Mail) -> Self {
        Self {
            mail: Arc::new(mail),
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "List all mailboxes (system folders, Folders/…, Labels/…) with total and unread counts.",
        annotations(read_only_hint = true)
    )]
    async fn list_mailboxes(&self) -> Result<String, String> {
        self.track("list_mailboxes", String::new(), false, async {
            let boxes = self.mail.list_mailboxes().await.map_err(err)?;
            Ok(Outcome::text(json(&boxes)?).note(format!("{} Ordner", boxes.len())))
        })
        .await
    }

    #[tool(
        description = "Search a mailbox. Returns newest messages first with UID, sender, subject, flags and a short snippet. Does not mark messages as read.",
        annotations(read_only_hint = true)
    )]
    async fn search_messages(
        &self,
        Parameters(p): Parameters<SearchParams>,
    ) -> Result<String, String> {
        let limit = p.limit.unwrap_or(self.mail.max_results());
        let summary = format!("{} {}", p.mailbox, crate::query::describe(&p.criteria));
        self.track("search_messages", summary, false, async {
            let r = self
                .mail
                .search(&p.mailbox, &p.criteria, limit)
                .await
                .map_err(err)?;
            Ok(Outcome::text(json(&r)?).note(format!("{} Treffer", r.total_matches)))
        })
        .await
    }

    #[tool(
        description = "Get one message as plain text (HTML is converted), with attachment names. Does not mark it as read.",
        annotations(read_only_hint = true)
    )]
    async fn get_message(&self, Parameters(p): Parameters<MessageRef>) -> Result<String, String> {
        self.track(
            "get_message",
            uids_desc(&p.mailbox, &[p.uid]),
            false,
            async {
                let m = self
                    .mail
                    .get_message(&p.mailbox, p.uid)
                    .await
                    .map_err(err)?;
                let affected = vec![AffectedMsg {
                    uid: m.uid,
                    from: m.from.clone(),
                    subject: m.subject.clone(),
                }];
                Ok(Outcome {
                    json: json(&m)?,
                    note: None,
                    affected,
                })
            },
        )
        .await
    }

    #[tool(
        description = "Add a Proton label to messages. The messages stay where they are. The label must exist (see create_label).",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn add_label(&self, Parameters(p): Parameters<AddLabelParams>) -> Result<String, String> {
        let summary = format!(
            "{} → Labels/{}",
            uids_desc(&p.mailbox, &p.uids),
            p.label.trim_start_matches(bridge::LABEL_PREFIX)
        );
        self.track("add_label", summary, p.dry_run, async {
            let target = bridge::label_mailbox(&p.label).map_err(err)?;
            let msgs = self
                .mail
                .copy(&p.mailbox, &p.uids, &target, p.uidvalidity, p.dry_run)
                .await
                .map_err(err)?;
            report(format!("add label {target}"), p.dry_run, msgs)
        })
        .await
    }

    #[tool(
        description = "Remove a Proton label from messages. Only the label is removed; the messages are not deleted. UIDs come from the label's mailbox 'Labels/<name>', or from `source_mailbox`.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn remove_label(
        &self,
        Parameters(p): Parameters<RemoveLabelParams>,
    ) -> Result<String, String> {
        let label = p.label.trim_start_matches(bridge::LABEL_PREFIX).to_string();
        let summary = match &p.source_mailbox {
            Some(src) => format!("{} − Labels/{label}", uids_desc(src, &p.uids)),
            None => uids_desc(&format!("Labels/{label}"), &p.uids),
        };
        self.track("remove_label", summary, p.dry_run, async {
            let label_box = bridge::label_mailbox(&p.label).map_err(err)?;
            let msgs = self
                .mail
                .remove_from_label(
                    &label_box,
                    &p.uids,
                    p.uidvalidity,
                    p.source_mailbox.as_deref(),
                    p.dry_run,
                )
                .await
                .map_err(err)?;
            report(format!("remove label {label_box}"), p.dry_run, msgs)
        })
        .await
    }

    #[tool(
        description = "Move messages to a folder: a system folder (INBOX, Archive, Spam, …) or a custom folder (Folders/<name>).",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn move_messages(&self, Parameters(p): Parameters<MoveParams>) -> Result<String, String> {
        let summary = format!("{} → {}", uids_desc(&p.mailbox, &p.uids), p.target);
        self.track("move_messages", summary, p.dry_run, async {
            let target = bridge::folder_mailbox(&p.target).map_err(err)?;
            let msgs = self
                .mail
                .move_to(&p.mailbox, &p.uids, &target, p.uidvalidity, p.dry_run)
                .await
                .map_err(err)?;
            report(format!("move to {target}"), p.dry_run, msgs)
        })
        .await
    }

    #[tool(
        description = "Move messages to Archive.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn archive_messages(
        &self,
        Parameters(p): Parameters<MessagesParams>,
    ) -> Result<String, String> {
        self.track(
            "archive_messages",
            uids_desc(&p.mailbox, &p.uids),
            p.dry_run,
            async {
                let msgs = self
                    .mail
                    .move_to(
                        &p.mailbox,
                        &p.uids,
                        bridge::ARCHIVE,
                        p.uidvalidity,
                        p.dry_run,
                    )
                    .await
                    .map_err(err)?;
                report("move to Archive".into(), p.dry_run, msgs)
            },
        )
        .await
    }

    #[tool(
        description = "Move messages to Trash (recoverable; nothing is permanently deleted).",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn trash_messages(
        &self,
        Parameters(p): Parameters<MessagesParams>,
    ) -> Result<String, String> {
        self.track(
            "trash_messages",
            uids_desc(&p.mailbox, &p.uids),
            p.dry_run,
            async {
                let msgs = self
                    .mail
                    .move_to(&p.mailbox, &p.uids, bridge::TRASH, p.uidvalidity, p.dry_run)
                    .await
                    .map_err(err)?;
                report("move to Trash".into(), p.dry_run, msgs)
            },
        )
        .await
    }

    #[tool(
        description = "Mark messages read/unread and/or starred/unstarred.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn set_flags(&self, Parameters(p): Parameters<FlagsParams>) -> Result<String, String> {
        let (mut add, mut remove) = (Vec::new(), Vec::new());
        match p.read {
            Some(true) => add.push("\\Seen"),
            Some(false) => remove.push("\\Seen"),
            None => {}
        }
        match p.starred {
            Some(true) => add.push("\\Flagged"),
            Some(false) => remove.push("\\Flagged"),
            None => {}
        }
        let mut what = add.iter().map(|f| format!("+{f}")).collect::<Vec<_>>();
        what.extend(remove.iter().map(|f| format!("-{f}")));
        let what = what.join(" ");
        let summary = format!("{} {what}", uids_desc(&p.mailbox, &p.uids));
        self.track("set_flags", summary, p.dry_run, async {
            if add.is_empty() && remove.is_empty() {
                return Err("set `read` and/or `starred`".into());
            }
            let msgs = self
                .mail
                .store_flags(&p.mailbox, &p.uids, &add, &remove, p.uidvalidity, p.dry_run)
                .await
                .map_err(err)?;
            report(format!("flags {what}"), p.dry_run, msgs)
        })
        .await
    }

    #[tool(
        description = "Create a new Proton label.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn create_label(&self, Parameters(p): Parameters<NameParams>) -> Result<String, String> {
        self.track("create_label", p.name.clone(), false, async {
            let name = bridge::label_mailbox(&p.name).map_err(err)?;
            self.mail.create_mailbox(&name).await.map_err(err)?;
            Ok(Outcome::text(format!("created {name}")))
        })
        .await
    }

    #[tool(
        description = "Create a new custom folder (Folders/<name>).",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn create_folder(&self, Parameters(p): Parameters<NameParams>) -> Result<String, String> {
        self.track("create_folder", p.name.clone(), false, async {
            let name = bridge::folder_mailbox(&p.name).map_err(err)?;
            if bridge::classify(&name) != bridge::MailboxKind::Folder {
                return Err(format!("{name:?} is a system folder"));
            }
            self.mail.create_mailbox(&name).await.map_err(err)?;
            Ok(Outcome::text(format!("created {name}")))
        })
        .await
    }

    #[tool(
        description = "Save a plain-text draft in Drafts (it is NOT sent; the user reviews and sends it in Proton Mail). With reply_to, it becomes a threaded reply.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn create_draft(&self, Parameters(p): Parameters<DraftParams>) -> Result<String, String> {
        let summary = match &p.reply_to {
            Some(r) => format!("Antwort auf {}", uids_desc(&r.mailbox, &[r.uid])),
            None => format!("an {}", p.draft.to.join(", ")),
        };
        self.track("create_draft", summary, false, async {
            let original = match &p.reply_to {
                Some(r) => Some(self.mail.raw(&r.mailbox, r.uid).await.map_err(err)?),
                None => None,
            };
            let raw =
                build_draft(self.mail.username(), &p.draft, original.as_deref()).map_err(err)?;
            self.mail.append_draft(&raw).await.map_err(err)?;
            Ok(Outcome::text(
                "draft saved in Drafts – review and send it in Proton Mail".into(),
            ))
        })
        .await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for MailServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(INSTRUCTIONS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn tools_are_registered() {
        let cfg = Config::from_toml_str("username = \"me\"\naccept_invalid_certs = true").unwrap();
        let server = MailServer::new(Mail::new(cfg, "pw".into(), crate::monitor::Hub::new()));
        let mut names: Vec<String> = server
            .tool_router
            .list_all()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "add_label",
                "archive_messages",
                "create_draft",
                "create_folder",
                "create_label",
                "get_message",
                "list_mailboxes",
                "move_messages",
                "remove_label",
                "search_messages",
                "set_flags",
                "trash_messages",
            ]
        );
    }

    #[test]
    fn remove_label_accepts_source_mailbox() {
        let p: RemoveLabelParams =
            serde_json::from_str(r#"{"label":"Rechnungen","uids":[5],"source_mailbox":"INBOX"}"#)
                .unwrap();
        assert_eq!(p.source_mailbox.as_deref(), Some("INBOX"));
        let p: RemoveLabelParams =
            serde_json::from_str(r#"{"label":"Rechnungen","uids":[5]}"#).unwrap();
        assert_eq!(p.source_mailbox, None);
    }

    #[tokio::test]
    async fn failed_tool_call_is_published_to_monitor() {
        use crate::monitor::Event;
        // port 1: nothing listens, so the call fails fast
        let cfg = Config::from_toml_str("username = \"me\"\nport = 1\naccept_invalid_certs = true")
            .unwrap();
        let hub = crate::monitor::Hub::new();
        let server = MailServer::new(Mail::new(cfg, "pw".into(), hub.clone()));
        let p = MessagesParams {
            mailbox: "INBOX".into(),
            uids: vec![3, 4],
            uidvalidity: None,
            dry_run: true,
        };
        assert!(server.trash_messages(Parameters(p)).await.is_err());
        let (snap, _) = hub.subscribe();
        let tool = snap
            .iter()
            .find_map(|e| match e {
                Event::Tool(t) => Some(t.clone()),
                _ => None,
            })
            .expect("tool event");
        assert_eq!(tool.tool, "trash_messages");
        assert!(!tool.ok && tool.dry_run);
        assert!(tool.summary.contains("INBOX"), "{}", tool.summary);
        assert!(
            tool.error.as_deref().unwrap().contains("Bridge"),
            "{:?}",
            tool.error
        );
    }

    #[test]
    fn search_params_flatten_criteria() {
        let p: SearchParams =
            serde_json::from_value(serde_json::json!({"from": "bob", "unread": true})).unwrap();
        assert_eq!(p.mailbox, "INBOX");
        assert_eq!(p.criteria.from.as_deref(), Some("bob"));
        assert_eq!(p.criteria.unread, Some(true));
    }
}
