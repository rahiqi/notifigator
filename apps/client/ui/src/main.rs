use leptos::prelude::*;
use notifigator_core::{
    detect_text_dir, ClientToHubMessage, ConnectorAuthState, ConnectorStatus, HubToClientMessage,
    NodeInfo, NotificationEvent, Platform, Priority, UserAction,
};
use uuid::Uuid;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{CloseEvent, MessageEvent, WebSocket};

#[wasm_bindgen(inline_js = r#"
export function is_tauri_env() {
  return typeof window !== 'undefined' && !!window.__TAURI_INTERNALS__;
}

const messageDateTime = new Intl.DateTimeFormat(undefined, {dateStyle: 'medium', timeStyle: 'short'});
export function format_message_time(milliseconds) {
  return messageDateTime.format(milliseconds);
}

export function client_endpoint(input) {
  const text = input.trim();
  if (!text) throw new Error("Enter the hub hostname or its WebSocket URL.");
  let url;
  try { url = new URL(text.includes('://') ? text : 'wss://' + text); }
  catch { throw new Error("Invalid hub address. Enter a hostname or a full WebSocket URL."); }
  if (url.protocol === 'https:') url.protocol = 'wss:';
  if (url.protocol === 'http:') url.protocol = 'ws:';
  if (!['ws:', 'wss:'].includes(url.protocol) || url.username || url.password || url.search || url.hash)
    throw new Error("Use a WebSocket URL without credentials, a query, or a fragment.");
  if (url.pathname === '/') url.pathname = '/ws/client';
  return url.href;
}

export async function tauri_check_notif_permission() {
  if (!is_tauri_env()) return false;
  try {
    const res = await window.__TAURI_INTERNALS__.invoke('plugin:android-notif|checkPermission', {});
    return !!(res && res.granted);
  } catch (_) {
    return false;
  }
}

export async function tauri_request_notif_permission() {
  if (!is_tauri_env()) return;
  try {
    await window.__TAURI_INTERNALS__.invoke('plugin:android-notif|requestPermission', {});
  } catch (_) {}
}

export async function tauri_configure_bg_sync(clientWsUrl, clusterSecret) {
  if (!is_tauri_env()) return false;
  try {
    const hubNodeWsUrl = clientWsUrl.replace(/\/ws\/client\/?$/, '/ws/node');
    const hubHttpUrl = clientWsUrl
      .replace(/^wss:/, 'https:')
      .replace(/^ws:/, 'http:')
      .replace(/\/ws\/client\/?$/, '');
    await window.__TAURI_INTERNALS__.invoke('plugin:android-notif|configureBackgroundSync', {
      hubHttpUrl,
      hubNodeWsUrl,
      clusterSecret,
      nodeId: 'android-phone'
    });
    return true;
  } catch (_) {
    return false;
  }
}

export async function tauri_get_debug_status() {
  if (!is_tauri_env()) return "";
  try {
    const res = await window.__TAURI_INTERNALS__.invoke('plugin:android-notif|getDebugStatus', {});
    return JSON.stringify(res || {});
  } catch (err) {
    return JSON.stringify({ error: String(err) });
  }
}

export async function tauri_open_original_notif(nativeRef) {
  if (!is_tauri_env() || !nativeRef) return false;
  try {
    const res = await window.__TAURI_INTERNALS__.invoke('plugin:android-notif|openOriginalNotification', {
      nativeRef
    });
    return !!(res && res.opened);
  } catch (_) {
    return false;
  }
}
"#)]
extern "C" {
    fn format_message_time(milliseconds: f64) -> String;
    #[wasm_bindgen(catch)]
    fn client_endpoint(input: &str) -> Result<String, JsValue>;
    fn is_tauri_env() -> bool;
    async fn tauri_request_notif_permission() -> JsValue;
    async fn tauri_configure_bg_sync(client_ws_url: &str, cluster_secret: &str) -> JsValue;
    async fn tauri_get_debug_status() -> JsValue;
    async fn tauri_open_original_notif(native_ref: &str) -> JsValue;
}

fn main() {
    console_error_panic_hook::set_once();
    mount_to_body(App);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewTab {
    Unread,
    AllInbox,
    Archived,
    Nodes,
    Settings,
}

fn load_storage(key: &str, fallback: &str) -> String {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(key).ok().flatten())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

fn save_storage(key: &str, value: &str) {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.set_item(key, value);
    }
}

fn default_ws_url() -> String {
    if is_tauri_env() {
        return String::new();
    }
    if let Some(loc) = web_sys::window().map(|w| w.location()) {
        if let (Ok(proto), Ok(host)) = (loc.protocol(), loc.host()) {
            if (proto == "http:" || proto == "https:") && !host.is_empty() && !host.contains("1420")
            {
                let ws_scheme = if proto == "https:" { "wss" } else { "ws" };
                return format!("{ws_scheme}://{host}/ws/client");
            }
        }
    }
    "ws://127.0.0.1:8080/ws/client".to_string()
}

fn extract_first_url(lines: &[String]) -> Option<String> {
    for line in lines {
        for word in line.split_whitespace() {
            let trimmed =
                word.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | '.' | '"' | '\''));
            if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn platform_badge_classes(platform: &Platform) -> &'static str {
    match platform {
        Platform::Telegram => "bg-sky-500/15 text-sky-300 border-sky-500/30",
        Platform::WhatsApp => "bg-emerald-500/15 text-emerald-300 border-emerald-500/30",
        Platform::Eitaa => "bg-amber-500/15 text-amber-300 border-amber-500/30",
        Platform::Bale => "bg-teal-500/15 text-teal-300 border-teal-500/30",
        Platform::Gmail => "bg-rose-500/15 text-rose-300 border-rose-500/30",
        Platform::X => "bg-slate-500/20 text-slate-200 border-slate-400/30",
        Platform::Sms => "bg-violet-500/15 text-violet-300 border-violet-500/30",
        Platform::PhoneCall => "bg-fuchsia-500/15 text-fuchsia-300 border-fuchsia-500/30",
        Platform::Custom(_) => "bg-indigo-500/15 text-indigo-300 border-indigo-500/30",
    }
}

