---
name: klipdeck-audio-audit
description: Read-only real-time audio thread-safety, DSP invariant, RAM budget (<80 MB), and PipeWire/WASAPI isolation audit for KlipDeck. Trigger whenever inspecting, reviewing, or modifying files under crates/klipdeck-audio/**, crates/klipdeck-core/src/protocol.rs, or any PipeWire, WASAPI, ringbuffer, or vocal-chain DSP code. Do NOT use for frontend/PWA UI, documentation-only edits, or unrelated crates.
---

# KlipDeck Real-Time Audio Audit Checklist

Run this read-only audit on every change touching `crates/klipdeck-audio/**` or `crates/klipdeck-core/src/protocol.rs`.
- **Strict Read-Only Mode:** Never edit, format, or create files while auditing.
- **Output Contract:** Report **only concrete P0/P1 violations with exact `file:line` references** and a one-line fix hint per violation. If zero violations are found after running all checks, output `PASS: 0 P0/P1 violations detected` along with the verification command summary.

## 1. Real-Time Audio Thread Safety (P0 — Hard Blockers)
Inspect every audio-callback and hot-loop function (`mixer::process_block`, `denoise::process_block`, `clipper` write path, PipeWire `process` callback, WASAPI capture/render loops):
- **Zero locks:** Flag any `Mutex::lock`, `RwLock::read`/`write`, `Condvar`, or blocking channel (`std::sync::mpsc`, `tokio::sync`) on the audio thread. Only lock-free `ringbuf 0.6.0` SPSC queues and `std::sync::atomic` types are allowed.
- **Zero heap allocations:** Flag `Vec::push`, `Vec::resize`, `Vec::with_capacity`, `Vec::new`, `String::from`, `to_string()`, `format!`, `Box::new`, `Arc::new`, or `.clone()` on heap collections inside per-block processing.
- **Zero I/O or logging:** Flag `println!`, `eprintln!`, `dbg!`, `tracing`/`log` formatting, file reads, or network calls on the audio thread.
- **Zero panics:** Flag `.unwrap()`, `.expect()`, `panic!()`, `todo!()`, `unimplemented!()`, or unchecked slice indexing inside audio callbacks. Use bounds-checked slices or `.get()`/`.get_mut()`.

## 2. Anti-Artifact DSP & Vocal Chain Invariants (P0)
- **5 ms De-Click Fades:** Verify `PanicStopAll`, choke-group cut-offs, and `ReleasePad` apply a 5 ms linear/cosine fade-out (240 samples at 48 kHz) instead of zeroing active voices abruptly.
- **Parameter Smoothing:** Verify bus gains, per-pad gains, and auto-ducking attenuation are smoothed exponentially per sample to eliminate zipper noise.
- **Locked 48 kHz Internal Graph:** Confirm all internal DSP runs at `48_000 Hz` stereo `f32`, with asynchronous resampling (`rubato 5.0.1`) isolating non-48 kHz or 8/16 kHz Bluetooth HFP endpoints at the I/O boundary.
- **Strict Bus 1 Vocal Chain Order:** Confirm `80 Hz HPF -> 480-sample (10 ms) FIFO frame adapter -> nnnoiseless (RNNoise) -> Soft Expander/Gate -> Speech Envelope Detector -> Post-FX Summing -> -1.0 dBTP Brickwall Limiter`.
- **No Speech-Jammer Feedback:** Confirm physical mic monitoring is muted by default in Local Monitor Out.

## 3. Hybrid RAM Budget `<80 MB` Idle (P0/P1)
- **No Full-Library Preload:** Verify `decoder.rs` caches only the **first 64 KB pre-decoded PCM header** of active-board pads in RAM and streams clip tails from disk on a background I/O thread via pre-allocated `ringbuf` channels.
- **Bounded Clipper Ring:** Verify `clipper.rs` stays capped at 30 seconds of 48 kHz stereo `f32` (~11.5 MB).

## 4. OS Backend Isolation & Hardware Resilience (M3 — P0)
- **Cross-OS `#[cfg]` Gates:** Verify `linux_pipewire.rs` and `pipewire` imports are strictly behind `#[cfg(target_os = "linux")]`, and `windows_wasapi.rs` and `wasapi` imports are strictly behind `#[cfg(target_os = "windows")]`.
- **PipeWire Rules:** Confirm `pipewire 0.10.1` runs on a dedicated `std::thread::spawn` (never Tokio), sets explicit `FL`/`FR` channel positions, and cleans up virtual nodes on `Drop`.
- **WASAPI Rules:** Confirm adaptive clock-drift resampling across separate hardware clocks, `IMMNotificationClient` hot-plug handling, and 500 ms pure-`0.0` `silent_zero_mic_detected` detection.
- **Watchdog Fallback:** Confirm both backends feed `CallbackWatchdog` (>500 ms stall threshold) and fall back cleanly to a dummy silent clock on stall before hot-rebinding.

## 5. Fast Static Scan & Verification Gate
Run these read-only checks before posting `[review]`:
```bash
# Quick static smell scan inside audio crate (manually discard hits inside #[cfg(test)] blocks)
grep -rnE "Mutex|RwLock|println!|eprintln!|\.unwrap\(|\.expect\(|panic!\(|Vec::new|format!\(" crates/klipdeck-audio/src/ || true

# Deterministic compile & DSP test gate (8 GB RAM safe)
CARGO_BUILD_JOBS=2 cargo check --workspace && CARGO_BUILD_JOBS=2 cargo test -p klipdeck-core -p klipdeck-audio
