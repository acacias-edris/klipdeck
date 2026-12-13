# TASK_STATE.md — KlipDeck Externalized State

> Track all progress & dependencies here — NEVER rely on `/swarm` chat memory. Tags: `[todo]`, `[in-progress]`, `[review]`, `[blocked]`, `[merged]`.

## Active Snapshot
- **Current Milestone:** M1 — Visual North Star (Tokens + Primitives + Desktop Deck + Mobile PWA Grid + `Ctrl+K` Fuzzy Search UI)
- **Last Completed Commit:** `none`
- **Active Antigravity Account:** `Acc1` | **Last `/usage` Reading:** `100% remaining`
- **Next Recommended Account:** `Acc1` (rotate to `Acc2` when `/usage` drops below 25%, or below 45% before Micro-`/swarm`)

## Milestone Backlog & Dependencies
- [x] **M0:** Phase 0 Workspace Scaffold, Linux PipeWire Dev Deps & `DESIGN_SYSTEM.md` `[merged]`
- [ ] **M1:** Visual North Star (Tokens + Primitives + Desktop Deck + Mobile PWA Grid + `Ctrl+K` Fuzzy Search UI) — *Blocked by: M0* `[review]`
- [ ] **M2:** Locked Contracts (`protocol.rs`/`protocol.ts`), SQLite + Pure-Rust DSP Engine (5 ms de-click, smoothed atomics, 80 Hz HPF + 480-sample RNNoise FIFO + Gate, 64 KB header + disk-stream cache, 30s Clipper) — *Blocked by: M1* `[todo]`
- [ ] **M3:** OS Audio Backends — Linux PipeWire & Windows WASAPI in Parallel Micro-`/swarm` (Watchdog >500 ms dummy-clock fallback, adaptive clock-drift resampling, BT HFP 16 kHz decoupling, Process Loopback) — *Blocked by: M2* `[todo]`
- [ ] **M4:** Embedded Axum `0.8.9` Server, QR Auth, mDNS & USB ADB Reverse Fallback — *Blocked by: M2* `[todo]`
- [ ] **M5:** Full UI-to-Rust Wiring, Mobile WebSocket, `Ctrl+K` Search & 3-Tap Live Friend Clipper (Micro-`/swarm`) — *Blocked by: M3, M4* `[todo]`
- [ ] **M6:** Discord Krisp + Silent-Zero Privacy Health Check Wizard, Opt-In Anti-Cheat-Safe Auto-PTT, Auto-Profiles & Unit Tests — *Blocked by: M5* `[todo]`
- [ ] **M7:** GitHub Actions CI (Linux AppImage/`.deb` + Windows NSIS) & Final Audit — *Blocked by: M6* `[todo]`

## Known Issues / Open Visual QA Defects
- None yet.

## Handoff Notes for Next Session
- Initialize Git repo and install Linux Mint system packages (`libpipewire-0.3-dev`, `libspa-0.2-dev`, `libclang-dev`, `libwebkit2gtk-4.1-dev`) before running `cargo check`.
- Keep `.cargo/config.toml` set to `[build]\njobs = 2` so M3 parallel Micro-`/swarm` never thrashes 8 GB RAM + swap.
