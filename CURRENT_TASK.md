# KlipDeck v0.1.0 — Pre-Launch Audit (P0/P1 only)

**Date:** 14 Dec 2026 · **Scope:** read-only review of `klipdeck-m7-audit.md` (12 files), `ARCHITECTURE.md`, `DESIGN_SYSTEM.md`, and 6 screenshots.
**Result:** **1 × P0 (release blocker)** · **25 × P1 (high-value fix)**. P2s and praise are left out.

## Coverage & limits

- **Reviewed:** `mixer.rs`, `denoise.rs`, `linux_pipewire.rs`, `windows_wasapi.rs`, `routes.rs`, `ws.rs`, `pack.rs`, `tauri.conf.json`, `.github/workflows/ci.yml`, `.github/workflows/release.yml`, `ARCHITECTURE.md`, `DESIGN_SYSTEM.md`.
- **Not in bundle:** `discovery.rs`, `src-tauri/{lib,main,ptt,health}.rs`, `backend.rs`, `decoder.rs`, `clipper.rs`, Tauri capability files, all TypeScript/CSS/HTML. Findings that depend on these are marked **(verify)**.
- **Clean checks:** no `unwrap()`/`expect()`, `Mutex::lock`, logging or blocking I/O inside any real-time callback (only `.expect` in tests, `eprintln!` on the main loop). No external URLs, telemetry or hardcoded secrets in the reviewed Rust/config.

## Summary

| ID | Sev | Lens | Finding | Location |
|---|---|---|---|---|
| P0-1 | **P0** | Audio | Windows virtual mic never rebinds after a stall | `windows_wasapi.rs:1982-1988, 2009-2011, 2072, 2167-2179` |
| R1 | P1 | Audio | No clock-drift correction on Linux | `linux_pipewire.rs:89-90, 1131-1152, 1249-1254, 1620-1640, 1684-1695` |
| R2 | P1 | Audio | Headphone hiccup tears down Linux virtual mic | `linux_pipewire.rs:1561, 2324-2326, 2340-2371` |
| R3 | P1 | Audio | Voice stealing cuts with no fade | `mixer.rs:21, 463-476, 494-516` |
| R4 | P1 | Audio | Stream underrun kills voices; loop wrap is a hard jump | `mixer.rs:238-245, 254-277`; `ws.rs:248` |
| R5 | P1 | Audio | Retired resources may be freed on the audio thread | `mixer.rs:351-355, 470, 540` |
| R6 | P1 | Audio | No FTZ/DAZ — denormal slowdowns | `mixer.rs:172-175, 611, 711`; `denoise.rs:188-190, 284, 297` |
| R7 | P1 | Audio | "-1.0 dBTP limiter" is a hard clipper | `mixer.rs:73-76, 777-778, 787-788` |
| R8 | P1 | Audio | Phone-supplied gains not range-checked | `ws.rs:268-288`; `mixer.rs:610, 640` |
| R9 | P1 | Audio | PANIC STOP can be dropped under load | `ws.rs:265-267, 443-445`; `mixer.rs:360` |
| R10 | P1 | Audio | Windows audio threads at normal priority | `windows_wasapi.rs:1832-1840, 2052, 2081, 2111, 2330` |
| R11 | P1 | Audio | RNNoise toggle not wired; bypass shifts latency | `mixer.rs:90-100, 458`; `denoise.rs:242-249` |
| R12 | P1 | Audio | Data race in PipeWire monitor stream | `linux_pipewire.rs:1542-1544, 1572, 1604, 1779` |
| S1 | P1 | Security | Token sniffable over HTTP, in URL, never expires | `routes.rs:115-131, 226-241, 302-305`; `ws.rs:172` |
| S2 | P1 | Security | Open `/api/health`; no Host/Origin checks | `routes.rs:234, 243-259`; `ws.rs:124-136` |
| S3 | P1 | Security | Pack import trusts PTT/hotkeys/window rules | `pack.rs:263-276, 372-376, 391-398` |
| S4 | P1 | Security | Zip bomb / partial-extract leftovers | `pack.rs:17-18, 208, 243-273` |
| PR1 | P1 | Privacy | `csp: null`; offline not enforced | `tauri.conf.json:23-25`; `routes.rs:540-556` |
| PR2 | P1 | Privacy | Live token visible in screenshots/UI | Pair Phone + Android screenshots |
| RL1 | P1 | Release | Linux built on ubuntu-24.04 (glibc 2.39) | `release.yml:20` |
| RL2 | P1 | Release | Windows installers unsigned | `tauri.conf.json:27-39`; `release.yml:75-89` |
| RL3 | P1 | Release | Release workflow hardening | `release.yml:7, 9-10, 27-76` |
| RL4 | P1 | Release | CI may fail: desktop dist not built before cargo | `ci.yml:66-67, 73, 85-86`; `tauri.conf.json:10` |
| V1 | P1 | Visual | Pad titles overlap waveforms | Desktop + Android pad grid |
| V2 | P1 | Visual | Auto-Profile rule targets non-existent profile | Settings screenshot |
| V3 | P1 | Visual | LUFS data inconsistent | Desktop + Android pad grid |
| V4 | P1 | Visual | Phone PWA is an insecure browser tab | Android screenshots |
| V5 | P1 | Visual | Screenshots not at stated sizes | All screenshots |

