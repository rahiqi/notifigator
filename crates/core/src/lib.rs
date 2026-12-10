use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Supported messaging, email, and social platforms.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum Platform {
    Telegram,
    Gmail,
    #[serde(rename = "whatsapp", alias = "whats_app")]
    WhatsApp,
    Eitaa,
    Bale,
    X,
    Sms,
    PhoneCall,
    Custom(String),
}

impl Platform {
    pub fn slug(&self) -> &str {
        match self {
            Self::Telegram => "telegram",
            Self::Gmail => "gmail",
            Self::WhatsApp => "whatsapp",
            Self::Eitaa => "eitaa",
            Self::Bale => "bale",
            Self::X => "x",
            Self::Sms => "sms",
            Self::PhoneCall => "phone_call",
            Self::Custom(name) => name.as_str(),
        }
    }

    pub fn display_name(&self) -> &str {
        match self {
            Self::Telegram => "Telegram",
            Self::Gmail => "Gmail",
            Self::WhatsApp => "WhatsApp",
            Self::Eitaa => "Eitaa",
            Self::Bale => "Bale",
            Self::X => "X (Twitter)",
            Self::Sms => "SMS",
            Self::PhoneCall => "Call",
            Self::Custom(name) => name.as_str(),
        }
    }

    pub fn from_slug(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "telegram" => Self::Telegram,
            "gmail" | "email" | "imap" => Self::Gmail,
            "whatsapp" => Self::WhatsApp,
            "eitaa" => Self::Eitaa,
            "bale" => Self::Bale,
            "x" | "twitter" => Self::X,
            "sms" => Self::Sms,
            "phone_call" | "call" => Self::PhoneCall,
            other => Self::Custom(other.to_string()),
        }
    }
}

/// Priority assigned by rules or optional AI triage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
    Urgent,
}

/// Roles a single `notifigator-node` instance may run simultaneously.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeRole {
    Hub,
    Agent,
}

impl NodeRole {
    pub fn parse_csv(input: &str) -> Vec<Self> {
        let mut roles = Vec::new();
        for part in input.split(',').map(|p| p.trim().to_ascii_lowercase()) {
            match part.as_str() {
                "hub" if !roles.contains(&Self::Hub) => roles.push(Self::Hub),
                "agent" if !roles.contains(&Self::Agent) => roles.push(Self::Agent),
                "both" | "all" | "standalone" => {
                    if !roles.contains(&Self::Hub) {
                        roles.push(Self::Hub);
                    }
                    if !roles.contains(&Self::Agent) {
                        roles.push(Self::Agent);
                    }
                }
                _ => {}
            }
        }
        roles
    }
}

/// Interactive login prompt kind relayed from a node connector to the Client UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthPromptKind {
    PhoneNumber,
    OtpCode,
    TwoFactorPassword,
    AppPassword,
    QrScan,
}

/// Live authentication & health state of an opt-in connector on a node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConnectorAuthState {
    Disabled,
    Starting,
    Authenticated {
        account_label: Option<String>,
    },
    AwaitingInput {
        prompt_kind: AuthPromptKind,
        instructions: String,
        qr_data_url: Option<String>,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorStatus {
    pub connector_id: String,
    pub platform: Platform,
    pub enabled: bool,
    pub auth: ConnectorAuthState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeInfo {
    pub node_id: String,
    pub roles: Vec<NodeRole>,
    pub online: bool,
    pub connectors: Vec<ConnectorStatus>,
    pub last_seen_ms: i64,
}

/// Canonical notification event normalized across server connectors and Android listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationEvent {
    pub id: Uuid,
    pub dedup_key: String,
    pub platform: Platform,
    pub origin_node_id: String,
    /// Platform-native reference (e.g., Android `sbn.key`, IMAP UID, Telegram peer+msg, PinchTab tag).
    /// Used to execute Quick Reply, Dismiss, or Deep-Link without marking threads as Seen on ingest.
    pub native_ref: Option<String>,
    pub sender_name: String,
    pub sender_handle: Option<String>,
    pub thread_title: Option<String>,
    /// Stacked preview messages (supports Android MessagingStyle multi-message bundles).
    pub preview_lines: Vec<String>,
    /// Optional Markdown link/content summary produced via Obscura / AI pipeline.
    pub summary_markdown: Option<String>,
    pub priority: Priority,
    pub can_quick_reply: bool,
    pub can_deep_link: bool,
    pub unread: bool,
    pub archived: bool,
    pub created_at_ms: i64,
}

impl NotificationEvent {
    /// Computes a deterministic deduplication key across multiple nodes/agents.
    /// Uses a 60-second time bucket so identical alerts arriving via both Phone and Server merge cleanly,
    /// while repeated identical messages ("ok") sent minutes apart remain distinct.
    pub fn compute_dedup_key(
        platform: &Platform,
        sender_name: &str,
        thread_title: Option<&str>,
        preview_lines: &[String],
        created_at_ms: i64,
    ) -> String {
        let bucket = created_at_ms.div_euclid(60_000);
        let joined_preview = preview_lines
            .iter()
            .map(|l| l.trim())
            .collect::<Vec<_>>()
            .join("\n");
        let mut hasher = Sha256::new();
        hasher.update(platform.slug().as_bytes());
        hasher.update(b"|");
        hasher.update(sender_name.trim().to_lowercase().as_bytes());
        hasher.update(b"|");
        hasher.update(thread_title.unwrap_or("").trim().to_lowercase().as_bytes());
        hasher.update(b"|");
        hasher.update(joined_preview.as_bytes());
        hasher.update(b"|");
        hasher.update(bucket.to_le_bytes());
        hex::encode(&hasher.finalize()[..16])
    }

    pub fn preview_text(&self) -> String {
        self.preview_lines.join("\n")
    }
}

/// Actions initiated by the user in a Client UI and routed by the Hub to the owning Node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UserAction {
    QuickReply {
        event_id: Uuid,
        platform: Platform,
        native_ref: Option<String>,
        reply_text: String,
    },
    Dismiss {
        event_id: Uuid,
        platform: Platform,
        native_ref: Option<String>,
    },
    SubmitConnectorAuth {
        connector_id: String,
        secret_or_code: String,
    },
    ToggleConnector {
        connector_id: String,
        enabled: bool,
    },
    UnfurlSummary {
        event_id: Uuid,
        url: String,
    },
}

