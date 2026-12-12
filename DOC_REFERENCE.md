# DOCS_REFERENCE.md — Verified Late-2026 Crate & API Notes

## Verified Crate Versions (Checked 2026-12-12)
- `tauri` `^2.12` (MSRV Rust 1.90–1.92) + `tauri-plugin-global-shortcut = "2.4.1"` + `tauri-plugin-store = "2.5.1"` + `tauri-plugin-window-state = "2.5.1"`
- `axum = "0.8.9"` — **Breaking change from 0.7:** route params MUST use `/{id}`, never `/:id`.
- `pipewire = "0.10.1"` — Runs on dedicated OS thread (`MainLoop`), NOT Tokio. `Direction::Output` creates a virtual mic (`Audio/Source/Virtual`). Explicitly set channel positions (`FL`/`FR`) to avoid left-only audio. If `libspa-sys` fails bindgen on newer system clang, pin `LIBCLANG_PATH`.
- `wasapi = "0.21.0"` — Safe Rust COM bindings; supports `record_application` process loopback (requires Rust 1.88+ for `sysinfo` example), `IMMNotificationClient` device notifications, and shared event-driven mode.
- `symphonia = "0.6.1"` (MSRV Rust 1.85), `rubato = "5.0.1"`, `ebur128 = "0.1.11"`, `nnnoiseless = "0.5.2"` (480-sample / 10 ms frames at 48 kHz), `ringbuf = "0.6.0"`, `mdns-sd = "0.22.0"` (auto-excludes point-to-point VPN interfaces).
- **PWA Secure Context Note:** Plain HTTP on a LAN IP works in mobile browsers for full pad control, while `http://127.0.0.1:47821` via Android USB `adb reverse` (or optional local TLS) unlocks full PWA install & WakeLock prompts.

## Hardened Audio & OS Edge-Case Notes (Added 2026-12-12)
- **Clock Drift (Windows WASAPI):** Physical mic, headphone monitor, and VB-Cable run on separate hardware crystals. Track ring-buffer fill level and apply micro-ratio adaptive resampling (`rubato` async resampler or WASAPI `IAudioClockAdjustment`) so long calls never underrun/overrun.
- **Bluetooth HFP Trap:** Opening a Bluetooth headset mic silently drops endpoint rate from 48 kHz stereo A2DP to 16 kHz / 8 kHz mono HFP. Never run DSP filter math at the raw device rate; always resample at the I/O boundary into the locked 48 kHz internal graph.
- **Callback Watchdog:** USB unplugs, monitor DisplayPort sleep/wake hijacks, and Exclusive Mode steals can silently stall OS callbacks. Any backend callback silent for `>500 ms` must be torn down by a supervisor thread and switched to a dummy silent clock until hot-rebind succeeds.
- **Windows Privacy Silent-Zero Trap:** Windows 11 Privacy ("Let desktop apps access your microphone") can feed pure `0.0` samples without returning a COM error. `health.rs` must inspect RMS/peak across 500 ms and flag pure digital zeroes explicitly.
- **Hotkeys & Anti-Cheat:** Windows UIPI blocks global hotkeys when a game runs as Administrator; Wayland blocks legacy X11 hooks. Treat the QR Phone PWA as the primary trigger path, and mark Auto-PTT (`SendInput`) opt-in per profile with a Riot Vanguard / kernel anti-cheat warning.
