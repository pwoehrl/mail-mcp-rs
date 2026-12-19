//! Parsing fetched messages into tool output, and building drafts.

use anyhow::Context;
use mail_builder::MessageBuilder;
use mail_parser::{Address, HeaderValue, MessageParser, MimeHeaders};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize)]
pub struct MessageSummary {
    pub uid: u32,
    pub mailbox: String,
    pub date: Option<String>,
    pub from: String,
    pub to: String,
    pub subject: String,
    pub flags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    /// Used internally to find the same message in another mailbox.
    #[serde(skip)]
    pub message_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AttachmentInfo {
    pub name: Option<String>,
    pub content_type: String,
    pub size: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct FullMessage {
    pub uid: u32,
    pub mailbox: String,
    pub date: Option<String>,
    pub from: String,
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub message_id: Option<String>,
    pub flags: Vec<String>,
    pub body: String,
    pub attachments: Vec<AttachmentInfo>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct DraftRequest {
    /// Recipient addresses.
    #[serde(default)]
    pub to: Vec<String>,
    /// CC addresses.
    #[serde(default)]
    pub cc: Vec<String>,
    /// Subject. For replies, "Re: " is added if missing; may be empty to reuse the original.
    #[serde(default)]
    pub subject: String,
    /// Plain-text body.
    pub body: String,
}

fn parse(raw: &[u8]) -> Option<mail_parser::Message<'_>> {
    MessageParser::default().parse(raw)
}

fn fmt_addr(a: Option<&Address<'_>>) -> String {
    a.map(|a| {
        a.iter()
            .filter_map(|x| match (x.name(), x.address()) {
                (Some(n), Some(e)) => Some(format!("{n} <{e}>")),
                (None, Some(e)) => Some(e.to_string()),
                (Some(n), None) => Some(n.to_string()),
                (None, None) => None,
            })
            .collect::<Vec<_>>()
            .join(", ")
    })
    .unwrap_or_default()
}

fn collapse(text: &str, max_chars: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= max_chars {
        joined
    } else {
        let mut out: String = joined.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

/// Summary from the raw header (optionally followed by the start of the body).
pub fn summarize(
    uid: u32,
    mailbox: &str,
    raw: &[u8],
    flags: Vec<String>,
    snippet_chars: usize,
) -> MessageSummary {
    let msg = parse(raw);
    let m = msg.as_ref();
    let snippet = if snippet_chars == 0 {
        None
    } else {
        m.and_then(|m| m.body_text(0))
            .map(|t| collapse(&t, snippet_chars))
            .filter(|s| !s.is_empty())
    };
    MessageSummary {
        uid,
        mailbox: mailbox.to_string(),
        date: m.and_then(|m| m.date()).map(|d| d.to_rfc3339()),
        from: fmt_addr(m.and_then(|m| m.from())),
        to: fmt_addr(m.and_then(|m| m.to())),
        subject: m.and_then(|m| m.subject()).unwrap_or_default().to_string(),
        flags,
        snippet,
        message_id: m.and_then(|m| m.message_id()).map(str::to_string),
    }
}

pub fn parse_full(uid: u32, mailbox: &str, raw: &[u8], flags: Vec<String>) -> FullMessage {
    let msg = parse(raw);
    let m = msg.as_ref();
    let attachments = m
        .map(|m| {
            m.attachments()
                .map(|a| AttachmentInfo {
                    name: a.attachment_name().map(str::to_string),
                    content_type: a
                        .content_type()
                        .map(|ct| match ct.subtype() {
                            Some(sub) => format!("{}/{}", ct.ctype(), sub),
                            None => ct.ctype().to_string(),
                        })
                        .unwrap_or_else(|| "application/octet-stream".into()),
                    size: a.body.len(),
                })
                .collect()
        })
        .unwrap_or_default();
    FullMessage {
        uid,
        mailbox: mailbox.to_string(),
        date: m.and_then(|m| m.date()).map(|d| d.to_rfc3339()),
        from: fmt_addr(m.and_then(|m| m.from())),
        to: fmt_addr(m.and_then(|m| m.to())),
        cc: fmt_addr(m.and_then(|m| m.cc())),
        subject: m.and_then(|m| m.subject()).unwrap_or_default().to_string(),
        message_id: m.and_then(|m| m.message_id()).map(str::to_string),
        flags,
        body: m
            .and_then(|m| m.body_text(0))
            .map(|t| t.into_owned())
            .unwrap_or_default(),
        attachments,
    }
}

fn header_ids(v: &HeaderValue<'_>) -> Vec<String> {
    match v {
        HeaderValue::Text(t) => vec![t.to_string()],
        HeaderValue::TextList(l) => l.iter().map(|t| t.to_string()).collect(),
        _ => vec![],
    }
}

/// Message-ID on the sender's domain, so the draft does not carry the local
/// hostname (mail-builder's default) once the user sends it.
fn new_message_id(from: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let domain = from
        .rsplit_once('@')
        .map(|(_, d)| d.trim_end_matches('>').trim())
        .filter(|d| !d.is_empty())
        .unwrap_or("mail-mcp-rs.invalid");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:x}.{:x}.{n}@{domain}", std::process::id())
}

/// RFC 5322 bytes for a draft. With `reply_to`, threads it as a reply.
/// Parses `local@domain.tld` or `Name <local@domain.tld>` into
/// (display name, address). A plausibility check, not full RFC 5322:
/// it catches typos and lists pasted into one entry.
fn parse_address(s: &str) -> Option<(Option<String>, String)> {
    let s = s.trim();
    let (name, addr) = match s.strip_suffix('>').and_then(|r| r.rsplit_once('<')) {
        Some((name, addr)) => {
            let name = name.trim();
            let name = name
                .strip_prefix('"')
                .and_then(|n| n.strip_suffix('"'))
                .unwrap_or(name)
                .trim();
            if name.contains(['<', '>']) {
                return None;
            }
            ((!name.is_empty()).then(|| name.to_string()), addr)
        }
        None => (None, s),
    };
    if addr
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || "<>(),;:\"[]\\".contains(c))
    {
        return None;
    }
    let (local, domain) = addr.split_once('@')?;
    let labels: Vec<&str> = domain.split('.').collect();
    if local.is_empty()
        || labels.len() < 2
        || labels.iter().any(|l| l.is_empty() || l.contains('@'))
    {
        return None;
    }
    Some((name, addr.to_string()))
}

fn address_list(
    addrs: Vec<(Option<String>, String)>,
) -> mail_builder::headers::address::Address<'static> {
    mail_builder::headers::address::Address::new_list(
        addrs
            .into_iter()
            .map(|(n, a)| mail_builder::headers::address::Address::new_address(n, a))
            .collect(),
    )
}

pub fn build_draft(
    from: &str,
    req: &DraftRequest,
    reply_to: Option<&[u8]>,
) -> anyhow::Result<Vec<u8>> {
    let mut invalid = Vec::new();
    let mut check = |list: &[String]| -> Vec<(Option<String>, String)> {
        list.iter()
            .filter_map(|a| {
                let parsed = parse_address(a);
                if parsed.is_none() {
                    invalid.push(format!("{a:?}"));
                }
                parsed
            })
            .collect()
    };
    let mut to = check(&req.to);
    let cc = check(&req.cc);
    if !invalid.is_empty() {
        anyhow::bail!(
            "invalid e-mail address(es): {} – expected local@domain.tld or Name <local@domain.tld>",
            invalid.join(", ")
        );
    }
    let mut subject = req.subject.trim().to_string();
    let mut in_reply_to: Option<String> = None;
    let mut references: Vec<String> = Vec::new();

    if let Some(raw) = reply_to {
        let orig = parse(raw).context("cannot parse the message being replied to")?;
        if to.is_empty() {
            let target = orig.reply_to().or_else(|| orig.from());
            if let Some(a) = target {
                to.extend(
                    a.iter()
                        .filter_map(|x| x.address())
                        .map(|x| (None, x.to_string())),
                );
            }
        }
        if subject.is_empty() {
            subject = orig.subject().unwrap_or_default().to_string();
        }
        let has_re = subject
            .get(..3)
            .is_some_and(|p| p.eq_ignore_ascii_case("re:"));
        if !has_re {
            subject = format!("Re: {subject}");
        }
        if let Some(id) = orig.message_id() {
            references = header_ids(orig.references());
            references.push(id.to_string());
            in_reply_to = Some(id.to_string());
        }
    }

    if to.is_empty() {
        anyhow::bail!("a draft needs at least one recipient in `to`");
    }

    let mut b = MessageBuilder::new()
        .message_id(new_message_id(from))
        .from(from.to_string())
        .to(address_list(to))
        .subject(subject)
        .text_body(req.body.clone());
    if !cc.is_empty() {
        b = b.cc(address_list(cc));
    }
    if let Some(id) = in_reply_to {
        b = b.in_reply_to(id).references(references);
    }
    b.write_to_vec().context("cannot serialize draft")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: &[u8] = b"From: Alice <alice@example.com>\r\n\
To: me@proton.me\r\n\
Subject: Hallo\r\n\
Date: Tue, 01 Dec 2026 10:00:00 +0100\r\n\
Message-ID: <id@x>\r\n\
\r\n\
Erste Zeile\r\n\
   zweite    Zeile mit viel Text danach\r\n";

    const HTML_WITH_ATTACHMENT: &[u8] = b"From: shop@example.com\r\n\
To: me@proton.me\r\n\
Subject: Rechnung\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b\"\r\n\
\r\n\
--b\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<html><body><p>Ihre <b>Rechnung</b></p></body></html>\r\n\
--b\r\n\
Content-Type: application/pdf; name=\"r.pdf\"\r\n\
Content-Disposition: attachment; filename=\"r.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--b--\r\n";

    #[test]
    fn summary_fields_and_truncated_snippet() {
        let s = summarize(7, "INBOX", PLAIN, vec!["\\Seen".into()], 20);
        assert_eq!(s.uid, 7);
        assert_eq!(s.from, "Alice <alice@example.com>");
        assert_eq!(s.to, "me@proton.me");
        assert_eq!(s.subject, "Hallo");
        assert!(s.date.as_deref().unwrap().starts_with("2026-12-01"));
        assert_eq!(s.snippet.as_deref(), Some("Erste Zeile zweite Z…"));
    }

    #[test]
    fn snippet_disabled_with_zero() {
        assert!(summarize(1, "INBOX", PLAIN, vec![], 0).snippet.is_none());
    }

    #[test]
    fn html_only_body_becomes_text_and_attachments_listed() {
        let m = parse_full(3, "INBOX", HTML_WITH_ATTACHMENT, vec![]);
        assert!(m.body.contains("Rechnung"), "{}", m.body);
        assert!(!m.body.contains("<p>"), "{}", m.body);
        assert_eq!(m.attachments.len(), 1);
        assert_eq!(m.attachments[0].name.as_deref(), Some("r.pdf"));
        assert_eq!(m.attachments[0].content_type, "application/pdf");
    }

    #[test]
    fn reply_draft_threads_and_prefixes_subject() {
        let req = DraftRequest {
            body: "Danke!".into(),
            ..Default::default()
        };
        let raw = build_draft("me@proton.me", &req, Some(PLAIN)).unwrap();
        let text = String::from_utf8(raw).unwrap();
        assert!(text.contains("In-Reply-To: <id@x>"), "{text}");
        assert!(text.contains("References: <id@x>"), "{text}");
        assert!(text.contains("Subject: Re: Hallo"), "{text}");
        assert!(
            text.contains("To: <alice@example.com>") || text.contains("alice@example.com"),
            "{text}"
        );
        assert!(text.contains("Danke!"));
    }

    #[test]
    fn reply_does_not_double_prefix() {
        let req = DraftRequest {
            subject: "Re: Hallo".into(),
            body: "x".into(),
            to: vec!["a@b.c".into()],
            ..Default::default()
        };
        let text =
            String::from_utf8(build_draft("me@proton.me", &req, Some(PLAIN)).unwrap()).unwrap();
        assert!(text.contains("Subject: Re: Hallo\r\n"), "{text}");
        assert!(!text.contains("Re: Re:"));
    }

    #[test]
    fn draft_message_id_uses_sender_domain_not_hostname() {
        let req = DraftRequest {
            to: vec!["a@b.c".into()],
            body: "x".into(),
            ..Default::default()
        };
        let text = String::from_utf8(build_draft("me@proton.me", &req, None).unwrap()).unwrap();
        let line = text
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("message-id:"))
            .expect("Message-ID");
        assert!(line.ends_with("@proton.me>"), "{line}");
    }