/// Agent Node -> Master Hub WebSocket protocol.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NodeToHubMessage {
    Register {
        node_id: String,
        cluster_secret: String,
        roles: Vec<NodeRole>,
        connectors: Vec<ConnectorStatus>,
    },
    IngestBatch {
        events: Vec<NotificationEvent>,
    },
    ConnectorStatusChanged {
        node_id: String,
        connector: ConnectorStatus,
    },
    ActionCompleted {
        action_id: Uuid,
        event_id: Option<Uuid>,
        success: bool,
        message: String,
        summary_markdown: Option<String>,
    },
    Heartbeat {
        timestamp_ms: i64,
    },
}

/// Master Hub -> Agent Node WebSocket protocol.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubToNodeMessage {
    RegisterAck {
        accepted: bool,
        reason: Option<String>,
    },
    AckBatch {
        event_ids: Vec<Uuid>,
    },
    ExecuteAction {
        action_id: Uuid,
        action: UserAction,
    },
}

/// Client UI (Desktop / Mobile) -> Master Hub WebSocket protocol.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientToHubMessage {
    Authenticate {
        client_name: String,
        cluster_secret: String,
    },
    SetUnread {
        event_id: Uuid,
        unread: bool,
    },
    SetArchived {
        event_id: Uuid,
        archived: bool,
    },
    MarkAllRead {
        platform: Option<Platform>,
    },
    DispatchAction {
        action_id: Uuid,
        target_node_id: String,
        action: UserAction,
    },
}

/// Master Hub -> Client UI WebSocket protocol.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubToClientMessage {
    Snapshot {
        notifications: Vec<NotificationEvent>,
        nodes: Vec<NodeInfo>,
    },
    NotificationUpserted {
        event: NotificationEvent,
    },
    NotificationStateChanged {
        event_id: Uuid,
        unread: bool,
        archived: bool,
        summary_markdown: Option<String>,
    },
    NodeUpdated {
        node: NodeInfo,
    },
    ActionResult {
        action_id: Uuid,
        success: bool,
        message: String,
    },
}

/// Detects natural text direction ("rtl" for Persian/Arabic/Hebrew, "ltr" otherwise)
/// by inspecting the first strong directional character.
pub fn detect_text_dir(text: &str) -> &'static str {
    for ch in text.chars() {
        if is_rtl_char(ch) {
            return "rtl";
        }
        if ch.is_alphabetic() {
            return "ltr";
        }
    }
    "ltr"
}

fn is_rtl_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0590..=0x08FF // Hebrew, Arabic, Persian, Syriac, Thaana
        | 0xFB1D..=0xFDFF // Hebrew & Arabic presentation forms A
        | 0xFE70..=0xFEFF // Arabic presentation forms B
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_node_roles_flexibly() {
        assert_eq!(
            NodeRole::parse_csv("hub,agent"),
            vec![NodeRole::Hub, NodeRole::Agent]
        );
        assert_eq!(NodeRole::parse_csv("agent"), vec![NodeRole::Agent]);
        assert_eq!(
            NodeRole::parse_csv("standalone"),
            vec![NodeRole::Hub, NodeRole::Agent]
        );
    }

    #[test]
    fn deduplicates_within_same_minute_bucket_across_nodes() {
        let lines = vec!["سلام وقت بخیر".to_string(), "فایل ارسال شد".to_string()];
        let k1 = NotificationEvent::compute_dedup_key(
            &Platform::Eitaa,
            "Ali Rezaei",
            Some("Project Group"),
            &lines,
            1_700_000_005_000,
        );
        let k2 = NotificationEvent::compute_dedup_key(
            &Platform::Eitaa,
            "ali rezaei ",
            Some("project group"),
            &lines,
            1_700_000_035_000,
        );
        let k_later = NotificationEvent::compute_dedup_key(
            &Platform::Eitaa,
            "Ali Rezaei",
            Some("Project Group"),
            &lines,
            1_700_000_125_000,
        );
        assert_eq!(k1, k2);
        assert_ne!(k1, k_later);
    }

    #[test]
    fn detects_persian_rtl_and_english_ltr() {
        assert_eq!(detect_text_dir("سلام، جلسه ساعت ۵ برگزار می‌شود"), "rtl");
        assert_eq!(detect_text_dir("123 سلام"), "rtl");
        assert_eq!(detect_text_dir("Urgent: server CPU high"), "ltr");
    }

    #[test]
    fn whatsapp_deserializes_both_whatsapp_and_legacy_whats_app() {
        let p1: Platform = serde_json::from_str(r#"{"kind":"whatsapp"}"#).unwrap();
        let p2: Platform = serde_json::from_str(r#"{"kind":"whats_app"}"#).unwrap();
        assert_eq!(p1, Platform::WhatsApp);
        assert_eq!(p2, Platform::WhatsApp);
        assert_eq!(serde_json::to_string(&Platform::WhatsApp).unwrap(), r#"{"kind":"whatsapp"}"#);
    }
}
