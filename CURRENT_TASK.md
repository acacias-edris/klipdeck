# CURRENT_TASK.md — Milestone 3: Hardened OS Audio Backends (Linux PipeWire + Windows WASAPI)

## Execution Metadata
- **Assigned Platform:** Google Antigravity Desktop App (`Acc2`, `Gemini 4 Hydrogen`, `/effort Medium`)
- **Execution Mode:** Micro-`/swarm` (2 non-overlapping file-owning workers + 1 read-only `@verifier`)
- **Pre-Flight `/usage` Required:** `>= 40–50%` remaining on `Acc2`
- **Locked Contracts (Read-Only):** `crates/klipdeck-audio/src/backend.rs`, `crates/klipdeck-core/src/protocol.rs`, `packages/shared-ui/src/types/protocol.ts`, `packages/shared-ui/src/styles/tokens.css`

## Objective
Implement native Linux PipeWire (`pipewire 0.10.1`) and Windows WASAPI (`wasapi 0.21.0`) audio backends against the locked `AudioBackend` trait with full real-time thread safety, `CallbackWatchdog` (>500 ms dummy-clock fallback), 48 kHz endpoint isolation, adaptive clock-drift resampling, per-app loopback capture for `clipper.rs`, and OS mic-privacy silent-zero diagnostics.

## File-Ownership Slices
| Worker Role | Owns (Editable Files) | MUST NOT Touch | Deliverable |
| :--- | :--- | :--- | :--- |
| `@linux-pw` | `crates/klipdeck-audio/src/linux_pipewire.rs`, `crates/klipdeck-audio/tests/pipewire_smoke.rs` | `windows_wasapi.rs`, `backend.rs`, `protocol.rs`, `apps/**` | `PipeWireBackend` on dedicated `std::thread`, virtual mic (`Audio/Source/Virtual`, `FL`/`FR`), mic/monitor/app capture, 48 kHz boundary resampling, `CallbackWatchdog` (>500 ms dummy clock), clean `Drop` teardown |
| `@win-wasapi` | `crates/klipdeck-audio/src/windows_wasapi.rs` | `linux_pipewire.rs`, `backend.rs`, `protocol.rs`, `apps/**` | `WasapiBackend` (`#[cfg(target_os = "windows")]`), VB-Cable/BT-HFP/Exclusive Mode detection, shared event-driven mic/virtual/monitor streams, adaptive clock-drift resampling, Process Loopback (`Discord.exe` PID), `IMMNotificationClient` + `CallbackWatchdog` (>500 ms dummy clock), 500 ms pure-`0.0` `silent_zero_mic_detected` |
| `@verifier` | **Read-Only** | All source files | Run `klipdeck-audio-audit` checklist, verify `#[cfg(target_os)]` gates & file ownership, run deterministic Cargo checks/tests, bounce exact compiler/safety failures to the owning worker |

## Deterministic Definition of Done
- [ ] `klipdeck-audio-audit` reports `PASS` (zero `Mutex`, heap allocations, logging, or `unwrap()` inside audio callbacks)
- [ ] `CARGO_BUILD_JOBS=2 cargo check --workspace` exits 0
- [ ] `CARGO_BUILD_JOBS=2 cargo test -p klipdeck-audio` passes 100%
- [ ] Linux Mint PipeWire smoke test creates `"KlipDeck Virtual Mic"` cleanly and leaves zero orphaned nodes on exit
- [ ] Windows target compiles cleanly via GitHub Actions (`windows-latest`)
