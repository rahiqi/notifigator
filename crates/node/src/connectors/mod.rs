pub mod eitaa;
pub mod gmail;
pub mod obscura;
pub mod pinchtab;
pub mod telegram;

use crate::db::AgentOutbox;
use notifigator_core::{ConnectorAuthState, ConnectorStatus, NotificationEvent, Platform};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex, RwLock};

/// Shared runtime handle passed into each opt-in connector task on an Agent node.
#[derive(Clone)]
pub struct ConnectorContext {
    pub connector_id: String,
    pub platform: Platform,
    pub node_id: String,
    pub outbox: AgentOutbox,
    pub enabled: Arc<RwLock<bool>>,
    pub auth_state: Arc<RwLock<ConnectorAuthState>>,
    pub auth_rx: Arc<Mutex<mpsc::UnboundedReceiver<String>>>,
    pub event_notify_tx: mpsc::UnboundedSender<()>,
    pub status_tx: mpsc::UnboundedSender<ConnectorStatus>,
}

impl ConnectorContext {
    pub async fn is_enabled(&self) -> bool {
        *self.enabled.read().await
    }

    pub async fn set_auth_state(&self, state: ConnectorAuthState) {
        {
            let mut guard = self.auth_state.write().await;
            if *guard == state {
                return;
            }
            *guard = state.clone();
        }
        let status = ConnectorStatus {
            connector_id: self.connector_id.clone(),
            platform: self.platform.clone(),
            enabled: self.is_enabled().await,
            auth: state,
        };
        let _ = self.status_tx.send(status);
    }

    pub async fn emit_event(&self, event: NotificationEvent) {
        if self.outbox.enqueue(&event).is_ok() {
            let _ = self.event_notify_tx.send(());
        }
    }

    pub async fn wait_for_auth_submission(&self) -> Option<String> {
        self.auth_rx.lock().await.recv().await
    }

    pub async fn try_recv_auth_submission(&self) -> Option<String> {
        self.auth_rx.lock().await.try_recv().ok()
    }
}
