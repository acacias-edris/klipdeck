# KlipDeck

**Zero-bloat, 100% local-first broadcast audio console, soundboard, and phone remote for Linux (PipeWire) and Windows (WASAPI).**

KlipDeck replaces bloated soundboard apps and noisy microphone passthroughs with a deterministic 48 kHz stereo `f32` Rust audio graph (`<80 MB` idle RAM), a High-Contrast Stage OLED desktop UI, a zero-install QR Phone PWA remote, and a 3-Tap Live Friend Clipper. No cloud accounts, no telemetry, and zero login walls.

---

## Key Features & Architecture

- **Real-Time 48 kHz Stereo `f32` DSP Mixer (`crates/klipdeck-audio`):**
  - Asynchronous endpoint resampling (`rubato`) isolates your physical microphone, monitor headphones, and virtual mic so independent hardware clocks or Bluetooth HFP 8/16 kHz profile switches never cause xruns.
  - Lock-free SPSC `ringbuf` queues and atomic parameter smoothing keep the OS audio thread free of heap allocations, mutexes, and disk I/O, with a `>500 ms` watchdog supervisor for automatic USB unplug/sleep recovery.
- **Pre-Mix Broadcast Vocal Chain (Bus 1 — Physical Mic):**
  - Strict fixed DSP chain: `80 Hz HPF → 480-sample (10 ms) FIFO → nnnoiseless (RNNoise) → Soft Expander/Gate → Speech Envelope Detector (Sidechain Auto-Ducking) → Post-FX Summing → -1.0 dBTP Brickwall Limiter`.
  - Voice sidetone in Local Monitor Out is muted by default to prevent speech-jammer latency feedback.
- **Hybrid `<80 MB` Streaming Engine (`crates/klipdeck-core`):**
  - Stores pad metadata, `-14.0 LUFS` loudness normalization offsets (`ebur128`), and waveform peaks in SQLite (`rusqlite`).
  - Only the first `64 KB` pre-decoded PCM header of active-board pads stays in RAM for `0 ms` trigger latency; clip tails stream from disk via a background I/O thread.
  - Up to 16 simultaneous SFX voices (`1-SHOT`, `RESTART`, `TOGGLE`, `HOLD`, `LOOP`), choke groups, `-10 dB` speech-triggered auto-ducking on Ambience, and `5 ms` de-click fades on Panic Stop / release.
- **3-Tap Live Friend Clipper:**
  - Maintains a rolling 30-second (`~11.5 MB`) stereo `f32` capture buffer from your target voice app (e.g., Discord), renders a 120-bar waveform summary, trims cleanly, normalizes to `-14.0 LUFS`, and binds straight onto a pad.
- **High-Contrast Stage OLED UI + QR Phone PWA (`apps/desktop`, `apps/mobile-pwa`, `crates/klipdeck-server`):**
  - Tauri v2 desktop console (`Ctrl+K` quick palette, global hotkeys, Studio Mixer, `.klipdeck` portable soundpack import/export).
  - Embedded `axum` + `rust-embed` server (`port 47821`) serving the Mobile PWA over LAN (with 256-bit ephemeral QR token + `mdns-sd` discovery) or Android USB (`adb reverse`).

---

## Quickstart

### Linux (PipeWire — Ubuntu 22.04+, Debian 12+, Linux Mint 21+, Fedora, Arch)

1. Download either the **`.deb`** installer or the portable **`.AppImage`** from GitHub Releases.
   - **`.deb` install:**
     ```bash
     sudo apt install ./KlipDeck_*.deb
     ```
   - **`.AppImage` install:** FUSE v2 is required by AppImage runtimes (`libfuse2` on Ubuntu 22.04/Mint 21 or `libfuse2t64` on Ubuntu 24.04+/Mint 22+):
     ```bash
     sudo apt install -y libfuse2t64 || sudo apt install -y libfuse2
     chmod +x KlipDeck_*.AppImage
     ./KlipDeck_*.AppImage
     ```
2. Launch KlipDeck. It automatically registers a native PipeWire virtual source (`KlipDeck Virtual Mic`) with explicit `FL`/`FR` stereo channels — no manual loopback configuration needed.
3. In **Discord / OBS / Teamspeak**, select **`KlipDeck Virtual Mic`** as your **Input Device**.

### Windows 10 / 11 (WASAPI + VB-Cable)

1. Download and run either the **NSIS `.exe` installer** or **`.msi` installer** from GitHub Releases.
   - **Windows signing / SmartScreen notice:** Draft builds without configured Authenticode CI secrets (`WINDOWS_CERTIFICATE`, `WINDOWS_CERTIFICATE_PASSWORD`, `WINDOWS_CERTIFICATE_THUMBPRINT`) are unsigned. If Windows Defender SmartScreen shows *"Windows protected your PC"*, click **More info → Run anyway** (or build from source below).
