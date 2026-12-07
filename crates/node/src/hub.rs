use crate::config::NodeConfig;
use crate::db::HubDb;
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Query, State,
    },
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use futures_util::{SinkExt, StreamExt};
use notifigator_core::{
    ClientToHubMessage, HubToClientMessage, HubToNodeMessage, NodeInfo, NodeToHubMessage,
    NotificationEvent,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, RwLock};
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;
use tracing::{info, warn};
use uuid::Uuid;

#[derive(Clone)]
pub struct HubState {
    pub db: HubDb,
    pub cluster_secret: String,
    pub nodes: Arc<RwLock<HashMap<String, ConnectedNode>>>,
    pub client_tx: broadcast::Sender<HubToClientMessage>,
}

pub struct ConnectedNode {
    pub info: NodeInfo,
    pub cmd_tx: mpsc::UnboundedSender<HubToNodeMessage>,
}

#[derive(Debug, Deserialize)]
pub struct LimitQuery {
    pub limit: Option<usize>,
}

pub fn build_hub_router(cfg: &NodeConfig, db: HubDb) -> Router {
    let (client_tx, _) = broadcast::channel(512);
    let state = HubState {
        db,
        cluster_secret: cfg.cluster_secret.clone(),
        nodes: Arc::new(RwLock::new(HashMap::new())),
        client_tx,
    };

    let mut app = Router::new()
        .route("/health", get(health_handler))
        .route("/api/notifications", get(list_notifications_handler))
        .route("/api/ingest", post(http_ingest_handler))
        .route("/ws/node", get(ws_node_upgrade))
        .route("/ws/client", get(ws_client_upgrade))
        .layer(CorsLayer::permissive())
        .with_state(state);

    if let Some(ref dir) = cfg.static_ui_dir {
        app = app.fallback_service(ServeDir::new(dir));
    }

    app
}

async fn health_handler() -> impl IntoResponse {
    Json(serde_json::json!({ "status": "ok", "service": "notifigator-node" }))
}

async fn list_notifications_handler(
    State(state): State<HubState>,
    headers: HeaderMap,
    Query(q): Query<LimitQuery>,
) -> Result<Json<Vec<NotificationEvent>>, StatusCode> {
    verify_bearer(&headers, &state.cluster_secret)?;
    let list = state
        .db
        .list_recent(q.limit.unwrap_or(200))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(list))
}

/// Direct HTTP ingest endpoint (used by Android background Kotlin service & webhooks).
async fn http_ingest_handler(
    State(state): State<HubState>,
    headers: HeaderMap,
    Json(events): Json<Vec<NotificationEvent>>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    verify_bearer(&headers, &state.cluster_secret)?;
    let mut inserted = 0usize;
    for ev in events {
        if let Ok(true) = state.db.insert_dedup(&ev) {
            inserted += 1;
            let _ = state
                .client_tx
                .send(HubToClientMessage::NotificationUpserted { event: ev });
        }
    }
    Ok(Json(serde_json::json!({ "accepted": true, "inserted": inserted })))
}

fn verify_bearer(headers: &HeaderMap, expected: &str) -> Result<(), StatusCode> {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let token = auth.strip_prefix("Bearer ").unwrap_or(auth);
    if token == expected {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

async fn ws_node_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<HubState>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_node_ws(socket, state))
}

