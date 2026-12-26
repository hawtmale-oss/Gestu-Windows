use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use gestu_llm::stream::ToolSchema;
use gestu_storage::{
    EmailAccountConfig, EmailAccountStore, EmailProviderPreset, EmailSyncState,
    detect_email_provider,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::gates::DestructiveActionType;
use crate::registry::{Tool, ToolContext, ToolEffect};

#[cfg(test)]
mod action_tests;
mod actions;
pub use actions::{MarkEmailReadTool, MoveEmailTool, ReplyEmailTool};

const NET_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_EMAIL_BODY_CHARS: usize = 16_000;
const MAX_LIST_EMAILS: usize = 50;
const LIST_MAILBOXES: &str = r#"LIST "" "*""#;
const MAX_MAILBOXES: usize = 4096;

const TOTAL_PRIVACY_EMAIL_ERR: &str = "Blocked by Total Privacy Mode: email tools are disabled.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailMessageSummary {
    pub uid: u32,
    pub subject: String,
    pub from: String,
    pub date: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailMessageDetail {
    pub uid: u32,
    #[serde(
        rename = "message_id",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub references: Option<String>,
    pub subject: String,
    pub from: String,
    pub to: String,
    pub date: String,
    pub body: String,
}

// --- Protocol Validation & Formatting Helpers ---

pub fn validate_no_crlf(label: &str, value: &str) -> Result<String, String> {
    if value.contains('\r') || value.contains('\n') || value.contains('\0') {
        return Err(format!(
            "{label} must not contain CR, LF, or NUL characters"
        ));
    }
    Ok(value.trim().to_string())
}

pub fn validate_email_address(raw: &str) -> Result<String, String> {
    let clean = validate_no_crlf("email address", raw)?;
    let Some((local, domain)) = clean.split_once('@') else {
        return Err(format!("Invalid email address '{clean}'"));
    };
    if local.is_empty()
        || domain.is_empty()
        || !domain.contains('.')
        || clean.contains(char::is_whitespace)
        || clean.contains('<')
        || clean.contains('>')
    {
        return Err(format!("Invalid email address '{clean}'"));
    }
    Ok(clean)
}

pub fn imap_quote(input: &str) -> Result<String, String> {
    let clean = validate_no_crlf("IMAP argument", input)?;
    let escaped = clean.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("\"{escaped}\""))
}

/// Formats an RFC 5322 message body with RFC 5321 dot-stuffing for SMTP `DATA`.
pub fn format_smtp_message(
    from: &str,
    to: &[String],
    cc: &[String],
    subject: &str,
    body: &str,
) -> Result<String, String> {
    let from_clean = validate_email_address(from)?;
    let subj_clean = validate_no_crlf("subject", subject)?;
    if to.is_empty() {
        return Err("At least one recipient is required".to_string());
    }
    let mut validated_to = Vec::with_capacity(to.len());
    for addr in to {
        validated_to.push(validate_email_address(addr)?);
    }
    let mut validated_cc = Vec::with_capacity(cc.len());
    for addr in cc {
        validated_cc.push(validate_email_address(addr)?);
    }

    let mut msg = String::new();
    msg.push_str(&format!("From: <{from_clean}>\r\n"));
    msg.push_str(&format!("To: {}\r\n", validated_to.join(", ")));
    if !validated_cc.is_empty() {
        msg.push_str(&format!("Cc: {}\r\n", validated_cc.join(", ")));
    }
    msg.push_str(&format!("Subject: {subj_clean}\r\n"));
    msg.push_str("MIME-Version: 1.0\r\n");
    msg.push_str("Content-Type: text/plain; charset=UTF-8\r\n");
    msg.push_str("\r\n");

    let normalized_body = body.replace("\r\n", "\n").replace('\r', "\n");
    for line in normalized_body.split('\n') {
        if line.starts_with('.') {
            msg.push('.');
        }
        msg.push_str(line);
        msg.push_str("\r\n");
    }
    msg.push_str(".\r\n");
    Ok(msg)
}

pub fn parse_imap_search_uids(lines: &[String]) -> Vec<u32> {
    let mut uids = Vec::new();
    for line in lines {
        if let Some(rest) = line.trim().strip_prefix("* SEARCH") {
            for tok in rest.split_whitespace() {
                if let Ok(uid) = tok.parse::<u32>() {
                    uids.push(uid);
                }
            }
        }
    }
    uids
}

pub fn parse_email_headers(raw: &str) -> (String, String, String, String) {
    let mut subject = String::new();
    let mut from = String::new();
    let mut to = String::new();
    let mut date = String::new();

    for line in raw.replace("\r\n", "\n").lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let val = v.trim().to_string();
        match k.trim().to_ascii_lowercase().as_str() {
            "subject" if subject.is_empty() => subject = val,
            "from" if from.is_empty() => from = val,
            "to" if to.is_empty() => to = val,
            "date" if date.is_empty() => date = val,
            _ => {}
        }
    }
    (subject, from, to, date)
}

// --- Async TLS Stream Abstraction ---

enum MailStream {
    Plain(BufReader<TcpStream>),
    Tls(Box<BufReader<tokio_native_tls::TlsStream<TcpStream>>>),
}

impl MailStream {
    async fn connect_plain(host: &str, port: u16) -> Result<Self, String> {
        let tcp = tokio::time::timeout(NET_TIMEOUT, TcpStream::connect((host, port)))
            .await
            .map_err(|_| format!("Timed out connecting to {host}:{port}"))?
            .map_err(|e| format!("Failed connecting to {host}:{port}: {e}"))?;
        Ok(Self::Plain(BufReader::new(tcp)))
    }

    async fn connect_tls(host: &str, port: u16) -> Result<Self, String> {
        let tcp = tokio::time::timeout(NET_TIMEOUT, TcpStream::connect((host, port)))
            .await
            .map_err(|_| format!("Timed out connecting to {host}:{port}"))?
            .map_err(|e| format!("Failed connecting to {host}:{port}: {e}"))?;
        let connector =
            native_tls::TlsConnector::new().map_err(|e| format!("TLS init error: {e}"))?;
        let tls = tokio::time::timeout(
            NET_TIMEOUT,
            tokio_native_tls::TlsConnector::from(connector).connect(host, tcp),
        )
        .await
        .map_err(|_| format!("TLS handshake timed out for {host}:{port}"))?
        .map_err(|e| format!("TLS handshake failed for {host}:{port}: {e}"))?;
        Ok(Self::Tls(Box::new(BufReader::new(tls))))
    }

