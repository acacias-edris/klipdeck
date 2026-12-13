# CURRENT_TASK.md — Motion Pass (Tactile Pad & Console Animation)

> **Milestone:** M1 — Visual North Star (Motion Pass) · **Status:** `[review]`
> **Execution mode:** Single agent, frontend only. No Rust, no protocol changes.
> **Read first:** `AGENTS.md` → `DESIGN_SYSTEM.md` §5 Motion → `TASK_STATE.md` → this file.

---

## 1. Goal
Add motion that **shows real audio state** and makes pads feel like physical silicone buttons. Every animation must be driven by an actual event (tap, trigger, playback position, meter level, duck state, panic). Decorative motion is out of scope.

## 2. Scope

### owns:
- `packages/shared-ui/src/styles/motion.css` *(motion durations & easings only, no colors)*
- `packages/shared-ui/src/hooks/usePrefersReducedMotion.ts` (+ `.test.ts`)
- `packages/shared-ui/src/hooks/useMeterBallistics.ts` (+ `.test.ts`)
- `packages/shared-ui/src/hooks/usePlayhead.ts` (+ `.test.ts`)
- `packages/shared-ui/src/components/PadButton.tsx`, `PadButton.module.css`, `PadButton.test.tsx` *(includes progress ring & playhead)*
- `packages/shared-ui/src/components/VuMeter.tsx`, `VuMeter.module.css`
- `packages/shared-ui/src/components/FaderSlider.tsx`, `FaderSlider.module.css`
- `packages/shared-ui/src/components/PanicBar.tsx`, `PanicBar.module.css`, `PanicBar.test.tsx`
- `packages/shared-ui/src/components/ViewStateBanner.module.css`
- `apps/desktop/src/views/DeckStudio.tsx`, `DeckStudio.module.css` *(Ctrl+K overlay & panic fade)*
- `apps/mobile-pwa/src/views/PadGrid.tsx` *(panic fade & OLED dim flag)*
- `apps/desktop/src/mocks/deckFixtures.ts` *(demo playback/meter data)*

### MUST NOT touch:
- `packages/shared-ui/src/styles/tokens.css` (**locked M1**)
- `packages/shared-ui/src/types/protocol.ts`, `crates/klipdeck-core/src/protocol.rs` (**locked M2**)
- `crates/**`, `src-tauri/**` (no audio-engine or IPC changes)
- Any store/socket production path — mock data stays in `apps/desktop/src/mocks/`

### Out of scope (separate tasks)
- Drawing waveforms on pads (this task only animates a playhead **if** a waveform already exists)
- Pad re-layout (square pads, 5–6 columns), mixer fader redesign, category colors

---

## 3. Motion tokens (`motion.css`)
`tokens.css` is locked, so motion values live in a new file imported after it. Colors, radii and spacing must still come from `tokens.css` only.

```css
:root {
  --ease-tactile: cubic-bezier(0.2, 0, 0, 1);
  --dur-press: 90ms;       /* DESIGN_SYSTEM §5 */
  --dur-hit: 120ms;
  --dur-overlay: 120ms;
  --dur-panic-fade: 150ms;
  --dur-fader-slide: 200ms;
  --meter-release: 300ms;
  --meter-peak-hold: 1000ms;
}
```
If the reviewer says motion values must live in `tokens.css`, stop and post `[blocked]: motion tokens need tokens.css unlock`.

---

## 4. Requirements

| # | Element | Behaviour | Driven by |
|---|---|---|---|
| M1 | **Pad press** | `scale(0.97)` over `--dur-press` with `--ease-tactile`. Top bevel `inset 0 1px 0 rgba(255,255,255,0.06)` switches to a pressed inner shadow while held. | `:active` / pointerdown |
| M2 | **Trigger hit** | One `filter: brightness()` flash, 1.6 → 1.0 over `--dur-hit`, then settles into the playing state. | Pad-start event from the engine. Re-triggering (`RESTART`) replays it. |
| M3 | **Progress ring** | SVG `stroke-dashoffset` fills over the clip duration. Must reset instantly on restart and clear instantly on stop/choke. | Engine start time + clip duration (see §5) |
| M4 | **Waveform playhead** *(only if a waveform is present)* | A 1px line moves via `transform: translateX()` in sync with M3. | Same source as M3 |
| M5 | **Loop pads** | Playhead/ring jumps back to 0 each cycle. **No** glow, pulse or breathing effect. | Loop wrap |
| M6 | **VU meters** | Instant attack, `--meter-release` decay, peak marker held for `--meter-peak-hold` then falls. Interpolated at display refresh rate between 20 Hz updates. | WebSocket meter frames |
| M7 | **Auto-duck** | Ambience fader cap slides −10 dB over `--dur-fader-slide` when ducking starts and back when it ends. | Duck state — **see §5 dependency** |
| M8 | **Panic** | All playing pads fade ring/highlight to idle over `--dur-panic-fade`, voice count drops to 0. The stop command is sent **before** any animation starts. | Panic button / Shift+Esc |
| M9 | **Search open/close** | Opacity 0→1 plus `translateY(4px)`→0 over `--dur-overlay`. Panic footer stays above the overlay and clickable. | Ctrl+K / Esc |
| M10 | **Loading skeleton** | Static `--bg-elevated` blocks, or a slow opacity pulse (≥1.2s). **No shimmer gradient.** | Loading state |

