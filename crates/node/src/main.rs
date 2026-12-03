mod agent;
mod config;
mod connectors;
mod db;
mod hub;

use crate::agent::run_agent_loop;
use crate::config::NodeConfig;
use crate::db::{AgentOutbox, HubDb};
use crate::hub::build_hub_router;
use tokio::net::TcpListener;
use tokio::time::{sleep, Duration};
use tracing::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "notifigator_node=info,tower_http=info".into()),
        )
        .init();

    let cfg = NodeConfig::from_env();
    std::fs::create_dir_all(&cfg.data_dir)?;

    info!(
        node_id = %cfg.node_id,
        roles = ?cfg.roles,
        enabled_connectors = ?cfg.enabled_connectors,
        "Starting notifigator-node"
    );

    let mut handles = Vec::new();

    if cfg.is_hub() {
        let hub_db_path = cfg.data_dir.join("hub.db");
        let hub_db = HubDb::open(&hub_db_path)?;
        let router = build_hub_router(&cfg, hub_db);
        let bind_addr = cfg.bind_addr.clone();

        handles.push(tokio::spawn(async move {
            let listener = TcpListener::bind(&bind_addr)
                .await
                .expect("failed to bind Hub HTTP/WS listener");
            info!(bind = %bind_addr, "Master Hub HTTP & WebSocket server listening");
            axum::serve(listener, router).await.expect("hub server failed");
        }));
    }

    if cfg.is_agent() {
        let outbox_path = cfg.data_dir.join(format!("agent_{}_outbox.db", cfg.node_id));
        let outbox = AgentOutbox::open(&outbox_path)?;
        let agent_cfg = cfg.clone();
        let wait_for_local_hub = cfg.is_hub();

        handles.push(tokio::spawn(async move {
            if wait_for_local_hub {
                sleep(Duration::from_millis(350)).await;
            }
            run_agent_loop(agent_cfg, outbox).await;
        }));
    }

    for h in handles {
        let _ = h.await;
    }

    Ok(())
}