---

## 1. Real-Time Audio Safety

### P0-1 · Windows virtual mic never recovers after a stall
- [ ] **Fix before release**

`windows_wasapi.rs:1982-1988` tears down the VB-Cable render stream on stall/disconnect, but `any_missing` at `:2009-2011` omits `vmic_stream`, so the respawn at `:2072` only runs on a topology change. Any >500 ms hitch (shader compile, UAC prompt, resume from sleep) leaves Discord silent permanently. The aggregate health check at `:2167-2179` ignores the virtual mic, so the UI still shows "Audio OK".

**Fix:** include `vmic_stream.is_none()` (when VB-Cable is present) in `any_missing` and in the health aggregation.

### R1 · No clock-drift correction on Linux
- [ ] Fix

The mixer is clocked by the monitor stream (`linux_pipewire.rs:1642`); the virtual mic and physical mic are separate nodes on their own clocks. Mismatch is absorbed by dropping samples (`:1131-1139`, `:1620-1627`) or zero-padding (`:1148-1152`, `:1636-1640`) → periodic clicks, worse with a USB mic. At 48 kHz the resampler is a pass-through (`:89-90`, `:1249-1254`). On the non-48 kHz path the mic ring is never trimmed (`:1684-1695`), so latency can creep to ~341 ms.

**Fix:** put all streams in one `node.group` so PipeWire handles drift, or port the Windows PI controller (`windows_wasapi.rs:336-361`).

### R2 · Headphone hiccup tears down the Linux virtual mic
- [ ] Fix

Only the monitor callback records a heartbeat (`:1561`). On a stall, `:2324-2326` destroys every node including "KlipDeck Virtual Mic" and rebuilds every 500 ms (`:2340-2371`). A Bluetooth headset profile switch is enough. Apps typically fall back to the raw default mic, bypassing KlipDeck's mute and RNNoise.

**Fix:** keep the virtual-mic node alive and drive it from the dummy clock while only the monitor is rebound.

### R3 · Voice stealing cuts audio instantly
- [ ] Fix

When all slots are busy, `mixer.rs:494-516` calls `retire_slot` (`:463-476`), which silences the stolen voice with no fade. The 17th SFX voice or 5th ambience voice (only 4 slots, `:21`) clicks.

**Fix:** reserve headroom slots, or start a 5 ms fade on the victim and use a spare slot for the new voice.

### R4 · Streamed voices die on brief underrun; loops jump
- [ ] Fix

At `mixer.rs:254-277`, a momentarily empty tail (`occupied_len() < 2`) ends a normal voice and snaps a loop back to start. Loop wraps at `:238-245` / `:260-270` are hard jumps, despite the "Seamless A/B Crossfade" promise in `ARCHITECTURE.md`. WebSocket triggers pass `tail_consumer: None` (`ws.rs:248`); if the RAM header is really 64 KB, phone-triggered streamed pads stop after ~170 ms **(verify)**.

**Fix:** output silence on underrun without deactivating; crossfade loop wraps; give WS triggers a tail stream.

### R5 · Retired resources may be freed on the audio thread
- [ ] Verify / fix

`try_push` results are ignored (`mixer.rs:470`, `:540`) and nothing in the bundle drains `MixerControl.retired_rx` (`:351-355`). Once the 256-slot queue fills, `Arc<[f32]>` headers drop on the audio thread → large frees in the RT path **(verify `lib.rs` drains it)**.

**Fix:** a dedicated drain thread; size the queue to the voice count × headroom.

### R6 · Denormal slowdowns
- [ ] Fix

No FTZ/DAZ anywhere. Gain smoothing toward 0 on mute (`mixer.rs:172-175`, `:611`) settles on denormals forever; same for envelope followers (`mixer.rs:711`, `denoise.rs:284`, `:297`) and HPF state on silence (`denoise.rs:188-190`). With the mic muted (as in the screenshots) every sample takes the slow path.

**Fix:** set FTZ/DAZ at audio-thread start, and snap tiny values to 0.

### R7 · "-1.0 dBTP brickwall limiter" is a hard clipper
- [ ] Fix

`mixer.rs:73-76` is a plain clamp (used at `:777-778`, `:787-788`): no lookahead, no oversampling. Loud mixes distort and inter-sample peaks exceed -1 dBTP while the UI labels it a limiter.

