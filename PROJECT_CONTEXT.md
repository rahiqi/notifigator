# Notifigator — Complete Vision, System Design & Implementation Plan

> **Purpose of this document:** Self-contained architectural context and implementation roadmap for **Notifigator** (`https://github.com/rahiqi/notifigator`), designed so any developer or AI model can immediately understand the product vision, hard constraints, solved infrastructure edge cases, wire protocols, codebase layout, and next implementation phases without losing context.

---

## 1. Product Vision & Problem Statement

The current domestic agent uses a direct Eitaa protocol worker for personal messages and channel posts. Eitaa sign-in runs through **Nodes & Auth**, and the agent stores the session and sync positions in its data volume. Bale uses the existing PinchTab browser session. The browser-based Eitaa design described later in this roadmap predates the direct connector.

A busy user interacts daily across **both global platforms** (**Telegram, WhatsApp, Gmail, X/Twitter**) and **Iranian domestic platforms** (**Eitaa, Bale**, plus **SMS / bank OTPs / calls**). Checking 6–8 separate apps across phone and desktop causes constant context switching, missed notifications, and unintended "Seen" (`✓✓`) pressure.

**Notifigator** aggregates notifications and message previews from **all** of these sources into **one self-hosted system** viewed from a **single cross-platform client app** (Desktop Windows/macOS/Linux, Android `.apk`, and Web UI).

### Core Non-Negotiable Rules
1. **Strict Zero-"Seen" Guarantee on Ingest:** Capturing a notification or preview **must never** mark the message, chat thread, or email as "Read / Seen" on the source platform. Marking an item "Read" inside Notifigator is strictly local until the user explicitly chooses to **Quick Reply** or **Open in Native App**.
2. **Defeating Android Background Killers & VPN Split-Routing:**
   * On Android phones in Iran, **Eitaa & Bale** are frequently killed by OEM battery savers (Xiaomi/Samsung) and break when a VPN is turned **ON**. Meanwhile, **Gmail & Telegram** push notifications stall when the VPN turns **OFF** or Android Doze throttles FCM.
   * Therefore, Notifigator uses a **Distributed Multi-Node Hybrid Architecture**:
     * **Domestic server node (Iran Home Server):** Collects **Eitaa & Bale** 24/7 over a clean domestic Iranian IP (never killed by Android, never broken by VPN).
     * **Global server node (Foreign VPS):** Collects **Gmail, Telegram, and X** 24/7 over an unrestricted global IP.
     * **Android Phone app:** Collects **phone-only** notifications (**WhatsApp** with 0% ban risk, **SMS**, **bank OTPs**, **missed calls**, local apps) via Android's official `NotificationListenerService`.
3. **One Unified Server Binary (`notifigator-node`):**
   * Rather than maintaining separate "Hub" and "Agent" server images, **every server deploys the exact same `notifigator-node` binary/Docker image**, configured via `NODE_ROLES` (`hub`, `agent`, or `hub,agent`) and `ENABLED_CONNECTORS`.
   * Exactly **one** node runs the `hub` role (which may also run `agent` simultaneously); any number of remote nodes run `agent` and dial **outbound** over `WSS` to the Hub.

---

## 2. Distributed Architecture & Deployment Topology

In the primary deployment, the **Iran Home Server** acts as `hub,agent` (keeping the SQLite database physically at home and accessible on local Wi-Fi/domestic internet even during international outages, exposed via Traefik HTTPS/WSS), while the **Foreign VPS** runs `agent` and connects outbound over `WSS` to the Home Server:

```mermaid
flowchart LR
    subgraph VPS["Foreign VPS (Portainer: portainer-stack.yml)"]
        VPSNode["notifigator-node (NODE_ROLES=agent)"]
        TG["Telegram Connector"] --> VPSNode
        GM["Gmail IMAP (EXAMINE + BODY.PEEK)"] --> VPSNode
        PTGlobal["PinchTab Sidecar (X / Global Web)"] --> VPSNode
        Obs["Obscura Sidecar (Fast Markdown URL Unfurler)"] --> VPSNode
    end

    subgraph Home["Iran Home Server (Portainer: portainer-stack.yml + traefik.yml)"]
        Traefik["Existing Traefik Reverse Proxy (443 TLS/WSS)"]
        HomeNode["notifigator-node (NODE_ROLES=hub,agent + SQLite)"]
        PTIran["PinchTab Sidecar (Eitaa Web + Bale Web)"] --> HomeNode
        Traefik --> HomeNode
    end

    subgraph Phone["Android Single APK (Tauri v2 + Kotlin Plugin)"]
        KotlinSvc["NotifListenerService (WhatsApp, SMS, Calls, RemoteInput)"]
        PhoneUI["Leptos WASM Mobile Inbox"]
    end

    subgraph Desktop["Desktop Client (Tauri v2 Windows/macOS/Linux)"]
        DeskUI["Leptos WASM Inbox + System Tray"]
    end

    VPSNode <-->|"Outbound WSS (/ws/node) + SQLite Store & Forward"| Traefik
    KotlinSvc <-->|"Outbound WSS (/ws/node) + /api/ingest Fallback"| Traefik
    PhoneUI <-->|"WSS (/ws/client)"| Traefik
    DeskUI <-->|"WSS (/ws/client)"| Traefik
```

