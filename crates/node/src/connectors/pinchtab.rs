use crate::connectors::ConnectorContext;
use crate::hub::now_ms;
use base64::Engine;
use notifigator_core::{
    AuthPromptKind, ConnectorAuthState, NotificationEvent, Platform, Priority,
};
use reqwest::{header, Client};
use serde::Deserialize;
use serde_json::json;
use tokio::time::{sleep, Duration};
use tracing::{info, warn};
use uuid::Uuid;

/// JavaScript injected into PinchTab tabs (`web.eitaa.com`, `web.bale.ai`, `x.com`).
///
/// Forces `document.hasFocus() === false` so MTProto web apps (Eitaa/Bale) NEVER send
/// `messages.readHistory` ("Seen" receipts) and always emit Web Notifications into our queue.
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
})()
"#;

/// Inspects login state across Eitaa Web (Telegram WebK fork), Bale Web, and X,
/// while draining any newly intercepted notifications.
const DRAIN_AND_CHECK_AUTH_JS: &str = r#"
(() => {
  const q = window.__notifigatorQueue || [];
  const items = q.splice(0, q.length);

  const bodyText = (document.body && document.body.innerText) ? document.body.innerText : '';
  const hasQrCanvas = !!document.querySelector('canvas, .qr-canvas, .auth-image qr-code, svg[class*="qr"]');
  const visibleInputs = Array.from(document.querySelectorAll('input:not([type="hidden"]), [contenteditable="true"]'))
    .filter(el => {
      const r = el.getBoundingClientRect();
      return r.width > 20 && r.height > 12;
    });

  // Detect logged-in workspace (chat list / sidebar present)
  const hasChatList = !!(
    document.querySelector('#folders-container, #column-left, .chatlist, [class*="ChatList"], [class*="chat-list"], [data-testid="AppTabBar_Notifications_Link"]')
  );

  const looksLikeOtp = /کد تایید|کد فعال|verification code|enter.*code|کد ارسال/i.test(bodyText);
  const looksLikePhone = /شماره تلفن|شماره موبایل|phone number|ورود با شماره|sign in/i.test(bodyText);

  let stage = 'authenticated';
  if (!hasChatList) {
    if (looksLikeOtp) {
      stage = 'otp';
    } else if (looksLikePhone || hasQrCanvas || visibleInputs.length <= 2) {
      stage = 'phone_or_qr';
    }
  }

  return JSON.stringify({ items, stage, title: document.title || '' });
})()
"#;

const CLICK_PHONE_LOGIN_BTN_JS: &str = r#"
(() => {
  const candidates = Array.from(document.querySelectorAll('button, a, div[role="button"], span'));
  const target = candidates.find(el => /شماره تلفن|شماره همراه|phone number|log in by phone/i.test(el.textContent || ''));
  if (target) {
    target.click();
    return true;
  }
  return false;
})()
"#;

