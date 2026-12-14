# DESIGN_SYSTEM.md — KlipDeck ("High-Contrast Stage Console")

## 1. Aesthetic Direction
- **Visual Identity:** Hardware-inspired tactile broadcast console built on the **High-Contrast Stage** theme (`#000000` true-black canvas, stronger `>= 3:1` borders, and WCAG AAA primary/secondary labels). Zero clutter — readable at arm's length in a dim gaming room or on a phone propped under a monitor.
- **Density & Ergonomics:** Large thumb-friendly tap targets on mobile (minimum `72px × 72px` pads, `10px` gutter), crisp tabular dB/LUFS/timer readouts, flat recessed mixer tracks (`--bg-track`), M3E connected segmented pill groups, shape-morphing active pads (`12px -> 20px`), and an always-pinned **PANIC STOP ALL** bar so users can kill audio in under 0.5 seconds.

## 2. Color System (`packages/shared-ui/src/styles/tokens.css`)
KlipDeck ships a single default theme (`[data-theme="stage"]`, initialized via `applyTheme(getStoredTheme())` from `@klipdeck/shared-ui` and persisted in `localStorage` under `klipdeck-theme`).

### Verified Semantic Color Tokens (`stage`)
All primary and secondary text pairs clear WCAG AAA (`>= 11:1`), filled button foregrounds (`--on-*`) clear WCAG AAA (`>= 7.3:1`), and hardware seams (`--border-default` / `--border-strong`) clear `>= 3.3:1`.

| Token | Value | Usage |
| :--- | :--- | :--- |
| `--bg-canvas` | `#000000` | Desktop application backdrop |
| `--bg-mobile-canvas` | `#000000` | Mobile PWA shell backdrop |
| `--bg-oled-pure` | `#000000` | Battery Saver OLED Dim overlay |
| `--bg-surface` | `#0D0F12` | Panels, pad idle faces, mixer strips |
| `--bg-elevated` | `#171B21` | Hover pads, modals, active drawers |
| `--bg-track` | `#000000` | Flat recessed fader rails, meter wells, inputs |
| `--border-hairline` | `#3A4454` | Subtle 1px channel/list seam dividers |
| `--border-default` | `#58677E` | Hardware seams & card outlines (`>= 3.3:1` on surface) |
| `--border-strong` | `#8899B2` | Interactive inputs & active borders (`>= 5.9:1` on elevated) |
| `--text-primary` | `#FFFFFF` | Primary pad labels & headings (`>= 17.2:1`) |
| `--text-secondary` | `#C8D1DE` | Metadata, hotkeys, captions (`>= 11.2:1`) |
| `--text-muted` | `#A6B2C4` | Quiet helper labels (`>= 8.9:1`) |
| `--accent-primary` | `#14F1C0` | Active pad ring, primary CTAs, LAN status |
| `--accent-hover` | `#52F7D2` | Primary CTA hover |
| `--on-accent` | `#000000` | Text/icons on `--accent-primary` (`14.37:1`) |
| `--accent-clipper` | `#FFB020` | Live Friend Clipper CTA & trim handles |
| `--on-clipper` | `#000000` | Text/icons on `--accent-clipper` (`11.48:1`) |
| `--status-success` | `#34E073` | Health check pass / VU safe zone (`<= -6 dB`) |
| `--on-success` | `#000000` | Text/icons on `--status-success` (`12.06:1`) |
| `--status-warning` | `#FFB020` | Krisp/PTT advisory / VU `-6` to `-1 dB` |
| `--on-warning` | `#000000` | Text/icons on `--status-warning` (`11.48:1`) |
| `--status-danger` | `#FF6666` | PANIC STOP ALL, clipping (`> -1 dBTP`), errors (`6.04:1` on elevated) |
| `--on-danger` | `#000000` | Text/icons on `--status-danger` (`7.34:1`) |
| `--focus-ring` | `#FFFFFF` | 2px `:focus-visible` ring (`21.0:1` on black) |
| `--bus-mic` | `#34E073` | Bus 1 Physical Mic fader fill |
| `--bus-ambience` | `#5CE1FF` | Bus 2 Ambience / Music fader fill & badge |
| `--bus-sfx` | `#14F1C0` | Bus 3 Soundboard SFX fader fill |
| `--bus-monitor` | `#C8D1DE` | Bus 4 Local Monitor Out fader fill |
| `--scrollbar-track` | `#000000` | Custom dark scrollbar track |
| `--scrollbar-thumb` | `#58677E` | Custom dark scrollbar thumb |
| `--scrollbar-thumb-hover` | `#8899B2` | Custom dark scrollbar thumb hover |
| `--safe-top` / `--safe-bottom` | `env(...)` | Mobile PWA edge-to-edge safe-area inset tokens |

## 3. Typography Scale
- **UI & Pad Labels:** `--font-ui` (`'Inter', system-ui, -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif`).
- **Audio Telemetry & Shortcuts:** `--font-mono` (`'JetBrains Mono', ui-monospace, SFMono-Regular, Menlo, Consolas, monospace`) with mandatory `font-variant-numeric: var(--font-num-tabular)` (`tabular-nums`) for dB, LUFS, Hz/kHz, ms latency, and countdowns.
- **Pad Title Wrapping:** Weight `600` (`--weight-semibold`), `--text-sm` (`0.8125rem` / `13px`), unitless `--leading-snug` (`1.35`), max 2 wrapped lines with `word-break: normal; overflow-wrap: break-word;` — NEVER single-line mid-word truncation.

## 4. Shape, Elevation & Selective M3E Craft
- **Shape Tokens:** `--radius-sm: 6px`, `--radius-md: 12px`, `--radius-lg: 16px`, `--radius-pad-idle: 12px`, `--radius-pad-active: 20px`, `--radius-pill: 999px`.
- **Shape-Morphing Active Pads:** Rapid tap press stays crisp (`90ms`, zero bounce), while `.playing` pads smoothly morph corner radius (`12px -> 20px` over `200ms`).
- **M3E Connected Segmented Groups:** Bus filters and board tabs sit in connected `--bg-track` capsules where the selected segment shifts to `--radius-pill` (`999px`) with higher tonal contrast.
- **Elevation:** Crisp `1px solid var(--border-default)` + subtle inner top bevel `inset 0 1px 0 var(--bevel-top)` to evoke physical silicone pads rather than blurry drop shadows. Never enable OS window `"transparent": true` in Tauri.

## 5. Motion & Responsive Breakpoints
- **Motion:** `90ms cubic-bezier(0.2, 0, 0, 1)` tactile press-down (`scale(0.97)`) on pads; restrained `--ease-spatial-spring` (`cubic-bezier(0.16, 1, 0.3, 1)`, zero-bounce exponential settle) ONLY on infrequent overlays/sheets; honor `prefers-reduced-motion`.
- **Desktop Breakpoints (CSS-only):** Min window `720×560`, fluid pad grid `repeat(auto-fill, minmax(156px, 1fr))`, `@container` collapse of Studio Mixer into a slide-over drawer below `1080px` width, and `360px` max mixer width on ultrawide monitors.
- **Mobile PWA Breakpoints (CSS-only):** Portrait Phone (`< 768px`, 3-col grid + bottom thumb dock), Landscape Phone (`max-height: 500px` and `orientation: landscape`: single-row header, 4–5 col grid, right-edge rail with `--safe-left`/`--safe-right`), and Tablet (`>= 768px` and `min-height: 501px`: side-by-side grid + persistent Touch Mixer sidebar).
