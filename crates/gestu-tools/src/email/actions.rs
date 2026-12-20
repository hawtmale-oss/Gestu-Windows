//! Mail operations requiring fresh, interactive approval.
use super::*;

pub struct ReplyEmailTool;
pub struct MoveEmailTool;
pub struct MarkEmailReadTool;

fn schema(id: &str, description: &str, mut properties: Value, required: &[&str]) -> ToolSchema {
    properties["account_id"] = json!({"type":"string","description":"Account ID or address"});
    properties["account"] = json!({"type":"string","description":"Alternative to account_id"});
    if id != "reply_email" {
        properties["uid"] = json!({"type":"integer","minimum":1,"maximum":4294967295u64});
    }
    ToolSchema {
        name: id.into(),
        description: description.into(),
        parameters: json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
    }
}

impl Tool for ReplyEmailTool {
    fn id(&self) -> &'static str {
        "reply_email"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        schema(
            self.id(),
            "Send a threaded SMTP reply after confirmation. Get the original message_id with read_email. No separate Sent copy is filed.",
            json!({
                "to":{"type":"string","description":"Comma-separated plain recipient addresses"},
                "cc":{"type":"string","description":"Comma-separated plain Cc addresses"},
                "subject":{"type":"string"},
                "body":{"type":"string"},
                "in_reply_to":{"type":"string","description":"Required original Message-ID including angle brackets, unless using message_id"},
                "message_id":{"type":"string","description":"Alternative to in_reply_to"},
                "references":{"type":"string","description":"Optional space-separated chain of earlier Message-IDs"}
            }),
            &["to", "subject", "body"],
        )
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(execute(self, args, ctx))
    }
}

impl Tool for MoveEmailTool {
    fn id(&self) -> &'static str {
        "move_email"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        schema(
            self.id(),
            "Move one UID after confirmation using IMAP MOVE. Specify one destination_folder (or folder or target_folder). Trash resolves to the server's Trash folder.",
            json!({
                "source_folder":{"type":"string","description":"Default INBOX"},
                "source_mailbox":{"type":"string","description":"Alternative to source_folder"},
                "destination_folder":{"type":"string","description":"Exact selectable folder name or Trash"},
                "folder":{"type":"string","description":"Alternative to destination_folder"},
                "target_folder":{"type":"string","description":"Alternative to destination_folder"}
            }),
            &["uid"],
        )
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(execute(self, args, ctx))
    }
}

impl Tool for MarkEmailReadTool {
    fn id(&self) -> &'static str {
        "mark_email_read"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        schema(
            self.id(),
            "Mark one IMAP UID read or unread after confirmation.",
            json!({
                "folder":{"type":"string","description":"Default INBOX"},
                "mailbox":{"type":"string","description":"Alternative to folder"},
                "read":{"type":"boolean","description":"True (default) for read, false for unread"}
            }),
            &["uid"],
        )
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(execute(self, args, ctx))
    }
}

pub(super) async fn execute(tool: &dyn Tool, args: Value, ctx: &ToolContext) -> Value {
    match run(tool, &args, ctx).await {
        Ok(output) => output,
        Err(error) => json!({"success":false,"error":error}),
    }
}

