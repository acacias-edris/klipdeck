# AGENTS.md — KlipDeck Engineering & Execution Contract

## Project Stack (Verified Late 2026)
- **Desktop Shell:** Tauri v2 (`tauri ^2.12`, Rust `>= 1.90`, `tauri-plugin-global-shortcut 2.4.1`)
- **Audio Core (`crates/klipdeck-audio`):** `pipewire 0.10.1` (Linux), `wasapi 0.21.0` (Windows), `symphonia 0.6.1`, `rubato 5.0.1`, `ebur128 0.1.11`, `nnnoiseless 0.5.2`, `ringbuf 0.6.0`
- **Local Server (`crates/klipdeck-server`):** `axum 0.8.9`, `tokio 1.44+`, `mdns-sd 0.22.0`
- **Frontend (`apps/desktop`, `apps/mobile-pwa`, `packages/shared-ui`):** React 19, TypeScript, Vite 6, CSS Modules + `packages/shared-ui/src/styles/tokens.css`
- **Testing:** `cargo test --workspace`, `pnpm typecheck`, `pnpm lint`, `pnpm test`, `pnpm build`

## Mandatory Read Order Before Any Edit
1. Read `AGENTS.md` (this file)
2. Read `DESIGN_SYSTEM.md` (for any UI change)
3. Read `TASK_STATE.md` (current milestone, completed work, blockers)
4. Read `CURRENT_TASK.md` (exact scope, execution mode, and file-ownership boundaries)

## Non-Negotiable Engineering & Real-Time Audio Rules
1. **Real-Time Audio Thread Safety & Anti-Artifact DSP:**
   - NEVER allocate memory (`Vec::push`, `String::from`, `Box::new`), acquire a `Mutex`, perform disk/network I/O, or call `println!` inside any PipeWire or WASAPI audio callback. Use lock-free `ringbuf 0.6.0` SPSC queues and atomics exclusively.
   - Apply a **5 ms de-click linear/cosine fade** whenever `PanicStopAll`, choke-group cut-offs, or `ReleasePad` stops an active voice.
   - Smooth all atomic parameter changes (bus volume, per-pad gain, auto-ducking attenuation) exponentially per sample to eliminate zipper noise.
2. **Fixed 48 kHz Internal Graph, Vocal Chain Order & Endpoint Isolation:**
   - Keep the entire internal DSP mixer locked at **48 kHz stereo `f32`**. Decouple physical mic, headphone monitor, and virtual mic endpoints via asynchronous resampling (`rubato 5.0.1` / adaptive clock-drift compensation) so separate hardware crystals never drift into xruns and Bluetooth HFP 16 kHz / 8 kHz switches never destabilize filters.
   - Enforce strict vocal chain order on Bus 1 (Physical Mic): `80 Hz HPF -> 480-sample (10 ms) FIFO frame adapter -> nnnoiseless (RNNoise) -> Soft Expander/Gate -> Speech Envelope Detector (sidechain ducking) -> Post-FX Summing w/ Soundboard -> -1.0 dBTP Brickwall Limiter`.
   - Keep voice monitoring muted by default in Local Monitor Out to prevent speech-jammer latency feedback.
3. **Hybrid RAM Streaming Budget (`<80 MB` Idle):**
   - NEVER preload full decoded clips for the entire library into RAM. Store metadata, pre-computed `-14.0 LUFS` offsets, and compact peak arrays in SQLite (`db.rs`).
   - Cache only the **first 64 KB pre-decoded PCM header** of active-board pads in RAM for 0 ms trigger latency, and stream clip tails from disk on a background I/O thread via lock-free SPSC ring buffers.
4. **Hardware Resilience & Watchdog Supervisor:**
   - `pipewire-rs` MUST run on its own dedicated OS thread (`std::thread::spawn`), NEVER inside a Tokio async task. Always set explicit channel positions (`FL`/`FR`) so virtual mics never play left-channel-only.
   - Both OS backends MUST run a **watchdog supervisor thread**: if an audio callback stalls for `>500 ms` (USB unplug, sleep/wake, DisplayPort hijack, Exclusive Mode steal), cleanly tear down dead handles, fall back to a dummy silent clock so UI/previews stay responsive, and hot-rebind automatically when devices return.
5. **OS Input, Hotkey & Anti-Cheat Boundaries:**
   - The QR Phone PWA (LAN + USB `adb reverse`) is the primary trigger surface (immune to Windows UIPI Admin-game hotkey blackouts and Linux Wayland X11-hook isolation).
   - Auto Push-to-Talk (`SendInput` / OS key injection) MUST be **opt-in per profile** with a visible warning for strict kernel anti-cheat titles (Riot Vanguard, Faceit, EAC, BattlEye). Never hook or inject into game processes.
6. **Axum 0.8 Route Syntax:** Always use brace parameters (`/{id}`), NEVER legacy `/:id`.
7. **Design System Lock:** Never invent ad-hoc hex colors, arbitrary border radii, or inline style hacks. Use only semantic CSS variables from `packages/shared-ui/src/styles/tokens.css`. Installed UI skills (`emil-design-eng`, `impeccable`, `web-design-guidelines`, `react-best-practices`) guide motion, accessibility, and refinement, but `DESIGN_SYSTEM.md` and `packages/shared-ui/src/styles/tokens.css` always take precedence on colors, fonts, radii, and CSS Modules.
8. **Strict File Ownership (`/swarm` & `/run-workflow`):** Edit ONLY files listed under your `owns:` scope in `CURRENT_TASK.md`. Never modify files under `MUST NOT touch:` or locked contract files (`protocol.rs`, `protocol.ts`, `tokens.css`). If a contract gap blocks you, post `[blocked]` and wait.
9. **No Mock Leaks:** Dummy soundboard data lives strictly inside `apps/desktop/src/mocks/` or test fixtures — never hardcode mock pads into production store/socket paths.
10. **Deterministic Verification Gate:** Before marking any task `[review]` or complete, run and pass:
    ```bash
    CARGO_BUILD_JOBS=2 cargo check --workspace && CARGO_BUILD_JOBS=2 cargo test --workspace && pnpm typecheck && pnpm lint && pnpm test && pnpm build
    ```
11. **File Hygiene:** Never create scratch planning `.md` files in the repo root. Keep screenshots inside gitignored `qa-screenshots/`. Never commit `.env` or real tokens.
12. **Beginner Architecture Summary:** End every completed milestone with a concise 5-bullet plain-English summary explaining what files changed, why each design decision was made, and how audio/data flows.