#[component]
fn App() -> impl IntoView {
    let (hub_url, set_hub_url) = signal(load_storage("notifigator_hub_url", &default_ws_url()));
    let (secret, set_secret) = signal(load_storage("notifigator_secret", "dev-cluster-secret"));
    let (connected, set_connected) = signal(false);
    let (connection_error, set_connection_error) = signal::<Option<String>>(None);
    let (progress, set_progress) = signal::<Option<&'static str>>(None);
    let address_input = NodeRef::<leptos::html::Input>::new();
    let secret_input = NodeRef::<leptos::html::Input>::new();
    let (toast, set_toast) = signal::<Option<(bool, String)>>(None);
    let (android_diag, set_android_diag) = signal::<Option<String>>(None);

    let (notifications, set_notifications) = signal::<Vec<NotificationEvent>>(Vec::new());
    let (nodes, set_nodes) = signal::<Vec<NodeInfo>>(Vec::new());
    let (active_tab, set_active_tab) = signal(ViewTab::Unread);
    let (platform_filter, set_platform_filter) = signal::<Option<String>>(None);
    let (search_query, set_search_query) = signal(String::new());

    let ws_handle: StoredValue<Option<WebSocket>, LocalStorage> = StoredValue::new_local(None);

    // `Callback` in Leptos 0.7 is `Copy + Send + Sync + 'static`
    let send_msg = Callback::new(move |msg: ClientToHubMessage| {
        ws_handle.with_value(|opt_ws| {
            if let Some(ws) = opt_ws {
                if ws.ready_state() == WebSocket::OPEN {
                    if let Ok(txt) = serde_json::to_string(&msg) {
                        let _ = ws.send_with_str(&txt);
                    }
                }
            }
        });
    });

    let connect_ws = Callback::new(move |_: ()| {
        ws_handle.with_value(|opt| {
            if let Some(old) = opt {
                old.set_onopen(None);
                old.set_onmessage(None);
                old.set_onerror(None);
                old.set_onclose(None);
                let _ = old.close();
            }
        });

        ws_handle.set_value(None);
        set_connected.set(false);
        set_progress.set(None);
        set_connection_error.set(None);
        let url = match client_endpoint(&hub_url.get_untracked()) {
            Ok(url) => url,
            Err(error) => {
                set_connection_error.set(Some(js_sys::Error::from(error).message().into()));
                return;
            }
        };
        set_hub_url.set(url.clone());
        let sec = secret.get_untracked();
        let hint = if let Some(host_path) = url.strip_prefix("ws://") {
            format!("For an HTTPS hub, use wss://{host_path}.")
        } else {
            "Check the phone’s network, the hub’s TLS certificate, and the WebSocket route.".into()
        };
        let ws = match WebSocket::new(&url) {
            Ok(ws) => ws,
            Err(error) => {
                let reason = js_sys::Reflect::get(&error, &JsValue::from_str("message"))
                    .ok().and_then(|v| v.as_string()).unwrap_or_else(|| "Connection blocked".into());
                set_connection_error.set(Some(format!("{url} — {reason}. {hint}")));
                return;
            }
        };

        set_progress.set(Some("Connecting to hub…"));
        let on_open = Closure::<dyn FnMut()>::new(move || {
            set_progress.set(Some("Waiting for hub sign-in…"));
            send_msg.run(ClientToHubMessage::Authenticate {
                client_name: "notifigator-leptos-client".into(),
                cluster_secret: sec.clone(),
            });
        });
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        on_open.forget();

        let on_msg = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
            let Some(txt) = e.data().as_string() else {
                return;
            };
            let Ok(parsed) = serde_json::from_str::<HubToClientMessage>(&txt) else {
                if progress.get_untracked().is_some() {
                    set_progress.set(None);
                    set_connection_error.set(Some("The hub replied with an unreadable message. Check the hub and client versions.".into()));
                }
                return;
            };
            match parsed {
                HubToClientMessage::Snapshot {
                    notifications: list,
                    nodes: node_list,
                } => {
                    set_connected.set(true);
                    set_progress.set(None);
                    set_connection_error.set(None);
                    set_notifications.set(list);
                    set_nodes.set(node_list);
                }
                HubToClientMessage::NotificationUpserted { event } => {
                    set_notifications.update(|list| {
                        if let Some(existing) = list.iter_mut().find(|n| n.id == event.id) {
                            *existing = event;
                        } else {
                            list.insert(0, event);
                        }
                    });
                }
                HubToClientMessage::NotificationStateChanged {
                    event_id,
                    unread,
                    archived,
                    summary_markdown,
                } => {
                    set_notifications.update(|list| {
                        if let Some(item) = list.iter_mut().find(|n| n.id == event_id) {
                            item.unread = unread;
                            item.archived = archived;
                            if summary_markdown.is_some() {
                                item.summary_markdown = summary_markdown;
                            }
                        }
                    });
                }
                HubToClientMessage::NodeUpdated { node } => {
                    set_nodes.update(|list| {
                        if let Some(existing) =
                            list.iter_mut().find(|n| n.node_id == node.node_id)
                        {
                            *existing = node;
                        } else {
                            list.push(node);
                        }
                    });
                }
                HubToClientMessage::ActionResult {
                    success, message, ..
                } => {
                    if !success && message.contains("Authentication failed") {
                        set_progress.set(None);
                        set_connected.set(false);
                        set_connection_error.set(Some(message.clone()));
                        set_active_tab.set(ViewTab::Settings);
                    }
                    set_toast.set(Some((success, message)));
                }
            }
        });
        ws.set_onmessage(Some(on_msg.as_ref().unchecked_ref()));
        on_msg.forget();

        let failure = format!("Could not connect to {url}. {hint}");
        let generic_failure = failure.clone();
        let on_error = Closure::<dyn FnMut()>::new(move || {
            set_progress.set(None);
            if connection_error.get_untracked().is_none() {
                set_connection_error.set(Some(generic_failure.clone()));
            }
        });
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        on_error.forget();

        let url_for_timeout = url.clone();
        let on_close = Closure::<dyn FnMut(CloseEvent)>::new(move |event: CloseEvent| {
            set_progress.set(None);
            let established = connected.get_untracked();
            set_connected.set(false);
            if connection_error.get_untracked().as_ref().is_some_and(|msg| msg != &failure) {
                return;
            }
            let reason = event.reason();
            let detail = if reason.is_empty() { hint.clone() } else { reason };
            let stage = if established { "Lost connection to" } else { "Could not connect to" };
            set_connection_error.set(Some(format!("{stage} {url} (WebSocket {}). {detail}", event.code())));
        });
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        on_close.forget();

        ws_handle.set_value(Some(ws.clone()));
        set_timeout(move || {
            if !ws_handle.with_value(|active| active.as_ref() == Some(&ws))
                || progress.get_untracked().is_none() {
                return;
            }
            let message = if ws.ready_state() == WebSocket::OPEN {
                "The socket opened, but the hub did not confirm sign-in within 20 seconds."
            } else {
                "The phone could not open the WebSocket within 20 seconds."
            };
            set_progress.set(None);
            set_connection_error.set(Some(format!("{message} Endpoint: {url_for_timeout}")));
            let _ = ws.close();
        }, std::time::Duration::from_secs(20));
    });

    Effect::new(move |_| {
        connect_ws.run(());
    });

    let unread_total = Memo::new(move |_| {
        notifications
            .get()
            .iter()
            .filter(|n| n.unread && !n.archived)
            .count()
    });

    let awaiting_auth_count = Memo::new(move |_| {
        nodes
            .get()
            .iter()
            .flat_map(|n| n.connectors.iter())
            .filter(|c| matches!(c.auth, ConnectorAuthState::AwaitingInput { .. }))
            .count()
    });

    let filtered_notifications = Memo::new(move |_| {
        let tab = active_tab.get();
        let pf = platform_filter.get();
        let q = search_query.get().trim().to_lowercase();

        notifications
            .get()
            .into_iter()
            .filter(|n| match tab {
                ViewTab::Unread => n.unread && !n.archived,
                ViewTab::AllInbox => !n.archived,
                ViewTab::Archived => n.archived,
                _ => false,
            })
            .filter(|n| match &pf {
                Some(slug) => n.platform.slug() == slug,
                None => true,
            })
            .filter(|n| {
                if q.is_empty() {
                    return true;
                }
                n.sender_name.to_lowercase().contains(&q)
                    || n.thread_title
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&q)
                    || n.preview_lines
                        .iter()
                        .any(|l| l.to_lowercase().contains(&q))
            })
            .collect::<Vec<_>>()
    });

    let filter_platforms = vec![
        ("telegram", "Telegram"),
        ("whatsapp", "WhatsApp"),
        ("eitaa", "Eitaa"),
        ("bale", "Bale"),
        ("x", "X"),
        ("gmail", "Gmail"),
        ("sms", "SMS"),
    ];

    view! {
        <div class="min-h-screen flex flex-col max-w-5xl mx-auto px-3 sm:px-6 py-4 gap-4">
            // Header Bar
            <header class="flex flex-wrap items-center justify-between gap-3 bg-slate-900/80 border border-slate-800 rounded-2xl px-4 py-3 backdrop-blur">
                <div class="flex items-center gap-3">
                    <div class="w-9 h-9 rounded-xl bg-indigo-600 flex items-center justify-center font-bold text-white shadow-lg shadow-indigo-600/30">
                        "N"
                    </div>
                    <div>
                        <div class="flex items-center gap-2">
                            <h1 class="font-bold text-base sm:text-lg tracking-tight">"Notifigator"</h1>
                            <span class="text-xs px-2 py-0.5 rounded-full bg-indigo-500/20 text-indigo-300 font-medium">
                                {move || format!("{} unread", unread_total.get())}
                            </span>
                        </div>
                        <p class="text-xs text-slate-400">"Zero-Seen Unified Notification & Action Hub"</p>
                    </div>
                </div>

                <div class="flex items-center gap-2">
                    <button
                        class="flex items-center gap-1.5 text-xs px-3 py-1.5 rounded-lg border border-slate-700 bg-slate-800/70 hover:bg-slate-800 transition"
                        on:click=move |_| connect_ws.run(())
                    >
                        <span class=move || {
                            if connected.get() {
                                "w-2 h-2 rounded-full bg-emerald-400 animate-pulse"
                            } else {
                                "w-2 h-2 rounded-full bg-rose-500"
                            }
                        }></span>
                        {move || progress.get().unwrap_or(if connected.get() { "Hub Connected" } else { "Disconnected (Retry)" })}
                    </button>
                </div>
            </header>

            {move || connection_error.get().map(|message| view! {
                <div role="alert" class="px-4 py-2.5 rounded-xl border border-rose-700/50 bg-rose-950/60 text-xs text-rose-200 break-words">
                    {message}
                    <button class="ml-2 underline" on:click=move |_| set_active_tab.set(ViewTab::Settings)>"Connection settings"</button>
                </div>
            })}

            // Optional Action Toast
            {move || toast.get().map(|(ok, msg)| view! {
                <div class=format!(
                    "flex items-center justify-between px-4 py-2.5 rounded-xl border text-xs font-medium {}",
                    if ok { "bg-emerald-950/60 border-emerald-700/50 text-emerald-200" }
                    else { "bg-rose-950/60 border-rose-700/50 text-rose-200" }
                )>
                    <span>{msg}</span>
                    <button class="text-slate-400 hover:text-white ml-4" on:click=move |_| set_toast.set(None)>"Dismiss"</button>
                </div>
            })}

            // Navigation Tabs
            <nav class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex items-center gap-1 bg-slate-900 border border-slate-800 p-1 rounded-xl">
                    <TabButton label="Unread" active=move || active_tab.get() == ViewTab::Unread on_click=move || set_active_tab.set(ViewTab::Unread) />
                    <TabButton label="All Inbox" active=move || active_tab.get() == ViewTab::AllInbox on_click=move || set_active_tab.set(ViewTab::AllInbox) />
                    <TabButton label="Archived" active=move || active_tab.get() == ViewTab::Archived on_click=move || set_active_tab.set(ViewTab::Archived) />
                    <button
                        class=move || format!(
                            "px-3 py-1.5 rounded-lg text-xs font-medium transition flex items-center gap-1.5 {}",
                            if active_tab.get() == ViewTab::Nodes { "bg-indigo-600 text-white" } else { "text-slate-400 hover:text-slate-200" }
                        )
                        on:click=move |_| set_active_tab.set(ViewTab::Nodes)
                    >
                        <span>"Nodes & Auth"</span>
                        {move || {
                            let c = awaiting_auth_count.get();
                            (c > 0).then(|| view! {
                                <span class="px-1.5 py-0.2 rounded-full bg-amber-500 text-slate-950 font-bold text-[10px]">{c}</span>
                            })
                        }}
                    </button>
                    <TabButton label="Connection" active=move || active_tab.get() == ViewTab::Settings on_click=move || set_active_tab.set(ViewTab::Settings) />
                </div>

                {move || matches!(active_tab.get(), ViewTab::Unread | ViewTab::AllInbox).then(|| view! {
                    <div class="flex items-center gap-2">
                        <input
                            type="text"
                            placeholder="Search sender or text..."
                            class="bg-slate-900 border border-slate-800 rounded-xl px-3 py-1.5 text-xs text-slate-200 placeholder-slate-500 focus:outline-none focus:border-indigo-500"
                            prop:value=move || search_query.get()
                            on:input=move |ev| set_search_query.set(event_target_value(&ev))
                        />
                        <button
                            class="text-xs px-3 py-1.5 rounded-xl bg-slate-800 hover:bg-slate-700 text-slate-300 transition"
                            on:click=move |_| {
                                let pf = platform_filter.get().map(|s| Platform::from_slug(&s));
                                send_msg.run(ClientToHubMessage::MarkAllRead { platform: pf });
                            }
                        >
                            "Mark All Read"
                        </button>
                    </div>
                })}
            </nav>

            // Platform Filter Bar
            {move || matches!(active_tab.get(), ViewTab::Unread | ViewTab::AllInbox | ViewTab::Archived).then(|| {
                let pills = filter_platforms.clone();
                view! {
                    <div class="flex items-center gap-1.5 overflow-x-auto pb-1">
                        <button
                            class=move || format!(
                                "px-3 py-1 rounded-full text-xs font-medium border transition shrink-0 {}",
                                if platform_filter.get().is_none() {
                                    "bg-slate-100 text-slate-900 border-slate-100"
                                } else {
                                    "bg-slate-900/60 text-slate-400 border-slate-800 hover:border-slate-700"
                                }
                            )
                            on:click=move |_| set_platform_filter.set(None)
                        >
                            "All Platforms"
                        </button>
                        {pills.into_iter().map(|(slug, label)| {
                            let s_owned = slug.to_string();
                            let s_cmp = slug.to_string();
                            let s_count = slug.to_string();
                            view! {
                                <button
                                    class=move || format!(
                                        "px-3 py-1 rounded-full text-xs font-medium border transition shrink-0 flex items-center gap-1.5 {}",
                                        if platform_filter.get().as_deref() == Some(s_cmp.as_str()) {
                                            "bg-indigo-600 text-white border-indigo-500"
                                        } else {
                                            "bg-slate-900/60 text-slate-400 border-slate-800 hover:border-slate-700"
                                        }
                                    )
                                    on:click=move |_| set_platform_filter.set(Some(s_owned.clone()))
                                >
                                    <span>{label}</span>
                                    <span class="text-[10px] opacity-75">
                                        {move || notifications.get().iter().filter(|n| n.unread && !n.archived && n.platform.slug() == s_count).count()}
                                    </span>
                                </button>
                            }
                        }).collect_view()}
                    </div>
                }
            })}

            // Main Content Area
            <main class="flex-1 flex flex-col gap-3">
                {move || match active_tab.get() {
                    ViewTab::Unread | ViewTab::AllInbox | ViewTab::Archived => {
                        let list = filtered_notifications.get();
                        if list.is_empty() {
                            view! {
                                <div class="border border-dashed border-slate-800 rounded-2xl p-12 text-center text-slate-500 text-sm">
                                    "Inbox zero for this filter — no unread notifications waiting."
                                </div>
                            }.into_any()
                        } else {
                            view! {
                                <div class="flex flex-col gap-2.5">
                                    {list.into_iter().map(|ev| view! {
                                        <NotificationCard event=ev send_msg=send_msg />
                                    }).collect_view()}
                                </div>
                            }.into_any()
                        }
                    }
                    ViewTab::Nodes => {
                        let node_list = nodes.get();
                        let is_conn = connected.get();
                        let open_settings = Callback::new(move |_: ()| set_active_tab.set(ViewTab::Settings));
                        view! {
                            <NodesPanel
                                nodes=node_list
                                is_connected=is_conn
                                open_settings=open_settings
                                send_msg=send_msg
                            />
                        }.into_any()
                    }
                    ViewTab::Settings => view! {
                        <div class="flex flex-col gap-4 max-w-xl">
                            <form class="bg-slate-900/80 border border-slate-800 rounded-2xl p-5 flex flex-col gap-4"
                                on:submit=move |event| {
                                    event.prevent_default();
                                    let (Some(address), Some(password)) = (address_input.get(), secret_input.get()) else { return };
                                    set_hub_url.set(address.value());
                                    let s = password.value();
                                    set_secret.set(s.clone());
                                    connect_ws.run(());
                                    if let Ok(u) = client_endpoint(&address.value()) {
                                        address.set_value(&u);
                                        save_storage("notifigator_hub_url", &u);
                                        save_storage("notifigator_secret", &s);
                                        wasm_bindgen_futures::spawn_local(async move {
                                            let _ = tauri_configure_bg_sync(&u, &s).await;
                                        });
                                    }
                                }>
                                <h2 class="font-semibold text-sm text-slate-200">"Master Hub Connection"</h2>
                                <label class="flex flex-col gap-1 text-xs text-slate-400">
                                    "Hub hostname or WebSocket URL"
                                    <input
                                        type="text" inputmode="url" autocapitalize="none" spellcheck="false"
                                        node_ref=address_input
                                        class="bg-slate-950 border border-slate-800 rounded-xl px-3 py-2 text-slate-100 text-sm"
                                        prop:value=hub_url.get_untracked()
                                        on:input=move |e| set_hub_url.set(event_target_value(&e))
                                    />
                                </label>
                                <label class="flex flex-col gap-1 text-xs text-slate-400">
                                    "Cluster Secret"
                                    <input
                                        type="password"
                                        node_ref=secret_input
                                        class="bg-slate-950 border border-slate-800 rounded-xl px-3 py-2 text-slate-100 text-sm"
                                        prop:value=secret.get_untracked()
                                        on:input=move |e| set_secret.set(event_target_value(&e))
                                    />
                                </label>
                                <button
                                    class="self-start px-4 py-2 rounded-xl bg-indigo-600 hover:bg-indigo-500 text-white text-xs font-semibold transition"
                                    type="submit"
                                >
                                    "Save & Reconnect"
                                </button>
                                <p role="status" class="text-xs text-slate-300 break-words">{move || {
                                    connection_error.get().unwrap_or_else(|| progress.get()
                                        .unwrap_or(if connected.get() { "Hub Connected" } else { "Disconnected" }).into())
                                }}</p>
                            </form>

                            {is_tauri_env().then(|| view! {
                                <div class="bg-slate-900/80 border border-slate-800 rounded-2xl p-5 flex flex-col gap-3">
                                    <h2 class="font-semibold text-sm text-slate-200">"Android Background Collector"</h2>
                                    <p class="text-xs text-slate-400">
                                        "On Android, grant Notification Access once so Notifigator silently captures WhatsApp, SMS, and missed calls in the background and executes Quick Replies."
                                    </p>
                                    <div class="flex flex-wrap items-center gap-2">
                                        <button
                                            class="px-3.5 py-2 rounded-xl bg-amber-500 hover:bg-amber-400 text-slate-950 text-xs font-semibold transition"
                                            on:click=move |_| {
                                                wasm_bindgen_futures::spawn_local(async move {
                                                    let _ = tauri_request_notif_permission().await;
                                                });
                                            }
                                        >
                                            "Grant Android Notification Access"
                                        </button>
                                        <button
                                            class="px-3.5 py-2 rounded-xl bg-slate-800 hover:bg-slate-700 text-slate-200 text-xs font-medium transition"
                                            on:click=move |_| {
                                                let u = hub_url.get_untracked();
                                                let s = secret.get_untracked();
                                                wasm_bindgen_futures::spawn_local(async move {
                                                    if let Ok(ep) = client_endpoint(&u) {
                                                        let _ = tauri_configure_bg_sync(&ep, &s).await;
                                                    }
                                                    let raw = tauri_get_debug_status().await.as_string().unwrap_or_default();
                                                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                                                        let perm = v.get("permissionGranted").and_then(|x| x.as_bool()).unwrap_or(false);
                                                        let svc = v.get("serviceRunning").and_then(|x| x.as_bool()).unwrap_or(false);
                                                        let ws = v.get("wsConnected").and_then(|x| x.as_bool()).unwrap_or(false);
                                                        let cnt = v.get("capturedCount").and_then(|x| x.as_u64()).unwrap_or(0);
                                                        let saved_ws = v.get("savedHubWsUrl").and_then(|x| x.as_str()).unwrap_or("(empty)");
                                                        let logs = v.get("recentLogs").and_then(|x| x.as_str()).unwrap_or("");
                                                        let summary = format!(
                                                            "Permission: {}\nService Bound: {}\nHub WS Connected: {}\nCaptured Count: {}\nSaved Hub WS: {}\n\n--- Recent Capture Logs ---\n{}",
                                                            if perm { "GRANTED" } else { "NOT GRANTED" },
                                                            if svc { "RUNNING" } else { "NOT RUNNING" },
                                                            if ws { "ONLINE" } else { "OFFLINE" },
                                                            cnt,
                                                            if saved_ws.is_empty() { "(not set — click Save & Reconnect)" } else { saved_ws },
                                                            logs
                                                        );
                                                        set_android_diag.set(Some(summary));
                                                    } else {
                                                        set_android_diag.set(Some(format!("Diagnostics unavailable: {raw}")));
                                                    }
                                                });
                                            }
                                        >
                                            "Refresh Collector Diagnostics"
                                        </button>
                                    </div>
                                    {move || android_diag.get().map(|txt| view! {
                                        <pre class="bg-slate-950 border border-slate-800 rounded-xl p-3 text-[11px] text-slate-300 whitespace-pre-wrap overflow-x-auto leading-relaxed">
                                            {txt}
                                        </pre>
                                    })}
                                </div>
                            })}
                        </div>
                    }.into_any(),
                }}
            </main>
        </div>
    }
}