    #[test]
    fn new_draft_requires_recipient() {
        let req = DraftRequest {
            subject: "Hi".into(),
            body: "x".into(),
            ..Default::default()
        };
        assert!(build_draft("me@proton.me", &req, None).is_err());
    }

    #[test]
    fn draft_rejects_invalid_addresses() {
        let req = DraftRequest {
            to: vec!["ok@example.com".into(), "kaputt".into()],
            cc: vec!["a@b".into()],
            body: "x".into(),
            ..Default::default()
        };
        let err = build_draft("me@proton.me", &req, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("\"kaputt\""), "{err}");
        assert!(err.contains("\"a@b\""), "{err}");
        assert!(!err.contains("ok@example.com"), "{err}");
    }

    #[test]
    fn draft_accepts_display_name_addresses() {
        let req = DraftRequest {
            to: vec!["Alice Muster <alice@example.com>".into()],
            body: "x".into(),
            ..Default::default()
        };
        let raw = String::from_utf8(build_draft("me@proton.me", &req, None).unwrap()).unwrap();
        let to = raw.lines().find(|l| l.starts_with("To:")).unwrap();
        assert!(to.contains("Alice Muster"), "{to}");
        assert!(to.contains("<alice@example.com>"), "{to}");
        assert!(!to.contains("<Alice"), "{to}");
    }

    #[test]
    fn address_check() {
        for ok in [
            "a@b.de",
            "x.y+z@sub.example.org",
            "Name <a@b.de>",
            "\"N, M\" <a@b.de>",
        ] {
            assert!(parse_address(ok).is_some(), "{ok}");
        }
        for bad in [
            "",
            "a",
            "a@b",
            "@b.de",
            "a@.de",
            "a b@c.de",
            "a@b.de, c@d.de",
            "Name <a@b.de",
            "a@@b.de",
        ] {
            assert!(parse_address(bad).is_none(), "{bad}");
        }
    }
}
