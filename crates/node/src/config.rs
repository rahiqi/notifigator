use notifigator_core::{NodeRole, Platform};
use std::env;
use std::path::PathBuf;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct NodeConfig {
    pub node_id: String,
    pub roles: Vec<NodeRole>,
    pub bind_addr: String,
    pub hub_ws_url: String,
    pub cluster_secret: String,
    pub data_dir: PathBuf,
    pub static_ui_dir: Option<PathBuf>,
    pub enabled_connectors: Vec<Platform>,
    pub gmail_user: Option<String>,
    pub gmail_app_password: Option<String>,
    pub gmail_imap_host: String,
    pub gmail_imap_port: u16,
    pub pinchtab_url: String,
    pub obscura_url: Option<String>,
    pub telegram_api_id: Option<i32>,
    pub telegram_api_hash: Option<String>,
}

impl NodeConfig {
    pub fn from_env() -> Self {
        let node_id = env::var("NODE_ID").unwrap_or_else(|_| "local-node".to_string());
        let roles_raw = env::var("NODE_ROLES").unwrap_or_else(|_| "hub,agent".to_string());
        let mut roles = NodeRole::parse_csv(&roles_raw);
        if roles.is_empty() {
            roles = vec![NodeRole::Hub, NodeRole::Agent];
        }

        let bind_addr = env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".to_string());
        let default_hub_ws = format!(
            "ws://127.0.0.1:{}/ws/node",
            bind_addr.split(':').nth(1).unwrap_or("8080")
        );
        let hub_ws_url = env::var("HUB_WS_URL").unwrap_or(default_hub_ws);
        let cluster_secret =
            env::var("CLUSTER_SECRET").unwrap_or_else(|_| "dev-cluster-secret".to_string());
        let data_dir = PathBuf::from(env::var("DATA_DIR").unwrap_or_else(|_| "./data".to_string()));
        let static_ui_dir = env::var("STATIC_UI_DIR").ok().map(PathBuf::from);

        let enabled_connectors = env::var("ENABLED_CONNECTORS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Platform::from_slug)
            .collect();

        let (gmail_imap_host, gmail_imap_port) = match env::var("GMAIL_IMAP_ADDR") {
            Ok(addr) => {
                let mut parts = addr.split(':');
                let host = parts.next().unwrap_or("imap.gmail.com").to_string();
                let port = parts
                    .next()
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(993u16);
                (host, port)
            }
            Err(_) => ("imap.gmail.com".to_string(), 993),
        };

        Self {
            node_id,
            roles,
            bind_addr,
            hub_ws_url,
            cluster_secret,
            data_dir,
            static_ui_dir,
            enabled_connectors,
            gmail_user: env::var("GMAIL_USER").ok().filter(|s| !s.is_empty()),
            gmail_app_password: env::var("GMAIL_APP_PASSWORD").ok().filter(|s| !s.is_empty()),
            gmail_imap_host,
            gmail_imap_port,
            pinchtab_url: env::var("PINCHTAB_URL")
                .unwrap_or_else(|_| "http://127.0.0.1:9867".to_string()),
            obscura_url: env::var("OBSCURA_URL").ok().filter(|s| !s.is_empty()),
            telegram_api_id: env::var("TELEGRAM_API_ID")
                .ok()
                .and_then(|v| v.parse().ok()),
            telegram_api_hash: env::var("TELEGRAM_API_HASH").ok().filter(|s| !s.is_empty()),
        }
    }

    pub fn is_hub(&self) -> bool {
        self.roles.contains(&NodeRole::Hub)
    }

    pub fn is_agent(&self) -> bool {
        self.roles.contains(&NodeRole::Agent)
    }
}
