use crate::connectors::ConnectorContext;
use crate::hub::now_ms;
use notifigator_core::{
    AuthPromptKind, ConnectorAuthState, NotificationEvent, Platform, Priority,
};
use rustls_pki_types::ServerName;
use std::collections::HashSet;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout, Duration};
use tokio_rustls::{rustls, TlsConnector};
use tracing::{info, warn};
use uuid::Uuid;

/// Zero-Seen Gmail IMAP connector.
///
/// Opens `INBOX` exclusively via RFC 3501 `EXAMINE INBOX` (read-only mode) and fetches headers/snippets
/// using `BODY.PEEK[...]`, guaranteeing the `\Seen` flag is never set on the mail server.
pub async fn run_gmail_connector(
    ctx: ConnectorContext,
    imap_host: String,
    imap_port: u16,
    env_user: Option<String>,
    env_app_password: Option<String>,
) {
    let connector_id = "gmail".to_string();
    let mut seen_uids: HashSet<String> = HashSet::new();
    let mut initial_sync_done = false;

    loop {
        if !ctx.is_enabled().await {
            ctx.set_auth_state(ConnectorAuthState::Disabled).await;
            sleep(Duration::from_secs(3)).await;
            continue;
        }

        // Resolve credentials from env or saved UI secret (`email:app_password` or `app_password`)
        let saved = ctx.outbox.load_secret(&connector_id).ok().flatten();
        let (user, pass) = match resolve_credentials(env_user.as_deref(), env_app_password.as_deref(), saved.as_deref()) {
            Some(pair) => pair,
            None => {
                ctx.set_auth_state(ConnectorAuthState::AwaitingInput {
                    prompt_kind: AuthPromptKind::AppPassword,
                    instructions: "Enter Gmail credentials as `you@gmail.com:16_char_app_password` (or set GMAIL_USER & GMAIL_APP_PASSWORD)".into(),
                    qr_data_url: None,
                })
                .await;
                if let Some(submitted) = ctx.wait_for_auth_submission().await {
                    let _ = ctx.outbox.save_secret(&connector_id, submitted.trim());
                }
                continue;
            }
        };

        ctx.set_auth_state(ConnectorAuthState::Starting).await;

        match poll_imap_readonly_session(
            &ctx,
            &imap_host,
            imap_port,
            &user,
            &pass,
            &mut seen_uids,
            &mut initial_sync_done,
        )
        .await
        {
            Ok(()) => {}
            Err(err) => {
                warn!(error = %err, "Gmail IMAP session ended; retrying");
                if err.contains("AUTHENTICATIONFAILED") || err.contains("Invalid credentials") {
                    ctx.set_auth_state(ConnectorAuthState::AwaitingInput {
                        prompt_kind: AuthPromptKind::AppPassword,
                        instructions: format!("Gmail login rejected ({err}). Re-enter `email:app_password`:"),
                        qr_data_url: None,
                    })
                    .await;
                    if let Some(submitted) = ctx.wait_for_auth_submission().await {
                        let _ = ctx.outbox.save_secret(&connector_id, submitted.trim());
                    }
                    continue;
                } else {
                    ctx.set_auth_state(ConnectorAuthState::Error { message: err })
                        .await;
                }
            }
        }

        sleep(Duration::from_secs(15)).await;
    }
}

fn resolve_credentials(
    env_user: Option<&str>,
    env_pass: Option<&str>,
    saved: Option<&str>,
) -> Option<(String, String)> {
    if let Some(s) = saved {
        if let Some((u, p)) = s.split_once(':') {
            return Some((u.trim().to_string(), p.trim().replace(' ', "")));
        }
        if let Some(u) = env_user {
            return Some((u.trim().to_string(), s.trim().replace(' ', "")));
        }
    }
    match (env_user, env_pass) {
        (Some(u), Some(p)) => Some((u.trim().to_string(), p.trim().replace(' ', ""))),
        _ => None,
    }
}

