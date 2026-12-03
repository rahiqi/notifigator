# Notifigator

Unified, **Zero-"Seen"** notification & quick-action hub built in pure **Rust** (`Axum` + `SQLite` + `Tauri v2` + `Leptos WASM` + Android `NotificationListenerService`).

## Architecture Highlights

- **Single Unified Server Image (`notifigator-node`):** Every server runs the exact same binary, configured via `NODE_ROLES`:
  - `NODE_ROLES=hub,agent` — Master Hub + local opt-in connectors.
  - `NODE_ROLES=agent` — Outbound-only collector node (zero port-forwarding required behind NAT/CGNAT) with a durable SQLite **store-and-forward** outbox.
  - `NODE_ROLES=hub` — Pure Master Hub.
- **Zero-"Seen" Guarantees:**
  - **Gmail:** RFC 3501 `EXAMINE INBOX` (read-only) + `BODY.PEEK[...]` + `IDLE` push.
  - **Eitaa, Bale & X (`PinchTab` sidecar):** Persistent `IndexedDB` session with `document.hasFocus = () => false` and `window.Notification` interception—never opens chat threads.
  - **Telegram:** Update streaming without `ReadHistory` + instant Quick Reply.
  - **WhatsApp, SMS & Calls (Android Tauri Plugin):** System-bound Kotlin `NotificationListenerService` capturing stacked `MessagingStyle` lines and preserving `RemoteInput` tokens for two-way Quick Reply.
- **Agent-Friendly Unfurling (`Obscura`):** 1-click stealth URL-to-Markdown unfurling right inside notification cards.

---

## Quick Start (Portainer / Docker)

Deploy [`deploy/portainer-stack.yml`](./deploy/portainer-stack.yml) in Portainer:

### 1. Foreign VPS (Master Hub + Global Apps)
```env
NODE_ID=foreign-vps
NODE_ROLES=hub,agent
CLUSTER_SECRET=your-strong-secret
ENABLED_CONNECTORS=telegram,gmail,x
COMPOSE_PROFILES=browser,ai
```

### 2. Home Server in Iran (Domestic Agent — Outbound WSS Only)
```env
NODE_ID=iran-home
NODE_ROLES=agent
HUB_WS_URL=wss://hub.yourdomain.com/ws/node
CLUSTER_SECRET=your-strong-secret
ENABLED_CONNECTORS=eitaa,bale
COMPOSE_PROFILES=browser
```

*(Tip: Set `ENABLED_CONNECTORS=demo` on first boot to seed realistic Persian & English sample notifications across Eitaa, Bale, Telegram, WhatsApp, X, Gmail, and SMS!)*

---

## Building Tauri v2 Desktop & Android Clients

1. Install [Rust (`rustup`)](https://rustup.rs) + `rustup target add wasm32-unknown-unknown` + `cargo install trunk tauri-cli`.
2. **Desktop (Windows / macOS / Linux):**
   ```bash
   cd apps/client/src-tauri
   cargo tauri dev
   ```
3. **Android (`.apk` with background `NotificationListenerService`):**
   ```bash
   cd apps/client/src-tauri
   cargo tauri android init
   cargo tauri android dev
   ```
