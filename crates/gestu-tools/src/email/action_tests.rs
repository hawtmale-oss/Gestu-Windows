use super::*;
use crate::gates::ConsentGates;
use gestu_crypto::InMemorySettings;
use gestu_storage::settings::AppSettings;
use tokio::net::TcpListener;

fn tool(name: &str) -> Arc<dyn Tool> {
    let tool = email_tools()
        .into_iter()
        .find(|t| t.id() == name)
        .unwrap_or_else(|| panic!("Missing {name}"));
    assert_eq!(tool.effect(), ToolEffect::World);
    tool
}

fn context(port: u16) -> ToolContext {
    let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
    settings.set_full_access_mode(true);
    settings.set_total_privacy_mode(false);
    let mut ctx = Arc::try_unwrap(crate::tests::test_context(
        settings.clone(),
        std::env::temp_dir(),
    ))
    .ok()
    .unwrap();
    ctx.gates = Some(Arc::new(ConsentGates::new(settings.clone(), None)));
    EmailAccountStore::new(settings).upsert(EmailAccountConfig {
        id: "one".into(),
        email: "me@example.test".into(),
        label: String::new(),
        username: String::new(),
        password: String::new(),
        provider: String::new(),
        imap_host: "127.0.0.1".into(),
        imap_port: port,
        imap_use_tls: false,
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        smtp_use_starttls: false,
        is_default: true,
    });
    ctx
}

fn reply() -> Value {
    json!({"to":"one@example.test, two@example.test","cc":"three@example.test","subject":"Agenda","body":"ok\n.\nThanks","in_reply_to":"<prior@example.test>"})
}