#[component]
fn TabButton(
    label: &'static str,
    active: impl Fn() -> bool + Send + Sync + 'static,
    on_click: impl Fn() + 'static,
) -> impl IntoView {
    view! {
        <button
            class=move || format!(
                "px-3 py-1.5 rounded-lg text-xs font-medium transition {}",
                if active() { "bg-indigo-600 text-white shadow" } else { "text-slate-400 hover:text-slate-200" }
            )
            on:click=move |_| on_click()
        >
            {label}
        </button>
    }
}

#[component]
fn NotificationCard(
    event: NotificationEvent,
    send_msg: Callback<ClientToHubMessage>,
) -> impl IntoView {
    let (reply_open, set_reply_open) = signal(false);
    let (reply_text, set_reply_text) = signal(String::new());

    let ev_id = event.id;
    let is_unread = event.unread;
    let is_archived = event.archived;
    let badge_cls = platform_badge_classes(&event.platform);
    let platform_label = event.platform.display_name().to_string();
    let origin_node = event.origin_node_id.clone();
    let detected_url = extract_first_url(&event.preview_lines);
    let sender_dir = detect_text_dir(&event.sender_name);
    let timestamp = event.created_at_ms as f64;
    let date = js_sys::Date::new(&JsValue::from_f64(timestamp));
    let message_time = date.get_time().is_finite().then(|| {
        let iso: String = date.to_iso_string().into();
        view! { <time datetime=iso dir="auto" class="text-slate-400">{format_message_time(timestamp)}</time> }
    });

    let priority_border = match event.priority {
        Priority::Urgent => "border-l-4 border-l-rose-500",
        Priority::High => "border-l-4 border-l-amber-400",
        _ => "",
    };

    let origin_for_unfurl = origin_node.clone();
    let origin_for_reply = origin_node.clone();
    let platform_for_reply = event.platform.clone();
    let nref_for_reply = event.native_ref.clone();

    view! {
        <article class=format!(
            "bg-slate-900/85 border border-slate-800/90 hover:border-slate-700 rounded-2xl p-4 flex flex-col gap-2.5 transition {priority_border} {}",
            if !is_unread { "opacity-70" } else { "" }
        )>
            // Top Meta Row
            <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex items-center gap-2 flex-wrap">
                    <span class=format!("text-[11px] font-semibold px-2.5 py-0.5 rounded-full border {badge_cls}")>
                        {platform_label}
                    </span>
                    <span dir=sender_dir class="font-semibold text-sm text-slate-100">
                        {event.sender_name.clone()}
                    </span>
                    {event.thread_title.clone().map(|t| {
                        let d = detect_text_dir(&t);
                        view! {
                            <span dir=d class="text-xs text-slate-400 bg-slate-800/70 px-2 py-0.5 rounded-md">
                                {t}
                            </span>
                        }
                    })}
                </div>

                <div class="flex flex-wrap items-center gap-2 text-[11px] text-slate-500">
                    {message_time}
                    <span class="px-2 py-0.5 rounded bg-slate-950 border border-slate-800 text-slate-400">
                        {format!("via {origin_node}")}
                    </span>
                </div>
            </div>

            // Stacked Preview Lines (RTL / LTR auto-aligned per line)
            <div class="flex flex-col gap-1 py-0.5">
                {event.preview_lines.iter().map(|line| {
                    let dir = detect_text_dir(line);
                    let align = if dir == "rtl" { "text-right" } else { "text-left" };
                    view! {
                        <p dir=dir class=format!("text-sm text-slate-200 leading-relaxed {align}")>
                            {line.clone()}
                        </p>
                    }
                }).collect_view()}
            </div>

            // Optional Obscura Markdown Summary
            {event.summary_markdown.clone().map(|md| {
                let d = detect_text_dir(&md);
                view! {
                    <div dir=d class="bg-indigo-950/30 border border-indigo-500/30 rounded-xl p-3 text-xs text-indigo-200 whitespace-pre-wrap">
                        <div class="font-semibold text-[10px] uppercase tracking-wider text-indigo-400 mb-1">
                            "Obscura Smart Preview"
                        </div>
                        {md}
                    </div>
                }
            })}

            // Action Footer
            <div class="flex flex-wrap items-center justify-between gap-2 pt-1 border-t border-slate-800/60 text-xs">
                <div class="flex items-center gap-2">
                    <button
                        class="px-2.5 py-1 rounded-lg bg-slate-800/80 hover:bg-slate-700 text-slate-300 transition"
                        on:click=move |_| {
                            send_msg.run(ClientToHubMessage::SetUnread {
                                event_id: ev_id,
                                unread: !is_unread,
                            });
                        }
                    >
                        {if is_unread { "Mark Read (Local Only)" } else { "Mark Unread" }}
                    </button>

                    <button
                        class="px-2.5 py-1 rounded-lg bg-slate-800/80 hover:bg-slate-700 text-slate-300 transition"
                        on:click=move |_| {
                            send_msg.run(ClientToHubMessage::SetArchived {
                                event_id: ev_id,
                                archived: !is_archived,
                            });
                        }
                    >
                        {if is_archived { "Unarchive" } else { "Archive" }}
                    </button>

                    {detected_url.map(|url| {
                        let target = origin_for_unfurl.clone();
                        view! {
                            <button
                                class="px-2.5 py-1 rounded-lg bg-indigo-500/15 hover:bg-indigo-500/25 text-indigo-300 border border-indigo-500/30 transition"
                                on:click=move |_| {
                                    send_msg.run(ClientToHubMessage::DispatchAction {
                                        action_id: Uuid::new_v4(),
                                        target_node_id: target.clone(),
                                        action: UserAction::UnfurlSummary {
                                            event_id: ev_id,
                                            url: url.clone(),
                                        },
                                    });
                                }
                            >
                                "Unfurl Link (Obscura)"
                            </button>
                        }
                    })}
                </div>

                <div class="flex items-center gap-2">
                    {(event.can_deep_link && is_tauri_env()).then(|| {
                        let nref_open = event.native_ref.clone().unwrap_or_default();
                        view! {
                            <button
                                class="px-2.5 py-1 rounded-lg bg-slate-800 hover:bg-slate-700 text-slate-200 transition"
                                on:click=move |_| {
                                    let r = nref_open.clone();
                                    wasm_bindgen_futures::spawn_local(async move {
                                        let _ = tauri_open_original_notif(&r).await;
                                    });
                                }
                            >
                                "Open in App"
                            </button>
                        }
                    })}
                    {event.can_quick_reply.then(|| view! {
                        <button
                            class="px-3 py-1 rounded-lg bg-emerald-500/15 hover:bg-emerald-500/25 text-emerald-300 border border-emerald-500/30 font-medium transition"
                            on:click=move |_| set_reply_open.update(|v| *v = !*v)
                        >
                            "Quick Reply"
                        </button>
                    })}
                </div>
            </div>

            // Inline Quick Reply Drawer
            {move || reply_open.get().then(|| {
                let target = origin_for_reply.clone();
                let plat = platform_for_reply.clone();
                let nref = nref_for_reply.clone();
                view! {
                    <div class="flex items-center gap-2 pt-2">
                        <input
                            type="text"
                            dir="auto"
                            placeholder="Write reply (sent via owning node)..."
                            class="flex-1 bg-slate-950 border border-slate-700 rounded-xl px-3 py-1.5 text-xs text-slate-100 focus:outline-none focus:border-emerald-500"
                            prop:value=move || reply_text.get()
                            on:input=move |e| set_reply_text.set(event_target_value(&e))
                        />
                        <button
                            class="px-3.5 py-1.5 rounded-xl bg-emerald-600 hover:bg-emerald-500 text-white text-xs font-semibold transition"
                            on:click=move |_| {
                                let txt = reply_text.get().trim().to_string();
                                if txt.is_empty() {
                                    return;
                                }
                                send_msg.run(ClientToHubMessage::DispatchAction {
                                    action_id: Uuid::new_v4(),
                                    target_node_id: target.clone(),
                                    action: UserAction::QuickReply {
                                        event_id: ev_id,
                                        platform: plat.clone(),
                                        native_ref: nref.clone(),
                                        reply_text: txt,
                                    },
                                });
                                set_reply_text.set(String::new());
                                set_reply_open.set(false);
                            }
                        >
                            "Send"
                        </button>
                    </div>
                }
            })}
        </article>
    }
}

