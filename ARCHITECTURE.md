# ARCHITECTURE.md — KlipDeck System Blueprint

## 1. Product Scope & Core Principles
- **100% Local-First & Zero-Login:** No cloud servers, no mandatory accounts, no telemetry. All boards, metadata, and audio live locally (`~/.local/share/klipdeck` on Linux, `%APPDATA%\klipdeck` on Windows).
- **Resource Target:** `<80 MB` idle RAM, `<1%` idle CPU, `<25 ms` perceived phone tap-to-audio latency (`<2 ms` over USB `adb reverse`).
- **v1 Explicit Non-Goals:** No real-time AI voice cloning, no custom Windows kernel WDM/WaveRT driver in v1 (uses native PipeWire on Linux and guided VB-Cable on Windows), no VST3 hosting, no embedded Electron browser.

## 2. Four Isolated Concurrency Domains
1. **OS Real-Time Audio Thread (`crates/klipdeck-audio`, dedicated high-priority `std::thread`, NEVER Tokio):**
   - **Linux (`linux_pipewire.rs`):** `pipewire 0.10.1` `MainLoop` registering Virtual Mic (`media.class = Audio/Source/Virtual`, `Direction::Output`, explicit `FL`/`FR`), Physical Mic Capture, Local Monitor Output, and Per-App Stream Capture.
   - **Windows (`windows_wasapi.rs`):** `wasapi 0.21.0` event-driven shared-mode mic capture, virtual-mic render (VB-Cable), headphone monitor render, per-app Process Loopback capture (`Discord.exe` PID), `IMMNotificationClient` hot-plug listener, and adaptive clock-drift resampling across independent hardware crystals.
   - **Watchdog Supervisor (`backend.rs`):** Monitors atomic callback heartbeats; if stalled `>500 ms`, tears down stale handles, switches to a dummy silent clock so UI/previews stay responsive, and hot-rebinds automatically.
   - **Silent-Zero Mic Detector:** Flags `0.0` digital silence across 500 ms to diagnose Windows 11/OS mic privacy blocks.
2. **Locked 48 kHz Stereo `f32` DSP Mixer Graph (`mixer.rs`, `denoise.rs`, `decoder.rs`, `clipper.rs`):**
   - Endpoint I/O resamples asynchronously at the boundary (isolating 8/16 kHz Bluetooth HFP and 44.1/96 kHz devices from internal DSP math).
   - **Bus 1 (Physical Mic):** `80 Hz HPF -> 480-sample (10 ms) FIFO Adapter -> nnnoiseless (RNNoise) -> Soft Expander/Gate -> Speech Envelope Detector (Sidechain Ducking) -> Virtual Mic Out` (muted in Local Monitor by default).
   - **Bus 2 (Ambience / Loops):** Hybrid 64 KB RAM header + lock-free `ringbuf` disk streaming -> Seamless A/B Crossfade -> Choke Group -> Auto-Ducking Attenuator (`-10 dB` when Bus 1 speaks) -> Dual Out (Virtual Mic + Local Monitor).
   - **Bus 3 (Overlapping SFX):** Up to 16 simultaneous voices (`OneShot | Restart | Toggle | Hold | Loop`), `-14.0 LUFS` offset (`ebur128`), 5 ms de-click ramp on stop/choke/panic, exponential per-sample parameter smoothing -> Post-FX Summing -> `-1.0 dBTP` Brickwall Limiter.
   - **Live Clipper (`clipper.rs`):** 30-second 48 kHz stereo `f32` rolling ring buffer (~11.5 MB RAM) fed strictly by Discord/target-app loopback -> 120-bar peak summary -> lossless trim-to-WAV export.
3. **Tokio Async Server (`crates/klipdeck-server`):**
   - Embedded `axum 0.8.9` (`/{id}` routes) serving `apps/mobile-pwa/dist` via `rust-embed`, 256-bit ephemeral QR session auth, bidirectional WebSockets (`<5 ms` dispatch to lock-free audio queue, 20 Hz VU meter broadcast), `mdns-sd 0.22.0` LAN advertising (`_klipdeck._tcp.local.`), VPN interface warnings, and Android USB `adb reverse tcp:47821 tcp:47821` bridge.
4. **Tauri v2 Desktop Shell (`src-tauri`):**
   - System tray, `tauri-plugin-global-shortcut`, typed IPC commands (`invoke`/`emit`), 15-second Discord Krisp & Silent-Zero Health Check Wizard (`health.rs`), opt-in per-profile Auto Push-to-Talk with anti-cheat warning (`ptt.rs`), and 1 Hz foreground-window Auto-Profile Switcher.

## 3. Workspace Layout & Locked Contracts
- `crates/klipdeck-core`: `protocol.rs` (**LOCKED in M2**), `db.rs` (SQLite WAL), `pack.rs` (`.klipdeck` ZIP with Zip-Slip protection).
- `crates/klipdeck-audio`: `backend.rs` (**LOCKED in M2**), `mixer.rs`, `decoder.rs`, `denoise.rs`, `clipper.rs`, `linux_pipewire.rs`, `windows_wasapi.rs`.
- `crates/klipdeck-server`: `routes.rs`, `ws.rs`, `discovery.rs`.
- `src-tauri`: `main.rs`, `lib.rs`, `ptt.rs`, `health.rs`.
- `packages/shared-ui`: `styles/tokens.css` (**LOCKED in M1**), `types/protocol.ts` (**LOCKED in M2**), shared React primitives.
- `apps/desktop`: Desktop Deck Studio (`Ctrl+K` fuzzy search, Mixer Console, QR Modal, Setup Wizard).
- `apps/mobile-pwa`: Zero-install QR Phone/Tablet Pad Grid, Touch Mixer, 3-Tap Live Clipper Trim, OLED Battery Saver.
