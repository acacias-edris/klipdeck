# CURRENT_TASK.md — Milestone 4: Embedded Axum 0.8.9 Server, QR Auth, mDNS & USB ADB Reverse

## Execution Metadata
- **Assigned Platform:** Google Antigravity Desktop App (`Acc2` or `Acc3` if `/usage < 30%`, `Gemini 4 Hydrogen`, `/effort Medium`)
- **Execution Mode:** `/goal` (sequential Axum routes -> WebSocket hub -> mDNS/QR/ADB discovery -> integration tests)
- **Locked Contracts (Read-Only):** `crates/klipdeck-core/src/protocol.rs`, `crates/klipdeck-audio/src/backend.rs`, `packages/shared-ui/src/types/protocol.ts`, `packages/shared-ui/src/styles/tokens.css`

## Objective
Implement `crates/klipdeck-server` and `scripts/adb-usb-bridge.sh` for zero-install local QR phone pairing, authenticated sub-15 ms WebSocket command/meter streaming, mDNS LAN discovery with VPN warnings, and Android USB `adb reverse` fallback.

## Exact File Ownership & Deliverables
1. **`crates/klipdeck-server/src/routes.rs` (Axum `0.8.9` — strictly `/{id}` syntax, NEVER `/:id`):**
   - Embed `apps/mobile-pwa/dist` via `rust-embed = "8.14"` (`#[derive(Embed)]` with graceful empty/fallback handling in debug/tests when `dist` is absent, plus accurate MIME types and SPA fallback to `index.html`).
   - `GET /api/health`: returns server version, bound port, active client count, and audio watchdog/health snapshot.
   - `POST /api/pair/verify`: constant-time verification of the 256-bit ephemeral QR session token; returns `200 OK` + session token/cookie or `401 Unauthorized`.
   - `GET /api/clips/{id}/waveform`: returns compact 120-bar peak waveform JSON for the requested clip snapshot ID (authenticated).
   - `POST /api/pads/upload`: authenticated multipart upload accepting phone-shared audio files (`.mp3`, `.wav`, `.ogg`, `.flac`, `.opus`, `.m4a`) with strict filename sanitization (reject `..`, path separators, null bytes, disallowed extensions, and files exceeding size cap).
   - `GET /ws`: upgrades to WebSocket ONLY when `?token=<valid-session-token>` (or valid auth header/cookie) matches in constant time; rejects invalid/missing tokens with `401 Unauthorized`.
2. **`crates/klipdeck-server/src/ws.rs`:**
   - Bidirectional WebSocket handler decoding `klipdeck_core::protocol::ClientCommand` JSON into lock-free audio mixer/clipper command dispatch (<5 ms dispatch path, zero blocking locks on audio threads).
   - Broadcasts `ServerEvent::VuLevels` at 20 Hz plus immediate `StateSync`, `PadProgress`, `ClipPreviewReady`, and `AudioHealthStatus` (including `silent_zero_mic_detected` and `watchdog_state`) to all connected phones/tablets simultaneously via `tokio::sync::broadcast`.
   - Implements WebSocket Ping/Pong heartbeat (5 s interval) and clean stale-client teardown so backgrounded iOS/Android browsers reconnect cleanly without leaking tasks.
3. **`crates/klipdeck-server/src/discovery.rs`:**
   - Ephemeral 256-bit CSPRNG session token generator (`rand` / `getrandom` hex/base64url).
   - `mdns-sd = "0.22"` advertiser for `_klipdeck._tcp.local.` on port `47821` (with clean shutdown on drop).
   - Non-VPN LAN IPv4 detector that flags active `tun`, `tap`, `wg`, `tailscale`, `utun`, or `zt` VPN adapters so Desktop UI can display the VPN warning + USB fallback button.
   - QR code SVG generator (`qrcode` crate) producing both the LAN pairing URL (`http://<lan-ip>:47821/?token=<tok>`) and USB loopback URL (`http://127.0.0.1:47821/?token=<tok>`).
   - Android USB bridge helper checking `adb devices` and executing `adb reverse tcp:47821 tcp:47821` on demand without blocking the Tokio runtime (`tokio::process::Command`).
4. **`crates/klipdeck-server/src/lib.rs` & `scripts/adb-usb-bridge.sh`:**
   - Export clean `ServerConfig`, `ServerHandle`, and `start_server(...)` API for M5 Tauri wiring.
   - Add executable `scripts/adb-usb-bridge.sh` helper verifying `adb` install, attached Android device authorization, and setting up `adb reverse tcp:47821 tcp:47821`.
5. **Deterministic Integration Tests:**
   - (a) Missing/invalid token on `GET /ws` and `POST /api/pair/verify` returns `401`.
   - (b) Valid token upgrades `GET /ws` and dispatches `ClientCommand::TriggerPad` and `ClientCommand::PanicStopAll` cleanly.
   - (c) Multi-client broadcast delivers state/progress events simultaneously to two connected WebSocket clients.
   - (d) `POST /api/pads/upload` rejects path traversal (`../evil.mp3`), bad extensions (`.sh`/`.exe`), and unauthenticated requests.
   - (e) QR SVG generation and ephemeral 256-bit token entropy checks pass deterministically offline.

## MUST NOT Touch
- `AGENTS.md`, `ARCHITECTURE.md`, `DESIGN_SYSTEM.md`, `DOCS_REFERENCE.md`, `crates/klipdeck-core/src/protocol.rs`, `crates/klipdeck-audio/src/backend.rs`, `packages/shared-ui/**`, `apps/**`, `src-tauri/**`.

## Deterministic Definition of Done
- [ ] `CARGO_BUILD_JOBS=2 cargo test -p klipdeck-server` passes 100%
- [ ] `CARGO_BUILD_JOBS=2 cargo check --workspace` exits 0
- [ ] Zero legacy Axum `/:id` route patterns anywhere in `crates/klipdeck-server/`
- [ ] Phone connects cleanly over LAN Wi-Fi and Android USB `adb reverse` (`http://127.0.0.1:47821`)