2. Install **[VB-Cable](https://vb-audio.com/Cable/)** (required on Windows v1 so KlipDeck has a virtual microphone cable to render into).
3. Launch KlipDeck and follow the in-app **Setup & Health Check**:
   - **Physical Mic Input:** Your real headset/XLR mic (if Discord reads digital `0.0` silence, verify *Windows Settings → Privacy & security → Microphone* allows desktop apps).
   - **Virtual Mic Output:** **`CABLE Input (VB-Audio Virtual Cable)`**.
   - **Local Monitor Output:** Your headphones/speakers.
4. In **Discord / OBS**, set **Input Device** to **`CABLE Output (VB-Audio Virtual Cable)`**.

---

## Discord Audio Setup Checklist

Because KlipDeck already performs RNNoise suppression, gating, `-14.0 LUFS` loudness matching, and `-1.0 dBTP` brickwall limiting *before* Discord receives the signal, Discord's built-in voice filters will otherwise treat music clips and soundboard SFX as background noise and chop them up.

Disable these in **Discord → User Settings → Voice & Video**:

- [ ] **Noise Suppression:** Set to **None** (disable **Krisp** and Standard suppression — KlipDeck handles vocal denoising on Bus 1 only)
- [ ] **Echo Cancellation:** **OFF** (prevents metallic ducking/chopping of soundboard playback)
- [ ] **Automatic Gain Control (AGC):** **OFF** (preserves KlipDeck's `-14.0 LUFS` mix and `-10 dB` voice ducking envelope)
- [ ] **Input Sensitivity:** Disable **Automatically determine input sensitivity** and set the manual threshold low enough that quiet clips pass cleanly, or use KlipDeck's **15-second Health Check Wizard** to verify loopback routing

---

## Pairing Your Phone (QR + Android USB `adb reverse`)

Your phone acts as a `<25 ms` LAN / `<2 ms` USB hardware deck that never loses focus to fullscreen games or Wayland compositor isolation:

1. Click **Pair Phone** in the top-right bar of KlipDeck Desktop (tokens are masked by default and one-time QR codes redeem into a per-device `HttpOnly` cookie session on scan).
2. **Recommended — Android USB Tethering (`127.0.0.1` Secure Context, `<2 ms`):**
   - Enable **USB Debugging** on Android (`Settings → Developer options`).
   - Connect via USB cable and click **Enable USB Mode (`adb reverse`)** in the pairing modal (or run `adb reverse tcp:47821 tcp:47821`).
   - Scan the **USB QR** tab (`http://127.0.0.1:47821/...`). Loopback `127.0.0.1` is a browser Secure Context, enabling Chrome **Install App**, standalone fullscreen OLED mode, and **Screen Wake Lock**.
3. **Wi-Fi / LAN Browser Mode (`<25 ms`):**
   - Ensure your phone and PC are on the same local network (pause VPNs with client isolation if needed) and scan the **LAN QR** code (`http://192.168.x.x:47821/...`).
   - *Note:* Plain HTTP on a LAN IP is not a browser Secure Context, so Chrome hides PWA install prompts and Screen Wake Lock over Wi-Fi; use USB mode above when you want standalone fullscreen app mode.

---

## Global Hotkeys & Auto-PTT Transparency Note

- **Master Shortcut Switch:** Press **`Ctrl+Shift+H`** (customizable) or use the **`Hotkeys: ON/OFF`** pill / system tray toggle to release all per-pad shortcuts back to games while keeping **Toggle Hotkeys** and **Panic Stop (`Shift+Esc`)** active.
- **Wayland & Windows Admin UIPI:** On Linux Wayland sessions and elevated Windows Admin games, OS security sandboxes may block global keyboard hooks. The QR Phone PWA works reliably regardless of compositor or privilege level.
- **Auto Push-to-Talk (Opt-In Only):** Auto-PTT is **disabled by default** and configurable per profile inside Profile Settings. When enabled, KlipDeck synthesizes standard OS key presses (`SendInput` / X11-desktop event) while clips play — it **never injects DLLs, reads memory, or hooks game processes**. Still, titles with strict kernel anti-cheat (**Riot Vanguard, Faceit AC, Easy Anti-Cheat, BattlEye**) may block or flag synthetic OS input; keep Auto-PTT off or use the Phone PWA when playing protected competitive titles.

---

## Local Development Build

### Prerequisites

- **Rust** `>= 1.90` (`rustup toolchain install stable`)
- **Node.js** `>= 24` and **pnpm** `12.x`
- **Linux system libraries (Ubuntu 24.04 / Linux Mint 22+):**
  ```bash
  sudo apt-get update && sudo apt-get install -y \
    libwebkit2gtk-4.1-dev build-essential curl wget file libxdo-dev \
    libssl-dev libayatana-appindicator3-dev librsvg2-dev patchelf \
    libfuse2t64 libpipewire-0.3-dev libspa-0.2-dev libclang-dev pkg-config
  ```
- **Windows:** Visual Studio Build Tools (MSVC + Windows SDK) and WebView2 Runtime (preinstalled on Windows 11).

### Commands

> **Important:** `crates/klipdeck-server` embeds `apps/mobile-pwa/dist` via `rust-embed` at compile time. Always build `@klipdeck/mobile-pwa` before running `cargo test --workspace` or `cargo check --workspace`.

```bash
# 1. Install JS workspace dependencies
pnpm install --frozen-lockfile

# 2. Pre-build the Mobile PWA so rust-embed compiles cleanly
pnpm --filter @klipdeck/mobile-pwa build

# 3. Run Rust + TypeScript + ESLint + Vitest verification
CARGO_BUILD_JOBS=2 cargo test --workspace
pnpm typecheck && pnpm lint && pnpm test && pnpm build

# 4. Run desktop app in development
pnpm tauri dev

# 5. Build production installers (.deb + .AppImage on Linux, .exe + .msi on Windows)
# On Ubuntu 24.04+ / Linux Mint 22+, set NO_STRIP=true for AppImage linuxdeploy compatibility:
CARGO_BUILD_JOBS=2 NO_STRIP=true pnpm tauri build
```
