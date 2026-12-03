use crate::connectors::ConnectorContext;
use crate::hub::now_ms;
use notifigator_core::{
    AuthPromptKind, ConnectorAuthState, NotificationEvent, Platform, Priority,
};
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;
use tokio::time::{sleep, Duration};
use tracing::{info, warn};
use uuid::Uuid;

/// JavaScript injected into PinchTab tabs (`web.eitaa.com`, `web.bale.ai`, `x.com`).
///
/// 1. Forces `document.hasFocus() === false` so MTProto web apps (Eitaa/Bale) NEVER send
///    `messages.readHistory` ("Seen" receipts) and always route incoming messages to Web Notifications.
/// 2. Hooks `window.Notification` and `ServiceWorkerRegistration.prototype.showNotification`
///    into an in-memory ring buffer drained by `notifigator-node`.
const ZERO_SEEN_INTERCEPTOR_JS: &str = r#"
(() => {
  if (window.__notifigatorHooked) return true;
  window.__notifigatorHooked = true;
  window.__notifigatorQueue = [];

  try {
    Object.defineProperty(document, 'hasFocus', { value: () => false, configurable: true });
    Object.defineProperty(document, 'visibilityState', { get: () => 'hidden', configurable: true });
    Object.defineProperty(document, 'hidden', { get: () => true, configurable: true });
  } catch (_) {}

  const pushItem = (title, options) => {
    const opts = options || {};
    window.__notifigatorQueue.push({
      title: String(title || 'Notification'),
      body: String(opts.body || ''),
      tag: opts.tag ? String(opts.tag) : null,
      ts: Date.now()
    });
    if (window.__notifigatorQueue.length > 200) {
      window.__notifigatorQueue.shift();
    }
  };

  function FakeNotification(title, options) {
    pushItem(title, options);
    this.title = title;
    this.close = () => {};
    this.addEventListener = () => {};
  }
  FakeNotification.permission = 'granted';
  FakeNotification.requestPermission = async () => 'granted';
  window.Notification = FakeNotification;

  if (window.ServiceWorkerRegistration && ServiceWorkerRegistration.prototype) {
    ServiceWorkerRegistration.prototype.showNotification = async function(title, options) {
      pushItem(title, options);
    };
  }
  return true;
})();
"#;

const DRAIN_QUEUE_JS: &str = r#"
(() => {
  const q = window.__notifigatorQueue || [];
  const items = q.splice(0, q.length);
  const needsOtp = !!document.querySelector('input[type="tel"], input[name*="code"], input[autocomplete="one-time-code"]');
  const needsPhone = !!document.querySelector('input[type="tel"][name*="phone"], .input-field-phone input');
  return JSON.stringify({ items, needsOtp, needsPhone });
})();
"#;

#[derive(Debug, Deserialize)]
struct DrainedPayload {
    #[serde(default)]
    items: Vec<InterceptedWebNotif>,
    #[serde(default)]
    needs_otp: bool,
    #[serde(default)]
    #[serde(rename = "needsOtp")]
    needs_otp_camel: bool,
    #[serde(default)]
    #[serde(rename = "needsPhone")]
    needs_phone: bool,
}

#[derive(Debug, Deserialize)]
struct InterceptedWebNotif {
    title: String,
    body: String,
    tag: Option<String>,
    ts: Option<i64>,
}

pub fn target_url_for_platform(platform: &Platform) -> &'static str {
    match platform {
        Platform::Eitaa => "https://web.eitaa.com",
        Platform::Bale => "https://web.bale.ai",
        Platform::X => "https://x.com/notifications",
        _ => "about:blank",
    }
}