    async fn upgrade_starttls(self, host: &str) -> Result<Self, String> {
        let Self::Plain(reader) = self else {
            return Ok(self);
        };
        let tcp = reader.into_inner();
        let connector =
            native_tls::TlsConnector::new().map_err(|e| format!("TLS init error: {e}"))?;
        let tls = tokio::time::timeout(
            NET_TIMEOUT,
            tokio_native_tls::TlsConnector::from(connector).connect(host, tcp),
        )
        .await
        .map_err(|_| format!("STARTTLS handshake timed out for {host}"))?
        .map_err(|e| format!("STARTTLS handshake failed for {host}: {e}"))?;
        Ok(Self::Tls(Box::new(BufReader::new(tls))))
    }

    async fn read_line(&mut self) -> Result<String, String> {
        let mut line = String::new();
        let n = tokio::time::timeout(NET_TIMEOUT, async {
            match self {
                Self::Plain(r) => r.read_line(&mut line).await,
                Self::Tls(r) => r.read_line(&mut line).await,
            }
        })
        .await
        .map_err(|_| "Timed out waiting for mail server response".to_string())?
        .map_err(|e| format!("Mail server read error: {e}"))?;
        if n == 0 {
            return Err("Mail server closed connection unexpectedly".to_string());
        }
        Ok(line)
    }

    async fn read_exact_bytes(&mut self, len: usize) -> Result<Vec<u8>, String> {
        let capped = len.min(2 * 1024 * 1024);
        let mut buf = vec![0u8; capped];
        tokio::time::timeout(NET_TIMEOUT, async {
            match self {
                Self::Plain(r) => read_exact_generic(r, &mut buf).await,
                Self::Tls(r) => read_exact_generic(r, &mut buf).await,
            }
        })
        .await
        .map_err(|_| "Timed out reading mail literal".to_string())?
        .map_err(|e| format!("Mail server literal read error: {e}"))?;
        Ok(buf)
    }

    async fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        tokio::time::timeout(NET_TIMEOUT, async {
            match self {
                Self::Plain(r) => write_flush_generic(r.get_mut(), data).await,
                Self::Tls(r) => write_flush_generic(r.get_mut(), data).await,
            }
        })
        .await
        .map_err(|_| "Timed out writing to mail server".to_string())?
        .map_err(|e| format!("Mail server write error: {e}"))
    }
}

async fn read_exact_generic<R: AsyncRead + Unpin>(
    r: &mut R,
    buf: &mut [u8],
) -> std::io::Result<()> {
    r.read_exact(buf).await.map(|_| ())
}

async fn write_flush_generic<W: AsyncWrite + Unpin>(w: &mut W, data: &[u8]) -> std::io::Result<()> {
    w.write_all(data).await?;
    w.flush().await
}

// --- Async IMAP Client ---

struct ImapClient {
    stream: MailStream,
    tag_seq: u32,
}

impl ImapClient {
    async fn connect(account: &EmailAccountConfig) -> Result<Self, String> {
        let mut stream = if account.imap_use_tls {
            MailStream::connect_tls(&account.imap_host, account.imap_port).await?
        } else {
            MailStream::connect_plain(&account.imap_host, account.imap_port).await?
        };
        let greeting = stream.read_line().await?;
        if !greeting.starts_with("* OK") && !greeting.starts_with("* PREAUTH") {
            return Err(format!("Unexpected IMAP greeting: {}", greeting.trim()));
        }
        let mut client = Self { stream, tag_seq: 0 };
        let user_q = imap_quote(&account.username)?;
        let pass_q = imap_quote(&account.password)?;
        client
            .command(&format!("LOGIN {user_q} {pass_q}"))
            .await
            .map_err(|_| "IMAP authentication failed.")?;
        Ok(client)
    }

    async fn command(&mut self, cmd: &str) -> Result<Vec<String>, String> {
        self.tag_seq += 1;
        let tag = format!("A{:04}", self.tag_seq);
        let wire = format!("{tag} {cmd}\r\n");
        self.stream.write_all(wire.as_bytes()).await?;

        let mut lines = Vec::new();
        loop {
            let line = self.stream.read_line().await?;
            let trimmed = line.trim_end_matches(['\r', '\n']);

            // Never resolve a Trash target from a truncated listing.
            if cmd == LIST_MAILBOXES
                && (lines.len() > MAX_MAILBOXES
                    || trimmed.len() > 4096
                    || extract_imap_literal_len(trimmed).is_some())
            {
                return Err("Unsupported or oversized IMAP mailbox listing.".into());
            }

            // Handle IMAP literal `{N}` at the end of an untagged response line.
            if let Some(lit_len) = extract_imap_literal_len(trimmed) {
                lines.push(trimmed.to_string());
                let bytes = self.stream.read_exact_bytes(lit_len).await?;
                lines.push(String::from_utf8_lossy(&bytes).into_owned());
                continue;
            }

            if let Some(after_tag) = trimmed.strip_prefix(&tag) {
                let status = after_tag.trim();
                if status.starts_with("OK") {
                    return Ok(lines);
                }
                return Err(format!("IMAP command failed: {status}"));
            }
            lines.push(trimmed.to_string());
        }
    }

    async fn select(&mut self, mailbox: &str) -> Result<(), String> {
        let mb = imap_quote(mailbox)?;
        let _ = self.command(&format!("SELECT {mb}")).await?;
        Ok(())
    }

    async fn search_unseen_uids(&mut self, mailbox: &str) -> Result<Vec<u32>, String> {
        self.select(mailbox).await?;
        let lines = self.command("UID SEARCH UNSEEN").await?;
        Ok(parse_imap_search_uids(&lines))
    }

    async fn fetch_header_summaries(
        &mut self,
        uids: &[u32],
    ) -> Result<Vec<EmailMessageSummary>, String> {
        let mut out = Vec::with_capacity(uids.len());
        for &uid in uids {
            let resp = self
                .command(&format!(
                    "UID FETCH {uid} (BODY.PEEK[HEADER.FIELDS (SUBJECT FROM DATE)])"
                ))
                .await?;
            let joined = resp.join("\n");
            let (subject, from, _, date) = parse_email_headers(&joined);
            out.push(EmailMessageSummary {
                uid,
                subject,
                from,
                date,
            });
        }
        Ok(out)
    }

    async fn list_messages(
        &mut self,
        mailbox: &str,
        limit: usize,
        unread_only: bool,
    ) -> Result<Vec<EmailMessageSummary>, String> {
        let criteria = if unread_only { "UNSEEN" } else { "ALL" };
        self.search_messages(mailbox, criteria, limit).await
    }

