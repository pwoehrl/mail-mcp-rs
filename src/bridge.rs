//! Proton Mail Bridge mailbox semantics.
//!
//! The Bridge exposes Proton labels as IMAP mailboxes under `Labels/` and
//! custom folders under `Folders/`. A message can be in many label
//! mailboxes but in only one folder (or system folder) at a time.

use anyhow::bail;
use serde::Serialize;

pub const INBOX: &str = "INBOX";
pub const ARCHIVE: &str = "Archive";
pub const TRASH: &str = "Trash";
pub const DRAFTS: &str = "Drafts";
pub const ALL_MAIL: &str = "All Mail";
pub const LABEL_PREFIX: &str = "Labels/";
pub const FOLDER_PREFIX: &str = "Folders/";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MailboxKind {
    System,
    Folder,
    Label,
}

/// System mailboxes the Bridge exposes at the top level.
const SYSTEM: &[&str] = &[
    INBOX, "Sent", DRAFTS, ARCHIVE, "Spam", TRASH, "Starred", ALL_MAIL,
];

fn system_name(name: &str) -> Option<&'static str> {
    SYSTEM
        .iter()
        .copied()
        .find(|s| s.eq_ignore_ascii_case(name))
}

/// Whether two names denote the same mailbox: system folders compare
/// case-insensitively ("inbox" = "INBOX"), everything else exactly.
pub fn same_mailbox(a: &str, b: &str) -> bool {
    match (system_name(a), system_name(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

pub fn classify(name: &str) -> MailboxKind {
    if name.starts_with(LABEL_PREFIX) {
        MailboxKind::Label
    } else if name.starts_with(FOLDER_PREFIX) {
        MailboxKind::Folder
    } else {
        MailboxKind::System
    }
}

fn check_name(name: &str) -> anyhow::Result<()> {
    if name.trim().is_empty() {
        bail!("name must not be empty");
    }
    if name.chars().any(|c| c.is_control()) {
        bail!("name must not contain control characters");
    }
    Ok(())
}

/// Mailbox name for a Proton label, given either `X` or `Labels/X`.
/// Proton labels are flat, so `/` inside the label name is rejected.
pub fn label_mailbox(label: &str) -> anyhow::Result<String> {
    let bare = label.strip_prefix(LABEL_PREFIX).unwrap_or(label);
    check_name(bare)?;
    if bare.contains('/') {
        bail!("label names cannot contain '/': {label:?}");
    }
    Ok(format!("{LABEL_PREFIX}{bare}"))
}

/// Mailbox name for a move target: a system folder (`Archive`, `INBOX`, ...)
/// keeps its name, anything else is a custom folder under `Folders/`.
pub fn folder_mailbox(folder: &str) -> anyhow::Result<String> {
    check_name(folder)?;
    if let Some(sys) = system_name(folder) {
        // Sent and Drafts are filled by Proton itself; Starred and All Mail
        // are virtual views. Moving into them has no clear meaning.
        if [INBOX, ARCHIVE, "Spam", TRASH].contains(&sys) {
            return Ok(sys.to_string());
        }
        bail!("{sys:?} is not a valid target; use INBOX, Archive, Spam, Trash or a custom folder");
    }
    if folder.starts_with(LABEL_PREFIX) {
        bail!("{folder:?} is a label, not a folder; use add_label/remove_label");
    }
    let bare = folder.strip_prefix(FOLDER_PREFIX).unwrap_or(folder);
    check_name(bare)?;
    Ok(format!("{FOLDER_PREFIX}{bare}"))
}

/// UTF-8 mailbox name to IMAP modified UTF-7 (RFC 3501 5.1.3).
pub fn encode_mailbox(name: &str) -> String {
    utf7_imap::encode_utf7_imap(name.to_string())
}

/// IMAP modified UTF-7 mailbox name to UTF-8.
pub fn decode_mailbox(name: &str) -> String {
    utf7_imap::decode_utf7_imap(name.to_string())
}

/// IMAP UID set (`1:3,5,9`) from a list of UIDs.
pub fn uid_set(uids: &[u32]) -> anyhow::Result<String> {
    if uids.is_empty() {
        bail!("no message UIDs given");
    }
    if uids.contains(&0) {
        bail!("0 is not a valid UID");
    }
    let mut v = uids.to_vec();
    v.sort_unstable();
    v.dedup();
    let mut parts = Vec::new();
    let mut i = 0;
    while i < v.len() {
        let start = v[i];
        let mut end = start;
        while i + 1 < v.len() && v[i + 1] == end + 1 {
            i += 1;
            end = v[i];
        }
        parts.push(if start == end {
            start.to_string()
        } else {
            format!("{start}:{end}")
        });
        i += 1;
    }
    Ok(parts.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uid_set_compresses_ranges() {
        assert_eq!(uid_set(&[5, 1, 2, 3, 9, 9]).unwrap(), "1:3,5,9");
        assert_eq!(uid_set(&[7]).unwrap(), "7");
    }

    #[test]
    fn uid_set_rejects_empty_and_zero() {
        assert!(uid_set(&[]).is_err());
        assert!(uid_set(&[0]).is_err());
    }

    #[test]
    fn label_names() {
        assert_eq!(label_mailbox("Rechnungen").unwrap(), "Labels/Rechnungen");
        assert_eq!(label_mailbox("Labels/X").unwrap(), "Labels/X");
        assert!(label_mailbox("a/b").is_err());
        assert!(label_mailbox("  ").is_err());
        assert!(label_mailbox("Labels/").is_err());
    }

    #[test]
    fn folder_names() {
        assert_eq!(folder_mailbox("Archive").unwrap(), "Archive");
        assert_eq!(folder_mailbox("inbox").unwrap(), "INBOX");
        assert_eq!(folder_mailbox("Projekte").unwrap(), "Folders/Projekte");
        assert_eq!(
            folder_mailbox("Folders/Projekte").unwrap(),
            "Folders/Projekte"
        );
        assert!(folder_mailbox("Labels/X").is_err());
        assert!(folder_mailbox("").is_err());
        assert_eq!(folder_mailbox("spam").unwrap(), "Spam");
        assert_eq!(folder_mailbox("Trash").unwrap(), "Trash");
    }

    #[test]
    fn virtual_or_special_folders_are_not_move_targets() {
        for f in ["All Mail", "Starred", "Sent", "Drafts", "all mail"] {
            assert!(folder_mailbox(f).is_err(), "{f}");
        }
    }

    #[test]
    fn mailbox_names_use_modified_utf7() {
        assert_eq!(encode_mailbox("Labels/Bücher"), "Labels/B&APw-cher");
        assert_eq!(decode_mailbox("Labels/B&APw-cher"), "Labels/Bücher");
        assert_eq!(encode_mailbox("All Mail"), "All Mail");
        assert_eq!(decode_mailbox(&encode_mailbox("A & B")), "A & B");
    }

    #[test]
    fn same_mailbox_ignores_case_only_for_system_folders() {
        assert!(same_mailbox("inbox", "INBOX"));
        assert!(same_mailbox("archive", "Archive"));
        assert!(!same_mailbox("INBOX", "Archive"));
        assert!(same_mailbox("Folders/A", "Folders/A"));
        assert!(!same_mailbox("Folders/a", "Folders/A"));
    }

    #[test]
    fn classify_mailboxes() {
        assert_eq!(classify("Labels/X"), MailboxKind::Label);
        assert_eq!(classify("Folders/X"), MailboxKind::Folder);
        assert_eq!(classify("INBOX"), MailboxKind::System);
        assert_eq!(classify("All Mail"), MailboxKind::System);
    }
}