#[component]
fn NodesPanel(
    nodes: Vec<NodeInfo>,
    is_connected: bool,
    open_settings: Callback<()>,
    send_msg: Callback<ClientToHubMessage>,
) -> impl IntoView {
    if !is_connected {
        return view! {
            <div class="bg-amber-950/30 border border-amber-600/40 rounded-2xl p-8 flex flex-col items-center gap-3 text-center">
                <h3 class="font-semibold text-amber-200 text-sm">
                    "Web UI is not authenticated with your Master Hub yet"
                </h3>
                <p class="text-xs text-slate-300 max-w-md">
                    "Enter the exact `CLUSTER_SECRET` from your Portainer stack inside the Connection tab so the UI can load your nodes and Eitaa/Bale/Gmail/Telegram account logins."
                </p>
                <button
                    class="px-4 py-2 rounded-xl bg-amber-500 hover:bg-amber-400 text-slate-950 text-xs font-semibold transition"
                    on:click=move |_| open_settings.run(())
                >
                    "Open Connection Tab & Set Secret"
                </button>
            </div>
        }
        .into_any();
    }

    if nodes.is_empty() {
        return view! {
            <div class="border border-dashed border-slate-800 rounded-2xl p-10 text-center text-slate-500 text-sm">
                "Connected to Hub, waiting for agent role to register... Check container logs if `NODE_ROLES` does not include `agent`."
            </div>
        }
        .into_any();
    }

    view! {
        <div class="grid grid-cols-1 md:grid-cols-2 gap-4">
            {nodes.into_iter().map(|node| {
                let nid = node.node_id.clone();
                view! {
                    <div class="bg-slate-900/85 border border-slate-800 rounded-2xl p-4 flex flex-col gap-3">
                        <div class="flex items-center justify-between">
                            <div class="flex items-center gap-2">
                                <span class=if node.online { "w-2.5 h-2.5 rounded-full bg-emerald-400" } else { "w-2.5 h-2.5 rounded-full bg-slate-600" }></span>
                                <h3 class="font-bold text-sm text-slate-100">{nid.clone()}</h3>
                            </div>
                            <span class="text-[11px] px-2 py-0.5 rounded bg-slate-800 text-slate-300">
                                {if node.online { "Online" } else { "Offline" }}
                            </span>
                        </div>

                        <div class="flex flex-col gap-2.5">
                            {node.connectors.into_iter().map(|conn| {
                                let target_nid = nid.clone();
                                view! { <ConnectorRow node_id=target_nid connector=conn send_msg=send_msg /> }
                            }).collect_view()}
                        </div>
                    </div>
                }
            }).collect_view()}
        </div>
    }
    .into_any()
}