    async fn search_messages(
        &mut self,
        mailbox: &str,
        criteria: &str,
        limit: usize,
    ) -> Result<Vec<EmailMessageSummary>, String> {
        self.select(mailbox).await?;
        let lines = self.command(&format!("UID SEARCH {criteria}")).await?;
        let mut uids = parse_imap_search_uids(&lines);
        uids.sort_unstable();
        let take_uids: Vec<u32> = uids
            .into_iter()
            .rev()
            .take(limit.clamp(1, MAX_LIST_EMAILS))
            .collect();

        let mut out = Vec::with_capacity(take_uids.len());
        for uid in take_uids {
            let resp = self
                .command(&format!(
                    "UID FETCH {uid} (BODY.PEEK[HEADER.FIELDS (SUBJECT FROM DATE)])"
                ))
                .await?;
            let joined = resp.join("\n");
            let (subject, from, _, date) = parse_email_headers(&joined);
            out.push(EmailMessageSummary {
                uid,
                subject,
                from,
                date,
            });
        }
        Ok(out)
    }

    async fn read_message(
        &mut self,
        mailbox: &str,
        uid: u32,
        allowed: impl Fn() -> bool + Send,
    ) -> Result<EmailMessageDetail, String> {
        self.select(mailbox).await?;
        if !allowed() {
            return Err("Email access changed during read.".into());
        }
        let hdr_lines = self
            .command(&format!(
                "UID FETCH {uid} (BODY.PEEK[HEADER.FIELDS (SUBJECT FROM TO DATE MESSAGE-ID REFERENCES)])"
            ))
            .await?;
        let (subject, from, to, date) = parse_email_headers(&hdr_lines.join("\n"));
        let message_id =
            thread_header(&hdr_lines, "Message-ID").and_then(|id| actions::message_id(&id));
        let references = thread_header(&hdr_lines, "References")
            .and_then(|chain| actions::thread_references(&chain, None).ok())
            .filter(|value| !value.is_empty());
        if !allowed() {
            return Err("Email access changed during read.".into());
        }
        let body_lines = self
            .command(&format!("UID FETCH {uid} (BODY.PEEK[TEXT])"))
            .await?;
        let raw_body = body_lines
            .into_iter()
            .filter(|l| !l.starts_with("* ") && l.trim() != ")")
            .collect::<Vec<_>>()
            .join("\n");
        let capped_body: String = raw_body.chars().take(MAX_EMAIL_BODY_CHARS).collect();
        Ok(EmailMessageDetail {
            uid,
            message_id,
            references,
            subject,
            from,
            to,
            date,
            body: capped_body,
        })
    }

    async fn list_mailboxes(&mut self) -> Result<MailboxListing, String> {
        let lines = self
            .command(LIST_MAILBOXES)
            .await
            .map_err(|_| "Could not read a complete IMAP mailbox listing.")?;
        parse_mailboxes(&lines)
    }

    async fn mailbox_validity(&mut self, mailbox: &str, writable: bool) -> Result<u32, String> {
        let verb = if writable { "SELECT" } else { "EXAMINE" };
        let lines = self
            .command(&format!("{verb} {}", imap_quote(mailbox)?))
            .await?;
        let mut validity = None;
        for line in lines {
            let upper = line.to_ascii_uppercase();
            if upper.starts_with("* OK [UIDNOTSTICKY]") {
                return Err("Mailbox UIDs are not stable.".into());
            }
            if let Some(rest) = upper.strip_prefix("* OK [UIDVALIDITY ") {
                let value = rest
                    .split_once(']')
                    .and_then(|(n, _)| n.parse::<u32>().ok());
                if validity.is_some() || value.is_none_or(|n| n == 0) {
                    return Err("Invalid mailbox UIDVALIDITY.".into());
                }
                validity = value;
            }
        }
        validity.ok_or_else(|| "Missing mailbox UIDVALIDITY.".into())
    }

    async fn logout(mut self) {
        let _ = self.command("LOGOUT").await;
    }
}

// Accept folded RFC header lines, but never pick a winner among conflicting headers.
fn thread_header(lines: &[String], name: &str) -> Option<String> {
    let mut value: Option<String> = None;
    let mut reading = false;
    for line in lines.iter().flat_map(|s| s.lines()) {
        if reading && line.starts_with([' ', '\t']) {
            let v = value.as_mut()?;
            v.push(' ');
            v.push_str(line.trim());
            continue;
        }
        reading = false;
        if let Some((key, raw)) = line.split_once(':')
            && key.eq_ignore_ascii_case(name)
        {
            if value.is_some() {
                return None;
            }
            value = Some(raw.trim().to_owned());
            reading = true;
        }
    }
    value
}

struct MailboxListing {
    names: Vec<String>,
    trash: Option<String>,
}

fn parse_mailboxes(lines: &[String]) -> Result<MailboxListing, String> {
    // Accept only complete LIST records. A literal, malformed response, or
    // unsupported extension could hide a second Trash and must fail closed.
    static LIST: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)^\* LIST \(([^()]*)\) (?:NIL|"(?:[^"\\]|\\["\\])") (?:"((?:[^"\\]|\\["\\])*)"|([^(){%*"\\\s]+))$"#).unwrap()
    });
    const CONVENTIONAL: &[&str] = &[
        "Trash",
        "Deleted Items",
        "Deleted Messages",
        "Bin",
        "[Gmail]/Trash",
        "INBOX.Trash",
    ];
    let mut names = Vec::new();
    let mut marked = Vec::new();
    let mut unavailable_trash = false;
    let mut conventional = Vec::new();
    for line in lines {
        let Some(fields) = LIST.captures(line) else {
            if line
                .split_ascii_whitespace()
                .nth(1)
                .is_some_and(|word| word.eq_ignore_ascii_case("LIST"))
            {
                return Err("Cannot verify the server's mailbox listing.".into());
            }
            continue;
        };
        let has = |flag: &str| {
            fields[1]
                .split_ascii_whitespace()
                .any(|s| s.eq_ignore_ascii_case(flag))
        };
        if has(r"\Noselect") || has(r"\NonExistent") {
            unavailable_trash |= has(r"\Trash");
            continue;
        }
        let name = match fields.get(2) {
            Some(quoted) => quoted.as_str().replace("\\\"", "\"").replace("\\\\", "\\"),
            None => fields[3].to_owned(),
        };
        if name.is_empty()
            || name.len() > 1024
            || name != name.trim()
            || name.chars().any(char::is_control)
        {
            return Err("Invalid IMAP mailbox name.".into());
        }
        if has(r"\Trash") {
            marked.push(name.clone());
        } else if CONVENTIONAL.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
            conventional.push(name.clone());
        }
        names.push(name);
    }
    names.sort_unstable();
    names.dedup();
    let candidates = if marked.is_empty() {
        conventional
    } else {
        marked
    };
    let trash = match candidates.as_slice() {
        [name] if !unavailable_trash && !name.eq_ignore_ascii_case("INBOX") => Some(name.clone()),
        _ => None,
    };
    Ok(MailboxListing { names, trash })
}

fn extract_imap_literal_len(line: &str) -> Option<usize> {
    let trimmed = line.trim_end();
    if !trimmed.ends_with('}') {
        return None;
    }
    let open = trimmed.rfind('{')?;
    let num_str = &trimmed[open + 1..trimmed.len() - 1];
    num_str.parse::<usize>().ok()
}