#[derive(Debug, Deserialize)]
struct DrainedPayload {
    #[serde(default)]
    items: Vec<InterceptedWebNotif>,
    #[serde(default)]
    stage: String,
    #[serde(default)]
    title: String,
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
    let token = std::env::var("PINCHTAB_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("CLUSTER_SECRET").ok());
    let target_url = target_url_for_platform(&platform);
    let mut active_tab_id: Option<String> = None;
    let mut last_qr_capture_ms: i64 = 0;
    let mut cached_screenshot: Option<String> = None;

    loop {
        if !ctx.is_enabled().await {
            ctx.set_auth_state(ConnectorAuthState::Disabled).await;
            sleep(Duration::from_secs(3)).await;
            continue;
        }

        if active_tab_id.is_none() {
            ctx.set_auth_state(ConnectorAuthState::Starting).await;
            match ensure_pinchtab_tab(&http, &base, token.as_deref(), target_url).await {
                Ok(tab_id) => {
                    info!(
                        platform = %platform.display_name(),
                        tab_id = %tab_id,
                        "Attached to persistent PinchTab tab"
                    );
                    // Give SPA 2s on initial open before first evaluation
                    sleep(Duration::from_secs(2)).await;
                    let _ = eval_js(&http, &base, token.as_deref(), &tab_id, ZERO_SEEN_INTERCEPTOR_JS).await;
                    active_tab_id = Some(tab_id);
                }
                Err(err) => {
                    warn!(platform = %platform.display_name(), error = %err, "PinchTab not ready");
                    ctx.set_auth_state(ConnectorAuthState::Error {
                        message: format!(
                            "Cannot reach PinchTab sidecar ({base}): {err}. Ensure COMPOSE_PROFILES=browser is set in Portainer."
                        ),
                    })
                    .await;
                    sleep(Duration::from_secs(8)).await;
                    continue;
                }
            }
        }

        let Some(ref tab_id) = active_tab_id else {
            continue;
        };

        // Handle any interactive command submitted by the user in Nodes & Auth
        while let Some(cmd) = ctx.try_recv_auth_submission().await {
            let trimmed = cmd.trim();
            if trimmed == "__SWITCH_TO_PHONE__" {
                let _ = eval_js(&http, &base, token.as_deref(), tab_id, CLICK_PHONE_LOGIN_BTN_JS).await;
                sleep(Duration::from_millis(1200)).await;
                cached_screenshot = fetch_screenshot_data_url(&http, &base, token.as_deref(), tab_id).await.ok();
                last_qr_capture_ms = now_ms();
            } else if trimmed == "__REFRESH_SCREEN__" {
                cached_screenshot = fetch_screenshot_data_url(&http, &base, token.as_deref(), tab_id).await.ok();
                last_qr_capture_ms = now_ms();
            } else if !trimmed.is_empty() {
                let _ = fill_login_input_and_submit(&http, &base, token.as_deref(), tab_id, trimmed).await;
                sleep(Duration::from_millis(1800)).await;
                cached_screenshot = fetch_screenshot_data_url(&http, &base, token.as_deref(), tab_id).await.ok();
                last_qr_capture_ms = now_ms();
            }
        }

        let _ = eval_js(&http, &base, token.as_deref(), tab_id, ZERO_SEEN_INTERCEPTOR_JS).await;
        match eval_js(&http, &base, token.as_deref(), tab_id, DRAIN_AND_CHECK_AUTH_JS).await {
            Ok(raw_json) => {
                let parsed = serde_json::from_str::<DrainedPayload>(&raw_json).ok();
                if let Some(drained) = parsed {
                    match drained.stage.as_str() {
                        "phone_or_qr" => {
                            if now_ms() - last_qr_capture_ms > 12_000 || cached_screenshot.is_none() {
                                cached_screenshot =
                                    fetch_screenshot_data_url(&http, &base, token.as_deref(), tab_id)
                                        .await
                                        .ok();
                                last_qr_capture_ms = now_ms();
                            }
                            ctx.set_auth_state(ConnectorAuthState::AwaitingInput {
                                prompt_kind: AuthPromptKind::PhoneNumber,
                                instructions: format!(
                                    "{} is waiting for login: either scan the QR preview below, or click 'Switch to Phone Login' and submit your phone number (e.g. +98912...):",
                                    platform.display_name()
                                ),
                                qr_data_url: cached_screenshot.clone(),
                            })
                            .await;
                        }
                        "otp" => {
                            if now_ms() - last_qr_capture_ms > 12_000 {
                                cached_screenshot =
                                    fetch_screenshot_data_url(&http, &base, token.as_deref(), tab_id)
                                        .await
                                        .ok();
                                last_qr_capture_ms = now_ms();
                            }
                            ctx.set_auth_state(ConnectorAuthState::AwaitingInput {
                                prompt_kind: AuthPromptKind::OtpCode,
                                instructions: format!(
                                    "Enter the SMS / App verification code sent to you by {}:",
                                    platform.display_name()
                                ),
                                qr_data_url: cached_screenshot.clone(),
                            })
                            .await;
                        }
                        _ => {
                            let label = if drained.title.is_empty() {
                                format!("{} Connected (Zero-Seen Active)", platform.display_name())
                            } else {
                                format!("{} — {}", platform.display_name(), drained.title)
                            };
                            ctx.set_auth_state(ConnectorAuthState::Authenticated {
                                account_label: Some(label),
                            })
                            .await;
                        }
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
                warn!(
                    platform = %platform.display_name(),
                    error = %err,
                    "PinchTab evaluate error; re-checking tab"
                );
                if err.contains("403") {
                    ctx.set_auth_state(ConnectorAuthState::Error {
                        message: "PinchTab returned 403 Forbidden on /evaluate — ensure security.allowEvaluate=true is enabled on pinchtab.".into(),
                    })
                    .await;
                } else {
                    active_tab_id = None;
                }
                sleep(Duration::from_secs(5)).await;
                continue;
            }
        }

        sleep(Duration::from_secs(2)).await;
    }
}

fn with_auth(req: reqwest::RequestBuilder, token: Option<&str>) -> reqwest::RequestBuilder {
    match token {
        Some(t) if !t.is_empty() => req.header(header::AUTHORIZATION, format!("Bearer {t}")),
        _ => req,
    }
}

async fn ensure_pinchtab_tab(
    http: &Client,
    base: &str,
    token: Option<&str>,
    target_url: &str,
) -> Result<String, String> {
    // 1. Reuse existing tab if already open for this origin
    if let Ok(resp) = with_auth(http.get(format!("{base}/tabs")), token).send().await {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<serde_json::Value>().await {
                let list = v
                    .as_array()
                    .cloned()
                    .or_else(|| v.get("tabs").and_then(|t| t.as_array()).cloned())
                    .unwrap_or_default();
                let host_hint = target_url.trim_start_matches("https://").split('/').next().unwrap_or(target_url);
                for tab in list {
                    let u = tab.get("url").and_then(|x| x.as_str()).unwrap_or("");
                    if u.contains(host_hint) {
                        if let Some(id) = tab
                            .get("id")
                            .or_else(|| tab.get("tabId"))
                            .and_then(|x| x.as_str())
                        {
                            return Ok(id.to_string());
                        }
                    }
                }
            }
        }
    }

    // 2. Open new tab via POST /tabs, falling back to POST /navigate
    let create_resp = with_auth(
        http.post(format!("{base}/tabs")).json(&json!({ "url": target_url })),
        token,
    )
    .send()
    .await
    .map_err(|e| e.to_string())?;

    if create_resp.status().is_success() {
        let v: serde_json::Value = create_resp.json().await.map_err(|e| e.to_string())?;
        if let Some(id) = v
            .get("tabId")
            .or_else(|| v.get("id"))
            .and_then(|x| x.as_str())
        {
            return Ok(id.to_string());
        }
    }

    let nav_resp = with_auth(
        http.post(format!("{base}/navigate")).json(&json!({ "url": target_url })),
        token,
    )
    .send()
    .await
    .map_err(|e| e.to_string())?;

    if !nav_resp.status().is_success() {
        return Err(format!("HTTP {}", nav_resp.status()));
    }
    let v: serde_json::Value = nav_resp.json().await.map_err(|e| e.to_string())?;
    v.get("tabId")
        .or_else(|| v.get("id"))
        .and_then(|id| id.as_str())
        .map(String::from)
        .ok_or_else(|| "Missing tabId in PinchTab response".into())
}

async fn eval_js(
    http: &Client,
    base: &str,
    token: Option<&str>,
    tab_id: &str,
    script: &str,
) -> Result<String, String> {
    let resp = with_auth(
        http.post(format!("{base}/tabs/{tab_id}/evaluate"))
            .json(&json!({ "expression": script })),
        token,
    )
    .send()
    .await
    .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("evaluate HTTP {}", resp.status()));
    }
    let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    if let Some(s) = v
        .get("result")
        .or_else(|| v.get("value"))
        .and_then(|r| r.as_str())
    {
        Ok(s.to_string())
    } else {
        Ok(v.get("result")
            .or_else(|| v.get("value"))
            .cloned()
            .unwrap_or_default()
            .to_string())
    }
}