#[component]
fn ConnectorRow(
    node_id: String,
    connector: ConnectorStatus,
    send_msg: Callback<ClientToHubMessage>,
) -> impl IntoView {
    let is_awaiting = matches!(connector.auth, ConnectorAuthState::AwaitingInput { .. });
    let (manual_open, set_manual_open) = signal(false);
    let (secret_input, set_secret_input) = signal(String::new());

    let cid = connector.connector_id.clone();
    let cid_auth = cid.clone();
    let cid_phone_btn = cid.clone();
    let cid_refresh_btn = cid.clone();
    let nid_toggle = node_id.clone();
    let nid_auth = node_id.clone();
    let nid_phone_btn = node_id.clone();
    let nid_refresh_btn = node_id;
    let is_enabled = connector.enabled;
    let is_web_browser_connector = matches!(
        connector.platform,
        Platform::Bale | Platform::X
    );
    let auth_input_type = match &connector.auth {
        ConnectorAuthState::AwaitingInput { prompt_kind: notifigator_core::AuthPromptKind::PhoneNumber, .. } => "tel",
        ConnectorAuthState::AwaitingInput { .. } if connector.platform == Platform::Eitaa => "password",
        _ => "text",
    };

    let placeholder_txt = match connector.platform {
        Platform::Eitaa => "Enter the requested sign-in detail",
        Platform::Bale => "Phone (+98912...) or SMS OTP Code...",
        Platform::Gmail => "you@gmail.com:16_char_app_password",
        Platform::Telegram => "Telegram Bot / Relay Token...",
        _ => "Enter login credential / code...",
    };

    let status_badge = match &connector.auth {
        ConnectorAuthState::Disabled => ("Disabled", "text-slate-500"),
        ConnectorAuthState::Starting => ("Starting...", "text-sky-400"),
        ConnectorAuthState::Authenticated { .. } => ("Connected", "text-emerald-400"),
        ConnectorAuthState::AwaitingInput { .. } => ("Login Needed", "text-amber-400"),
        ConnectorAuthState::Error { .. } => ("Error", "text-rose-400"),
    };

    let (auth_instructions, qr_url) = match &connector.auth {
        ConnectorAuthState::AwaitingInput {
            instructions,
            qr_data_url,
            ..
        } => (Some(instructions.clone()), qr_data_url.clone()),
        _ => (None, None),
    };

    view! {
        <div class="bg-slate-950/70 border border-slate-800/80 rounded-xl p-3 flex flex-col gap-2">
            <div class="flex items-center justify-between gap-2">
                <div class="flex items-center gap-2">
                    <span class="text-xs font-semibold text-slate-200">{connector.platform.display_name().to_string()}</span>
                    <span class=format!("text-[11px] font-medium {}", status_badge.1)>{status_badge.0}</span>
                </div>
                <div class="flex items-center gap-1.5">
                    {is_enabled.then(|| view! {
                        <button
                            class="text-[11px] px-2.5 py-1 rounded-lg bg-amber-500/15 border border-amber-500/30 text-amber-300 hover:bg-amber-500/25 transition"
                            on:click=move |_| set_manual_open.update(|v| *v = !*v)
                        >
                            "Account / OTP"
                        </button>
                    })}
                    <button
                        class=format!(
                            "text-[11px] px-2.5 py-1 rounded-lg border transition {}",
                            if is_enabled {
                                "bg-slate-800 border-slate-700 text-slate-300 hover:bg-slate-700"
                            } else {
                                "bg-indigo-600/20 border-indigo-500/40 text-indigo-300 hover:bg-indigo-600/30"
                            }
                        )
                        on:click=move |_| {
                            send_msg.run(ClientToHubMessage::DispatchAction {
                                action_id: Uuid::new_v4(),
                                target_node_id: nid_toggle.clone(),
                                action: UserAction::ToggleConnector {
                                    connector_id: cid.clone(),
                                    enabled: !is_enabled,
                                },
                            });
                        }
                    >
                        {if is_enabled { "Disable" } else { "Enable" }}
                    </button>
                </div>
            </div>

            {match &connector.auth {
                ConnectorAuthState::Authenticated { account_label: Some(lbl) } => view! {
                    <p class="text-[11px] text-emerald-300/90">{lbl.clone()}</p>
                }.into_any(),
                ConnectorAuthState::Error { message } => view! {
                    <p class="text-[11px] text-rose-400">{message.clone()}</p>
                }.into_any(),
                _ => ().into_any(),
            }}

            {move || (is_awaiting || manual_open.get()).then(|| {
                let nid_send = nid_auth.clone();
                let cid_send = cid_auth.clone();
                let nid_ph = nid_phone_btn.clone();
                let cid_ph = cid_phone_btn.clone();
                let nid_ref = nid_refresh_btn.clone();
                let cid_ref = cid_refresh_btn.clone();
                let instr = auth_instructions.clone();
                let qr = qr_url.clone();

                view! {
                    <div class="flex flex-col gap-2.5 pt-2 border-t border-slate-800">
                        {instr.map(|txt| view! {
                            <p class="text-[11px] text-amber-200 leading-relaxed">{txt}</p>
                        })}

                        {qr.map(|src| view! {
                            <img src=src alt="Live Browser Login Screen" class="w-full max-w-xs rounded-lg border border-slate-700 bg-white p-1 self-center" />
                        })}

                        {is_web_browser_connector.then(|| view! {
                            <div class="flex flex-wrap items-center gap-1.5">
                                <button
                                    class="text-[11px] px-2.5 py-1 rounded-lg bg-slate-800 hover:bg-slate-700 text-slate-200 border border-slate-700 transition"
                                    on:click=move |_| {
                                        send_msg.run(ClientToHubMessage::DispatchAction {
                                            action_id: Uuid::new_v4(),
                                            target_node_id: nid_ph.clone(),
                                            action: UserAction::SubmitConnectorAuth {
                                                connector_id: cid_ph.clone(),
                                                secret_or_code: "__SWITCH_TO_PHONE__".into(),
                                            },
                                        });
                                    }
                                >
                                    "Switch to Phone Login"
                                </button>
                                <button
                                    class="text-[11px] px-2.5 py-1 rounded-lg bg-slate-800 hover:bg-slate-700 text-slate-200 border border-slate-700 transition"
                                    on:click=move |_| {
                                        send_msg.run(ClientToHubMessage::DispatchAction {
                                            action_id: Uuid::new_v4(),
                                            target_node_id: nid_ref.clone(),
                                            action: UserAction::SubmitConnectorAuth {
                                                connector_id: cid_ref.clone(),
                                                secret_or_code: "__REFRESH_SCREEN__".into(),
                                            },
                                        });
                                    }
                                >
                                    "Refresh Live Screen"
                                </button>
                            </div>
                        })}

                        <div class="flex items-center gap-1.5">
                            <input
                                type=auth_input_type
                                placeholder=placeholder_txt
                                class="flex-1 bg-slate-900 border border-slate-700 rounded-lg px-2.5 py-1.5 text-xs text-slate-100 focus:outline-none focus:border-amber-500"
                                prop:value=move || secret_input.get()
                                on:input=move |e| set_secret_input.set(event_target_value(&e))
                            />
                            <button
                                class="px-3 py-1.5 rounded-lg bg-amber-500 hover:bg-amber-400 text-slate-950 font-semibold text-xs transition"
                                on:click=move |_| {
                                    let val = secret_input.get().trim().to_string();
                                    if val.is_empty() {
                                        return;
                                    }
                                    send_msg.run(ClientToHubMessage::DispatchAction {
                                        action_id: Uuid::new_v4(),
                                        target_node_id: nid_send.clone(),
                                        action: UserAction::SubmitConnectorAuth {
                                            connector_id: cid_send.clone(),
                                            secret_or_code: val,
                                        },
                                    });
                                    set_secret_input.set(String::new());
                                }
                            >
                                "Submit"
                            </button>
                        </div>
                    </div>
                }
            })}
        </div>
    }
}