---

## 3. Key Technical Decisions & Solved Edge Cases (Critical Context)

### 3.1 Why Both `PinchTab` AND `Obscura` Are Used (Instead of Plain Chromium or Obscura Alone)
* **Why `Obscura` (`h4ckf0r0day/obscura`) alone fails on Eitaa & Bale:** `web.eitaa.com` (a fork of Telegram WebK) and `web.bale.ai` are full cryptographic PWAs. They persist MTProto authorization keys inside **`IndexedDB`** and run continuous AES/MTProto packet loops inside **`Web Workers`** over binary WebSockets 24/7. Lightweight from-scratch Rust/Zig engines like Obscura and Lightpanda optimize for ephemeral scraping (shared V8 isolate locks, ~30s script execution watchdogs, and partial `IndexedDB` persistence), causing chat workers to terminate or lose auth sessions across restarts.
* **Why `PinchTab` (`pinchtab/pinchtab:latest`) wins for 24/7 Stateful Messengers:** PinchTab is a 12 MB Go agent orchestrator driving a single stripped headless Chromium instance (~180 MB RAM shared across tabs) with full persistent `IndexedDB` + `WebWorker` support **plus** AI-agent primitives (compact Accessibility Tree snapshots with `e0`, `e1` element refs and `--snap-diff` for low-token UI actions).
* **Where `Obscura` shines (`COMPOSE_PROFILES=ai`):** Used as an on-demand ~57 MB distroless sidecar for stealth-fetching shared links inside notifications and converting them directly into clean **Markdown** (`UnfurlSummary`) for instant in-card reading and future LLM summarization.

### 3.2 Hard-Won PinchTab v0.8 Docker & API Requirements (Do NOT Regress)
Testing against `pinchtab/pinchtab:latest` uncovered 5 critical requirements already encoded in `deploy/portainer-stack.yml` and `crates/node/src/connectors/pinchtab.rs`:
1. **Entrypoint / Command:** PinchTab's image uses `ENTRYPOINT ["/usr/bin/dumb-init", "--"]` and `CMD ["/usr/local/bin/docker-entrypoint.sh", "pinchtab", "server"]`. Any custom `command:` **must** end with `exec pinchtab server` (running `docker-entrypoint.sh` without args exits `0` immediately and causes a restart loop).
2. **Chromium Container Sandbox:** Unprivileged Docker blocks Chromium's namespace sandbox. The container **must** have `security_opt: [seccomp:unconfined]` and `CHROME_NO_SANDBOX: "true"`. *(Do NOT put `--no-sandbox` in `browser.extraFlags`—PinchTab's config validator rejects it).*
3. **Config Keys & Network Guards (`/data/.pinchtab/config.json`):**
   * Do **not** pass `--yolo` on `pinchtab server` inside Docker, because `--yolo` forces `server.bind` back to `127.0.0.1` (breaking container-to-container requests to `http://pinchtab:9867`).
   * Instead, explicitly set via CLI before `exec pinchtab server`:
     * `server.bind = 0.0.0.0`, `server.port = 9867`, `server.token = $PINCHTAB_TOKEN`
     * `security.allowEvaluate = true` (`/tabs/{id}/evaluate` returns `403` by default!)
     * `security.idpi.enabled = false`
     * `security.allowedDomains = ["*"]` and `security.trustedResolveCIDRs = ["0.0.0.0/0", "::/0"]` (prevents `403 navigation target resolves to blocked private/internal IP` when DNS/VPN uses Fake-IP ranges like `198.18.0.0/15`).