async fn handle_node_ws(socket: WebSocket, state: HubState) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<HubToNodeMessage>();

    let mut registered_node_id: Option<String> = None;

    let writer = tokio::spawn(async move {
        while let Some(msg) = cmd_rx.recv().await {
            if let Ok(txt) = serde_json::to_string(&msg) {
                if ws_tx.send(Message::Text(txt)).await.is_err() {
                    break;
                }
            }
        }
    });

    while let Some(Ok(frame)) = ws_rx.next().await {
        let Message::Text(text) = frame else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<NodeToHubMessage>(&text) else {
            warn!("Ignoring malformed NodeToHubMessage");
            continue;
        };

        match parsed {
            NodeToHubMessage::Register {
                node_id,
                cluster_secret,
                roles,
                connectors,
            } => {
                if cluster_secret != state.cluster_secret {
                    let _ = cmd_tx.send(HubToNodeMessage::RegisterAck {
                        accepted: false,
                        reason: Some("Invalid cluster_secret".into()),
                    });
                    break;
                }
                let info = NodeInfo {
                    node_id: node_id.clone(),
                    roles,
                    online: true,
                    connectors,
                    last_seen_ms: now_ms(),
                };
                state.nodes.write().await.insert(
                    node_id.clone(),
                    ConnectedNode {
                        info: info.clone(),
                        cmd_tx: cmd_tx.clone(),
                    },
                );
                registered_node_id = Some(node_id.clone());
                info!(node_id = %node_id, "Agent node registered on Hub");

                let _ = cmd_tx.send(HubToNodeMessage::RegisterAck {
                    accepted: true,
                    reason: None,
                });
                let _ = state
                    .client_tx
                    .send(HubToClientMessage::NodeUpdated { node: info });
            }
            NodeToHubMessage::IngestBatch { events } => {
                if registered_node_id.is_none() {
                    continue;
                }
                let mut ack_ids = Vec::with_capacity(events.len());
                for ev in events {
                    if let Ok(inserted) = state.db.insert_dedup(&ev) {
                        ack_ids.push(ev.id);
                        if inserted {
                            let _ = state.client_tx.send(HubToClientMessage::NotificationUpserted { event: ev });
                        }
                    }
                }
                let _ = cmd_tx.send(HubToNodeMessage::AckBatch { event_ids: ack_ids });
            }
            NodeToHubMessage::ConnectorStatusChanged { node_id, connector } => {
                let mut nodes = state.nodes.write().await;
                if let Some(entry) = nodes.get_mut(&node_id) {
                    entry.info.last_seen_ms = now_ms();
                    if let Some(existing) = entry
                        .info
                        .connectors
                        .iter_mut()
                        .find(|c| c.connector_id == connector.connector_id)
                    {
                        *existing = connector;
                    } else {
                        entry.info.connectors.push(connector);
                    }
                    let _ = state.client_tx.send(HubToClientMessage::NodeUpdated {
                        node: entry.info.clone(),
                    });
                }
            }
            NodeToHubMessage::ActionCompleted {
                action_id,
                event_id,
                success,
                message,
                summary_markdown,
            } => {
                if let (Some(eid), Some(ref md)) = (event_id, &summary_markdown) {
                    if let Ok(Some((unread, archived, saved_md))) =
                        state.db.update_state(eid, None, None, Some(md))
                    {
                        let _ = state.client_tx.send(
                            HubToClientMessage::NotificationStateChanged {
                                event_id: eid,
                                unread,
                                archived,
                                summary_markdown: saved_md,
                            },
                        );
                    }
                }
                let _ = state.client_tx.send(HubToClientMessage::ActionResult {
                    action_id,
                    success,
                    message,
                });
            }
            NodeToHubMessage::Heartbeat { timestamp_ms } => {
                if let Some(ref nid) = registered_node_id {
                    if let Some(entry) = state.nodes.write().await.get_mut(nid) {
                        entry.info.last_seen_ms = timestamp_ms;
                    }
                }
            }
        }
    }

    if let Some(nid) = registered_node_id {
        let mut nodes = state.nodes.write().await;
        if let Some(entry) = nodes.get_mut(&nid) {
            entry.info.online = false;
            entry.info.last_seen_ms = now_ms();
            let _ = state.client_tx.send(HubToClientMessage::NodeUpdated {
                node: entry.info.clone(),
            });
        }
        info!(node_id = %nid, "Agent node disconnected");
    }
    writer.abort();
}

async fn ws_client_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<HubState>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_client_ws(socket, state))
}

