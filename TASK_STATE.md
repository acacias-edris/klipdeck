# TASK_STATE.md — KlipDeck Externalized State

> Track all progress & dependencies here — NEVER rely on `/swarm` chat memory. Tags: `[todo]`, `[in-progress]`, `[review]`, `[blocked]`, `[merged]`.

## Active Snapshot
- **Current Milestone:** M6 — Discord Krisp + Silent-Zero Privacy Health Check Wizard, Opt-In Auto-PTT, Auto-Profiles & Unit Tests (`[review]`)
- **Last Completed Commit:** `53db5f1` (`feat(m1): lock polished Visual North Star checkpoint`)
- **Active Antigravity Account:** `Acc2` | **Last `/usage` Reading:** `not measured in session`
- **Next Recommended Account:** `Acc1` (rotate to `Acc2` when `/usage` drops below 25%, or below 45% before Micro-`/swarm`)

## Milestone Backlog & Dependencies
- [x] **M0:** Phase 0 Workspace Scaffold, Linux PipeWire Dev Deps & `DESIGN_SYSTEM.md` `[merged]`
- [x] **M1:** Visual North Star (Tokens + Primitives + Desktop Deck + Mobile PWA Grid + `Ctrl+K` Fuzzy Search UI + Motion Pass) — *Blocked by: M0* `[merged]`
- [ ] **M2:** Locked Contracts (`protocol.rs`/`protocol.ts`), SQLite + Pure-Rust DSP Engine (5 ms de-click, smoothed atomics, 80 Hz HPF + 480-sample RNNoise FIFO + Gate, 64 KB header + disk-stream cache, 30s Clipper) — *Blocked by: M1* `[review]`
- [ ] **M3:** OS Audio Backends — Linux PipeWire & Windows WASAPI in Parallel Micro-`/swarm` (Watchdog >500 ms dummy-clock fallback, adaptive clock-drift resampling, BT HFP 16 kHz decoupling, Process Loopback) — *Blocked by: M2* `[review]`
- [ ] **M4:** Embedded Axum `0.8.9` Server, QR Auth, mDNS & USB ADB Reverse Fallback — *Blocked by: M2* `[review]`
- [ ] **M5:** Full UI-to-Rust Wiring, Mobile WebSocket, `Ctrl+K` Search & 3-Tap Live Friend Clipper (Micro-`/swarm`) — *Blocked by: M3, M4* `[review]`
- [ ] **M6:** Discord Krisp + Silent-Zero Privacy Health Check Wizard, Opt-In Anti-Cheat-Safe Auto-PTT, Auto-Profiles & Unit Tests — *Blocked by: M5* `[review]`
- [ ] **M6.5:** Full Desktop & Android UI/Theme Refinement (Controlled `DESIGN_SYSTEM.md`/`tokens.css` overhaul, Tauri v2 desktop polish, Android PWA edge-to-edge/safe-area/haptics, Dual-Model Visual QA) — *Blocked by: M6* `[todo]`
- [x] **M7:** GitHub Actions CI (Linux AppImage/`.deb` + Windows NSIS) & Final Audit — *Blocked by: M6.5* `[merged]`

## Known Issues / Open Visual QA Defects
- None blocking M2; live engine auto-ducking cap slide (`M7` in the motion pass) awaits `protocol.rs`/`protocol.ts` duck-active state in M2/M5.

## Handoff Notes for Next Session
- M1 Visual North Star, hardware-style pad/mixer polish, and `motion.css` / `rAF` motion pass (with 5 Vitest test files / 7 passing tests) are complete and verified.
- Start M2 by locking `crates/klipdeck-core/src/protocol.rs` and `packages/shared-ui/src/types/protocol.ts` (include clip start timestamp / duration, per-voice stop/choke/panic, 20 Hz meter frames, and duck active/inactive state), then build SQLite WAL persistence (`db.rs`), `.klipdeck` ZIP pack I/O (`pack.rs`), and the pure-Rust 48 kHz DSP engine.
- Keep `.cargo/config.toml` set to `[build]\njobs = 2` so M3 parallel Micro-`/swarm` never thrashes 8 GB RAM + swap.
- M4 (`crates/klipdeck-server` + `scripts/adb-usb-bridge.sh`) implemented & verified (`start_server`, `ServerConfig`, `ServerHandle`, Axum `0.8.9` `/{id}` routes, `rust-embed` PWA assets, 256-bit constant-time QR/WS auth, 20 Hz VU + immediate event broadcast, 5 s Ping/Pong heartbeat, mDNS `_klipdeck._tcp.local.`, VPN warning + `adb reverse` helpers). Ready for M5 Tauri wiring.
- M5 (`src-tauri`, `apps/desktop`, `apps/mobile-pwa`) implemented via `/swarm` and verified (`[review]`): SQLite + AudioBackend + Axum `47821` managed in Tauri `AppState` with tray teardown, desktop Tauri IPC + QR/Clipper modals + `Ctrl+K` palette, mobile WebSocket + OLED dim + 3-Tap Live Friend Clipper, all Rust & JS checks passing (`36/36` Rust tests, `14/14` JS tests, `impeccable detect` 0 findings).
- M6 (`src-tauri/src/health.rs`, `src-tauri/src/ptt.rs`, `src-tauri/src/lib.rs`, `apps/desktop/src/views/SetupWizard.tsx`, `apps/desktop/src/views/DeckStudio.tsx`, `packages/shared-ui/src/components/__tests__/`, `apps/mobile-pwa/src/hooks/__tests__/useDeckSocket.test.ts`) verified (`[review]`): 15-Second Audio Health Check + 400 ms loopback tone + Discord Krisp/Echo/AGC checklist + silent-zero privacy detector, opt-in per-profile Auto-PTT (default OFF, 100 ms release tail, Riot Vanguard/Faceit/EAC/BattlEye advisory), 1 Hz Auto-Profile foreground window matcher, locked contracts & `tokens.css` verified unmodified, `54` Rust workspace tests passed, `28` JS Vitest tests passed, `pnpm --filter @klipdeck/mobile-pwa build`, `pnpm typecheck`, `pnpm lint`, and `pnpm build` all exited `0`.