pub async fn run_pinchtab_connector(
    ctx: ConnectorContext,
    http: Client,
    pinchtab_base: String,
    platform: Platform,
) {
    let base = pinchtab_base.trim_end_matches('/').to_string();
    let target_url = target_url_for_platform(&platform);
    let mut active_tab_id: Option<String> = None;

    loop {
        if !ctx.is_enabled().await {
            ctx.set_auth_state(ConnectorAuthState::Disabled).await;
            sleep(Duration::from_secs(3)).await;
            continue;
        }

        // Ensure persistent tab exists in PinchTab
        if active_tab_id.is_none() {
            ctx.set_auth_state(ConnectorAuthState::Starting).await;
            match ensure_pinchtab_tab(&http, &base, &ctx.connector_id, target_url).await {
                Ok(tab_id) => {
                    info!(platform = %platform.display_name(), tab_id = %tab_id, "Attached to persistent PinchTab session");
                    let _ = eval_js(&http, &base, &tab_id, ZERO_SEEN_INTERCEPTOR_JS).await;
                    active_tab_id = Some(tab_id);
                }
                Err(err) => {
                    warn!(platform = %platform.display_name(), error = %err, "Waiting for PinchTab sidecar");
                    ctx.set_auth_state(ConnectorAuthState::Error {
                        message: format!("PinchTab unreachable at {base}: {err}"),
                    })
                    .await;
                    sleep(Duration::from_secs(10)).await;
                    continue;
                }
            }
        }

        let Some(ref tab_id) = active_tab_id else {
            continue;
        };

        // Re-ensure hook and drain intercepted notifications without touching/clicking any chat
        let _ = eval_js(&http, &base, tab_id, ZERO_SEEN_INTERCEPTOR_JS).await;
        match eval_js(&http, &base, tab_id, DRAIN_QUEUE_JS).await {
            Ok(raw_json) => {
                if let Ok(drained) = serde_json::from_str::<DrainedPayload>(&raw_json) {
                    if drained.needs_phone {
                        let qr = fetch_screenshot_data_url(&http, &base, tab_id).await.ok();
                        ctx.set_auth_state(ConnectorAuthState::AwaitingInput {
                            prompt_kind: AuthPromptKind::PhoneNumber,
                            instructions: format!(
                                "Enter your {} phone number (e.g. +98912...) or scan QR:",
                                platform.display_name()
                            ),
                            qr_data_url: qr,
                        })
                        .await;
                        if let Some(phone) = ctx.try_recv_auth_submission().await {
                            let _ = fill_first_input_and_enter(&http, &base, tab_id, &phone).await;
                        }
                    } else if drained.needs_otp || drained.needs_otp_camel {
                        ctx.set_auth_state(ConnectorAuthState::AwaitingInput {
                            prompt_kind: AuthPromptKind::OtpCode,
                            instructions: format!(
                                "Enter the SMS/App verification code sent by {}:",
                                platform.display_name()
                            ),
                            qr_data_url: None,
                        })
                        .await;
                        if let Some(otp) = ctx.try_recv_auth_submission().await {
                            let _ = fill_first_input_and_enter(&http, &base, tab_id, &otp).await;
                        }
                    } else {
                        ctx.set_auth_state(ConnectorAuthState::Authenticated {
                            account_label: Some(format!("{} Web Session", platform.display_name())),
                        })
                        .await;
                    }

                    for item in drained.items {
                        let created = item.ts.unwrap_or_else(now_ms);
                        let lines: Vec<String> = item
                            .body
                            .lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .map(String::from)
                            .collect();
                        let preview_lines = if lines.is_empty() {
                            vec![item.title.clone()]
                        } else {
                            lines
                        };
                        let dedup_key = NotificationEvent::compute_dedup_key(
                            &platform,
                            &item.title,
                            item.tag.as_deref(),
                            &preview_lines,
                            created,
                        );
                        let ev = NotificationEvent {
                            id: Uuid::new_v4(),
                            dedup_key,
                            platform: platform.clone(),
                            origin_node_id: ctx.node_id.clone(),
                            native_ref: item.tag.map(|t| format!("tab:{tab_id}|tag:{t}")),
                            sender_name: item.title,
                            sender_handle: None,
                            thread_title: None,
                            preview_lines,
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
                }
            }
            Err(err) => {
                warn!(platform = %platform.display_name(), error = %err, "PinchTab tab lost; re-attaching");
                active_tab_id = None;
            }
        }

        sleep(Duration::from_secs(2)).await;
    }
}

async fn ensure_pinchtab_tab(
    http: &Client,
    base: &str,
    profile_key: &str,
    url: &str,
) -> Result<String, String> {
    let resp = http
        .post(format!("{base}/tabs"))
        .json(&json!({
            "url": url,
            "profile": profile_key,
            "stealth": true
        }))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    v.get("id")
        .or_else(|| v.get("tabId"))
        .and_then(|id| id.as_str())
        .map(String::from)
        .ok_or_else(|| "Missing tab id in PinchTab response".into())
}

async fn eval_js(http: &Client, base: &str, tab_id: &str, script: &str) -> Result<String, String> {
    let resp = http
        .post(format!("{base}/tabs/{tab_id}/eval"))
        .json(&json!({ "expression": script }))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("eval HTTP {}", resp.status()));
    }
    let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    if let Some(s) = v.get("result").and_then(|r| r.as_str()) {
        Ok(s.to_string())
    } else {
        Ok(v.get("result").cloned().unwrap_or_default().to_string())
    }
}

async fn fetch_screenshot_data_url(
    http: &Client,
    base: &str,
    tab_id: &str,
) -> Result<String, String> {
    let resp = http
        .get(format!("{base}/tabs/{tab_id}/screenshot?format=base64"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    let b64 = v
        .get("data")
        .and_then(|d| d.as_str())
        .ok_or_else(|| "No screenshot data".to_string())?;
    Ok(format!("data:image/png;base64,{b64}"))
}

async fn fill_first_input_and_enter(
    http: &Client,
    base: &str,
    tab_id: &str,
    value: &str,
) -> Result<(), String> {
    let escaped = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into());
    let js = format!(
        r#"(() => {{
            const el = document.querySelector('input[type="tel"], input[type="text"], input:not([type="hidden"])');
            if (!el) return false;
            el.focus();
            el.value = {escaped};
            el.dispatchEvent(new Event('input', {{ bubbles: true }}));
            el.dispatchEvent(new KeyboardEvent('keydown', {{ key: 'Enter', code: 'Enter', bubbles: true }}));
            return true;
        }})()"#
    );
    let _ = eval_js(http, base, tab_id, &js).await?;
    Ok(())
}