fn unsafe_label(s: &str) -> bool {
    s.is_empty()
        || s.trim() != s
        || s.chars().any(|c| {
            c.is_control() || matches!(c,'\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

async fn run(tool: &dyn Tool, args: &Value, ctx: &ToolContext) -> Result<Value, String> {
    if ctx.settings.total_privacy_mode() {
        return Err(TOTAL_PRIVACY_EMAIL_ERR.into());
    }
    let gates = ctx
        .gates
        .as_ref()
        .filter(|_| !ctx.unattended)
        .ok_or("This email action requires interactive confirmation.")?;
    let schema = tool.schema();
    let properties = &schema.parameters["properties"];
    let uid = if properties.get("uid").is_some() {
        Some(
            args["uid"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or("uid must be a positive 32-bit integer")?,
        )
    } else {
        None
    };
    for (key, value) in args.as_object().ok_or("Expected an object.")? {
        let valid = match properties[key]["type"].as_str() {
            Some("string") => value.as_str().is_some_and(|s| {
                if key == "body" {
                    !s.trim().is_empty() && !s.contains('\0')
                } else {
                    !unsafe_label(s)
                }
            }),
            Some("integer") => key == "uid" && uid.is_some(),
            Some("boolean") => value.is_boolean(),
            _ => false,
        };
        if !valid {
            return Err("Invalid or unsupported email parameter.".into());
        }
    }
    let account = resolve_account(ctx, args)?;
    if !plain_address(&account.email) {
        return Err("Invalid sending account address.".into());
    }
    let request = Request {
        tool,
        args,
        ctx,
        gates,
        account,
    };
    request.check()?;
    match uid {
        Some(uid) => request.organize(uid).await,
        None => request.reply().await,
    }
}

struct Request<'a> {
    tool: &'a dyn Tool,
    args: &'a Value,
    ctx: &'a ToolContext,
    gates: &'a crate::gates::ConsentGates,
    account: EmailAccountConfig,
}

impl Request<'_> {
    fn check(&self) -> Result<(), String> {
        if self.ctx.still_allowed(self.tool)
            && !self.ctx.settings.total_privacy_mode()
            && resolve_account(self.ctx, self.args).as_ref() == Ok(&self.account)
        {
            Ok(())
        } else {
            Err("Email access changed during approval.".to_string())
        }
    }

    fn declined(&self) -> Result<Value, String> {
        Ok(
            json!({"success":false,"cancelled":true,"error":format!("User declined {}.",self.tool.id())}),
        )
    }

    async fn reply(&self) -> Result<Value, String> {
        let (args, account) = (self.args, &self.account);
        let mut details = vec![("From".into(), account.email.clone())];
        let to = addresses(args["to"].as_str().ok_or("to is required.")?)?;
        let cc = args["cc"]
            .as_str()
            .map(addresses)
            .transpose()?
            .unwrap_or_default();
        let subject = args["subject"].as_str().ok_or("subject is required.")?;
        let subject = if subject
            .get(..3)
            .is_some_and(|s| s.eq_ignore_ascii_case("Re:"))
        {
            subject.to_owned()
        } else {
            format!("Re: {subject}")
        };
        let body = args["body"].as_str().ok_or("body is required.")?;
        let id = message_id(selector(args, "in_reply_to", "message_id", "")?)
            .ok_or("Supply the original Message-ID from read_email as in_reply_to.")?;
        let references = thread_references(args["references"].as_str().unwrap_or(""), Some(&id))?;
        let mut mime = format_smtp_message(&account.email, &to, &cc, &subject, body)?;
        mime.insert_str(
            0,
            &format!("In-Reply-To: {id}\r\nReferences: {references}\r\n"),
        );
        let destination = to
            .iter()
            .chain(cc.iter())
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        details.extend([
            ("To".into(), to.join(", ")),
            ("Cc".into(), cc.join(", ")),
            ("Subject".into(), subject.clone()),
            ("In-Reply-To".into(), id.clone()),
            ("References".into(), references.clone()),
            ("Body".into(), body.into()),
        ]);
        if !self
            .gates
            .action
            .confirm_action_mandatory(
                DestructiveActionType::EmailSend,
                "Send email reply",
                format!("{} to {destination}", account.email),
                details,
                destination,
                self.ctx.conversation_id.clone(),
            )
            .await
        {
            return self.declined();
        }
        self.check()?;
        deliver_smtp(account, &to, &cc, &mime, || self.check())
            .await
            .map_err(|_| "Reply delivery could not be confirmed. Check before retrying.")?;
        Ok(
            json!({"success":true,"from":account.email,"to":to.join(", "),"cc":cc.join(", "),"subject":subject,"in_reply_to":id,"references":references}),
        )
    }

    async fn organize(&self, uid: u32) -> Result<Value, String> {
        let (args, account, tool) = (self.args, &self.account, self.tool);
        let mut details = vec![("Account".into(), account.email.clone())];
        let moving = tool.id() == "move_email";
        let source = if moving {
            selector(args, "source_folder", "source_mailbox", "INBOX")?
        } else {
            selector(args, "folder", "mailbox", "INBOX")?
        };
        let change = match tool.id() {
            "move_email" => {
                let mut dest = ["destination_folder", "target_folder", "folder"]
                    .into_iter()
                    .filter_map(|key| args[key].as_str());
                let name = dest.next().ok_or("Specify a destination_folder.")?;
                if dest.next().is_some() {
                    return Err("Specify only one destination folder.".into());
                }
                Change::Move(name)
            }
            "delete_email" => Change::Move("Trash"),
            "mark_email_read" => Change::Seen(args["read"].as_bool().unwrap_or(true)),
            _ => return Err("Unsupported email action.".into()),
        };
        let mut preview = ImapClient::connect(account).await?;
        let snapshot = preview.snapshot(source, uid, change, false).await;
        preview.logout().await;
        let snapshot = snapshot?;
        self.check()?;
        details.extend([
            ("Mailbox".into(), source.into()),
            ("UID".into(), uid.to_string()),
            ("Source UIDVALIDITY".into(), snapshot.validity.to_string()),
        ]);
        let mut target = format!("{}: UID {uid} in {source}", account.email);
        let (kind, title, destination) = match &snapshot.destination {
            Some((name, validity)) => {
                target.push_str(&format!(" to {name}"));
                details.extend([
                    ("Destination".into(), name.clone()),
                    ("Destination UIDVALIDITY".into(), validity.to_string()),
                ]);
                if moving {
                    (
                        DestructiveActionType::EmailOrganize,
                        "Move email",
                        name.clone(),
                    )
                } else {
                    (
                        DestructiveActionType::EmailDelete,
                        "Move email to Trash",
                        name.clone(),
                    )
                }
            }
            None => {
                let title = if matches!(change, Change::Seen(true)) {
                    "Mark email read"
                } else {
                    "Mark email unread"
                };
                (
                    DestructiveActionType::EmailOrganize,
                    title,
                    source.to_owned(),
                )
            }
        };
        if !self
            .gates
            .action
            .confirm_action_mandatory(
                kind,
                title,
                target,
                details,
                destination,
                self.ctx.conversation_id.clone(),
            )
            .await
        {
            return self.declined();
        }
        self.check()?;
        let mut client = ImapClient::connect(account).await?;

        let result = async {
            if client.snapshot(source, uid, change, true).await? != snapshot {
                return Err(
                    "Mailbox changed during approval. Review the message again.".to_string()
                );
            }
            self.check()?;
            let mut output = json!({
                "success":true, "account":account.email, "uid":uid,
                "mailbox":source, "source_folder":source
            });
            match change {
                Change::Move(_) => {
                    let (dest, _) = snapshot.destination.ok_or("Missing destination.")?;
                    client.move_uid(uid, &dest).await?;
                    output["destination_folder"] = json!(dest);
                    output["moved_uid"] = json!(uid);
                    if !moving {
                        output["trash_folder"] = json!(dest);
                    }
                }
                Change::Seen(read) => {
                    client.set_seen(uid, read).await?;
                    output["is_read"] = json!(read);
                    output["read"] = json!(read);
                }
            }
            Ok(output)
        }
        .await;
        client.logout().await;
        result
    }
}

// Restrict envelope addresses and threading headers to unambiguous ASCII forms.
pub(super) fn thread_references(chain: &str, parent: Option<&str>) -> Result<String, String> {
    if chain.len() > 980 {
        return Err("References header is too long.".into());
    }
    let mut refs = Vec::new();
    for item in chain.split_ascii_whitespace() {
        let item = message_id(item).ok_or("Invalid Message-ID in references.")?;
        if Some(item.as_str()) != parent && !refs.contains(&item) {
            refs.push(item);
        }
    }
    if let Some(id) = parent {
        refs.push(id.to_owned());
    }
    let result = refs.join(" ");
    if result.len() > 980 {
        return Err("References header is too long.".into());
    }
    Ok(result)
}

fn plain_address(s: &str) -> bool {
    static ADDRESS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[A-Za-z0-9!#$%&'*+/=?^_\x60{|}~-]+(?:\.[A-Za-z0-9!#$%&'*+/=?^_\x60{|}~-]+)*@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+$").unwrap()
    });
    s.len() <= 254 && ADDRESS.is_match(s)
}

fn addresses(s: &str) -> Result<Vec<String>, String> {
    s.split([',', ';'])
        .map(|addr| {
            let addr = addr.trim();
            if plain_address(addr) {
                Ok(addr.into())
            } else {
                Err("Use plain recipient addresses separated by commas.".into())
            }
        })
        .collect()
}

pub(super) fn message_id(s: &str) -> Option<String> {
    static ID: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^<[a-zA-Z0-9!#$%&'*+/=?^_\x60{|}~-]+(?:\.[a-zA-Z0-9!#$%&'*+/=?^_\x60{|}~-]+)*@[a-zA-Z0-9_-]+(?:\.[a-zA-Z0-9_-]+)*>$").unwrap()
    });
    if s.len() > 952 {
        return None;
    }
    let normalized = if s.starts_with('<') {
        s.to_string()
    } else {
        format!("<{s}>")
    };
    (normalized.len() <= 952 && ID.is_match(&normalized)).then_some(normalized)
}

#[derive(Clone, Copy)]
enum Change<'a> {
    Move(&'a str),
    Seen(bool),
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    validity: u32,
    destination: Option<(String, u32)>,
}

impl ImapClient {
    async fn snapshot(
        &mut self,
        source: &str,
        uid: u32,
        change: Change<'_>,
        writable: bool,
    ) -> Result<Snapshot, String> {
        // Examine the destination first so that the source stays selected for UID MOVE.
        let destination = if let Change::Move(requested) = change {
            let name = self.move_destination(requested).await?;
            if source.eq_ignore_ascii_case(&name) || unsafe_label(&name) {
                return Err("Invalid or identical destination mailbox.".into());
            }
            let validity = self.mailbox_validity(&name, false).await?;
            Some((name, validity))
        } else {
            None
        };
        let validity = self.mailbox_validity(source, writable).await?;
        let found = self.command(&format!("UID SEARCH UID {uid}")).await?;
        if parse_imap_search_uids(&found) != [uid] {
            return Err("Message UID not found.".into());
        }
        Ok(Snapshot {
            validity,
            destination,
        })
    }

    async fn move_destination(&mut self, requested: &str) -> Result<String, String> {
        let supported = self.command("CAPABILITY").await?.iter().any(|line| {
            let mut fields = line.split_ascii_whitespace();
            fields.next() == Some("*")
                && fields
                    .next()
                    .is_some_and(|s| s.eq_ignore_ascii_case("CAPABILITY"))
                && fields
                    .any(|s| s.eq_ignore_ascii_case("MOVE") || s.eq_ignore_ascii_case("IMAP4rev2"))
        });
        if !supported {
            return Err("Moving email requires IMAP MOVE or IMAP4rev2.".into());
        }
        let listing = self.list_mailboxes().await?;
        if requested.eq_ignore_ascii_case("Trash") {
            listing
                .trash
                .ok_or_else(|| "The server must list one unambiguous Trash mailbox.".into())
        } else {
            listing
                .names
                .into_iter()
                .find(|name| name == requested)
                .ok_or_else(|| "Use an exact selectable name from list_email_folders.".into())
        }
    }

    async fn move_uid(&mut self, uid: u32, dest: &str) -> Result<(), String> {
        let quoted = imap_quote(dest)?;
        // Never fall back to STORE, COPY or EXPUNGE, even on a lost response.
        // A vanished UID may get tagged OK without moving any message.
        // This session has not enabled QRESYNC, so expect an EXPUNGE
        // notification from the server for an actual move.
        let uncertain = "Could not confirm the move. Check the destination before retrying.";
        let response = self
            .command(&format!("UID MOVE {uid} {quoted}"))
            .await
            .map_err(|_| uncertain.to_string())?;
        if response.iter().any(|line| {
            let mut parts = line.split_ascii_whitespace();
            parts.next() == Some("*")
                && parts
                    .next()
                    .and_then(|n| n.parse::<u32>().ok())
                    .is_some_and(|n| n > 0)
                && parts
                    .next()
                    .is_some_and(|op| op.eq_ignore_ascii_case("EXPUNGE"))
                && parts.next().is_none()
        }) {
            Ok(())
        } else {
            Err(uncertain.to_string())
        }
    }

    async fn set_seen(&mut self, uid: u32, read: bool) -> Result<(), String> {
        let sign = if read { '+' } else { '-' };
        let uncertain = "Could not verify the message's read status. Check before retrying.";
        self.command(&format!(r"UID STORE {uid} {sign}FLAGS.SILENT (\Seen)"))
            .await
            .map_err(|_| uncertain)?;
        // STORE may return tagged OK for a vanished UID. Accept only an explicit
        // FLAGS response for this message, in either legal attribute order.
        let lines = self
            .command(&format!("UID FETCH {uid} (UID FLAGS)"))
            .await
            .map_err(|_| uncertain)?;
        static FLAGS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"(?i)^\* [1-9][0-9]* FETCH \((?:UID ([0-9]+) FLAGS \(([^()]*)\)|FLAGS \(([^()]*)\) UID ([0-9]+))\)$").unwrap()
        });
        let mut seen = None;
        for line in lines {
            let Some(fields) = FLAGS.captures(&line) else {
                continue;
            };
            let (id, flags) = if fields.get(1).is_some() {
                (&fields[1], &fields[2])
            } else {
                (&fields[4], &fields[3])
            };
            if id.parse::<u32>() == Ok(uid) {
                if seen.is_some() {
                    return Err(uncertain.into());
                }
                seen = Some(
                    flags
                        .split_ascii_whitespace()
                        .any(|s| s.eq_ignore_ascii_case(r"\Seen")),
                );
            }
        }
        if seen == Some(read) {
            Ok(())
        } else {
            Err(uncertain.into())
        }
    }
}