async fn poll_imap_readonly_session(
    ctx: &ConnectorContext,
    host: &str,
    port: u16,
    user: &str,
    pass: &str,
    seen_uids: &mut HashSet<String>,
    initial_sync_done: &mut bool,
) -> Result<(), String> {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let tls_cfg = rustls::ClientConfig::builder_with_provider(
        rustls::crypto::aws_lc_rs::default_provider().into(),
    )
    .with_safe_default_protocol_versions()
    .map_err(|e| format!("TLS configuration failed: {e}"))?
    .with_root_certificates(root_store)
    .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(tls_cfg));

    let deadline = Duration::from_secs(15);
    let tcp = timeout(deadline, TcpStream::connect((host, port)))
        .await
        .map_err(|_| format!("Connection to {host}:{port} timed out. Check outbound IMAP access."))?
        .map_err(|e| format!("TCP connect failed: {e}"))?;
    let server_name = ServerName::try_from(host.to_string())
        .map_err(|e| format!("Invalid IMAP hostname: {e}"))?;
    let tls = timeout(deadline, connector.connect(server_name, tcp))
        .await
        .map_err(|_| format!("TLS handshake with {host}:{port} timed out"))?
        .map_err(|e| format!("TLS handshake failed: {e}"))?;

    let (reader, mut writer) = tokio::io::split(tls);
    let mut lines = BufReader::new(reader).lines();

    // Server greeting
    timeout(deadline, lines.next_line())
        .await
        .map_err(|_| format!("Timed out waiting for the IMAP greeting from {host}"))?
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "IMAP server disconnected before its greeting".to_string())?;

    // Authenticate
    timeout(deadline, async {
        send_cmd(
            &mut writer,
            &format!("A01 LOGIN \"{}\" \"{}\"", escape_imap(user), escape_imap(pass)),
        )
        .await?;
        read_until_tag(&mut lines, "A01").await
    })
    .await
    .map_err(|_| "Timed out waiting for Gmail login".to_string())??;

    ctx.set_auth_state(ConnectorAuthState::Authenticated {
        account_label: Some(user.to_string()),
    })
    .await;
    info!(account = %user, "Gmail IMAP connected in strict READ-ONLY (EXAMINE + PEEK) mode");

    loop {
        if !ctx.is_enabled().await {
            let _ = send_cmd(&mut writer, "A99 LOGOUT").await;
            return Ok(());
        }

        // EXAMINE opens INBOX strictly READ-ONLY (RFC 3501 guarantees \Seen is never altered)
        send_cmd(&mut writer, "A02 EXAMINE INBOX").await?;
        read_until_tag(&mut lines, "A02").await?;

        send_cmd(&mut writer, "A03 UID SEARCH UNSEEN").await?;
        let search_lines = read_until_tag(&mut lines, "A03").await?;
        let unseen_uids = parse_search_uids(&search_lines);

        if !*initial_sync_done {
            // Seed existing unseen UIDs on first boot (emit up to 5 newest so inbox isn't flooded)
            let skip_count = unseen_uids.len().saturating_sub(5);
            for uid in unseen_uids.iter().take(skip_count) {
                seen_uids.insert(uid.clone());
            }
            *initial_sync_done = true;
        }

        for uid in unseen_uids {
            if seen_uids.contains(&uid) {
                continue;
            }
            seen_uids.insert(uid.clone());

            send_cmd(
                &mut writer,
                &format!("A04 UID FETCH {uid} (BODY.PEEK[HEADER.FIELDS (FROM SUBJECT)])"),
            )
            .await?;
            let fetch_lines = read_until_tag(&mut lines, "A04").await?;
            let (from, subject) = parse_headers(&fetch_lines);

            let created = now_ms();
            let preview = vec![subject.clone()];
            let dedup_key = NotificationEvent::compute_dedup_key(
                &Platform::Gmail,
                &from,
                Some(&subject),
                &preview,
                created,
            );

            let ev = NotificationEvent {
                id: Uuid::new_v4(),
                dedup_key,
                platform: Platform::Gmail,
                origin_node_id: ctx.node_id.clone(),
                native_ref: Some(format!("imap_uid:{uid}")),
                sender_name: from,
                sender_handle: Some(user.to_string()),
                thread_title: Some(subject),
                preview_lines: preview,
                summary_markdown: None,
                priority: Priority::Normal,
                can_quick_reply: false,
                can_deep_link: false,
                unread: true,
                archived: false,
                created_at_ms: created,
            };
            ctx.emit_event(ev).await;
        }

        // Wait via IMAP IDLE (push) for up to 4 minutes before re-issuing NOOP/EXAMINE
        send_cmd(&mut writer, "A05 IDLE").await?;
        let idle_wait = tokio::time::timeout(Duration::from_secs(240), async {
            while let Ok(Some(line)) = lines.next_line().await {
                if line.contains("EXISTS") || line.contains("RECENT") {
                    break;
                }
            }
        })
        .await;
        let _ = idle_wait;
        send_cmd(&mut writer, "DONE").await?;
        let _ = read_until_tag(&mut lines, "A05").await;
    }
}

fn escape_imap(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

async fn send_cmd<W: AsyncWriteExt + Unpin>(writer: &mut W, cmd: &str) -> Result<(), String> {
    writer
        .write_all(format!("{cmd}\r\n").as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    writer.flush().await.map_err(|e| e.to_string())
}

async fn read_until_tag<R: AsyncBufReadExt + Unpin>(
    lines: &mut tokio::io::Lines<R>,
    tag: &str,
) -> Result<Vec<String>, String> {
    let mut collected = Vec::new();
    while let Some(line) = lines.next_line().await.map_err(|e| e.to_string())? {
        if line.starts_with(tag) {
            if line.contains(&format!("{tag} OK")) {
                return Ok(collected);
            } else {
                return Err(line);
            }
        }
        collected.push(line);
    }
    Err("IMAP stream closed unexpectedly".into())
}

fn parse_search_uids(lines: &[String]) -> Vec<String> {
    let mut uids = Vec::new();
    for line in lines {
        if let Some(rest) = line.strip_prefix("* SEARCH") {
            for tok in rest.split_whitespace() {
                if tok.chars().all(|c| c.is_ascii_digit()) {
                    uids.push(tok.to_string());
                }
            }
        }
    }
    uids
}

fn parse_headers(lines: &[String]) -> (String, String) {
    let mut from = "Unknown Sender".to_string();
    let mut subject = "(No Subject)".to_string();
    for line in lines {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("from:") {
            from = line[5..].trim().trim_matches('"').to_string();
        } else if lower.starts_with("subject:") {
            subject = line[8..].trim().to_string();
        }
    }
    (from, subject)
}