**Fix:** a short-lookahead peak limiter with 4× true-peak detection, or relabel as "Clip guard".

### R8 · Phone-supplied gains not range-checked
- [ ] Fix

`ws.rs:268-288` forwards `gain_db` / `attenuation_db` unchecked to `mixer.rs:610` / `:640`. +60 dB, or a positive "duck" value that boosts, sends full-scale clipping to Discord and headphones.

**Fix:** clamp gain to e.g. `[-90, +12]` dB and attenuation to `[-40, 0]` dB; reject non-finite values.

### R9 · PANIC STOP can be lost
- [ ] Fix

`ws.rs:265-267` ignores the send result; the forwarder drops commands when the 256-slot ring is full (`ws.rs:443-445`, `mixer.rs:360`). A trigger burst can swallow a panic.

**Fix:** a dedicated `AtomicBool` panic flag checked at the start of every `process_block`.

### R10 · Windows audio threads at normal priority
- [ ] Fix

Threads spawned at `:2052`, `:2081`, `:2111`, `:2330` don't join MMCSS "Pro Audio" or raise priority. The mixer is a `thread::sleep` loop that skips ahead (dropping audio) when >4 blocks late (`:1832-1840`) → dropouts under game load.

**Fix:** `AvSetMmThreadCharacteristicsW("Pro Audio")`; drive the mixer from the render event rather than `sleep`.

### R11 · RNNoise toggle not wired; bypass shifts latency
- [ ] Verify / fix

`set_denoiser_enabled(&mut self)` (`mixer.rs:458`) has no matching `MixerCommand` (`:90-100`), but the mixer is owned by the audio callback (`linux_pipewire.rs:1496`, `windows_wasapi.rs:1794`). The "RNNoise: ON" chip can't change anything live **(verify IPC)**. Bypass skips the 480-sample FIFO (`denoise.rs:242-249`), so toggling shifts latency by 10 ms and replays stale audio.

**Fix:** add `MixerCommand::SetDenoiser`; keep the FIFO delay in bypass and crossfade the switch.

### R12 · Data race in the PipeWire monitor stream
- [ ] Fix

With `RT_PROCESS` (`:1779`), `process` runs on the data thread while `param_changed` runs on the main loop. Both touch the same user data: rate/channels written at `:1542-1544`, read at `:1572` / `:1604`. Undefined behaviour; can emit one buffer in the wrong format.

**Fix:** publish format through atomics or the existing swap ring, and read only from the swapped resampler.

---

## 2. LAN/USB Security

**Direct answers:**
- **Unauthenticated pad triggers / `/ws` / uploads:** No. `RequireSessionAuth` runs before the WS and Multipart extractors (`routes.rs:82-103`, `:344-348`, `:483-489`) with a constant-time compare. Filename sanitizing is solid (`:160-223`).
- **Zip-Slip:** No. Traversal, absolute paths, drive letters, backslashes and symlinks are rejected, and the canonical parent is checked (`pack.rs:58-96`, `:177-211`, `:243-250`).

The risks are around those checks:

### S1 · Token sniffable, persists, never expires
- [ ] Fix

Plain HTTP (phone shows "Not secure"). Token accepted in the query string (`routes.rs:115-131`) and kept in address bar/history. The cookie is the master token (`:302-305`), there's one fixed `session_token` (`ws.rs:172`), and no revoke/rotate (`routes.rs:226-241`). A sniffer on shared Wi-Fi gets full control, including **unmuting the mic** via `SetBusGain` (`ws.rs:268-278`).

**Fix:** one-time QR token exchanged for a per-device cookie; strip `?token` via `history.replaceState` after pairing; new token each time Pair Phone opens; per-device revoke.

### S2 · Open health endpoint; no Host/Origin checks
- [ ] Fix