#[tokio::test]
async fn reject_unsafe_or_unattended_before_connect_or_prompt() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut ctx = context(listener.local_addr().unwrap().port());
    let mut invalid = vec![
        (
            "move_email",
            json!({"uid":1,"folder":"Work","destination_folder":"Elsewhere"}),
        ),
        (
            "move_email",
            json!({"uid":1,"source_mailbox":"Work","source_folder":"Inbox","folder":"Team"}),
        ),
        ("move_email", json!({"uid":1,"folder":"\r\nEXPUNGE"})),
        ("move_email", json!({"uid":1,"folder":" Work"})),
        ("mark_email_read", json!({"uid":0})),
        ("mark_email_read", json!({"uid":4294967296u64})),
        ("mark_email_read", json!({"uid":1,"read":"false"})),
        ("mark_email_read", json!({"uid":1,"flags":"\\Deleted"})),
    ];
    for (key, val) in [
        ("to", "a@b.test\r\nBcc: x@b.test"),
        ("cc", "x@b.test,@bad"),
        ("in_reply_to", "<bad@test>\nCc: x@b.test"),
        ("in_reply_to", "<a@test> <b@test>"),
        ("message_id", "<other@test>"),
        ("references", "<prior@example.test>\r\nBcc: x@example.test"),
        ("references", "<prior@example.test> text"),
        ("references", "<first@example.test> <bad@>"),
        ("subject", "ok\r\nX: 1"),
        ("bcc", "hidden@example.test"),
        ("account", " "),
    ] {
        let mut args = reply();
        args[key] = json!(val);
        invalid.push(("reply_email", args));
    }
    let mut no_id = reply();
    no_id.as_object_mut().unwrap().remove("in_reply_to");
    invalid.push(("reply_email", no_id));
    for mode in ["malformed", "unattended", "private", "no gates"] {
        ctx.unattended = mode == "unattended";
        ctx.settings.set_total_privacy_mode(mode == "private");
        if mode == "no gates" {
            ctx.gates = None;
        }
        let cases = if mode == "malformed" {
            std::mem::take(&mut invalid)
        } else {
            vec![
                ("move_email", json!({"uid":1,"folder":"Work"})),
                ("mark_email_read", json!({"uid":1})),
                ("reply_email", reply()),
            ]
        };
        for (name, args) in cases {
            let tool = tool(name);
            let result =
                tokio::time::timeout(Duration::from_secs(2), tool.execute(args.clone(), &ctx))
                    .await
                    .unwrap_or_else(|_| panic!("{name} stalled: {mode} {args}"));
            assert_eq!(result["success"], false, "{name} {mode} {args}");
        }
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn reply_shows_envelope_every_time_and_sends_only_approved_thread() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctx = context(listener.local_addr().unwrap().port());
    let smtp = tokio::spawn(async move {
        let mut stream = BufReader::new(listener.accept().await.unwrap().0);
        stream.get_mut().write_all(b"220 Ready\r\n").await.unwrap();
        let mut wire = String::new();
        let mut data = false;
        loop {
            let mut line = String::new();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
            wire.push_str(&line);
            let answer = match line.as_str() {
                ".\r\n" => {
                    data = false;
                    "250 Sent\r\n"
                }
                _ if data => continue,
                "DATA\r\n" => {
                    data = true;
                    "354 Start\r\n"
                }
                "QUIT\r\n" => break,
                _ => "250 OK\r\n",
            };
            stream.get_mut().write_all(answer.as_bytes()).await.unwrap();
        }
        wire
    });
    let gate = &ctx.gates.as_ref().unwrap().action;
    let tool = tool("reply_email");
    for mode in ["decline", "disable", "disable parent", "send", "remove"] {
        let mut notices = gate.subscribe();
        notices.borrow_and_update();
        let mut args = reply();
        if mode == "send" {
            args.as_object_mut().unwrap().remove("in_reply_to");
            args["message_id"] = json!("prior@example.test");
            args["references"] = json!(
                "<first@example.test> second@example.test <first@example.test> <prior@example.test>"
            );
            args["subject"] = json!("Re: Agenda");
        }
        let call = tool.execute(args, &ctx);
        tokio::pin!(call);
        tokio::select! { result=&mut call=>panic!("approval skipped {result}"), note=notices.changed()=>note.unwrap() }
        let request = gate.current_pending().unwrap();
        assert_eq!(request.action_type, DestructiveActionType::EmailSend);
        let expected = if mode == "send" {
            "<first@example.test> <second@example.test> <prior@example.test>"
        } else {
            "<prior@example.test>"
        };
        assert!(
            request
                .details
                .iter()
                .any(|(k, v)| k == "References" && v == expected)
        );
        for addr in ["one@example.test", "two@example.test", "three@example.test"] {
            assert!(request.destination.contains(addr));
        }
        for visible in [
            "me@example.test",
            "one@example.test, two@example.test",
            "three@example.test",
            "Re: Agenda",
            "<prior@example.test>",
            "ok\n.\nThanks",
        ] {
            assert!(
                request.details.iter().any(|(_, v)| v == visible),
                "{visible}"
            );
        }
        match mode {
            "disable" => ctx.settings.set_tool_enabled("reply_email", false),
            "disable parent" => ctx.settings.set_tool_enabled("send_email", false),
            "remove" => assert!(EmailAccountStore::new(ctx.settings.clone()).remove("one")),
            _ => (),
        }
        assert!(if mode == "decline" {
            gate.respond(request.id, false)
        } else {
            gate.respond_allow_session(request.id)
        });
        let output = call.await;
        assert_eq!(output["success"], mode == "send", "{mode} {output}");
        if mode == "send" {
            assert_eq!(output["references"], expected);
        }
        ctx.settings.set_tool_enabled("reply_email", true);
        ctx.settings.set_tool_enabled("send_email", true);
    }
    let wire = smtp.await.unwrap();
    assert_eq!(wire.matches("RCPT TO:").count(), 3);
    for line in [
        "RCPT TO:<one@example.test>",
        "RCPT TO:<two@example.test>",
        "RCPT TO:<three@example.test>",
        "Subject: Re: Agenda",
        "In-Reply-To: <prior@example.test>",
        "References: <first@example.test> <second@example.test> <prior@example.test>",
        "ok\r\n..\r\nThanks",
    ] {
        assert!(wire.contains(&format!("\r\n{line}\r\n")), "{wire}");
    }
}

