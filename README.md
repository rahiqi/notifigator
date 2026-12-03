# Notifigator

Unified, **Zero-"Seen"** notification & quick-action hub built in pure **Rust** (`Axum` + `SQLite` + `Tauri v2` + `Leptos WASM` + Android `NotificationListenerService`).

## Architecture Highlights

- **Single Unified Server Image (`notifigator-node`):** Every server runs the exact same binary, configured via `NODE_ROLES`:
  - `NODE_ROLES=hub,agent` — Master Hub + local opt-in connectors.
  - `NODE_ROLES=agent` — Outbound-only collector node (zero port-forwarding required) with a durable SQLite **store-and-forward** outbox.
  - `NODE_ROLES=hub` — Pure Master Hub.
- **Zero-"Seen" Guarantees:**
  - **Gmail:** RFC 3501 `EXAMINE INBOX` (read-only) + `BODY.PEEK[...]` + `IDLE` push.
  - **Eitaa, Bale & X (`PinchTab` sidecar):** Persistent `IndexedDB` session with `document.hasFocus = () => false` and `window.Notification` interception—never opens chat threads.
  - **Telegram:** Update streaming without `ReadHistory` + instant Quick Reply.
  - **WhatsApp, SMS & Calls (Android Tauri Plugin):** System-bound Kotlin `NotificationListenerService` capturing stacked `MessagingStyle` lines and preserving `RemoteInput` tokens for two-way Quick Reply.
- **Agent-Friendly Unfurling (`Obscura`):** 1-click stealth URL-to-Markdown unfurling right inside notification cards.

---

## Portainer Deployment Guide

### 1. Home Server (2 Stacks: Traefik + Master Hub/Domestic Agent)

1. Point a DNS `A` record (e.g., `notif.yourdomain.com`) to your Home Server IP and forward ports `80` and `443`.
2. **Deploy Stack 1 — [`deploy/traefik.yml`](./deploy/traefik.yml):**
   ```env
   ACME_EMAIL=you@yourdomain.com
   ```
3. **Deploy Stack 2 — [`deploy/portainer-stack.yml`](./deploy/portainer-stack.yml):**
   ```env
   NOTIF_DOMAIN=notif.yourdomain.com
   CLUSTER_SECRET=your-strong-secret
   ENABLED_CONNECTORS=eitaa,bale
   COMPOSE_PROFILES=browser
   ```

### 2. Foreign VPS (1 Stack: Outbound Global Agent)

Deploy [`deploy/portainer-agent.yml`](./deploy/portainer-agent.yml) (no open ports or Traefik needed):
```env
NODE_ID=foreign-vps
HUB_WS_URL=wss://notif.yourdomain.com/ws/node
CLUSTER_SECRET=your-strong-secret
ENABLED_CONNECTORS=telegram,gmail,x
COMPOSE_PROFILES=browser,ai
```

*(Tip: Add `demo` to `ENABLED_CONNECTORS` on first boot if you want sample Persian & English notifications seeded immediately).*

---

## Building Tauri v2 Desktop & Android Clients

Pre-built Windows (`x64` `.msi` / `-setup.exe` / portable `.exe`) and signed Android (`.apk`) releases are built automatically via [`.github/workflows/release-clients.yml`](./.github/workflows/release-clients.yml).

To build locally:
1. Install [Rust (`rustup`)](https://rustup.rs) + `rustup target add wasm32-unknown-unknown` + `cargo install trunk tauri-cli`.
2. **Desktop:** `cd apps/client/src-tauri && cargo tauri dev`
3. **Android:** `cd apps/client/src-tauri && cargo tauri android init && cargo tauri android dev`
