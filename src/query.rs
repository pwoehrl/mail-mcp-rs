//! Structured search criteria to IMAP SEARCH strings.

use anyhow::{Context, bail};
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct SearchCriteria {
    /// Sender contains this text.
    #[serde(default)]
    pub from: Option<String>,
    /// Recipient contains this text.
    #[serde(default)]
    pub to: Option<String>,
    /// Subject contains this text.
    #[serde(default)]
    pub subject: Option<String>,
    /// Headers or body contain this text.
    #[serde(default)]
    pub text: Option<String>,
    /// Received on or after this date (YYYY-MM-DD).
    #[serde(default)]
    pub since: Option<String>,
    /// Received before this date (YYYY-MM-DD).
    #[serde(default)]
    pub before: Option<String>,
    /// true: only unread, false: only read.
    #[serde(default)]
    pub unread: Option<bool>,
    /// true: only starred, false: only unstarred.
    #[serde(default)]
    pub flagged: Option<bool>,
}

/// Short human-readable form for the monitor, e.g. `from="bob" unread`.
pub fn describe(c: &SearchCriteria) -> String {
    let mut parts = Vec::new();
    for (k, v) in [
        ("from", &c.from),
        ("to", &c.to),
        ("subject", &c.subject),
        ("text", &c.text),
        ("since", &c.since),
        ("before", &c.before),
    ] {
        if let Some(v) = v {
            parts.push(format!("{k}={v:?}"));
        }
    }
    match c.unread {
        Some(true) => parts.push("ungelesen".into()),
        Some(false) => parts.push("gelesen".into()),
        None => {}
    }
    if c.flagged == Some(true) {
        parts.push("Stern".into());
    }
    parts.join(" ")
}

pub fn to_imap_search(c: &SearchCriteria) -> anyhow::Result<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut non_ascii = false;
    for (key, val) in [
        ("FROM", &c.from),
        ("TO", &c.to),
        ("SUBJECT", &c.subject),
        ("TEXT", &c.text),
    ] {
        if let Some(v) = val {
            non_ascii |= !v.is_ascii();
            parts.push(format!("{key} {}", quote(v)?));
        }
    }
    if let Some(d) = &c.since {
        parts.push(format!("SINCE {}", imap_date(d)?));
    }
    if let Some(d) = &c.before {
        parts.push(format!("BEFORE {}", imap_date(d)?));
    }
    match c.unread {
        Some(true) => parts.push("UNSEEN".into()),
        Some(false) => parts.push("SEEN".into()),
        None => {}
    }
    match c.flagged {
        Some(true) => parts.push("FLAGGED".into()),
        Some(false) => parts.push("UNFLAGGED".into()),
        None => {}
    }
    if parts.is_empty() {
        return Ok("ALL".into());
    }
    let q = parts.join(" ");
    Ok(if non_ascii {
        format!("CHARSET UTF-8 {q}")
    } else {
        q
    })
}

/// IMAP quoted string. CR, LF and NUL cannot appear in a quoted string,
/// so they are rejected instead of being smuggled into the command.
pub(crate) fn quote(v: &str) -> anyhow::Result<String> {
    if v.chars().any(|ch| matches!(ch, '\r' | '\n' | '\0')) {
        bail!("search text must not contain line breaks");
    }
    Ok(format!(
        "\"{}\"",
        v.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

fn imap_date(d: &str) -> anyhow::Result<String> {
    let date = chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d")
        .with_context(|| format!("invalid date {d:?}, expected YYYY-MM-DD"))?;
    Ok(date.format("%d-%b-%Y").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_is_all() {
        assert_eq!(to_imap_search(&SearchCriteria::default()).unwrap(), "ALL");
    }

    #[test]
    fn combines_criteria() {
        let c = SearchCriteria {
            from: Some("bob".into()),
            unread: Some(true),
            ..Default::default()
        };
        assert_eq!(to_imap_search(&c).unwrap(), r#"FROM "bob" UNSEEN"#);
        let c = SearchCriteria {
            unread: Some(false),
            flagged: Some(true),
            ..Default::default()
        };
        assert_eq!(to_imap_search(&c).unwrap(), "SEEN FLAGGED");
    }

    #[test]
    fn dates_use_imap_format() {
        let c = SearchCriteria {
            since: Some("2026-03-05".into()),
            before: Some("2026-12-01".into()),
            ..Default::default()
        };
        assert_eq!(
            to_imap_search(&c).unwrap(),
            "SINCE 05-Mar-2026 BEFORE 01-Dec-2026"
        );
        let bad = SearchCriteria {
            since: Some("05.03.2026".into()),
            ..Default::default()
        };
        assert!(to_imap_search(&bad).is_err());
    }

    #[test]
    fn quotes_are_escaped() {
        let c = SearchCriteria {
            subject: Some("a\"b\\c".into()),
            ..Default::default()
        };
        assert_eq!(to_imap_search(&c).unwrap(), r#"SUBJECT "a\"b\\c""#);
    }

    #[test]
    fn line_breaks_rejected() {
        let c = SearchCriteria {
            text: Some("x\r\nA1 DELETE INBOX".into()),
            ..Default::default()
        };
        assert!(to_imap_search(&c).is_err());
    }

    #[test]
    fn non_ascii_declares_utf8_charset() {
        let c = SearchCriteria {
            subject: Some("Grüße".into()),
            ..Default::default()
        };
        assert_eq!(
            to_imap_search(&c).unwrap(),
            "CHARSET UTF-8 SUBJECT \"Grüße\""
        );
    }
}