#[tokio::test]
async fn mailbox_approval_binds_uid_and_source_and_destination_epochs() {
    for (name, args, write) in [
        (
            "move_email",
            json!({"uid":42,"source_folder":"INBOX","destination_folder":"Work"}),
            "UID MOVE 42 \"Work\"",
        ),
        (
            "move_email",
            json!({"uid":42,"source_mailbox":"INBOX","folder":"Trash"}),
            "UID MOVE 42 \"Bin\"",
        ),
        (
            "mark_email_read",
            json!({"uid":42}),
            r"UID STORE 42 +FLAGS.SILENT (\Seen)",
        ),
        (
            "mark_email_read",
            json!({"uid":42,"folder":"INBOX","read":false}),
            r"UID STORE 42 -FLAGS.SILENT (\Seen)",
        ),
    ] {
        for case in [
            "changed source",
            "changed destination",
            "decline",
            "gone",
            "success",
            "no-op",
            "revoked",
        ] {
            if name == "mark_email_read" && case == "changed destination" {
                continue;
            }
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let ctx = context(listener.local_addr().unwrap().port());
            let live = ctx.settings.clone();
            let server = tokio::spawn(async move {
                let mut writes = vec![];
                for second in [false, true] {
                    let mut stream = BufReader::new(listener.accept().await.unwrap().0);
                    stream.get_mut().write_all(b"* OK Ready\r\n").await.unwrap();
                    loop {
                        let mut line = String::new();
                        if stream.read_line(&mut line).await.unwrap() == 0 {
                            break;
                        }
                        let (tag, command) = line.trim_end().split_once(' ').unwrap();
                        let response = match command {
                            "CAPABILITY" => "* CAPABILITY MOVE\r\n",
                            LIST_MAILBOXES => {
                                "* LIST () \"/\" Work\r\n* LIST (\\Trash) \"/\" Bin\r\n"
                            }
                            "EXAMINE \"Work\"" | "EXAMINE \"Bin\""
                                if second && case == "changed destination" =>
                            {
                                "* OK [UIDVALIDITY 91] new\r\n"
                            }
                            "EXAMINE \"Work\"" | "EXAMINE \"Bin\"" => {
                                "* OK [UIDVALIDITY 90] dest\r\n"
                            }
                            "SELECT \"INBOX\"" if second && case == "changed source" => {
                                "* OK [UIDVALIDITY 22] new\r\n"
                            }
                            "SELECT \"INBOX\"" | "EXAMINE \"INBOX\"" => {
                                "* OK [UIDVALIDITY 21] source\r\n"
                            }
                            "UID SEARCH UID 42" if second && case == "gone" => "* SEARCH\r\n",
                            "UID SEARCH UID 42" => {
                                if second && case == "revoked" {
                                    live.set_tool_enabled(name, false);
                                }
                                "* SEARCH 42\r\n"
                            }
                            "UID FETCH 42 (UID FLAGS)" if case == "no-op" => {
                                "* 1 FETCH (UID 43 FLAGS (\\Seen))\r\n"
                            }
                            "UID FETCH 42 (UID FLAGS)" if write.contains("-FLAGS") => {
                                "* 1 FETCH (UID 42 FLAGS ())\r\n"
                            }
                            "UID FETCH 42 (UID FLAGS)" => {
                                "* 1 FETCH (UID 42 FLAGS (\\Seen \\Flagged))\r\n"
                            }
                            "LOGOUT" => "",
                            _ if command.starts_with("LOGIN ") => "",
                            _ => {
                                assert!(second, "write before confirmation");
                                writes.push(command.to_string());
                                if command.starts_with("UID MOVE") && case != "no-op" {
                                    "* 3 EXPUNGE\r\n"
                                } else {
                                    ""
                                }
                            }
                        };
                        stream
                            .get_mut()
                            .write_all(format!("{response}{tag} OK done\r\n").as_bytes())
                            .await
                            .unwrap();
                        if command == "LOGOUT" {
                            break;
                        }
                    }
                    if case == "decline" {
                        break;
                    }
                }
                writes
            });
            let gate = &ctx.gates.as_ref().unwrap().action;
            let mut notices = gate.subscribe();
            let tool = tool(name);
            let call = tool.execute(args.clone(), &ctx);
            tokio::pin!(call);
            tokio::select! {result=&mut call=>panic!("approval skipped {result}"),note=notices.changed()=>note.unwrap()}
            let request = gate.current_pending().unwrap();
            for visible in ["me@example.test", "INBOX", "42", "21"] {
                assert!(
                    request.details.iter().any(|(_, v)| v == visible),
                    "{visible}"
                );
            }
            if name == "move_email" {
                assert!(request.details.iter().any(|(_, v)| v == "90"));
                assert_eq!(
                    request.destination,
                    if args["folder"] == "Trash" {
                        "Bin"
                    } else {
                        "Work"
                    }
                );
            } else {
                assert!(request.title.contains(if args["read"] == false {
                    "unread"
                } else {
                    "read"
                }));
            }
            assert!(gate.respond(request.id, case != "decline"));
            let result = call.await;
            assert_eq!(result["success"], case == "success", "{case}: {result}");
            let writes = tokio::time::timeout(Duration::from_secs(2), server)
                .await
                .unwrap()
                .unwrap();
            if matches!(case, "success" | "no-op") {
                assert_eq!(writes, [write]);
            } else {
                assert!(writes.is_empty(), "{case} {writes:?}");
            }
        }
    }
}

