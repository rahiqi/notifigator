use crate::connectors::ConnectorContext;
use crate::hub::now_ms;
use notifigator_core::{
    AuthPromptKind, ConnectorAuthState, NotificationEvent, Platform, Priority,
};
use reqwest::Client;
use serde::Deserialize;
use tokio::time::{sleep, Duration};
use tracing::{info, warn};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
struct TgUpdatesResponse {
    ok: bool,
    #[serde(default)]
    result: Vec<TgUpdate>,
}

#[derive(Debug, Deserialize)]
struct TgUpdate {
    update_id: i64,
    message: Option<TgMessage>,
    channel_post: Option<TgMessage>,
}

#[derive(Debug, Deserialize)]
struct TgMessage {
    message_id: i64,
    chat: TgChat,
    from: Option<TgUser>,
    text: Option<String>,
    caption: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TgChat {
    id: i64,
    title: Option<String>,
    first_name: Option<String>,
    username: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TgUser {
    first_name: String,
    last_name: Option<String>,
    username: Option<String>,
}

/// Telegram connector supporting long-poll update capture without marking personal chats as read,
/// plus two-way Quick Reply via `sendMessage`.
///
/// Accepts either a Bot/Relay token via UI interactive prompt or `TELEGRAM_BOT_TOKEN` env var,
/// and is structured so MTProto user-session sidecars/grammers plug into the exact same auth state machine.
pub async fn run_telegram_connector(ctx: ConnectorContext, http: Client) {
    let connector_id = "telegram";
    let env_token = std::env::var("TELEGRAM_BOT_TOKEN").ok().filter(|s| !s.is_empty());
    let mut offset: i64 = 0;

    loop {
        if !ctx.is_enabled().await {
            ctx.set_auth_state(ConnectorAuthState::Disabled).await;
            sleep(Duration::from_secs(3)).await;
            continue;
        }

        let token = env_token
            .clone()
            .or_else(|| ctx.outbox.load_secret(connector_id).ok().flatten());

        let Some(token) = token else {
            ctx.set_auth_state(ConnectorAuthState::AwaitingInput {
                prompt_kind: AuthPromptKind::OtpCode,
                instructions:
                    "Enter Telegram Relay/Bot Token (or MTProto bridge token) to start streaming updates:"
                        .into(),
                qr_data_url: None,
            })
            .await;
            if let Some(submitted) = ctx.wait_for_auth_submission().await {
                let _ = ctx.outbox.save_secret(connector_id, submitted.trim());
            }
            continue;
        };

        ctx.set_auth_state(ConnectorAuthState::Authenticated {
            account_label: Some("Telegram Live Stream".into()),
        })
        .await;

        let url = format!(
            "https://api.telegram.org/bot{token}/getUpdates?timeout=25&offset={offset}"
        );
        match http.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(parsed) = resp.json::<TgUpdatesResponse>().await {
                    if parsed.ok {
                        for upd in parsed.result {
                            offset = upd.update_id + 1;
                            if let Some(msg) = upd.message.or(upd.channel_post) {
                                let body = msg
                                    .text
                                    .or(msg.caption)
                                    .unwrap_or_else(|| "[Media attachment]".into());
                                let sender = msg
                                    .from
                                    .as_ref()
                                    .map(|u| match &u.last_name {
                                        Some(last) => format!("{} {}", u.first_name, last),
                                        None => u.first_name.clone(),
                                    })
                                    .or_else(|| msg.chat.title.clone())
                                    .or_else(|| msg.chat.first_name.clone())
                                    .unwrap_or_else(|| "Telegram".into());
                                let handle = msg
                                    .from
                                    .and_then(|u| u.username)
                                    .or(msg.chat.username)
                                    .map(|u| format!("@{u}"));
                                let created = now_ms();
                                let preview_lines = vec![body];
                                let dedup_key = NotificationEvent::compute_dedup_key(
                                    &Platform::Telegram,
                                    &sender,
                                    msg.chat.title.as_deref(),
                                    &preview_lines,
                                    created,
                                );

                                let ev = NotificationEvent {
                                    id: Uuid::new_v4(),
                                    dedup_key,
                                    platform: Platform::Telegram,
                                    origin_node_id: ctx.node_id.clone(),
                                    native_ref: Some(format!(
                                        "tg:{}:{}",
                                        msg.chat.id, msg.message_id
                                    )),
                                    sender_name: sender,
                                    sender_handle: handle,
                                    thread_title: msg.chat.title,
                                    preview_lines,
                                    summary_markdown: None,
                                    priority: Priority::Normal,
                                    can_quick_reply: true,
                                    can_deep_link: true,
                                    unread: true,
                                    archived: false,
                                    created_at_ms: created,
                                };
                                ctx.emit_event(ev).await;
                            }
                        }
                    }
                }
            }
            Ok(resp) if resp.status().as_u16() == 401 => {
                warn!("Telegram token unauthorized; requesting new token via UI");
                ctx.set_auth_state(ConnectorAuthState::AwaitingInput {
                    prompt_kind: AuthPromptKind::OtpCode,
                    instructions: "Telegram token rejected (401). Enter a valid token:".into(),
                    qr_data_url: None,
                })
                .await;
                if let Some(submitted) = ctx.wait_for_auth_submission().await {
                    let _ = ctx.outbox.save_secret(connector_id, submitted.trim());
                }
            }
            Ok(resp) => {
                ctx.set_auth_state(ConnectorAuthState::Error {
                    message: format!("Telegram HTTP {}", resp.status()),
                })
                .await;
                sleep(Duration::from_secs(10)).await;
            }
            Err(err) => {
                warn!(error = %err, "Telegram network error");
                ctx.set_auth_state(ConnectorAuthState::Error {
                    message: err.to_string(),
                })
                .await;
                sleep(Duration::from_secs(10)).await;
            }
        }
    }
}

