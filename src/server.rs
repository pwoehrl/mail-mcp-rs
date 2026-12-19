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
use crate::query::SearchCriteria;

const INSTRUCTIONS: &str = "\
Organizes a Proton Mail mailbox through Proton Mail Bridge (IMAP).
- Labels are mailboxes named 'Labels/<name>'; a message can carry many labels. \
Folders are 'Folders/<name>'; system folders are INBOX, Archive, Sent, Drafts, Spam, Trash, Starred, All Mail. \
A message lives in exactly one folder.
- Message UIDs belong to one mailbox. Always pass the mailbox the UIDs came from. \
To remove a label, use UIDs from search_messages with mailbox 'Labels/<name>'. \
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
    /// UIDs within the label's mailbox ('Labels/<name>'), not INBOX UIDs.
    pub uids: Vec<u32>,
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

fn report(action: String, dry_run: bool, msgs: Vec<MessageSummary>) -> Result<String, String> {
    let messages: Vec<Affected> = msgs
        .into_iter()
        .map(|m| Affected { uid: m.uid, from: m.from, subject: m.subject })
        .collect();
    json(&MutationReport { action, dry_run, count: messages.len(), messages })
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

#[tool_router]
impl MailServer {
    pub fn new(mail: Mail) -> Self {
        Self { mail: Arc::new(mail), tool_router: Self::tool_router() }
    }

    #[tool(
        description = "List all mailboxes (system folders, Folders/…, Labels/…) with total and unread counts.",
        annotations(read_only_hint = true)
    )]
    async fn list_mailboxes(&self) -> Result<String, String> {
        json(&self.mail.list_mailboxes().await.map_err(err)?)
    }

    #[tool(
        description = "Search a mailbox. Returns newest messages first with UID, sender, subject, flags and a short snippet. Does not mark messages as read.",
        annotations(read_only_hint = true)
    )]
    async fn search_messages(&self, Parameters(p): Parameters<SearchParams>) -> Result<String, String> {
        let limit = p.limit.unwrap_or(self.mail.max_results());
        json(&self.mail.search(&p.mailbox, &p.criteria, limit).await.map_err(err)?)
    }

    #[tool(
        description = "Get one message as plain text (HTML is converted), with attachment names. Does not mark it as read.",
        annotations(read_only_hint = true)
    )]
    async fn get_message(&self, Parameters(p): Parameters<MessageRef>) -> Result<String, String> {
        json(&self.mail.get_message(&p.mailbox, p.uid).await.map_err(err)?)
    }

    #[tool(
        description = "Add a Proton label to messages. The messages stay where they are. The label must exist (see create_label).",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true)
    )]
    async fn add_label(&self, Parameters(p): Parameters<AddLabelParams>) -> Result<String, String> {
        let target = bridge::label_mailbox(&p.label).map_err(err)?;
        let msgs = self.mail.copy(&p.mailbox, &p.uids, &target, p.uidvalidity, p.dry_run).await.map_err(err)?;
        report(format!("add label {target}"), p.dry_run, msgs)
    }

    #[tool(
        description = "Remove a Proton label from messages. Only the label is removed; the messages are not deleted. UIDs must come from the label's mailbox 'Labels/<name>'.",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true)
    )]
    async fn remove_label(&self, Parameters(p): Parameters<RemoveLabelParams>) -> Result<String, String> {
        let label_box = bridge::label_mailbox(&p.label).map_err(err)?;
        let msgs = self.mail.remove_from_label(&label_box, &p.uids, p.uidvalidity, p.dry_run).await.map_err(err)?;
        report(format!("remove label {label_box}"), p.dry_run, msgs)
    }

    #[tool(
        description = "Move messages to a folder: a system folder (INBOX, Archive, Spam, …) or a custom folder (Folders/<name>).",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn move_messages(&self, Parameters(p): Parameters<MoveParams>) -> Result<String, String> {
        let target = bridge::folder_mailbox(&p.target).map_err(err)?;
        let msgs = self.mail.move_to(&p.mailbox, &p.uids, &target, p.uidvalidity, p.dry_run).await.map_err(err)?;
        report(format!("move to {target}"), p.dry_run, msgs)
    }

    #[tool(
        description = "Move messages to Archive.",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn archive_messages(&self, Parameters(p): Parameters<MessagesParams>) -> Result<String, String> {
        let msgs = self.mail.move_to(&p.mailbox, &p.uids, bridge::ARCHIVE, p.uidvalidity, p.dry_run).await.map_err(err)?;
        report("move to Archive".into(), p.dry_run, msgs)
    }

    #[tool(
        description = "Move messages to Trash (recoverable; nothing is permanently deleted).",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn trash_messages(&self, Parameters(p): Parameters<MessagesParams>) -> Result<String, String> {
        let msgs = self.mail.move_to(&p.mailbox, &p.uids, bridge::TRASH, p.uidvalidity, p.dry_run).await.map_err(err)?;
        report("move to Trash".into(), p.dry_run, msgs)
    }

    #[tool(
        description = "Mark messages read/unread and/or starred/unstarred.",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true)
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
        if add.is_empty() && remove.is_empty() {
            return Err("set `read` and/or `starred`".into());
        }
        let msgs = self
            .mail
            .store_flags(&p.mailbox, &p.uids, &add, &remove, p.uidvalidity, p.dry_run)
            .await
            .map_err(err)?;
        let mut what = add.iter().map(|f| format!("+{f}")).collect::<Vec<_>>();
        what.extend(remove.iter().map(|f| format!("-{f}")));
        report(format!("flags {}", what.join(" ")), p.dry_run, msgs)
    }

    #[tool(
        description = "Create a new Proton label.",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false)
    )]
    async fn create_label(&self, Parameters(p): Parameters<NameParams>) -> Result<String, String> {
        let name = bridge::label_mailbox(&p.name).map_err(err)?;
        self.mail.create_mailbox(&name).await.map_err(err)?;
        Ok(format!("created {name}"))
    }

    #[tool(
        description = "Create a new custom folder (Folders/<name>).",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false)
    )]
    async fn create_folder(&self, Parameters(p): Parameters<NameParams>) -> Result<String, String> {
        let name = bridge::folder_mailbox(&p.name).map_err(err)?;
        if bridge::classify(&name) != bridge::MailboxKind::Folder {
            return Err(format!("{name:?} is a system folder"));
        }
        self.mail.create_mailbox(&name).await.map_err(err)?;
        Ok(format!("created {name}"))
    }

    #[tool(
        description = "Save a plain-text draft in Drafts (it is NOT sent; the user reviews and sends it in Proton Mail). With reply_to, it becomes a threaded reply.",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false)
    )]
    async fn create_draft(&self, Parameters(p): Parameters<DraftParams>) -> Result<String, String> {
        let original = match &p.reply_to {
            Some(r) => Some(self.mail.raw(&r.mailbox, r.uid).await.map_err(err)?),
            None => None,
        };
        let raw = build_draft(self.mail.username(), &p.draft, original.as_deref()).map_err(err)?;
        self.mail.append_draft(&raw).await.map_err(err)?;
        Ok("draft saved in Drafts – review and send it in Proton Mail".into())
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for MailServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")))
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
        let server = MailServer::new(Mail::new(cfg, "pw".into()));
        let mut names: Vec<String> =
            server.tool_router.list_all().into_iter().map(|t| t.name.to_string()).collect();
        names.sort();
        assert_eq!(
            names,
            [
                "add_label", "archive_messages", "create_draft", "create_folder", "create_label",
                "get_message", "list_mailboxes", "move_messages", "remove_label", "search_messages",
                "set_flags", "trash_messages",
            ]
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
