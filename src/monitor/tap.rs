//! Write tap around the IMAP stream: reports each command line the client
//! sends, with the LOGIN password redacted and literal payloads (e.g. the
//! draft body in APPEND) left out. Server responses are not reported, so
//! no mail content reaches the monitor.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::{Event, Hub};

#[derive(Debug, Default)]
pub struct LineAssembler {
    buf: Vec<u8>,
    skip: usize,
    last_literal: usize,
    /// A `{n}` literal was announced and the server's `+` has not arrived yet.
    awaiting_continuation: bool,
}

impl LineAssembler {
    /// Feeds bytes received from the server. While a synchronizing literal
    /// waits for the server's `+`, a tagged response instead means the server
    /// refused the command and the literal will never be sent.
    pub fn on_read(&mut self, data: &[u8]) -> Vec<String> {
        if !self.awaiting_continuation {
            return Vec::new();
        }
        for line in data.split(|&b| b == b'\n') {
            match line.first() {
                Some(b'+') => {
                    self.awaiting_continuation = false;
                    return Vec::new();
                }
                Some(b'*') | None | Some(b'\r') => continue,
                Some(_) => {
                    self.awaiting_continuation = false;
                    self.skip = 0;
                    return vec!["[literal refused by server]".into()];
                }
            }
        }
        Vec::new()
    }

    /// Feeds sent bytes; returns completed, sanitized lines.
    pub fn push(&mut self, mut data: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        while !data.is_empty() {
            if self.skip > 0 {
                let n = self.skip.min(data.len());
                self.skip -= n;
                self.awaiting_continuation = false;
                data = &data[n..];
                if self.skip == 0 {
                    out.push(format!("[{} bytes literal]", self.last_literal));
                }
                continue;
            }
            match data.iter().position(|&b| b == b'\n') {
                Some(i) => {
                    self.buf.extend_from_slice(&data[..i]);
                    data = &data[i + 1..];
                    let raw = std::mem::take(&mut self.buf);
                    let line = String::from_utf8_lossy(&raw)
                        .trim_end_matches('\r')
                        .to_string();
                    let literal = literal_size(&line);
                    let non_sync = line.ends_with("+}");
                    if !line.is_empty() {
                        out.push(sanitize(line));
                    }
                    match literal {
                        Some(0) => out.push("[0 bytes literal]".into()),
                        Some(n) => {
                            self.skip = n;
                            self.last_literal = n;
                            self.awaiting_continuation = !non_sync;
                        }
                        None => {}
                    }
                }
                None => {
                    self.buf.extend_from_slice(data);
                    data = &[];
                }
            }
        }
        out
    }
}

/// `{n}` or `{n+}` at the end of a command line announces an n-byte literal.
fn literal_size(line: &str) -> Option<usize> {
    let inner = line.strip_suffix('}')?;
    let start = inner.rfind('{')?;
    inner[start + 1..].trim_end_matches('+').parse().ok()
}

fn sanitize(line: String) -> String {
    let mut parts = line.splitn(3, ' ');
    let tag = parts.next().unwrap_or_default();
    match parts.next() {
        Some(cmd)
            if cmd.eq_ignore_ascii_case("LOGIN") || cmd.eq_ignore_ascii_case("AUTHENTICATE") =>
        {
            format!("{tag} {cmd} <redacted>")
        }
        _ => line,
    }
}

/// Stream wrapper that reports sent command lines to the hub.
pub struct Tap<S> {
    inner: S,
    lines: LineAssembler,
    hub: Arc<Hub>,
}

impl<S> Tap<S> {
    pub fn new(inner: S, hub: Arc<Hub>) -> Self {
        Self {
            inner,
            lines: LineAssembler::default(),
            hub,
        }
    }
}

impl<S> std::fmt::Debug for Tap<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tap")
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Tap<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let before = buf.filled().len();
        let res = Pin::new(&mut this.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &res {
            // Only used to notice a refused literal; nothing read is published.
            for line in this.lines.on_read(&buf.filled()[before..]) {
                this.hub.publish(Event::Imap {
                    ts: super::now(),
                    line,
                });
            }
        }
        res
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Tap<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        let res = Pin::new(&mut this.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = &res {
            for line in this.lines.push(&buf[..*n]) {
                this.hub.publish(Event::Imap {
                    ts: super::now(),
                    line,
                });
            }
        }
        res
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_split_across_pushes() {
        let mut a = LineAssembler::default();
        assert!(a.push(b"A1 SEL").is_empty());
        assert_eq!(a.push(b"ECT \"INBOX\"\r\nA2 NO"), ["A1 SELECT \"INBOX\""]);
        assert_eq!(a.push(b"OP\r\n"), ["A2 NOOP"]);
    }

    #[test]
    fn login_is_redacted() {
        let mut a = LineAssembler::default();
        let out = a.push(b"A0001 LOGIN \"me@proton.me\" \"s3cret\"\r\n");
        assert_eq!(out, ["A0001 LOGIN <redacted>"]);
        let out = a.push(b"a2 login me pw\r\n");
        assert_eq!(out, ["a2 login <redacted>"]);
    }

    #[test]
    fn literal_payload_is_left_out() {
        let mut a = LineAssembler::default();
        let out = a.push(b"A3 APPEND \"Drafts\" (\\Draft) {11}\r\nHello");
        assert_eq!(out, ["A3 APPEND \"Drafts\" (\\Draft) {11}"]);
        let out = a.push(b" World\r\nA4 NOOP\r\n");
        assert_eq!(out, ["[11 bytes literal]", "A4 NOOP"]);
    }

    #[test]
    fn refused_append_does_not_swallow_next_command() {
        let mut a = LineAssembler::default();
        a.push(b"A3 APPEND \"Nope\" (\\Draft) {11}\r\n");
        assert_eq!(
            a.on_read(b"A3 NO [TRYCREATE] no such mailbox\r\n"),
            ["[literal refused by server]"]
        );
        assert_eq!(a.push(b"A4 NOOP\r\n"), ["A4 NOOP"]);
    }

    #[test]
    fn continuation_keeps_literal_hidden() {
        let mut a = LineAssembler::default();
        a.push(b"A3 APPEND \"Drafts\" {5}\r\n");
        assert!(a.on_read(b"+ go ahead\r\n").is_empty());
        assert_eq!(
            a.push(b"Hello\r\nA4 NOOP\r\n"),
            ["[5 bytes literal]", "A4 NOOP"]
        );
    }

    #[test]
    fn untagged_data_while_waiting_is_ignored() {
        let mut a = LineAssembler::default();
        a.push(b"A3 APPEND \"Drafts\" {5}\r\n");
        assert!(a.on_read(b"* 3 EXISTS\r\n").is_empty());
        assert!(a.on_read(b"+ ok\r\n").is_empty());
        assert_eq!(a.push(b"Hello\r\n"), ["[5 bytes literal]"]);
    }

    #[test]
    fn non_synchronizing_literal_is_left_out() {
        let mut a = LineAssembler::default();
        let out = a.push(b"A5 APPEND \"Drafts\" {3+}\r\nabc\r\n");
        assert_eq!(out, ["A5 APPEND \"Drafts\" {3+}", "[3 bytes literal]"]);
    }
}