// --- Async SMTP Client ---

async fn smtp_read_response(stream: &mut MailStream) -> Result<(u16, String), String> {
    let mut lines = Vec::new();
    let final_code = loop {
        let line = stream.read_line().await?;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.len() < 3 {
            return Err(format!("Malformed SMTP response: {trimmed}"));
        }
        let code = trimmed[..3]
            .parse::<u16>()
            .map_err(|_| format!("Malformed SMTP status code: {trimmed}"))?;
        lines.push(trimmed.to_string());
        let is_multiline = trimmed.as_bytes().get(3) == Some(&b'-');
        if !is_multiline {
            break code;
        }
    };
    Ok((final_code, lines.join("\n")))
}

async fn smtp_expect(
    stream: &mut MailStream,
    cmd: Option<&str>,
    expected_prefix: u16,
) -> Result<String, String> {
    if let Some(c) = cmd {
        stream.write_all(format!("{c}\r\n").as_bytes()).await?;
    }
    let (code, text) = smtp_read_response(stream).await?;
    if code / 100 != expected_prefix {
        return Err(format!("SMTP error {code}: {text}"));
    }
    Ok(text)
}

async fn send_via_smtp(
    account: &EmailAccountConfig,
    to: &[String],
    cc: &[String],
    subject: &str,
    body: &str,
) -> Result<(), String> {
    let mime = format_smtp_message(&account.email, to, cc, subject, body)?;
    deliver_smtp(account, to, cc, &mime, || Ok(())).await
}

async fn deliver_smtp(
    account: &EmailAccountConfig,
    to: &[String],
    cc: &[String],
    mime: &str,
    check_access: impl Fn() -> Result<(), String> + Send,
) -> Result<(), String> {
    check_access()?;

    let mut stream = if account.smtp_port == 465 && !account.smtp_use_starttls {
        MailStream::connect_tls(&account.smtp_host, account.smtp_port).await?
    } else {
        MailStream::connect_plain(&account.smtp_host, account.smtp_port).await?
    };

    let _ = smtp_expect(&mut stream, None, 2).await?;
    let _ = smtp_expect(&mut stream, Some("EHLO gestu.local"), 2).await?;

    if account.smtp_use_starttls {
        let _ = smtp_expect(&mut stream, Some("STARTTLS"), 2).await?;
        stream = stream.upgrade_starttls(&account.smtp_host).await?;
        let _ = smtp_expect(&mut stream, Some("EHLO gestu.local"), 2).await?;
    }

    if !account.username.is_empty() && !account.password.is_empty() {
        check_access()?;
        let _ = smtp_expect(&mut stream, Some("AUTH LOGIN"), 3).await?;
        let user_b64 = BASE64.encode(account.username.as_bytes());
        let pass_b64 = BASE64.encode(account.password.as_bytes());
        let _ = smtp_expect(&mut stream, Some(&user_b64), 3)
            .await
            .map_err(|_| "SMTP authentication failed.")?;
        let _ = smtp_expect(&mut stream, Some(&pass_b64), 2)
            .await
            .map_err(|_| "SMTP authentication failed.")?;
    }

    let from_clean = validate_email_address(&account.email)?;
    check_access()?;
    let _ = smtp_expect(&mut stream, Some(&format!("MAIL FROM:<{from_clean}>")), 2).await?;
    for rcpt in to.iter().chain(cc.iter()) {
        check_access()?;
        let r = validate_email_address(rcpt)?;
        let _ = smtp_expect(&mut stream, Some(&format!("RCPT TO:<{r}>")), 2).await?;
    }
    let _ = smtp_expect(&mut stream, Some("DATA"), 3).await?;
    check_access()?;
    stream.write_all(mime.as_bytes()).await?;
    let _ = smtp_expect(&mut stream, None, 2).await?;
    let _ = smtp_expect(&mut stream, Some("QUIT"), 2).await;
    Ok(())
}

// --- Core Email Tools ---

/// Keep legacy defaults only for the native keys. A malformed or conflicting
/// selector must never silently route a request to a different account or folder.
fn selector<'a>(
    args: &'a Value,
    native: &str,
    portable: &str,
    default: &'a str,
) -> Result<&'a str, String> {
    let (key, value) = match (args.get(native), args.get(portable)) {
        (Some(_), Some(_)) => return Err(format!("Use either {native} or {portable}, not both.")),
        (Some(value), None) => (native, value),
        (None, Some(value)) => (portable, value),
        (None, None) => return Ok(default),
    };
    let value = value
        .as_str()
        .ok_or_else(|| format!("{key} must be a string."))?;
    validate_no_crlf(key, value)?;
    if value.trim().is_empty() {
        if key == portable {
            return Err(format!("{key} cannot be blank."));
        }
        return Ok(default);
    }
    Ok(value.trim())
}

fn resolve_account(ctx: &ToolContext, args: &Value) -> Result<EmailAccountConfig, String> {
    let store = EmailAccountStore::new(ctx.settings.clone());
    let key = selector(args, "account", "account_id", "")?;
    if key.is_empty() {
        return store
            .default_account()
            .ok_or_else(|| "No email account configured. Use setup_email first.".into());
    }
    let mut matches = store.list().into_iter().filter(|account| {
        account.id == key
            || account.email.eq_ignore_ascii_case(key)
            || (args.get("account_id").is_none() && account.label.eq_ignore_ascii_case(key))
    });
    let account = matches
        .next()
        .ok_or("No matching email account. Check list_email_accounts.")?;
    if matches.next().is_some() {
        return Err("Ambiguous account selector. Specify a unique account_id.".into());
    }
    Ok(account)
}

/// IMAP SEARCH keys are implicitly ANDed. Quote every user-supplied string
/// and re-render validated dates so none can be interpreted as a search key.
fn search_criteria(args: &Value) -> Result<String, String> {
    let mut criteria = Vec::new();
    for (key, op) in [
        ("query", "TEXT"),
        ("from", "FROM"),
        ("subject", "SUBJECT"),
        ("since", "SINCE"),
    ] {
        let Some(value) = args.get(key) else {
            continue;
        };
        let raw = value
            .as_str()
            .ok_or_else(|| format!("{key} must be a string."))?;
        let text = validate_no_crlf(key, raw)?;
        if text.is_empty() {
            return Err(format!("{key} cannot be blank."));
        }
        let token = if key == "since" {
            let date = chrono::NaiveDate::parse_from_str(&text, "%d-%b-%Y")
                .map_err(|_| "since must be an IMAP date such as 2-Jan-2026.")?;
            let canonical = date.format("%d-%b-%Y").to_string();
            if canonical.len() != 11
                || !text.eq_ignore_ascii_case(&canonical)
                    && !text.eq_ignore_ascii_case(canonical.trim_start_matches('0'))
            {
                return Err("since must be an IMAP date such as 2-Jan-2026.".into());
            }
            canonical
        } else {
            imap_quote(&text)?
        };
        criteria.push(format!("{op} {token}"));
    }
    if criteria.is_empty() {
        return Err("Provide query, from, subject or since.".into());
    }
    Ok(criteria.join(" "))
}