pub async fn send_telegram_quick_reply(
    http: &Client,
    token: &str,
    native_ref: &str,
    reply_text: &str,
) -> Result<(), String> {
    // native_ref format: "tg:{chat_id}:{message_id}"
    let mut parts = native_ref.split(':');
    let _prefix = parts.next();
    let chat_id: i64 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "Invalid Telegram native_ref chat_id".to_string())?;
    let reply_to: Option<i64> = parts.next().and_then(|s| s.parse().ok());

    let mut payload = serde_json::json!({
        "chat_id": chat_id,
        "text": reply_text,
    });
    if let Some(msg_id) = reply_to {
        payload["reply_to_message_id"] = serde_json::json!(msg_id);
    }

    let resp = http
        .post(format!("https://api.telegram.org/bot{token}/sendMessage"))
        .json(&payload)
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if resp.status().is_success() {
        info!(chat_id = chat_id, "Sent Telegram quick reply");
        Ok(())
    } else {
        Err(format!("Telegram sendMessage HTTP {}", resp.status()))
    }
}

/// Optional `demo` connector (`ENABLED_CONNECTORS=demo`) that seeds realistic bilingual
/// notifications across Eitaa, Bale, Telegram, WhatsApp, X, SMS, and Gmail so you can test
/// filtering, RTL/LTR rendering, and actions immediately without external credentials.
pub async fn run_demo_connector(ctx: ConnectorContext) {
    ctx.set_auth_state(ConnectorAuthState::Authenticated {
        account_label: Some("Built-in Demo Simulator".into()),
    })
    .await;

    let samples = vec![
        (
            Platform::Eitaa,
            "محمد رضایی",
            Some("گروه فنی پروژه"),
            vec![
                "سلام علی جان، نسخه جدید روی سرور تست دیپلوی شد.".to_string(),
                "لطفاً وقت کردی لاگ‌ها رو بررسی کن.".to_string(),
            ],
            Priority::High,
            true,
        ),
        (
            Platform::Bale,
            "بانک ملی - بله",
            None,
            vec!["واریز مبلغ ۱۲,۵۰۰,۰۰۰ ریال به حساب شما انجام شد.".to_string()],
            Priority::Normal,
            false,
        ),
        (
            Platform::Telegram,
            "Sarah Jenkins",
            Some("Rust Backend Guild"),
            vec![
                "Hey! Did we finalize the WebSocket store-and-forward ack batching?".to_string(),
                "Check https://tokio.rs when you have a sec.".to_string(),
            ],
            Priority::Urgent,
            true,
        ),
        (
            Platform::WhatsApp,
            "پدر",
            None,
            vec!["رسیدی خونه یه خبر بده پسرم".to_string()],
            Priority::Urgent,
            true,
        ),
        (
            Platform::Gmail,
            "GitHub Security",
            Some("[notifigator] New SSH key added to your account"),
            vec!["A new public key was added to your GitHub account.".to_string()],
            Priority::High,
            false,
        ),
        (
            Platform::X,
            "Tauri Apps (@TauriApps)",
            None,
            vec!["Mentioned you: Tauri v2 mobile plugins + Leptos WASM is a super clean stack!".to_string()],
            Priority::Normal,
            false,
        ),
        (
            Platform::Sms,
            "BluBank",
            None,
            vec!["کد تایید ورود به بلوبانک: 482910 (محرمانه)".to_string()],
            Priority::Urgent,
            false,
        ),
    ];

    for (idx, (platform, sender, thread, lines, priority, replyable)) in
        samples.into_iter().enumerate()
    {
        if !ctx.is_enabled().await {
            break;
        }
        let created = now_ms() - ((7 - idx as i64) * 45_000);
        let dedup_key = NotificationEvent::compute_dedup_key(
            &platform,
            sender,
            thread,
            &lines,
            created,
        );
        ctx.emit_event(NotificationEvent {
            id: Uuid::new_v4(),
            dedup_key,
            platform,
            origin_node_id: ctx.node_id.clone(),
            native_ref: Some(format!("demo-ref-{idx}")),
            sender_name: sender.to_string(),
            sender_handle: None,
            thread_title: thread.map(String::from),
            preview_lines: lines,
            summary_markdown: None,
            priority,
            can_quick_reply: replyable,
            can_deep_link: true,
            unread: true,
            archived: false,
            created_at_ms: created,
        })
        .await;
        sleep(Duration::from_millis(250)).await;
    }

    // Stay idle after seeding demo cards unless toggled
    loop {
        sleep(Duration::from_secs(30)).await;
    }
}
