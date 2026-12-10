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
/// Captures page-context notifications and reports the page as hidden. The
/// messenger controls read receipts and notifications emitted by its workers.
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

/// Auto-dismisses Bale's initial splash screen ("Got it" + "Login" buttons when no inputs exist yet),
/// inspects login stage across Eitaa Web, Bale Web, and X, and drains intercepted notifications.
const DRAIN_AND_CHECK_AUTH_JS: &str = concat!(r#"
(() => {
    "#, include_str!("bale_previews.js"), r#"
  const q = window.__notifigatorQueue || [];
  const items = q.splice(0, q.length);

  // Auto-advance Bale Web welcome splash ("Got it" + "Login") so the Phone input is immediately ready
  const visibleInputs = Array.from(document.querySelectorAll('input:not([type="hidden"]), [contenteditable="true"]'))
    .filter(el => {
      const r = el.getBoundingClientRect();
      return r.width > 20 && r.height > 12;
    });

  if (visibleInputs.length === 0) {
    const buttons = Array.from(document.querySelectorAll('button'));
    const gotIt = buttons.find(b => /^got it$|^متوجه شدم$/i.test((b.innerText || '').trim()));
    if (gotIt) gotIt.click();
    const loginSplash = buttons.find(b => /^login$|^ورود$/i.test((b.innerText || '').trim()));
    if (loginSplash) loginSplash.click();
  }

  const bodyText = (document.body && document.body.innerText) ? document.body.innerText : '';
  const hasQrCanvas = !!document.querySelector('canvas, .qr-canvas, .auth-image, svg[class*="qr"]');

  // Detect logged-in workspace (chat list / sidebar present)
  const bale = location.origin === 'https://web.bale.ai';
  const hasChatList = !!(
    document.querySelector('#folders-container, #column-left, .chatlist, [class*="ChatList"], [class*="chat-list"], [data-testid="AppTabBar_Notifications_Link"]')
  ) || (bale && (!!document.querySelector('[data-dialog-key] .dialog-item-content') ||
    (!!document.querySelector('[data-testid="dialog-tab"]') &&
     !!document.querySelector("use[*|href='#bi-Contacts']"))));

  const looksLikeOtp = /کد تایید|کد فعال|verification code|enter.*code|کد ارسال|کد پیامک/i.test(bodyText);
  const looksLikePhone = /شماره تلفن|شماره موبایل|mobile number|phone number|ورود با شماره|sign in|submit and continue/i.test(bodyText);

  let stage = 'authenticated';
  if (!hasChatList) {
    if (looksLikeOtp && (!bale || visibleInputs.length > 0)) {
      stage = 'otp';
    } else if (bale) {
      stage = visibleInputs.some(el => el.id === 'Mobile number' || el.type === 'tel') ? 'phone_or_qr' : 'unknown';
    } else if (looksLikePhone || hasQrCanvas || visibleInputs.length <= 3) {
      stage = 'phone_or_qr';
    }
  }

  if (bale && hasChatList) items.push(...collectBalePreviews(items));
  return JSON.stringify({ items, stage, title: document.title || '' });
})()
"#);

const CLICK_PHONE_LOGIN_BTN_JS: &str = r#"
(() => {
  const candidates = Array.from(document.querySelectorAll('button, a, div[role="button"], span'));
  const target = candidates.find(el => /شماره تلفن|شماره همراه|phone number|log in by phone|^login$|^ورود$/i.test((el.textContent || '').trim()));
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
                    sleep(Duration::from_secs(3)).await;
                    active_tab_id = Some(tab_id);
                }
                Err(err) => {
                    warn!(platform = %platform.display_name(), error = %err, "PinchTab not ready");
                    ctx.set_auth_state(ConnectorAuthState::Error {
                        message: format!(
                            "Waiting for PinchTab browser at {base} ({err}). Ensure COMPOSE_PROFILES=browser is enabled."
                        ),
                    })
                    .await;
                    sleep(Duration::from_secs(6)).await;
                    continue;
                }
            }
        }

        let Some(ref tab_id) = active_tab_id else {
            continue;
        };

        if platform == Platform::Bale {
            let origin = eval_js(&http, &base, token.as_deref(), tab_id, "location.origin").await;
            if origin.as_deref() != Ok("https://web.bale.ai") {
                ctx.set_auth_state(ConnectorAuthState::Error {
                    message: "Bale Web did not load. Check connectivity from the browser container.".into(),
                }).await;
                sleep(Duration::from_secs(6)).await;
                if origin.is_ok() {
                    // PinchTab lists the requested URL even when Chromium shows its
                    // network error page. Reattaching alone never retries navigation.
                    let _ = with_auth(
                        http.post(format!("{base}/tabs/{tab_id}/navigate"))
                            .json(&json!({ "url": target_url })),
                        token.as_deref(),
                    )
                    .timeout(Duration::from_secs(35))
                    .send()
                    .await;
                } else {
                    active_tab_id = None;
                }
                continue;
            }
        }

        // Process user actions from Nodes & Auth panel
        while let Some(cmd) = ctx.try_recv_auth_submission().await {
            let trimmed = cmd.trim();
            if trimmed == "__SWITCH_TO_PHONE__" {
                let _ = eval_js(&http, &base, token.as_deref(), tab_id, CLICK_PHONE_LOGIN_BTN_JS).await;
                sleep(Duration::from_millis(1500)).await;
                cached_screenshot = fetch_screenshot_data_url(&http, &base, token.as_deref(), tab_id).await.ok();
                last_qr_capture_ms = now_ms();
            } else if trimmed == "__REFRESH_SCREEN__" {
                cached_screenshot = fetch_screenshot_data_url(&http, &base, token.as_deref(), tab_id).await.ok();
                last_qr_capture_ms = now_ms();
            } else if !trimmed.is_empty() {
                if let Err(message) = fill_login_input_and_submit(&http, &base, token.as_deref(), tab_id, trimmed, &platform).await {
                    ctx.set_auth_state(ConnectorAuthState::Error { message }).await;
                    continue;
                }
                sleep(Duration::from_millis(2000)).await;
                cached_screenshot = fetch_screenshot_data_url(&http, &base, token.as_deref(), tab_id).await.ok();
                last_qr_capture_ms = now_ms();
            }
        }

        let _ = eval_js(&http, &base, token.as_deref(), tab_id, ZERO_SEEN_INTERCEPTOR_JS).await;
        match eval_js(&http, &base, token.as_deref(), tab_id, DRAIN_AND_CHECK_AUTH_JS).await {
            Ok(raw_json) => {
                if let Ok(drained) = serde_json::from_str::<DrainedPayload>(&raw_json) {
                    match drained.stage.as_str() {
                        "phone_or_qr" => {
                            if now_ms() - last_qr_capture_ms > 10_000 || cached_screenshot.is_none() {
                                cached_screenshot =
                                    fetch_screenshot_data_url(&http, &base, token.as_deref(), tab_id)
                                        .await
                                        .ok();
                                last_qr_capture_ms = now_ms();
                            }
                            ctx.set_auth_state(ConnectorAuthState::AwaitingInput {
                                prompt_kind: AuthPromptKind::PhoneNumber,
                                instructions: format!(
                                    "{} login: enter your phone number (e.g. +989123456789) and click Submit, or scan the QR preview if shown:",
                                    platform.display_name()
                                ),
                                qr_data_url: cached_screenshot.clone(),
                            })
                            .await;
                        }
                        "otp" => {
                            if now_ms() - last_qr_capture_ms > 10_000 {
                                cached_screenshot =
                                    fetch_screenshot_data_url(&http, &base, token.as_deref(), tab_id)
                                        .await
                                        .ok();
                                last_qr_capture_ms = now_ms();
                            }
                            ctx.set_auth_state(ConnectorAuthState::AwaitingInput {
                                prompt_kind: AuthPromptKind::OtpCode,
                                instructions: format!(
                                    "Enter the verification code (OTP) sent to your {} app or SMS:",
                                    platform.display_name()
                                ),
                                qr_data_url: cached_screenshot.clone(),
                            })
                            .await;
                        }
                        "authenticated" => {
                            let label = if drained.title.is_empty() {
                                format!("{} Connected", platform.display_name())
                            } else {
                                format!("{} — {}", platform.display_name(), drained.title)
                            };
                            ctx.set_auth_state(ConnectorAuthState::Authenticated {
                                account_label: Some(label),
                            })
                            .await;
                        }
                        _ => {
                            ctx.set_auth_state(ConnectorAuthState::Error {
                                message: format!("{} screen not recognized", platform.display_name()),
                            }).await;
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
                    "PinchTab evaluate error; re-attaching tab"
                );
                active_tab_id = None;
                sleep(Duration::from_secs(4)).await;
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
                    .get("tabs")
                    .and_then(|t| t.as_array())
                    .cloned()
                    .or_else(|| v.as_array().cloned())
                    .unwrap_or_default();
                let host_hint = target_url
                    .trim_start_matches("https://")
                    .split('/')
                    .next()
                    .unwrap_or(target_url);
                for tab in list {
                    let u = tab.get("url").and_then(|x| x.as_str()).unwrap_or("");
                    if reqwest::Url::parse(u).ok().is_some_and(|url| {
                        url.scheme() == "https" && url.host_str() == Some(host_hint)
                            && url.port().is_none()
                    }) {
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

    // 2. Open dedicated new tab via verified PinchTab `POST /navigate` (`newTab: true`)
    let nav_resp = with_auth(
        http.post(format!("{base}/navigate"))
            .json(&json!({ "url": target_url, "newTab": true })),
        token,
    )
    .send()
    .await
    .map_err(|e| e.to_string())?;

    if !nav_resp.status().is_success() {
        let status = nav_resp.status();
        let body = nav_resp.text().await.unwrap_or_default();
        return Err(format!("navigate HTTP {status}: {body}"));
    }
    let v: serde_json::Value = nav_resp.json().await.map_err(|e| e.to_string())?;
    v.get("tabId")
        .or_else(|| v.get("id"))
        .and_then(|id| id.as_str())
        .map(String::from)
        .ok_or_else(|| "Missing tabId in PinchTab /navigate response".into())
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

/// Captures tab screenshot via verified PinchTab `GET /screenshot?tabId=...&raw=false&scale=0.75`
async fn fetch_screenshot_data_url(
    http: &Client,
    base: &str,
    token: Option<&str>,
    tab_id: &str,
) -> Result<String, String> {
    let resp = with_auth(
        http.get(format!("{base}/screenshot?tabId={tab_id}&raw=false&scale=0.75")),
        token,
    )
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
        let mime = if content_type.contains("png") {
            "image/png"
        } else {
            "image/jpeg"
        };
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        return Ok(format!("data:{mime};base64,{b64}"));
    }

    let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    let b64 = v
        .get("base64")
        .or_else(|| v.get("data"))
        .or_else(|| v.get("screenshot"))
        .and_then(|d| d.as_str())
        .ok_or_else(|| "No base64 screenshot field".to_string())?;
    if b64.starts_with("data:image") {
        Ok(b64.to_string())
    } else if b64.starts_with("/9j/") {
        Ok(format!("data:image/jpeg;base64,{b64}"))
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
    platform: &Platform,
) -> Result<(), String> {
    let escaped = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into());
    let bale = platform == &Platform::Bale;
    let js = format!(
        r#"(() => {{
            let rawVal = {escaped}.trim();
            if ({bale} && location.origin !== 'https://web.bale.ai') return false;
            // Bale Web explicitly uses id="Mobile number" alongside id="Country" ("Iran") and expects 10 digits ("9123456789")
            const baleMobile = document.getElementById('Mobile number');
            if (baleMobile && (!{bale} || /^\+?[\d\s]+$/.test(rawVal))) {{
              let normalized = rawVal.replace(/\s+/g, '');
              if (normalized.startsWith('+98')) normalized = normalized.slice(3);
              else if (normalized.startsWith('0098')) normalized = normalized.slice(4);
              else if (normalized.startsWith('09') && normalized.length === 11) normalized = normalized.slice(1);

              baleMobile.focus();
              const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set;
              if (setter) setter.call(baleMobile, normalized);
              else baleMobile.value = normalized;
              baleMobile.dispatchEvent(new Event('input', {{ bubbles: true }}));
              baleMobile.dispatchEvent(new Event('change', {{ bubbles: true }}));

              const submitBtn = Array.from(document.querySelectorAll('button'))
                .find(b => /submit|continue|ادامه|تایید|ورود/i.test(b.innerText || ''));
              if (submitBtn) setTimeout(() => submitBtn.click(), 200);
              return true;
            }}

            // Generic / Eitaa Web (Telegram WebK) & OTP inputs (may be multi-box OTP or single input/contenteditable)
            const inputs = Array.from(document.querySelectorAll('input:not([type="hidden"]):not(#Country), [contenteditable="true"]'))
              .filter(el => {{ const r = el.getBoundingClientRect(); return r.width > 16 && r.height > 12; }});

            // Handle multi-digit split OTP boxes (e.g. 5 or 6 separate 1-char inputs on Bale OTP screen)
            if (inputs.length >= 4 && inputs.every(i => i.maxLength === 1) && /^\d+$/.test(rawVal)) {{
              const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set;
              rawVal.split('').forEach((ch, idx) => {{
                const box = inputs[idx];
                if (!box) return;
                box.focus();
                if (setter) setter.call(box, ch);
                else box.value = ch;
                box.dispatchEvent(new Event('input', {{ bubbles: true }}));
                box.dispatchEvent(new Event('change', {{ bubbles: true }}));
              }});
              return true;
            }}

            if ({bale} && !(inputs.length === 1 && inputs[0].autocomplete === 'one-time-code' && /^\d+$/.test(rawVal))) return false;
            const el = inputs.length > 1 ? inputs[inputs.length - 1] : inputs[0];
            if (!el) return false;
            el.focus();
            if (el.isContentEditable) {{
              el.textContent = rawVal;
            }} else {{
              const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set;
              if (setter) setter.call(el, rawVal);
              else el.value = rawVal;
            }}
            el.dispatchEvent(new Event('input', {{ bubbles: true }}));
            el.dispatchEvent(new Event('change', {{ bubbles: true }}));
            el.dispatchEvent(new KeyboardEvent('keydown', {{ key: 'Enter', code: 'Enter', keyCode: 13, bubbles: true }}));

            const btn = Array.from(document.querySelectorAll('button, .btn-primary'))
              .find(b => /ادامه|تایید|ورود|بعدی|next|continue|submit|sign in/i.test(b.textContent || ''));
            if (btn) setTimeout(() => btn.click(), 200);
            return true;
        }})()"#
    );
    match eval_js(http, base, token, tab_id, &js).await?.as_str() {
        "true" => Ok(()),
        _ => Err("Could not identify the requested login field".into()),
    }
}