`/api/health` (`routes.rs:234`, `:243-259`) is unauthenticated and returns device names (often including the owner's name), VPN state, connected-client count and version (`ws.rs:124-136`). No Host-header allowlist and no `/ws` Origin check → readable from any website via DNS rebinding.

**Fix:** require auth or return only `{status}`; allowlist Host to LAN IP/`127.0.0.1`; check Origin on `/ws`.

### S3 · Pack import trusts the profile
- [ ] Fix

`pack.rs:263-276` keeps `ptt_enabled`, `ptt_key`, `window_match_pattern`, `hotkey` and gains as supplied (fields at `:372-376`, `:391-398`). A shared `.klipdeck` could silently enable Auto-PTT key injection, bypassing the anti-cheat opt-in.

**Fix:** on import force PTT off, clear keys/hotkeys/window rules, clamp gains, regenerate IDs.

### S4 · Zip bomb / partial-extract leftovers
- [ ] Fix

Only per-entry limits (`pack.rs:17-18`, `:208`, `:253-258`); no total-size or entry-count cap. `File::create` overwrites (`:252`); a mid-import failure leaves files on disk (`:243-273`).

**Fix:** total-bytes and entry-count caps; extract to a temp dir and atomically rename on success.

---

## 3. Privacy & Offline Integrity

No external requests, CDNs, web fonts, telemetry or hardcoded secrets in the reviewed Rust/config. The only URLs are the editor `$schema` and `devUrl` (`tauri.conf.json:2`, `:8`). TypeScript not in bundle → unchecked.

### PR1 · Nothing enforces offline
- [ ] Fix

`tauri.conf.json:23-25` sets `"csp": null`; PWA assets are served with no CSP (`routes.rs:540-556`). One stray font link or `fetch` in TS would leak silently.

**Fix:** strict CSP (`default-src 'self'`, `connect-src` limited to IPC + local WS) in Tauri and as a header on PWA responses. Bundle Inter and JetBrains Mono locally (`DESIGN_SYSTEM.md:49-50`; `.woff2` already handled at `routes.rs:576`).

### PR2 · Live token visible in screenshots/UI
- [ ] Fix

Pair Phone shows the full 64-char token and LAN IP; Android screenshots show it in the address bar. With S1 this leaks a working credential — and streamers will show this dialog on stream.

**Fix:** mask the token by default (QR + "Reveal"/"Copy"); redact published screenshots.

---

## 4. Release & Visual Craft

### RL1 · Linux built on ubuntu-24.04
- [ ] Fix

`release.yml:20` → `.deb`/AppImage need glibc ≥ 2.39; won't run on Ubuntu 22.04, Debian 12 or Mint 21. Tauri's reference workflow builds on `ubuntu-22.04`.

**Fix:** build Linux artifacts on `ubuntu-22.04` (with `libfuse2` instead of `libfuse2t64`).

### RL2 · Windows installers unsigned
- [ ] Fix

No signing in `tauri.conf.json:27-39` or `release.yml:75-89`. Expect SmartScreen blocks; AV may flag the mix of keyboard hooks, synthetic keys and per-process audio capture.

**Fix:** Authenticode signing (e.g. Azure Trusted Signing) via `bundle.windows` + secrets.

### RL3 · Release workflow hardening
- [ ] Fix

`contents: write` (`release.yml:9-10`) with actions pinned to movable tags (`:27`, `:51`, `:56`, `:62`, `:65`, `:76`); no tests before publishing (`:67-75`); `workflow_dispatch` allowed from any branch (`:7`). The versions themselves (checkout@v7, pnpm 12, tauri-action@v1) are valid.

**Fix:** pin to commit SHAs; add `cargo test` + `pnpm test` before bundling; restrict dispatch to tags.

### RL4 · CI may fail on a fresh runner
- [ ] Verify / fix

`ci.yml:66-67` builds only the PWA before `cargo check --workspace` (`:73`). If `src-tauri` is a workspace member, it needs `apps/desktop/dist` (`tauri.conf.json:10`), which is built later at `:85-86`.

**Fix:** build the desktop UI before cargo, or exclude `src-tauri` from the check.

### V1 · Pad titles overlap waveforms
- [ ] Fix

On desktop and phone ("Abey Saale", "Bhot Takleef Hoti Hai") titles sit on the grey bars, breaking the AAA contrast claim (`DESIGN_SYSTEM.md:4`, `:11`).

**Fix:** move the waveform to a dedicated strip, or add a solid label backing.

### V2 · Auto-Profile defaults point at a missing profile
- [ ] Fix

The enabled Discord rule targets "profile-discord (Not cr…" — truncated mid-word — and all 6 rules ship enabled.

**Fix:** ship rules disabled (or map to Default); show a clear "Profile missing" state without truncation.

### V3 · Inconsistent loudness data
- [ ] Fix

Phone shows LUFS on 7 of 9 pads; "Abey Saale" and "Kya Soch Hai Re Teri" have none (analysis may have failed → not normalised). Desktop shows LUFS on none. Values use warning amber (`DESIGN_SYSTEM.md:34`).

**Fix:** surface analysis failures; show LUFS consistently in a neutral secondary colour.

### V4 · Phone PWA is an insecure browser tab
- [ ] Fix / document

A plain-HTTP LAN origin is not a secure context: no install, no service worker, no Wake Lock, no Clipboard; browser chrome eats ~100 px. Only USB `127.0.0.1` is secure.

**Fix:** local TLS with a pinned self-signed cert, or make USB the recommended path and adjust copy.



---

## Release gate

- [ ] P0-1 fixed and covered by a stall-recovery test
- [ ] S1, S3, R8, R9 fixed (security + safety of the live mic)
- [ ] R1/R2 fixed or Linux marked beta
- [ ] RL1, RL2 resolved before publishing installers
- [ ] PR2 screenshots redacted