async fn fetch_screenshot_data_url(
    http: &Client,
    base: &str,
    token: Option<&str>,
    tab_id: &str,
) -> Result<String, String> {
    let resp = with_auth(http.get(format!("{base}/tabs/{tab_id}/screenshot")), token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("screenshot HTTP {}", resp.status()));
    }

    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if content_type.contains("image/") {
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        return Ok(format!("data:image/png;base64,{b64}"));
    }

    let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    let b64 = v
        .get("data")
        .or_else(|| v.get("screenshot"))
        .or_else(|| v.get("base64"))
        .and_then(|d| d.as_str())
        .ok_or_else(|| "No screenshot field".to_string())?;
    if b64.starts_with("data:image") {
        Ok(b64.to_string())
    } else {
        Ok(format!("data:image/png;base64,{b64}"))
    }
}

async fn fill_login_input_and_submit(
    http: &Client,
    base: &str,
    token: Option<&str>,
    tab_id: &str,
    value: &str,
) -> Result<(), String> {
    let escaped = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into());
    let js = format!(
        r#"(() => {{
            const inputs = Array.from(document.querySelectorAll('input:not([type="hidden"]), [contenteditable="true"]'))
              .filter(el => {{ const r = el.getBoundingClientRect(); return r.width > 20 && r.height > 12; }});
            // Prefer empty or phone/code input (skip country-code prefix box if 2 inputs exist)
            const el = inputs.length > 1 ? inputs[inputs.length - 1] : inputs[0];
            if (!el) return false;
            el.focus();
            if (el.isContentEditable) {{
              el.textContent = {escaped};
            }} else {{
              const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set;
              if (setter) setter.call(el, {escaped});
              else el.value = {escaped};
            }}
            el.dispatchEvent(new Event('input', {{ bubbles: true }}));
            el.dispatchEvent(new Event('change', {{ bubbles: true }}));
            el.dispatchEvent(new KeyboardEvent('keydown', {{ key: 'Enter', code: 'Enter', keyCode: 13, bubbles: true }}));

            const btn = Array.from(document.querySelectorAll('button, .btn-primary'))
              .find(b => /ادامه|تایید|ورود|بعدی|next|continue|submit|sign in/i.test(b.textContent || ''));
            if (btn) setTimeout(() => btn.click(), 150);
            return true;
        }})()"#
    );
    let _ = eval_js(http, base, token, tab_id, &js).await?;
    Ok(())
}
