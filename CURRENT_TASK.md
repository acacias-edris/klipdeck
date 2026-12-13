# CURRENT_TASK.md — Milestone 2: Locked Contracts, SQLite Store & Pure-Rust DSP Engine

## Execution Mode
- **Mode:** `/goal` (`agy` CLI, `Acc1` or `Acc2` if `/usage < 35%`, `Gemini 4 Hydrogen`, `/effort Medium`)
- **Rule:** Lock canonical cross-crate/TS contracts, SQLite storage, `.klipdeck` pack I/O, and the pure-Rust 48 kHz DSP engine. Do NOT implement OS-specific PipeWire or WASAPI streams yet (those belong to M3).

## Exact File Ownership & Deliverables
1. **Locked Cross-Language Contracts (LOCKED after M2):**
   - `crates/klipdeck-core/src/protocol.rs` and exact TypeScript mirror `packages/shared-ui/src/types/protocol.ts`:
     - `BoardProfile`, `SoundPad` (`PlayMode`: `OneShot | Restart | Toggle | Hold | Loop`, `choke_group`, `lufs_gain_db`, `loop_start_ms`, `loop_end_ms`, `peak_waveform`)
     - `ClientCommand` (`TriggerPad`, `ReleasePad`, `StopPad`, `PanicStopAll`, `SetBusGain`, `SetAutoDucking`, `RequestClipSnapshot`, `SaveTrimmedClip`)
     - `ServerEvent` (`StateSync`, `PadProgress`, `VuLevels`, `ClipPreviewReady`, `AudioHealthStatus` including `silent_zero_mic_detected` and `watchdog_state`)
2. **Local Persistence & Portable Packs (`crates/klipdeck-core/src/`):**
   - `db.rs`: Bundled `rusqlite` in WAL mode with `STRICT` tables for profiles, boards, pads, pre-computed `-14.0 LUFS` offsets, compact peak arrays, and settings.
   - `pack.rs`: Portable `.klipdeck` ZIP archive export/import with strict Zip-Slip path sanitization (reject `..`, absolute paths, and symlink escapes).
   - Export modules cleanly from `crates/klipdeck-core/src/lib.rs`.
3. **Cross-Platform Backend Trait & Watchdog (`crates/klipdeck-audio/src/backend.rs` — LOCKED after M2):**
   - Define `AudioBackend` trait, `AudioDeviceInfo`, `WatchdogStatus` (`Active`, `FallbackDummyClock`, `Rebinding`), and a reusable lock-free `CallbackWatchdog` atomic heartbeat monitor (`>500 ms` stall threshold).
4. **Hardened Pure-Rust 48 kHz DSP Engine (`crates/klipdeck-audio/src/`):**
   - `decoder.rs`: `symphonia 0.6.1` + `rubato 5.0.1` (resample 8/16/44.1/48/96 kHz mono/stereo to 48 kHz stereo `f32`) + `ebur128 0.1.11` (`-14.0 LUFS` gain offset). Implement **hybrid streaming clip loading**: cache ONLY the first **64 KB pre-decoded PCM header** of active-board pads in RAM for 0 ms trigger start, and stream clip tails from a background disk-reader thread via pre-allocated lock-free `ringbuf 0.6.0` SPSC channels.
   - `denoise.rs`: Strict Bus 1 vocal chain with zero per-frame heap allocation: `80 Hz 2nd-order Butterworth HPF` -> `480-sample (10 ms @ 48 kHz) lock-free FIFO frame adapter` -> `nnnoiseless 0.5.2` (RNNoise) -> `soft expander/noise gate`.
   - `mixer.rs`: Lock-free `ringbuf 0.6.0` command receiver, 3 buses (Bus 1: Mic via `denoise.rs` + Speech Envelope Detector; Bus 2: Ambience/Loop with choke groups; Bus 3: up to 16 simultaneous SFX voices), exponential per-sample parameter smoothing on all gain/ducking changes, **5 ms de-click linear/cosine fade-out** (240 samples @ 48 kHz) on `PanicStopAll`, choke cut-offs, and `ReleasePad`, sidechain auto-ducking (`-10 dB`), dual output mix (Virtual Mic Out vs. Local Monitor Out with mic muted in monitor by default), and `-1.0 dBTP` brickwall limiter.
   - `clipper.rs`: 30-second 48 kHz stereo `f32` rolling ring buffer (~11.5 MB RAM), 120-bar peak waveform summary generator, and lossless trim-to-WAV export.
   - Export modules cleanly from `crates/klipdeck-audio/src/lib.rs` (update `Cargo.toml` only if adding small pure-Rust helpers like `zip`/`hound` needed for `.klipdeck` or WAV export).

## MUST NOT Touch
- `AGENTS.md`, `ARCHITECTURE.md`, `DESIGN_SYSTEM.md`, `DOCS_REFERENCE.md`, `packages/shared-ui/src/styles/tokens.css`, `apps/**`, `crates/klipdeck-server/**`, `src-tauri/**`.

## Verification Gate (All Must Exit 0)
```bash
CARGO_BUILD_JOBS=2 cargo test -p klipdeck-core -p klipdeck-audio && pnpm typecheck
