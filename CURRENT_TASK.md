# CURRENT_TASK.md — Milestone 6: Health Check Wizard, Opt-In Auto-PTT, Auto-Profiles & Unit Tests

## Execution Metadata
- **Assigned Platform:** Google Antigravity Desktop App (`Acc1` or `Acc3` with `/usage >= 35%`, `Gemini 4 Hydrogen`, `/effort Medium`)
- **Execution Mode:** `/run-workflow` (Stage 1 `parallel()` isolated modules -> Stage 2 `pipeline()` wiring + full verification gate)
- **Locked Contracts (Read-Only):** `crates/klipdeck-core/src/protocol.rs`, `packages/shared-ui/src/types/protocol.ts`, `crates/klipdeck-audio/src/backend.rs`, `packages/shared-ui/src/styles/tokens.css`

## Stage 1: Parallel Isolated Modules (`parallel()`)
| Task | Owns (Editable Files) | MUST NOT Touch | Deliverable |
| :--- | :--- | :--- | :--- |
| **Task A** | `src-tauri/src/health.rs` | `lib.rs`, `ptt.rs`, `crates/**`, `apps/**`, `packages/**` | 15-Second Audio Health Check engine: detects virtual mic (Linux PipeWire `"KlipDeck Virtual Mic"` / Windows VB-Cable), Bluetooth HFP 8/16 kHz mono trap, Windows Exclusive Mode risk, `CallbackWatchdog` status, and `silent_zero_mic_detected` (pure `0.0` digital silence across 500 ms for OS mic privacy blocks); plays a 400 ms diagnostic test tone for loopback verification; returns structured health check report + Discord Krisp/Echo Cancellation/AGC checklist; includes Rust unit tests. |
| **Task B** | `src-tauri/src/ptt.rs` | `lib.rs`, `health.rs`, `crates/**`, `apps/**`, `packages/**` | Opt-in per-profile Auto Push-to-Talk (defaults **OFF** globally; holds configured PTT key while any SFX voice plays + 100 ms release tail via standard OS input APIs — never DLL injection or game process hooking — with explicit anti-cheat warning metadata for Riot Vanguard/Faceit/EAC/BattlEye) + lightweight 1 Hz foreground-window matcher emitting `AutoProfileSwitch` for configured apps (Discord, Valorant, CS2, OBS, Foundry VTT, Zoom) + Rust unit tests. |
| **Task C** | `apps/desktop/src/views/SetupWizard.tsx`, `apps/desktop/src/views/SetupWizard.module.css`, `packages/shared-ui/src/components/__tests__/*.test.tsx`, `apps/mobile-pwa/src/hooks/__tests__/useDeckSocket.test.ts` | `src-tauri/**`, `crates/**`, `DeckStudio.tsx`, `tokens.css` | 3-step Setup & Audio Health Check Wizard UI using strictly `tokens.css` (Step 1: Virtual Mic & OS Privacy Silent-Zero Check; Step 2: Live 400 ms Loopback Test & BT HFP/Exclusive Mode diagnostics; Step 3: Interactive Discord Krisp/Echo Cancellation/AGC checklist) handling Default, Loading, Empty, Error, and Focus-Visible states; plus Vitest unit tests covering `PadButton`, `PanicBar`, `FaderSlider`, and `useDeckSocket` backoff/reconnect + `visibilitychange` resync. |

## Stage 2: Sequential Wiring & Deterministic Verification (`pipeline()`)
1. Wire `mod health; mod ptt;` and Tauri commands (`run_audio_health_check`, `get_ptt_config`, `set_ptt_config`, `get_auto_profile_rules`, `set_auto_profile_rules`) in `src-tauri/src/lib.rs`, and hook the **Setup / Audio Health Wizard** button + **Opt-In Auto-PTT per-profile toggle (with visible Riot Vanguard / kernel anti-cheat warning banner)** into `apps/desktop/src/views/DeckStudio.tsx`.
2. Run full deterministic verification gate until exit 0.

## Deterministic Definition of Done
- [ ] `CARGO_BUILD_JOBS=2 cargo test --workspace` passes 100% (including `health.rs` and `ptt.rs` tests)
- [ ] `pnpm --filter mobile-pwa build && pnpm typecheck && pnpm lint && pnpm test && pnpm build` exits 0
- [ ] `npx impeccable detect packages/shared-ui/src apps/desktop/src apps/mobile-pwa/src` reports zero new P0 violations
- [ ] Live `pnpm tauri dev` test verifies Health Check Wizard detects PipeWire virtual mic and Auto-PTT defaults OFF