### Hard rules
1. **Animate only `transform`, `opacity` and `filter`.** No animating `width`, `height`, `top`, `left`, `box-shadow` size or layout properties. (Bevel swap in M1 is an instant state change, not an animation.)
2. **No per-frame React re-renders.** M3, M4 and M6 update via `requestAnimationFrame` writing to refs / CSS variables.
3. **No CSS-timer-only progress.** The ring must not keep running after a stop, choke or panic.
4. **Nothing over 300ms** except meter decay, peak hold and clip-length progress. No springs, bounces or overshoot.
5. **No decorative motion:** no pulsing glows, gradient shimmers, staggered card entrances or idle animations.
6. **Focus-visible ring** (2px `--accent-primary`) appears instantly — never animated.
7. Respect AGENTS.md rule 7: no new hex colors, radii or inline style hacks.

### Reduced motion (`prefers-reduced-motion: reduce`)
- Disable M1 scale, M2 flash, M9 slide, M10 pulse, M7 slide (fader jumps).
- Keep state feedback: playing border/background still changes instantly; ring and meters still show values (meters may update at 20 Hz without interpolation).
- Every tap must still give visible confirmation.

### Optional (needs product sign-off, not in DESIGN_SYSTEM.md)
- Mobile OLED Dim mode disables M2 and M4 to save battery. Implement behind a flag, default **off**.

---

## 5. Dependencies & blockers
Check what the locked protocol already sends **before** coding:

| Needed | If present | If missing |
|---|---|---|
| Pad start time (or position) + clip duration | Drive M3/M4 from it | Post `[blocked]: protocol lacks playback position for progress ring` |
| Stop / choke / panic events per voice | Clear ring instantly | Post `[blocked]` — do not fake with timers |
| Duck active/inactive state | Implement M7 | **Skip M7**, note it in the summary. Do not infer ducking from meter levels. |
| Meter frames (20 Hz) | Implement M6 | — |

---

## 6. Acceptance criteria
- [ ] M1–M10 behave as specified on desktop (1440×900) and mobile PWA (390×844).
- [ ] Re-triggering a `RESTART` pad mid-play resets the ring to 0 and replays the hit flash.
- [ ] Panic: audio-stop command is dispatched in the same tick as the click/keypress; visual fade completes within 150ms; no ring keeps moving afterwards.
- [ ] Panic footer is visible and clickable while the Ctrl+K overlay is open.
- [ ] With 16 pads playing and meters live, Chrome DevTools Performance shows no long tasks >50ms and no layout/reflow caused by animation over a 10s recording.
- [ ] With reduced motion on: no scale, slide, flash or pulse; all state changes still visible.
- [ ] No new hex values or radii outside `tokens.css` (grep check).
- [ ] Screenshots / short screen recordings saved to `qa-screenshots/` (gitignored).

## 7. Tests
- `useMeterBallistics`: instant attack, correct decay at 300ms, peak hold 1000ms then release.
- `usePlayhead`: progress 0→1 over duration; reset on restart; stops on stop/choke/panic.
- `usePrefersReducedMotion`: reacts to media-query change.
- Pad: hit flash class applied on start event and re-applied on restart.
- PanicBar: stop command fires before animation state changes.

## 8. Verification gate (must pass before `[review]`)
```bash
CARGO_BUILD_JOBS=2 cargo check --workspace && CARGO_BUILD_JOBS=2 cargo test --workspace && pnpm typecheck && pnpm lint && pnpm test && pnpm build
```

## 9. Completion
End with the 5-bullet plain-English summary required by AGENTS.md rule 12: files changed, why each motion choice was made, and how playback/meter data flows from the WebSocket to the animated elements.