4. **Verified PinchTab HTTP Endpoints:**
   * List tabs: `GET /tabs` (`Authorization: Bearer <token>`) → `{"tabs": [{"id": "...", "url": "..."}]}`
   * Open new tab: `POST /navigate` with `{"url": "https://web.bale.ai", "newTab": true}` → `{"tabId": "..."}`
   * Evaluate JS: `POST /tabs/{tab_id}/evaluate` with `{"expression": "..."}` → `{"result": ...}`
   * Screenshot: `GET /screenshot?tabId={tab_id}&raw=false&scale=0.75` → `{"base64": "/9j/..."}` (JPEG base64).
5. **Zero-Seen Hook & Bale/Eitaa Login Specifics:**
   * Injected JS overrides `document.hasFocus = () => false` and `document.visibilityState = 'hidden'` so MTProto web apps never call `messages.readHistory`, and intercepts `window.Notification` + `ServiceWorkerRegistration.prototype.showNotification` into `window.__notifigatorQueue`.
   * **Bale Web (`web.bale.ai`)** initially renders a welcome splash (`"Got it"` / `"Login"` buttons with zero `<input>` elements); `pinchtab.rs` auto-clicks through to the phone screen, strips `+98`/`0` before filling `id="Mobile number"` (since `id="Country"` is pre-filled as `"Iran"`), and handles split 1-character OTP boxes.

### 3.3 Gmail Zero-Seen Guarantee (`crates/node/src/connectors/gmail.rs`)
* Connects over `tokio-rustls` to `imap.gmail.com:993` and opens the mailbox exclusively with RFC 3501 **`EXAMINE INBOX`** (read-only selection—the IMAP server is forbidden by RFC 3501 §6.3.2 from ever setting the `\Seen` flag), combined with `UID FETCH <uid> (BODY.PEEK[HEADER.FIELDS (FROM SUBJECT)])` and `IDLE` push.

