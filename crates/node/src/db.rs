use notifigator_core::{NotificationEvent, Platform, Priority};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Thread-safe SQLite store for Master Hub notifications and Agent store-and-forward outbox.
#[derive(Clone)]
pub struct HubDb {
    conn: Arc<Mutex<Connection>>,
}

impl HubDb {
    pub fn open(path: &Path) -> Result<Self, rusqlite::Error> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS notifications (
                 id TEXT PRIMARY KEY,
                 dedup_key TEXT NOT NULL UNIQUE,
                 platform_json TEXT NOT NULL,
                 origin_node_id TEXT NOT NULL,
                 native_ref TEXT,
                 sender_name TEXT NOT NULL,
                 sender_handle TEXT,
                 thread_title TEXT,
                 preview_lines_json TEXT NOT NULL,
                 summary_markdown TEXT,
                 priority_json TEXT NOT NULL,
                 can_quick_reply INTEGER NOT NULL,
                 can_deep_link INTEGER NOT NULL,
                 unread INTEGER NOT NULL,
                 archived INTEGER NOT NULL,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_notifications_created
                 ON notifications(created_at_ms DESC);",
        )?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Inserts a notification if its `dedup_key` has not been seen yet.
    /// Returns `Ok(true)` if newly inserted, `Ok(false)` if deduplicated as a duplicate.
    pub fn insert_dedup(&self, ev: &NotificationEvent) -> Result<bool, String> {
        let platform_json = serde_json::to_string(&ev.platform).map_err(|e| e.to_string())?;
        let preview_json = serde_json::to_string(&ev.preview_lines).map_err(|e| e.to_string())?;
        let priority_json = serde_json::to_string(&ev.priority).map_err(|e| e.to_string())?;

        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        let changed = guard
            .execute(
                "INSERT INTO notifications (
                    id, dedup_key, platform_json, origin_node_id, native_ref,
                    sender_name, sender_handle, thread_title, preview_lines_json,
                    summary_markdown, priority_json, can_quick_reply, can_deep_link,
                    unread, archived, created_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                ON CONFLICT(dedup_key) DO NOTHING",
                params![
                    ev.id.to_string(),
                    ev.dedup_key,
                    platform_json,
                    ev.origin_node_id,
                    ev.native_ref,
                    ev.sender_name,
                    ev.sender_handle,
                    ev.thread_title,
                    preview_json,
                    ev.summary_markdown,
                    priority_json,
                    ev.can_quick_reply as i32,
                    ev.can_deep_link as i32,
                    ev.unread as i32,
                    ev.archived as i32,
                    ev.created_at_ms,
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }

    pub fn list_recent(&self, limit: usize) -> Result<Vec<NotificationEvent>, String> {
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = guard
            .prepare(
                "SELECT id, dedup_key, platform_json, origin_node_id, native_ref,
                        sender_name, sender_handle, thread_title, preview_lines_json,
                        summary_markdown, priority_json, can_quick_reply, can_deep_link,
                        unread, archived, created_at_ms
                 FROM notifications
                 ORDER BY created_at_ms DESC
                 LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map(params![limit as i64], |row| {
                let id_str: String = row.get(0)?;
                let platform_str: String = row.get(2)?;
                let preview_str: String = row.get(8)?;
                let priority_str: String = row.get(10)?;
                Ok(NotificationEvent {
                    id: Uuid::parse_str(&id_str).unwrap_or_else(|_| Uuid::nil()),
                    dedup_key: row.get(1)?,
                    platform: serde_json::from_str(&platform_str)
                        .unwrap_or(Platform::Custom("unknown".into())),
                    origin_node_id: row.get(3)?,
                    native_ref: row.get(4)?,
                    sender_name: row.get(5)?,
                    sender_handle: row.get(6)?,
                    thread_title: row.get(7)?,
                    preview_lines: serde_json::from_str(&preview_str).unwrap_or_default(),
                    summary_markdown: row.get(9)?,
                    priority: serde_json::from_str(&priority_str).unwrap_or(Priority::Normal),
                    can_quick_reply: row.get::<_, i32>(11)? != 0,
                    can_deep_link: row.get::<_, i32>(12)? != 0,
                    unread: row.get::<_, i32>(13)? != 0,
                    archived: row.get::<_, i32>(14)? != 0,
                    created_at_ms: row.get(15)?,
                })
            })
            .map_err(|e| e.to_string())?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn update_state(
        &self,
        event_id: Uuid,
        unread: Option<bool>,
        archived: Option<bool>,
        summary_markdown: Option<&str>,
    ) -> Result<Option<(bool, bool, Option<String>)>, String> {
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        let id_s = event_id.to_string();

        if let Some(u) = unread {
            guard
                .execute(
                    "UPDATE notifications SET unread = ?1 WHERE id = ?2",
                    params![u as i32, id_s],
                )
                .map_err(|e| e.to_string())?;
        }
        if let Some(a) = archived {
            guard
                .execute(
                    "UPDATE notifications SET archived = ?1 WHERE id = ?2",
                    params![a as i32, id_s],
                )
                .map_err(|e| e.to_string())?;
        }
        if let Some(md) = summary_markdown {
            guard
                .execute(
                    "UPDATE notifications SET summary_markdown = ?1 WHERE id = ?2",
                    params![md, id_s],
                )
                .map_err(|e| e.to_string())?;
        }

        guard
            .query_row(
                "SELECT unread, archived, summary_markdown FROM notifications WHERE id = ?1",
                params![id_s],
                |row| {
                    Ok((
                        row.get::<_, i32>(0)? != 0,
                        row.get::<_, i32>(1)? != 0,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| e.to_string())
    }

    pub fn mark_all_read(&self, platform: Option<&Platform>) -> Result<Vec<Uuid>, String> {
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        let platform_filter = platform
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| e.to_string())?;

        let mut ids = Vec::new();
        if let Some(pf) = platform_filter {
            let mut stmt = guard
                .prepare(
                    "SELECT id FROM notifications WHERE unread = 1 AND platform_json = ?1",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![pf], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            for r in rows {
                if let Ok(u) = Uuid::parse_str(&r.map_err(|e| e.to_string())?) {
                    ids.push(u);
                }
            }
            guard
                .execute(
                    "UPDATE notifications SET unread = 0 WHERE unread = 1 AND platform_json = ?1",
                    params![pf],
                )
                .map_err(|e| e.to_string())?;
        } else {
            let mut stmt = guard
                .prepare("SELECT id FROM notifications WHERE unread = 1")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            for r in rows {
                if let Ok(u) = Uuid::parse_str(&r.map_err(|e| e.to_string())?) {
                    ids.push(u);
                }
            }
            guard
                .execute("UPDATE notifications SET unread = 0 WHERE unread = 1", [])
                .map_err(|e| e.to_string())?;
        }
        Ok(ids)
    }
}

/// Durable local SQLite store-and-forward buffer for Agent nodes.
#[derive(Clone)]
pub struct AgentOutbox {
    conn: Arc<Mutex<Connection>>,
}

impl AgentOutbox {
    pub fn open(path: &Path) -> Result<Self, rusqlite::Error> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS outbox (
                 id TEXT PRIMARY KEY,
                 payload_json TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS connector_secrets (
                 connector_id TEXT PRIMARY KEY,
                 secret_value TEXT NOT NULL
             );",
        )?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn enqueue(&self, event: &NotificationEvent) -> Result<(), String> {
        let payload = serde_json::to_string(event).map_err(|e| e.to_string())?;
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        guard
            .execute(
                "INSERT OR IGNORE INTO outbox (id, payload_json, created_at_ms) VALUES (?1, ?2, ?3)",
                params![event.id.to_string(), payload, event.created_at_ms],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn peek_batch(&self, limit: usize) -> Result<Vec<NotificationEvent>, String> {
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = guard
            .prepare("SELECT payload_json FROM outbox ORDER BY created_at_ms ASC LIMIT ?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![limit as i64], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut events = Vec::new();
        for row in rows {
            let raw = row.map_err(|e| e.to_string())?;
            if let Ok(ev) = serde_json::from_str::<NotificationEvent>(&raw) {
                events.push(ev);
            }
        }
        Ok(events)
    }

    pub fn ack_batch(&self, ids: &[Uuid]) -> Result<(), String> {
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        for id in ids {
            guard
                .execute("DELETE FROM outbox WHERE id = ?1", params![id.to_string()])
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn save_secret(&self, connector_id: &str, value: &str) -> Result<(), String> {
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        guard
            .execute(
                "INSERT INTO connector_secrets (connector_id, secret_value) VALUES (?1, ?2)
                 ON CONFLICT(connector_id) DO UPDATE SET secret_value = excluded.secret_value",
                params![connector_id, value],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn load_secret(&self, connector_id: &str) -> Result<Option<String>, String> {
        let guard = self.conn.lock().map_err(|e| e.to_string())?;
        guard
            .query_row(
                "SELECT secret_value FROM connector_secrets WHERE connector_id = ?1",
                params![connector_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notifigator_core::{Platform, Priority};

    #[test]
    fn hub_db_deduplicates_and_updates_state() {
        let tmp = std::env::temp_dir().join(format!("notifigator_test_{}.db", Uuid::new_v4()));
        let db = HubDb::open(&tmp).expect("open db");

        let lines = vec!["Hello".to_string(), "Are you free?".to_string()];
        let dedup = NotificationEvent::compute_dedup_key(
            &Platform::WhatsApp,
            "Sara",
            None,
            &lines,
            1_700_000_000_000,
        );

        let ev1 = NotificationEvent {
            id: Uuid::new_v4(),
            dedup_key: dedup.clone(),
            platform: Platform::WhatsApp,
            origin_node_id: "ali-phone".into(),
            native_ref: Some("sbn-key-1".into()),
            sender_name: "Sara".into(),
            sender_handle: None,
            thread_title: None,
            preview_lines: lines.clone(),
            summary_markdown: None,
            priority: Priority::High,
            can_quick_reply: true,
            can_deep_link: true,
            unread: true,
            archived: false,
            created_at_ms: 1_700_000_000_000,
        };

        assert!(db.insert_dedup(&ev1).unwrap());

        // Duplicate from another node with same dedup_key must be ignored
        let mut ev2 = ev1.clone();
        ev2.id = Uuid::new_v4();
        ev2.origin_node_id = "foreign-vps".into();
        assert!(!db.insert_dedup(&ev2).unwrap());

        let recent = db.list_recent(10).unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].preview_lines.len(), 2);

        let _ = std::fs::remove_file(&tmp);
    }
}