async fn handle_client_ws(socket: WebSocket, state: HubState) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (direct_tx, mut direct_rx) = mpsc::unbounded_channel::<HubToClientMessage>();
    let (subscribe_tx, subscribe_rx) = tokio::sync::oneshot::channel();
    let mut subscribe_tx = Some(subscribe_tx);
    let mut authenticated = false;

    let writer = tokio::spawn(async move {
        let mut bcast_rx: tokio::sync::broadcast::Receiver<HubToClientMessage> = tokio::select! {
            biased;
            Ok(rx) = subscribe_rx => rx,
            Some(msg) = direct_rx.recv() => {
                if let Ok(txt) = serde_json::to_string(&msg) {
                    let _ = ws_tx.send(Message::Text(txt)).await;
                }
                return;
            }
        };
        loop {
            let outbound = tokio::select! {
                Some(msg) = direct_rx.recv() => msg,
                Ok(msg) = bcast_rx.recv() => msg,
                else => break,
            };
            if let Ok(txt) = serde_json::to_string(&outbound) {
                if ws_tx.send(Message::Text(txt)).await.is_err() {
                    break;
                }
            }
        }
    });

    while let Some(Ok(frame)) = ws_rx.next().await {
        let Message::Text(text) = frame else {
            continue;
        };
        let Ok(msg) = serde_json::from_str::<ClientToHubMessage>(&text) else {
            continue;
        };

        match msg {
            ClientToHubMessage::Authenticate {
                client_name,
                cluster_secret,
            } => {
                if cluster_secret != state.cluster_secret {
                    let _ = direct_tx.send(HubToClientMessage::ActionResult {
                        action_id: Uuid::nil(),
                        success: false,
                        message: "Authentication failed: Cluster Secret does not match server CLUSTER_SECRET. Update it in the Connection tab.".into(),
                    });
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    break;
                }
                authenticated = true;
                if let Some(tx) = subscribe_tx.take() {
                    let _ = tx.send(state.client_tx.subscribe());
                }
                info!(client = %client_name, "Client connected to Hub");

                let notifications = state.db.list_recent(250).unwrap_or_default();
                let nodes = state
                    .nodes
                    .read()
                    .await
                    .values()
                    .map(|n| n.info.clone())
                    .collect();
                let _ = direct_tx.send(HubToClientMessage::Snapshot {
                    notifications,
                    nodes,
                });
            }
            ClientToHubMessage::SetUnread { event_id, unread } if authenticated => {
                if let Ok(Some((u, a, md))) = state.db.update_state(event_id, Some(unread), None, None)
                {
                    let _ = state.client_tx.send(
                        HubToClientMessage::NotificationStateChanged {
                            event_id,
                            unread: u,
                            archived: a,
                            summary_markdown: md,
                        },
                    );
                }
            }
            ClientToHubMessage::SetArchived { event_id, archived } if authenticated => {
                if let Ok(Some((u, a, md))) =
                    state
                        .db
                        .update_state(event_id, Some(false), Some(archived), None)
                {
                    let _ = state.client_tx.send(
                        HubToClientMessage::NotificationStateChanged {
                            event_id,
                            unread: u,
                            archived: a,
                            summary_markdown: md,
                        },
                    );
                }
            }
            ClientToHubMessage::MarkAllRead { platform } if authenticated => {
                if let Ok(ids) = state.db.mark_all_read(platform.as_ref()) {
                    for id in ids {
                        let _ = state.client_tx.send(
                            HubToClientMessage::NotificationStateChanged {
                                event_id: id,
                                unread: false,
                                archived: false,
                                summary_markdown: None,
                            },
                        );
                    }
                }
            }
            ClientToHubMessage::DispatchAction {
                action_id,
                target_node_id,
                action,
            } if authenticated => {
                let nodes = state.nodes.read().await;
                if let Some(target) = nodes.get(&target_node_id) {
                    if target.info.online {
                        let _ = target
                            .cmd_tx
                            .send(HubToNodeMessage::ExecuteAction { action_id, action });
                    } else {
                        let _ = direct_tx.send(HubToClientMessage::ActionResult {
                            action_id,
                            success: false,
                            message: format!("Target node '{}' is currently offline", target_node_id),
                        });
                    }
                } else {
                    let _ = direct_tx.send(HubToClientMessage::ActionResult {
                        action_id,
                        success: false,
                        message: format!("Target node '{}' is not registered", target_node_id),
                    });
                }
            }
            _ => {}
        }
    }

    writer.abort();
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