#[tokio::test]
async fn reading_returns_the_original_message_id_for_replies() {
    for revoked in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ctx = context(listener.local_addr().unwrap().port());
        let settings = ctx.settings.clone();
        let server = tokio::spawn(async move {
            let mut stream = BufReader::new(listener.accept().await.unwrap().0);
            stream.get_mut().write_all(b"* OK Ready\r\n").await.unwrap();
            loop {
                let mut line = String::new();
                if stream.read_line(&mut line).await.unwrap() == 0 {
                    break;
                }
                let (tag, command) = line.trim_end().split_once(' ').unwrap();
                let mut data = String::new();
                if revoked {
                    assert!(!command.contains("BODY.PEEK[TEXT]"));
                }
                if command.contains("BODY.PEEK[HEADER.FIELDS") && command.contains("MESSAGE-ID") {
                    if revoked {
                        settings.set_total_privacy_mode(true);
                    }
                    let header = if command.contains("REFERENCES") {
                        "Message-ID: <prior@example.test>\r\nReferences: <first@example.test>\r\n\t<second@example.test>\r\n"
                    } else {
                        "Message-ID: <prior@example.test>\r\n"
                    };
                    data = format!(
                        "* 1 FETCH (UID 42 BODY[HEADER.FIELDS (MESSAGE-ID)] {{{}}}\r\n{header})\r\n",
                        header.len()
                    );
                }
                stream
                    .get_mut()
                    .write_all(format!("{data}{tag} OK done\r\n").as_bytes())
                    .await
                    .unwrap();
                if command == "LOGOUT" {
                    break;
                }
            }
        });
        let result = ReadEmailTool.execute(json!({"uid":42}), &ctx).await;
        server.await.unwrap();
        if revoked {
            assert_eq!(result["success"], false);
            assert!(!result.to_string().contains("prior@example.test"));
            continue;
        }
        assert_eq!(result["message"]["message_id"], "<prior@example.test>");
        assert_eq!(result["message_id"], "<prior@example.test>");
        assert_eq!(
            result["references"],
            "<first@example.test> <second@example.test>"
        );
    }
}
