use crate::config::NodeConfig;
use crate::connectors::{
    gmail::run_gmail_connector, obscura::unfurl_url_with_obscura, pinchtab::run_pinchtab_connector,
    telegram::{run_demo_connector, run_telegram_connector, send_telegram_quick_reply},
    ConnectorContext,
};
use crate::db::AgentOutbox;
use crate::hub::now_ms;
use futures_util::{SinkExt, StreamExt};
use notifigator_core::{
    ConnectorAuthState, ConnectorStatus, HubToNodeMessage, NodeToHubMessage, Platform, UserAction,
};
use reqwest::Client;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio::time::{interval, sleep, Duration};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tracing::{info, warn};
use uuid::Uuid;

struct ManagedConnector {
    connector_id: String,
    platform: Platform,
    enabled: Arc<RwLock<bool>>,
    auth_state: Arc<RwLock<ConnectorAuthState>>,
    auth_tx: mpsc::UnboundedSender<String>,
}

impl ManagedConnector {
    async fn snapshot(&self) -> ConnectorStatus {
        ConnectorStatus {
            connector_id: self.connector_id.clone(),
            platform: self.platform.clone(),
            enabled: *self.enabled.read().await,
            auth: self.auth_state.read().await.clone(),
        }
    }
}

pub async fn run_agent_loop(cfg: NodeConfig, outbox: AgentOutbox) {
    let http = Client::builder()
        .timeout(Duration::from_secs(35))
        .build()
        .expect("build reqwest client");

    let (event_notify_tx, mut event_notify_rx) = mpsc::unbounded_channel::<()>();
    let (status_tx, mut status_rx) = mpsc::unbounded_channel::<ConnectorStatus>();

    // Register standard connectors; enable those opted-in via ENABLED_CONNECTORS env var
    let mut connectors: HashMap<String, ManagedConnector> = HashMap::new();
    let catalog = vec![
        Platform::Gmail,
        Platform::Telegram,
        Platform::Eitaa,
        Platform::Bale,
        Platform::X,
        Platform::Custom("demo".into()),
    ];

    for platform in catalog {
        let cid = platform.slug().to_string();
        let initially_enabled = cfg.enabled_connectors.iter().any(|p| p.slug() == cid);
        // Only register demo if explicitly requested in ENABLED_CONNECTORS
        if cid == "demo" && !initially_enabled {
            continue;
        }

        let enabled = Arc::new(RwLock::new(initially_enabled));
        let initial_auth = if initially_enabled {
            ConnectorAuthState::Starting
        } else {
            ConnectorAuthState::Disabled
        };
        let auth_state = Arc::new(RwLock::new(initial_auth));
        let (auth_tx, auth_rx) = mpsc::unbounded_channel::<String>();

        let ctx = ConnectorContext {
            connector_id: cid.clone(),
            platform: platform.clone(),
            node_id: cfg.node_id.clone(),
            outbox: outbox.clone(),
            enabled: enabled.clone(),
            auth_state: auth_state.clone(),
            auth_rx: Arc::new(Mutex::new(auth_rx)),
            event_notify_tx: event_notify_tx.clone(),
            status_tx: status_tx.clone(),
        };

        match &platform {
            Platform::Gmail => {
                let host = cfg.gmail_imap_host.clone();
                let port = cfg.gmail_imap_port;
                let u = cfg.gmail_user.clone();
                let p = cfg.gmail_app_password.clone();
                tokio::spawn(run_gmail_connector(ctx, host, port, u, p));
            }
            Platform::Telegram => {
                let client = http.clone();
                tokio::spawn(run_telegram_connector(ctx, client));
            }
            Platform::Eitaa => {
                tokio::spawn(crate::connectors::eitaa::run_eitaa_connector(ctx, cfg.data_dir.clone()));
            }
            Platform::Bale | Platform::X => {
                let client = http.clone();
                let pt_url = cfg.pinchtab_url.clone();
                let plat = platform.clone();
                tokio::spawn(run_pinchtab_connector(ctx, client, pt_url, plat));
            }
            Platform::Custom(name) if name == "demo" => {
                tokio::spawn(run_demo_connector(ctx));
            }
            _ => {}
        }

        connectors.insert(
            cid.clone(),
            ManagedConnector {
                connector_id: cid,
                platform,
                enabled,
                auth_state,
                auth_tx,
            },
        );
    }

    let connectors = Arc::new(connectors);

    // Persistent outbound WebSocket connection to Master Hub with exponential backoff
    let mut backoff_secs = 1u64;
    loop {
        info!(hub_url = %cfg.hub_ws_url, node_id = %cfg.node_id, "Connecting Agent to Master Hub...");
        match connect_async(&cfg.hub_ws_url).await {
            Ok((ws_stream, _)) => {
                backoff_secs = 1;
                let (mut ws_tx, mut ws_rx) = ws_stream.split();

                let mut initial_statuses = Vec::new();
                for c in connectors.values() {
                    initial_statuses.push(c.snapshot().await);
                }

                let reg = NodeToHubMessage::Register {
                    node_id: cfg.node_id.clone(),
                    cluster_secret: cfg.cluster_secret.clone(),
                    roles: cfg.roles.clone(),
                    connectors: initial_statuses,
                };
                if send_node_msg(&mut ws_tx, &reg).await.is_err() {
                    sleep(Duration::from_secs(2)).await;
                    continue;
                }

                // Flush any queued offline outbox events immediately on connect
                let _ = flush_outbox_batch(&outbox, &mut ws_tx).await;

                let mut hb_ticker = interval(Duration::from_secs(25));
                let mut flush_ticker = interval(Duration::from_secs(5));

                loop {
                    tokio::select! {
                        _ = hb_ticker.tick() => {
                            let hb = NodeToHubMessage::Heartbeat { timestamp_ms: now_ms() };
                            if send_node_msg(&mut ws_tx, &hb).await.is_err() {
                                break;
                            }
                        }
                        _ = flush_ticker.tick() => {
                            if flush_outbox_batch(&outbox, &mut ws_tx).await.is_err() {
                                break;
                            }
                        }
                        Some(()) = event_notify_rx.recv() => {
                            // Drain extra wakeups and flush immediately
                            while event_notify_rx.try_recv().is_ok() {}
                            if flush_outbox_batch(&outbox, &mut ws_tx).await.is_err() {
                                break;
                            }
                        }
                        Some(status) = status_rx.recv() => {
                            let msg = NodeToHubMessage::ConnectorStatusChanged {
                                node_id: cfg.node_id.clone(),
                                connector: status,
                            };
                            if send_node_msg(&mut ws_tx, &msg).await.is_err() {
                                break;
                            }
                        }
                        incoming = ws_rx.next() => {
                            match incoming {
                                Some(Ok(Message::Text(txt))) => {
                                    if let Ok(hub_msg) = serde_json::from_str::<HubToNodeMessage>(&txt) {
                                        match hub_msg {
                                            HubToNodeMessage::RegisterAck { accepted, reason } => {
                                                if !accepted {
                                                    warn!(?reason, "Hub rejected Agent registration");
                                                    break;
                                                }
                                                info!(node_id = %cfg.node_id, "Agent authenticated with Hub");
                                            }
                                            HubToNodeMessage::AckBatch { event_ids } => {
                                                let _ = outbox.ack_batch(&event_ids);
                                            }
                                            HubToNodeMessage::ExecuteAction { action_id, action } => {
                                                let reply = handle_hub_action(
                                                    action_id,
                                                    action,
                                                    &cfg,
                                                    &http,
                                                    &outbox,
                                                    &connectors,
                                                    &status_tx,
                                                ).await;
                                                if send_node_msg(&mut ws_tx, &reply).await.is_err() {
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                                    warn!("Agent WebSocket disconnected from Hub");
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            Err(err) => {
                warn!(error = %err, retry_in_secs = backoff_secs, "Failed to reach Master Hub; events remain buffered in local SQLite outbox");
            }
        }

        sleep(Duration::from_secs(backoff_secs)).await;
        backoff_secs = (backoff_secs * 2).min(15);
    }
}

async fn flush_outbox_batch<S>(outbox: &AgentOutbox, ws_tx: &mut S) -> Result<(), ()>
where
    S: SinkExt<Message> + Unpin,
{
    let pending = outbox.peek_batch(50).unwrap_or_default();
    if pending.is_empty() {
        return Ok(());
    }
    let msg = NodeToHubMessage::IngestBatch { events: pending };
    send_node_msg(ws_tx, &msg).await
}

async fn send_node_msg<S>(ws_tx: &mut S, msg: &NodeToHubMessage) -> Result<(), ()>
where
    S: SinkExt<Message> + Unpin,
{
    let txt = serde_json::to_string(msg).map_err(|_| ())?;
    ws_tx.send(Message::Text(txt.into())).await.map_err(|_| ())
}

async fn handle_hub_action(
    action_id: Uuid,
    action: UserAction,
    cfg: &NodeConfig,
    http: &Client,
    outbox: &AgentOutbox,
    connectors: &HashMap<String, ManagedConnector>,
    status_tx: &mpsc::UnboundedSender<ConnectorStatus>,
) -> NodeToHubMessage {
    match action {
        UserAction::SubmitConnectorAuth {
            connector_id,
            secret_or_code,
        } => {
            if let Some(c) = connectors.get(&connector_id) {
                let _ = c.auth_tx.send(secret_or_code);
                NodeToHubMessage::ActionCompleted {
                    action_id,
                    event_id: None,
                    success: true,
                    message: format!("Submitted credentials to '{connector_id}'"),
                    summary_markdown: None,
                }
            } else {
                NodeToHubMessage::ActionCompleted {
                    action_id,
                    event_id: None,
                    success: false,
                    message: format!("Unknown connector '{connector_id}'"),
                    summary_markdown: None,
                }
            }
        }
        UserAction::ToggleConnector {
            connector_id,
            enabled,
        } => {
            if let Some(c) = connectors.get(&connector_id) {
                *c.enabled.write().await = enabled;
                let snap = c.snapshot().await;
                let _ = status_tx.send(snap);
                NodeToHubMessage::ActionCompleted {
                    action_id,
                    event_id: None,
                    success: true,
                    message: format!(
                        "Connector '{}' {}",
                        connector_id,
                        if enabled { "enabled" } else { "disabled" }
                    ),
                    summary_markdown: None,
                }
            } else {
                NodeToHubMessage::ActionCompleted {
                    action_id,
                    event_id: None,
                    success: false,
                    message: format!("Unknown connector '{connector_id}'"),
                    summary_markdown: None,
                }
            }
        }
        UserAction::QuickReply {
            event_id,
            platform,
            native_ref,
            reply_text,
        } => {
            match platform {
                Platform::Telegram => {
                    let token = std::env::var("TELEGRAM_BOT_TOKEN")
                        .ok()
                        .or_else(|| outbox.load_secret("telegram").ok().flatten());
                    match (token, native_ref.as_deref()) {
                        (Some(tok), Some(nref)) if nref.starts_with("tg:") => {
                            match send_telegram_quick_reply(http, &tok, nref, &reply_text).await {
                                Ok(()) => NodeToHubMessage::ActionCompleted {
                                    action_id,
                                    event_id: Some(event_id),
                                    success: true,
                                    message: "Telegram reply delivered".into(),
                                    summary_markdown: None,
                                },
                                Err(err) => NodeToHubMessage::ActionCompleted {
                                    action_id,
                                    event_id: Some(event_id),
                                    success: false,
                                    message: err,
                                    summary_markdown: None,
                                },
                            }
                        }
                        _ if native_ref
                            .as_deref()
                            .is_some_and(|r| r.starts_with("demo-ref-")) =>
                        {
                            NodeToHubMessage::ActionCompleted {
                                action_id,
                                event_id: Some(event_id),
                                success: true,
                                message: format!("Demo reply simulated: \"{reply_text}\""),
                                summary_markdown: None,
                            }
                        }
                        _ => NodeToHubMessage::ActionCompleted {
                            action_id,
                            event_id: Some(event_id),
                            success: false,
                            message: "Missing Telegram credentials or native reference".into(),
                            summary_markdown: None,
                        },
                    }
                }
                _ if native_ref
                    .as_deref()
                    .is_some_and(|r| r.starts_with("demo-ref-")) =>
                {
                    NodeToHubMessage::ActionCompleted {
                        action_id,
                        event_id: Some(event_id),
                        success: true,
                        message: format!(
                            "Demo reply simulated on {}: \"{reply_text}\"",
                            platform.display_name()
                        ),
                        summary_markdown: None,
                    }
                }
                _ => NodeToHubMessage::ActionCompleted {
                    action_id,
                    event_id: Some(event_id),
                    success: false,
                    message: format!(
                        "Quick reply for {} is handled by its Android RemoteInput or PinchTab session",
                        platform.display_name()
                    ),
                    summary_markdown: None,
                },
            }
        }
        UserAction::Dismiss { event_id, .. } => NodeToHubMessage::ActionCompleted {
            action_id,
            event_id: Some(event_id),
            success: true,
            message: "Notification dismissed".into(),
            summary_markdown: None,
        },
        UserAction::UnfurlSummary { event_id, url } => {
            if let Some(ref obs_url) = cfg.obscura_url {
                match unfurl_url_with_obscura(http, obs_url, &url).await {
                    Ok(md) => NodeToHubMessage::ActionCompleted {
                        action_id,
                        event_id: Some(event_id),
                        success: true,
                        message: "Unfurled URL via Obscura".into(),
                        summary_markdown: Some(md),
                    },
                    Err(err) => NodeToHubMessage::ActionCompleted {
                        action_id,
                        event_id: Some(event_id),
                        success: false,
                        message: err,
                        summary_markdown: None,
                    },
                }
            } else {
                NodeToHubMessage::ActionCompleted {
                    action_id,
                    event_id: Some(event_id),
                    success: false,
                    message: "OBSCURA_URL is not configured on this node".into(),
                    summary_markdown: None,
                }
            }
        }
    }
}