pub struct SetupEmailTool;
impl Tool for SetupEmailTool {
    fn id(&self) -> &'static str {
        "setup_email"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Configure an IMAP/SMTP email account (auto-detects major providers or custom hosts).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "email": { "type": "string" },
                    "password": { "type": "string", "description": "Password or app password (encrypted)" },
                    "username": { "type": "string", "description": "Login username (default: email)" },
                    "label": { "type": "string" },
                    "imap_host": { "type": "string" },
                    "imap_port": { "type": "integer" },
                    "imap_use_tls": { "type": "boolean" },
                    "smtp_host": { "type": "string" },
                    "smtp_port": { "type": "integer" },
                    "smtp_use_starttls": { "type": "boolean" },
                    "is_default": { "type": "boolean" }
                },
                "required": ["email", "password"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if ctx.settings.total_privacy_mode() {
                return json!({ "success": false, "error": TOTAL_PRIVACY_EMAIL_ERR });
            }
            let email = match validate_email_address(
                args.get("email").and_then(|v| v.as_str()).unwrap_or(""),
            ) {
                Ok(e) => e,
                Err(err) => return json!({ "success": false, "error": err }),
            };
            let password = args
                .get("password")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if password.is_empty() {
                return json!({ "success": false, "error": "password is required" });
            }
            let username = args
                .get("username")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&email)
                .to_string();
            let label = args
                .get("label")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&email)
                .to_string();

            let detected = detect_email_provider(&email);
            let imap_host = args
                .get("imap_host")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| detected.as_ref().map(|p| p.imap_host.clone()))
                .unwrap_or_default();
            let smtp_host = args
                .get("smtp_host")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| detected.as_ref().map(|p| p.smtp_host.clone()))
                .unwrap_or_default();

            if imap_host.is_empty() || smtp_host.is_empty() {
                return json!({
                    "success": false,
                    "error": "Unknown email provider domain; specify imap_host and smtp_host explicitly."
                });
            }

            let imap_port = args
                .get("imap_port")
                .and_then(|v| v.as_u64())
                .map(|p| p as u16)
                .or_else(|| detected.as_ref().map(|p| p.imap_port))
                .unwrap_or(993);
            let smtp_port = args
                .get("smtp_port")
                .and_then(|v| v.as_u64())
                .map(|p| p as u16)
                .or_else(|| detected.as_ref().map(|p| p.smtp_port))
                .unwrap_or(587);
            let imap_use_tls = args
                .get("imap_use_tls")
                .and_then(|v| v.as_bool())
                .or_else(|| detected.as_ref().map(|p| p.imap_use_tls))
                .unwrap_or_else(|| EmailProviderPreset::imap_use_tls_for(imap_port));
            let smtp_use_starttls = args
                .get("smtp_use_starttls")
                .and_then(|v| v.as_bool())
                .or_else(|| detected.as_ref().map(|p| p.smtp_use_starttls))
                .unwrap_or_else(|| EmailProviderPreset::smtp_use_starttls_for(smtp_port));
            let is_default = args
                .get("is_default")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let provider = detected
                .as_ref()
                .map(|p| p.provider_name.clone())
                .unwrap_or_else(|| "Custom".to_string());
            let note = detected.map(|p| p.note).unwrap_or_default();

            let store = EmailAccountStore::new(ctx.settings.clone());
            let saved = store.upsert(EmailAccountConfig {
                id: String::new(),
                label,
                email,
                username,
                password,
                provider,
                imap_host,
                imap_port,
                imap_use_tls,
                smtp_host,
                smtp_port,
                smtp_use_starttls,
                is_default,
            });
            json!({
                "success": true,
                "account": saved.to_summary(),
                "note": note,
            })
        })
    }
}

pub struct ListEmailAccountsTool;
impl Tool for ListEmailAccountsTool {
    fn id(&self) -> &'static str {
        "list_email_accounts"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List configured email accounts (passwords are redacted).".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }
    fn execute<'a>(
        &'a self,
        _args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if ctx.settings.total_privacy_mode() {
                return json!({ "success": false, "error": TOTAL_PRIVACY_EMAIL_ERR });
            }
            let store = EmailAccountStore::new(ctx.settings.clone());
            let accounts = store.list_redacted();
            json!({
                "success": true,
                "count": accounts.len(),
                "accounts": accounts,
            })
        })
    }
}

pub struct ListEmailFoldersTool;
impl Tool for ListEmailFoldersTool {
    fn id(&self) -> &'static str {
        "list_email_folders"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List selectable email folders and identify Trash when unambiguous. Use next_offset for another page.".into(),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "account_id":{"type":"string","description":"Account ID or email address (defaults to primary)"},
                    "account":{"type":"string","description":"Account ID, label or email address instead of account_id"},
                    "offset":{"type":"integer","minimum":0,"description":"Folders to skip (default 0)"},
                    "limit":{"type":"integer","minimum":1,"description":"Page size (default and cap 50)"}
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if ctx.settings.total_privacy_mode() {
                return json!({"success":false,"error":TOTAL_PRIVACY_EMAIL_ERR});
            }
            if !args.as_object().is_some_and(|items| {
                items
                    .keys()
                    .all(|k| matches!(k.as_str(), "account_id" | "account" | "limit" | "offset"))
            }) {
                return json!({"success":false,"error":"Unsupported folder listing options."});
            }
            let offset = match args.get("offset") {
                None => 0,
                Some(v) => match v.as_u64().and_then(|n| usize::try_from(n).ok()) {
                    Some(n) => n,
                    None => {
                        return json!({"success":false,"error":"offset must be a nonnegative integer."});
                    }
                },
            };
            let limit = match args.get("limit") {
                None => MAX_LIST_EMAILS,
                Some(v) => match v.as_u64() {
                    Some(n) if n > 0 => n.min(MAX_LIST_EMAILS as u64) as usize,
                    _ => {
                        return json!({"success":false,"error":"limit must be a positive integer."});
                    }
                },
            };
            let account = match resolve_account(ctx, &args) {
                Ok(a) => a,
                Err(e) => return json!({"success":false,"error":e}),
            };
            let allowed =
                || ctx.still_allowed(self) && ctx.settings.is_tool_enabled("list_emails", true);
            if !allowed() {
                return json!({"success":false,"error":"Email folder listing is disabled."});
            }
            let mut client = match ImapClient::connect(&account).await {
                Ok(c) => c,
                Err(_) => {
                    return json!({"success":false,"error":"Could not connect to IMAP for folder listing."});
                }
            };
            let listing = client.list_mailboxes().await;
            client.logout().await;
            if !allowed() || resolve_account(ctx, &args).as_ref() != Ok(&account) {
                return json!({"success":false,"error":"Email access changed during folder listing."});
            }
            let listing = match listing {
                Ok(value) => value,
                Err(e) => return json!({"success":false,"error":e}),
            };
            let folders: Vec<_> = listing
                .names
                .iter()
                .skip(offset)
                .take(limit)
                .map(|name| json!({"name":name,"is_trash":listing.trash.as_ref()==Some(name)}))
                .collect();
            let end = offset + folders.len();
            json!({
                "success":true,"account":account.email,"count":folders.len(),"folders":folders,
                "total":listing.names.len(),"next_offset":(end < listing.names.len()).then_some(end)
            })
        })
    }
}

