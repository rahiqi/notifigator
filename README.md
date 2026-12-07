# Notifigator

Unified, **Zero-"Seen"** notification & quick-action hub built in pure **Rust** (`Axum` + `SQLite` + `Tauri v2` + `Leptos WASM` + Android `NotificationListenerService`).

## Architecture Highlights

- **Single Unified Server Image (`notifigator-node`):** Every server runs the exact same binary, configured via `NODE_ROLES`:
  - `NODE_ROLES=hub,agent` — Master Hub + local opt-in connectors.
  - `NODE_ROLES=agent` — Outbound-only collector node (zero port-forwarding required behind NAT/CGNAT) with a durable SQLite **store-and-forward** outbox.
  - `NODE_ROLES=hub` — Pure Master Hub.
- **Zero-"Seen" Guarantees:**
  - **Gmail:** RFC 3501 `EXAMINE INBOX` (read-only) + `BODY.PEEK[...]` + `IDLE` push.
  - **Eitaa:** The bundled [EitaaBun](https://github.com/ghaemifard/EitaaBun) protocol client polls the personal account and its channels independently. Enable `eitaa` on the domestic agent, then enter your phone number, login code and any two-step password under **Nodes & Auth → Eitaa**. The agent stores the session and sync positions in its private data volume and queues incoming messages without sending read receipts. A new account starts at its current position.
  - **Bale & X (`PinchTab` sidecar):** A persistent browser collects notification previews. Bale can also collect changes to unread chat-list previews.
  - **Telegram:** Update streaming without `ReadHistory` + instant Quick Reply.
  - **WhatsApp, SMS & Calls (Android Tauri Plugin):** System-bound Kotlin `NotificationListenerService` capturing stacked `MessagingStyle` lines and preserving `RemoteInput` tokens for two-way Quick Reply.
- **Agent-Friendly Unfurling (`Obscura`):** 1-click stealth URL-to-Markdown unfurling right inside notification cards.

---

## Quick Start (Portainer / Docker)

In Portainer (**Stacks → Add stack → Repository** pointing to `https://github.com/rahiqi/notifigator`):

### 1. Home Server (`hub,agent` + Existing Traefik)
* **Compose path:** `deploy/portainer-stack.yml`
* **Additional path:** `deploy/traefik.yml`
* **Environment variables:**
```env
NODE_ID=iran-home
NODE_ROLES=hub,agent
CLUSTER_SECRET=your-strong-secret
HUB_DOMAIN=notif.yourdomain.com
TRAEFIK_NETWORK=traefik
TRAEFIK_ENTRYPOINT=websecure
TRAEFIK_CERTRESOLVER=letsencrypt
ENABLED_CONNECTORS=eitaa,bale
COMPOSE_PROFILES=browser
```

### 2. Foreign VPS (`agent` Only — Outbound WSS)
* **Compose path:** `deploy/portainer-stack.yml` *(no `traefik.yml` needed)*
* **Environment variables:**
```env
NODE_ID=foreign-vps
NODE_ROLES=agent
DOCKER_REGISTRY=docker.io/
HUB_WS_URL=wss://notif.yourdomain.com/ws/node
CLUSTER_SECRET=your-strong-secret
ENABLED_CONNECTORS=telegram,gmail,x
COMPOSE_PROFILES=browser,ai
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