### 3.4 Tauri v2 Android Lifecycle & `RemoteInput` Ordering (`plugins/android-notif`)
* **WebView Independence:** When a user swipes the Tauri UI closed on Android, `MainActivity` and its WebView are destroyed, while `NotifListenerService` (`android.service.notification.NotificationListenerService`) stays bound by the OS 24/7. Therefore, `NotifListenerService.kt` maintains its own `OkHttp` WebSocket (`/ws/node`) + HTTP `POST /api/ingest` fallback using credentials stored in `SharedPreferences` (`configureBackgroundSync`).
* **Never Prematurely Cancel Notifications:** Calling `cancelNotification(sbn.key)` *before* firing `action.actionIntent.send(...)` invalidates Android's `RemoteInput` token and causes inline Quick Reply to fail. On the phone, noisy apps should have their OS notification channels set to **Silent & Minimized**; `NotifListenerService` caches `PendingIntent` + `RemoteInput` in memory and only calls `cancelNotification(sbn.key)` *after* sending a Quick Reply.
* **Android SDK Matrix:** `minSdk = 24` (Android 7.0+) and `compileSdk = 36` (required by Tauri 2.13's `:tauri-android` library), using Kotlin 2.2+ `compilerOptions { jvmTarget = JvmTarget.JVM_1_8 }` and `consumer-rules.pro` to prevent R8 from stripping `@TauriPlugin` / `@Command` / `@InvokeArg` classes in release builds.

---

## 4. Monorepo Structure & File Map

Pure Rust Cargo Workspace (`Cargo.toml` at root; `default-members` excludes `src-tauri` so server Docker builds never pull Linux GTK desktop dependencies):

```text
notifigator/
├── Cargo.toml                        # Workspace root (core, node, ui, src-tauri)
├── Dockerfile                        # Multi-stage build: notifigator-node + Trunk WASM UI -> debian:bookworm-slim
├── PROJECT_CONTEXT.md                # This architecture & handoff document
├── README.md                         # Quick-start & Portainer instructions
├── .github/workflows/
│   ├── docker-publish.yml            # Builds & pushes ghcr.io/rahiqi/notifigator-node:latest on push to main
│   └── release-clients.yml           # Builds Windows x64 (.msi, NSIS .exe, portable .exe) & signed Android .apk on v* tags
├── crates/
│   ├── core/                         # Shared WASM-safe crate imported by BOTH server node and Leptos UI
│   │   └── src/lib.rs                # Platform, Priority, NotificationEvent, SHA-256 dedup_key, RTL detector, WS enums
│   └── node/                         # Unified Server Binary (`notifigator-node`)
│       └── src/
│           ├── main.rs               # Boots `hub` listener, `agent` loop, or both in-process
│           ├── config.rs             # Env-driven NodeConfig (NODE_ID, NODE_ROLES, ENABLED_CONNECTORS, etc.)
│           ├── db.rs                 # SQLite `HubDb` (ON CONFLICT(dedup_key) DO NOTHING) & `AgentOutbox` + secrets store
│           ├── hub.rs                # Axum HTTP/WS Hub (/health, /api/ingest, /api/notifications, /ws/node, /ws/client)
│           ├── agent.rs              # Outbound WS reconnect loop, batch outbox flushing/acking, action execution router
│           └── connectors/
│               ├── mod.rs            # Shared `ConnectorContext` (live status updates, auth input channel, outbox emit)
│               ├── gmail.rs          # Read-only IMAP EXAMINE + BODY.PEEK + IDLE connector
│               ├── pinchtab.rs       # Zero-Seen Eitaa, Bale & X browser connector + live screenshot/OTP relay
│               ├── telegram.rs       # Telegram update poller + Quick Reply + `demo` bilingual event generator
│               └── obscura.rs        # On-demand URL -> Markdown unfurler via Obscura sidecar
├── apps/
│   └── client/
│       ├── ui/                       # Leptos 0.7 CSR (WASM) + Tailwind CSS (`Inter` + `Vazirmatn` Persian font)
│       │   ├── index.html            # Trunk entry point
│       │   └── src/main.rs           # Unified Inbox, RTL/LTR cards, Quick Reply, Nodes & Auth OTP/QR Control Plane
│       └── src-tauri/                # Tauri v2 Cross-Platform Shell (Windows, macOS, Linux, Android)
│           ├── tauri.conf.json       # Bundle config, icons, Trunk build hook
│           ├── tauri.ci.json         # CI override (`beforeBuildCommand: ""` when UI is prebuilt)
│           ├── src/lib.rs            # Desktop System Tray + Android plugin registration
│           └── plugins/android-notif/ # Custom Tauri v2 Mobile Plugin
│               ├── src/lib.rs        # Rust plugin bridge
│               └── android/          # Kotlin `NotifListenerService.kt` & `AndroidNotifPlugin.kt`
└── deploy/
    ├── portainer-stack.yml           # Universal base stack (used alone on Agent VPS, or merged on Hub)
    └── traefik.yml                   # Compose overlay attaching Hub to existing external Traefik network + TLS labels
```

---

## 5. Wire Protocol & Deduplication Specification

### 5.1 Cross-Node Deduplication (`NotificationEvent::compute_dedup_key`)
Implemented identically in Rust (`crates/core/src/lib.rs`) and Kotlin (`NotifListenerService.kt`) so duplicate alerts arriving from both Phone and Server within the same 60-second bucket collapse into a single row (`ON CONFLICT(dedup_key) DO NOTHING`):
* `bucket = floor_div(created_at_ms, 60_000)` (little-endian 8 bytes)
* `SHA-256("{platform_slug}|{sender_lower}|{thread_lower}|{joined_trimmed_lines}|" || le_bytes(bucket))[0..16]` hex-encoded (32 hex chars).

### 5.2 Store-and-Forward Durability (`NodeToHubMessage` / `HubToNodeMessage`)
1. Connector calls `ctx.emit_event(event)` → written synchronously to local `agent_<node_id>_outbox.db`.
2. Agent sends `NodeToHubMessage::IngestBatch { events }` over `/ws/node`.
3. Master Hub inserts into `hub.db`, broadcasts `NotificationUpserted` to connected UI clients, and replies `HubToNodeMessage::AckBatch { event_ids }`.
4. Agent deletes `event_ids` from `outbox` **only after** receiving `AckBatch`. If international connectivity drops, zero notifications are lost.

### 5.3 Action & Interactive Auth Routing (`ClientToHubMessage::DispatchAction`)
Every `NotificationEvent` carries `origin_node_id` (and every `NodeInfo` lists its `ConnectorStatus`). When a user triggers:
* `UserAction::QuickReply { event_id, platform, native_ref, reply_text }`
* `UserAction::SubmitConnectorAuth { connector_id, secret_or_code }` *(including `"__SWITCH_TO_PHONE__"` and `"__REFRESH_SCREEN__"` for PinchTab connectors)*
* `UserAction::ToggleConnector { connector_id, enabled }`
* `UserAction::UnfurlSummary { event_id, url }`

The Hub looks up `target_node_id` in its active WebSocket registry, sends `HubToNodeMessage::ExecuteAction`, and relays `NodeToHubMessage::ActionCompleted` back to all UI clients.

---

## 6. Build, CI & Portainer Reference

* **VPN / MTU Cargo Note:** Always keep `CARGO_HTTP_MULTIPLEXING=false` in Dockerfiles and local container builds when building over tunnels/VPNs to prevent Cargo from hanging on `Updating crates.io index`.
* **Domestic Registry Mirror:** `deploy/portainer-stack.yml` prefixes Docker Hub images with `${DOCKER_REGISTRY:-docker.arvancloud.ir/}` so Iran hosts pull seamlessly; on foreign VPS hosts, set `DOCKER_REGISTRY=docker.io/`. `notifigator-node` pulls from `${GHCR_REGISTRY:-ghcr.io/}rahiqi/notifigator-node:latest`.
* **Traefik Multi-Network Rule (`deploy/traefik.yml`):** Keep `"traefik.docker.network=${TRAEFIK_NETWORK:-traefik}"` so Traefik never picks the internal `default` compose network IP (which would cause `504 Gateway Timeout`).

---

## 7. Implementation Status & Next Roadmap Phases

### Completed (Phases 1–4 MVP)
- [x] **Phase 1:** Cargo monorepo, `notifigator-core` models/dedup/RTL detector, unified `notifigator-node` (`hub`, `agent`, `hub,agent`), SQLite Hub DB & Agent store-and-forward outbox.
- [x] **Phase 2:** Tauri v2 + Leptos 0.7 WASM UI (`Unread`, `All Inbox`, `Archived`, `Nodes & Auth`, `Connection`), bilingual RTL/LTR rendering, Desktop System Tray, bundled Web UI fallback on Hub.
- [x] **Phase 3:** Read-only Gmail IMAP (`EXAMINE` + `BODY.PEEK` + `IDLE`), PinchTab Zero-Seen connector for Eitaa/Bale/X with live screenshot & Phone/OTP login control plane, Telegram Bot/Relay stream + Quick Reply, Obscura Markdown unfurler, and `demo` simulator.
- [x] **Phase 4:** Tauri v2 Android `NotificationListenerService` Kotlin plugin (`MessagingStyle` stacked lines, `RemoteInput` Quick Reply, `PendingIntent` deep-linking, background `OkHttp` sync) + GitHub Actions CI for GHCR Docker image, Windows `x64` installers, and signed Android `.apk`.

### Next Planned Roadmap (Phase 5 & Beyond — Pickup Points for Next AI Session)
1. **End-to-End Verification & Refinement of Live Eitaa / Bale Logins & Notification Hooks:**
   * Verify Eitaa Web (`tweb` WebK) DOM selectors on OTP / 2FA password screens and confirm real-time incoming DM/group/channel notifications fire `window.Notification` reliably while unfocused (adding IndexedDB/WebSocket worker fallback listener if any silent channel post skips `window.Notification`).
2. **Full Personal Telegram User MTProto Connector (`grammers-client`):**
   * Upgrade `crates/node/src/connectors/telegram.rs` from Bot API polling to full personal user MTProto (`grammers-client` with `TELEGRAM_API_ID` & `TELEGRAM_API_HASH`), wiring `PhoneNumber -> OtpCode -> TwoFactorPassword` directly into the existing `ConnectorAuthState::AwaitingInput` UI flow and persisting the session in `/data/telegram.session` (without calling `ReadHistory` so personal DMs stay unread).
3. **Two-Way Quick Reply for Eitaa & Bale via PinchTab Accessibility Snapshots:**
   * Implement `UserAction::QuickReply` inside `pinchtab.rs` using PinchTab's token-efficient accessibility snapshot (`/snapshot?filter=interactive`) + `/action` (`fill` / `click`) when the user intentionally replies (where marking the thread as read is expected).
4. **Phase 5 — AI Triage, Smart Digests & Priority Rules ("Premium" Agentic Layer):**
   * Integrate an OpenAI-compatible / Gemini / local Ollama endpoint into `notifigator-node`:
     * Auto-classify incoming notifications into `Priority::{Urgent, High, Normal, Low}`.
     * Auto-unfurl shared URLs via the `Obscura` sidecar (`POST /evaluate` / CLI markdown dump) and attach a 2-line TL;DR in `summary_markdown`.
     * Generate scheduled or on-demand **"Channel & Group Digests"** summarizing noisy Telegram/Eitaa/Bale channels into one card.
5. **Client Quality-of-Life & Scale Polish:**
   * Add SQLite `FTS5` full-text search + cursor pagination on `hub.db` (`/api/notifications?before=...&q=...`).
   * Add custom alert rules on Desktop & Android (e.g., only trigger native OS sound/toast when `priority == Urgent` or sender matches VIP whitelist).
   * Optional custom `ANDROID_KEYSTORE_BASE64` secret setup in GitHub Actions so Android `.apk` upgrades install seamlessly over previous versions without uninstalling.