pub struct ListEmailsTool;
impl Tool for ListEmailsTool {
    fn id(&self) -> &'static str {
        "list_emails"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List newest email summaries in a folder (default INBOX).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "account_id": { "type": "string" },
                    "account": { "type": "string" },
                    "folder": { "type":"string" },
                    "mailbox": { "type": "string" },
                    "limit": { "type": "integer", "description": "1..50 (default 15)" },
                    "unread_only": { "type": "boolean" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if ctx.settings.total_privacy_mode() {
                return json!({ "success": false, "error": TOTAL_PRIVACY_EMAIL_ERR });
            }
            let account = match resolve_account(ctx, &args) {
                Ok(a) => a,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let mailbox = match selector(&args, "mailbox", "folder", "INBOX") {
                Ok(value) => value,
                Err(e) => return json!({"success":false,"error":e}),
            };
            let limit = match args.get("limit") {
                None => 15,
                Some(v) => match v.as_u64() {
                    Some(n) if n > 0 => n.min(MAX_LIST_EMAILS as u64) as usize,
                    _ => {
                        return json!({"success":false,"error":"limit must be a positive integer."});
                    }
                },
            };
            let unread_only = match args.get("unread_only") {
                None => false,
                Some(Value::Bool(b)) => *b,
                _ => return json!({"success":false,"error":"unread_only must be boolean."}),
            };

            let mut client = match ImapClient::connect(&account).await {
                Ok(c) => c,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let res = client.list_messages(mailbox, limit, unread_only).await;
            client.logout().await;
            match res {
                Ok(messages) => json!({
                    "success": true,
                    "account": account.email,
                    "mailbox": mailbox,
                    "count": messages.len(),
                    "messages": messages,
                }),
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

pub struct ReadEmailTool;
impl Tool for ReadEmailTool {
    fn id(&self) -> &'static str {
        "read_email"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Read email headers and body by IMAP UID (read-only).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "uid": { "type": "integer", "minimum": 1, "maximum": 4294967295u64 },
                    "account_id": { "type": "string" },
                    "account": { "type": "string" },
                    "folder": { "type":"string" },
                    "mailbox": { "type": "string" }
                },
                "required": ["uid"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if ctx.settings.total_privacy_mode() {
                return json!({ "success": false, "error": TOTAL_PRIVACY_EMAIL_ERR });
            }
            if args
                .get("mark_read")
                .is_some_and(|v| v.as_bool() != Some(false))
            {
                return json!({"success":false,"error":"read_email is read-only. Omit mark_read or set it to false."});
            }
            let Some(uid) = args
                .get("uid")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
            else {
                return json!({ "success": false, "error": "uid must be a positive 32-bit integer" });
            };
            let account = match resolve_account(ctx, &args) {
                Ok(a) => a,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let mailbox = match selector(&args, "mailbox", "folder", "INBOX") {
                Ok(value) => value,
                Err(e) => return json!({"success":false,"error":e}),
            };

            let mut client = match ImapClient::connect(&account).await {
                Ok(c) => c,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let allowed =
                || ctx.still_allowed(self) && resolve_account(ctx, &args).as_ref() == Ok(&account);
            let res = client.read_message(mailbox, uid, allowed).await;
            client.logout().await;
            if !allowed() {
                return json!({"success":false,"error":"Email access changed during read."});
            }
            match res {
                Ok(detail) => {
                    let mut output = json!({ "success": true, "message": detail });
                    if let Some(id) = detail.message_id {
                        output["message_id"] = json!(id);
                    }
                    if let Some(chain) = detail.references {
                        output["references"] = json!(chain);
                    }
                    output
                }
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

pub struct SearchEmailsTool;
impl Tool for SearchEmailsTool {
    fn id(&self) -> &'static str {
        "search_emails"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Search emails by query, from, subject, or since (all provided filters match).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "from": { "type": "string" },
                    "subject": { "type": "string" },
                    "since": { "type": "string", "description":"IMAP date e.g. 2-Jan-2026" },
                    "account_id": { "type": "string" },
                    "account": { "type": "string" },
                    "folder": { "type":"string" },
                    "mailbox": { "type": "string" },
                    "limit": { "type": "integer", "description": "1..50 (default 15)" }
                },
                "anyOf": [{"required":["query"]},{"required":["from"]},{"required":["subject"]},{"required":["since"]}]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if ctx.settings.total_privacy_mode() {
                return json!({ "success": false, "error": TOTAL_PRIVACY_EMAIL_ERR });
            }
            let criteria = match search_criteria(&args) {
                Ok(value) => value,
                Err(e) => return json!({"success":false,"error":e}),
            };
            let account = match resolve_account(ctx, &args) {
                Ok(a) => a,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let mailbox = match selector(&args, "mailbox", "folder", "INBOX") {
                Ok(value) => value,
                Err(e) => return json!({"success":false,"error":e}),
            };
            let limit = match args.get("limit") {
                None => 15,
                Some(v) => match v.as_u64() {
                    Some(n) if n > 0 => n.min(MAX_LIST_EMAILS as u64) as usize,
                    _ => {
                        return json!({"success":false,"error":"limit must be a positive integer."});
                    }
                },
            };

            let mut client = match ImapClient::connect(&account).await {
                Ok(c) => c,
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let res = client.search_messages(mailbox, &criteria, limit).await;
            client.logout().await;
            match res {
                Ok(messages) => json!({
                    "success": true,
                    "count": messages.len(),
                    "messages": messages,
                }),
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

pub struct SendEmailTool;
impl Tool for SendEmailTool {
    fn id(&self) -> &'static str {
        "send_email"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Send an email via SMTP (requires confirmation).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "to": { "type": "string", "description": "Comma-separated recipients" },
                    "cc": { "type": "string" },
                    "subject": { "type": "string" },
                    "body": { "type": "string" },
                    "account_id": { "type": "string" },
                    "account": { "type": "string" }
                },
                "required": ["to", "subject", "body"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if ctx.settings.total_privacy_mode() {
                return json!({ "success": false, "error": TOTAL_PRIVACY_EMAIL_ERR });
            }
            if args.as_object().is_some_and(|items| {
                items.keys().any(|k| {
                    !matches!(
                        k.as_str(),
                        "to" | "cc" | "subject" | "body" | "account" | "account_id"
                    )
                })
            }) {
                return json!({"success":false,"error":"send_email sends immediately after approval. Drafts, Bcc and attachments are unsupported."});
            }
            let to_list = parse_recipient_list(args.get("to"));
            if to_list.is_empty() {
                return json!({ "success": false, "error": "At least one recipient in 'to' is required" });
            }
            let cc_list = parse_recipient_list(args.get("cc"));
            let subject = args
                .get("subject")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let Some(body) = args.get("body").and_then(Value::as_str) else {
                return json!({"success":false,"error":"body is required."});
            };
            if subject.is_empty() {
                return json!({ "success": false, "error": "subject is required" });
            }
            let account = match resolve_account(ctx, &args) {
                Ok(a) => a,
                Err(e) => return json!({ "success": false, "error": e }),
            };

            if let Some(gates) = &ctx.gates
                && !gates
                    .action
                    .confirm_action(
                        DestructiveActionType::EmailSend,
                        "Send email",
                        to_list.join(", "),
                        vec![
                            ("From".into(), account.email.clone()),
                            ("To".into(), to_list.join(", ")),
                            ("Cc".into(), cc_list.join(", ")),
                            ("Subject".into(), subject.to_string()),
                            ("Body".into(), body.to_string()),
                        ],
                        to_list.join(", "),
                        ctx.conversation_id.clone(),
                    )
                    .await
            {
                return json!({ "success": false, "error": "User declined send_email." });
            }

            if !ctx.still_allowed(self) || resolve_account(ctx, &args).as_ref() != Ok(&account) {
                return json!({"success":false,"error":"Email access changed during approval."});
            }
            match send_via_smtp(&account, &to_list, &cc_list, subject, body).await {
                Ok(()) => json!({
                    "success": true,
                    "from": account.email,
                    "to": to_list,
                    "subject": subject,
                }),
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

pub struct DeleteEmailTool;
impl Tool for DeleteEmailTool {
    fn id(&self) -> &'static str {
        "delete_email"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Move one IMAP UID to Trash after approval.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "uid": { "type": "integer", "minimum": 1, "maximum": 4294967295u64 },
                    "account_id": { "type": "string" },
                    "account": { "type": "string" },
                    "folder": { "type":"string" },
                    "mailbox": { "type": "string" }
                },
                "required": ["uid"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(actions::execute(self, args, ctx))
    }
}

fn parse_recipient_list(val: Option<&Value>) -> Vec<String> {
    match val {
        Some(Value::String(s)) => s
            .split([',', ';'])
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str().map(str::trim))
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Selects the next undelivered page of unseen IMAP UIDs (matching Android `EmailTools.unseenPage`).
///
/// For `INBOX`, returns the oldest unseen UIDs strictly greater than `last_seen` up to `limit` so a
/// small limit never advances the watermark past undelivered mail. Non-INBOX folders return the
/// newest `limit` unseen UIDs without touching the INBOX delivery cursor.
pub fn unseen_page(uids: &[u32], last_seen: u32, inbox: bool, limit: usize) -> Vec<u32> {
    let cap = limit.clamp(1, MAX_LIST_EMAILS);
    if inbox {
        let mut filtered: Vec<u32> = uids.iter().copied().filter(|&u| u > last_seen).collect();
        filtered.sort_unstable();
        filtered.dedup();
        filtered.truncate(cap);
        filtered
    } else {
        let mut sorted = uids.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let skip = sorted.len().saturating_sub(cap);
        sorted.into_iter().skip(skip).collect()
    }
}

pub struct CheckEmailTool;
impl Tool for CheckEmailTool {
    fn id(&self) -> &'static str {
        "check_email"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List newly arrived emails not yet surfaced by Gestu (parallel watermarked sweep across all accounts by default). For older or already-surfaced mail, use search_emails.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "account_id": { "type": "string", "description": "Account ID or email (default: all accounts)" },
                    "account": { "type": "string", "description": "Alias for account_id" },
                    "folder": { "type": "string", "description": "Default INBOX; other folders list unseen mail without updating inbox delivery" },
                    "mailbox": { "type": "string", "description": "Alias for folder" },
                    "limit": { "type": "integer", "description": "Messages per account (default 20, max 50)" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if ctx.settings.total_privacy_mode() {
                return json!({ "success": false, "error": TOTAL_PRIVACY_EMAIL_ERR });
            }
            let folder = match selector(&args, "mailbox", "folder", "INBOX") {
                Ok(v) => v.to_string(),
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let inbox = folder.eq_ignore_ascii_case("INBOX");
            let limit = match args.get("limit") {
                None => 20,
                Some(v) => match v.as_u64() {
                    Some(n) if n > 0 => n.min(MAX_LIST_EMAILS as u64) as usize,
                    _ => return json!({ "success": false, "error": "limit must be a positive integer." }),
                },
            };
            let account_key = match selector(&args, "account", "account_id", "") {
                Ok(v) => v.to_string(),
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let store = EmailAccountStore::new(ctx.settings.clone());
            let all_accounts = store.list();
            if all_accounts.is_empty() {
                return json!({ "success": false, "error": "No email account configured. Use setup_email first." });
            }
            let targets: Vec<EmailAccountConfig> = if account_key.is_empty() {
                all_accounts
            } else {
                match resolve_account(ctx, &args) {
                    Ok(a) => vec![a],
                    Err(e) => return json!({ "success": false, "error": e }),
                }
            };

            let accounts_info: Vec<Value> = targets
                .iter()
                .map(|a| json!({ "account_id": a.id, "email": a.email }))
                .collect();

            struct AccountSweep {
                idx: usize,
                account_id: String,
                account_email: String,
                emails: Vec<Value>,
                max_delivered_uid: Option<u32>,
                total_unseen: Option<u32>,
                error: Option<String>,
            }

            // Sweep all target mailboxes concurrently so multi-account checks complete in ~1 RTT.
            let mut join_set = tokio::task::JoinSet::new();
            for (idx, account) in targets.into_iter().enumerate() {
                let prev_last_seen = store.get_sync_state(&account.id).last_seen_uid;
                let folder_clone = folder.clone();
                join_set.spawn(async move {
                    let mut emails = Vec::new();
                    let mut max_delivered_uid = None;
                    let mut total_unseen = None;
                    let mut error = None;
                    match ImapClient::connect(&account).await {
                        Ok(mut client) => {
                            let res = async {
                                let unseen_uids = client.search_unseen_uids(&folder_clone).await?;
                                total_unseen = Some(unseen_uids.len() as u32);
                                let page = unseen_page(&unseen_uids, prev_last_seen, inbox, limit);
                                if page.is_empty() {
                                    return Ok::<Vec<EmailMessageSummary>, String>(Vec::new());
                                }
                                client.fetch_header_summaries(&page).await
                            }
                            .await;
                            client.logout().await;
                            match res {
                                Ok(messages) => {
                                    for msg in messages {
                                        if inbox {
                                            max_delivered_uid = Some(
                                                max_delivered_uid.map_or(msg.uid, |cur: u32| cur.max(msg.uid)),
                                            );
                                        }
                                        emails.push(json!({
                                            "uid": msg.uid,
                                            "account_id": account.id,
                                            "account_email": account.email,
                                            "from": msg.from,
                                            "subject": msg.subject,
                                            "date": msg.date,
                                        }));
                                    }
                                }
                                Err(e) => error = Some(format!("{}: {e}", account.email)),
                            }
                        }
                        Err(e) => error = Some(format!("{}: {e}", account.email)),
                    }
                    AccountSweep {
                        idx,
                        account_id: account.id,
                        account_email: account.email,
                        emails,
                        max_delivered_uid,
                        total_unseen,
                        error,
                    }
                });
            }

            let mut sweeps = Vec::with_capacity(accounts_info.len());
            while let Some(res) = join_set.join_next().await {
                if let Ok(sweep) = res {
                    sweeps.push(sweep);
                }
            }
            sweeps.sort_by_key(|s| s.idx);

            let now_ms = chrono::Utc::now().timestamp_millis();
            let mut all_emails = Vec::new();
            let mut errors = Vec::new();
            for sweep in sweeps {
                if inbox {
                    let mut st = store.get_sync_state(&sweep.account_id);
                    st.last_attempt_epoch_ms = now_ms;
                    if let Some(err) = &sweep.error {
                        st.last_error = Some(err.clone());
                    } else {
                        st.last_sync_epoch_ms = now_ms;
                        st.last_error = None;
                        if let Some(unseen) = sweep.total_unseen {
                            st.unread_count = unseen;
                        }
                        if let Some(max_uid) = sweep.max_delivered_uid
                            && max_uid > st.last_seen_uid
                        {
                            st.last_seen_uid = max_uid;
                        }
                    }
                    store.set_sync_state(&st);
                }
                let _ = &sweep.account_email;
                all_emails.extend(sweep.emails);
                if let Some(err) = sweep.error {
                    errors.push(err);
                }
            }

            if !accounts_info.is_empty() && errors.len() == accounts_info.len() {
                return json!({
                    "success": false,
                    "error": format!("Failed to check email: {}", errors.join("; ")),
                    "unread_count": 0,
                    "emails": [],
                    "accounts": accounts_info,
                    "errors": errors,
                });
            }

            let mut payload = json!({
                "success": true,
                "folder": folder,
                "count": all_emails.len(),
                "unread_count": all_emails.len(),
                "emails": all_emails,
                "accounts": accounts_info,
                "errors": errors,
            });
            if inbox && all_emails.is_empty() {
                payload["hint"] = json!(
                    "No new emails since the last delivery. To find a message Gestu has already surfaced (or any older email), call search_emails with the account_id from `accounts` and a `from` / `subject` / `since` filter."
                );
            }
            payload
        })
    }
}

pub struct GetEmailStatusTool;
impl Tool for GetEmailStatusTool {
    fn id(&self) -> &'static str {
        "get_email_status"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Report each connected account's cached unread total, last sync time, and last error without connecting to IMAP or advancing delivery watermarks.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "account_id": { "type": "string", "description": "Optional account ID or email address; omit to report every connected account" },
                    "account": { "type": "string", "description": "Alias for account_id" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if ctx.settings.total_privacy_mode() {
                return json!({ "success": false, "error": TOTAL_PRIVACY_EMAIL_ERR });
            }
            let account_key = match selector(&args, "account", "account_id", "") {
                Ok(v) => v.to_string(),
                Err(e) => return json!({ "success": false, "error": e }),
            };
            let store = EmailAccountStore::new(ctx.settings.clone());
            let selected: Vec<EmailAccountConfig> = if account_key.is_empty() {
                store.list()
            } else {
                match resolve_account(ctx, &args) {
                    Ok(a) => vec![a],
                    Err(e) => return json!({ "success": false, "error": e }),
                }
            };
            if selected.is_empty() {
                return json!({ "success": false, "error": "No email account configured. Use setup_email first." });
            }
            let rows: Vec<Value> = selected
                .iter()
                .map(|acc| {
                    let state: EmailSyncState = store.get_sync_state(&acc.id);
                    json!({
                        "account_id": acc.id,
                        "account_email": acc.email,
                        "email": acc.email,
                        "unread_count": state.unread_count,
                        "last_seen_uid": state.last_seen_uid,
                        "last_sync_epoch_ms": state.last_sync_epoch_ms,
                        "last_error": state.last_error.as_deref().unwrap_or("none"),
                    })
                })
                .collect();
            json!({
                "success": true,
                "count": rows.len(),
                "account_count": rows.len(),
                "accounts": rows,
            })
        })
    }
}

pub fn email_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(SetupEmailTool),
        Arc::new(ListEmailAccountsTool),
        Arc::new(ListEmailFoldersTool),
        Arc::new(CheckEmailTool),
        Arc::new(GetEmailStatusTool),
        Arc::new(ListEmailsTool),
        Arc::new(ReadEmailTool),
        Arc::new(SearchEmailsTool),
        Arc::new(SendEmailTool),
        Arc::new(ReplyEmailTool),
        Arc::new(MoveEmailTool),
        Arc::new(MarkEmailReadTool),
        Arc::new(DeleteEmailTool),
    ]
}

#[cfg(test)]
mod sync_tests {
    use super::*;

    #[test]
    fn unseen_page_advances_inbox_oldest_first_and_keeps_other_folders_newest_first() {
        let uids = vec![10, 5, 20, 15, 25, 30];
        // INBOX: strictly > last_seen (10), sorted ascending, capped at 2 -> [15, 20] (never skips 15/20 to jump to 30)
        assert_eq!(unseen_page(&uids, 10, true, 2), vec![15, 20]);
        // Next page after advancing watermark to 20 -> [25, 30]
        assert_eq!(unseen_page(&uids, 20, true, 2), vec![25, 30]);
        // Non-INBOX folder ignores INBOX watermark and takes newest 2 -> [25, 30]
        assert_eq!(unseen_page(&uids, 25, false, 2), vec![25, 30]);
    }
}
