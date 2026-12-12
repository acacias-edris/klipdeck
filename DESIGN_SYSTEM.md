# DESIGN_SYSTEM.md — KlipDeck ("Tactile OLED Studio Console")

## 1. Aesthetic Direction
- **Visual Identity:** Hardware-inspired tactile broadcast console (Teenage Engineering precision meets true-black OLED audio mixer). High-contrast, dark-first, zero clutter — readable at a glance in a dim gaming room or on a phone propped under a monitor.
- **Density & Ergonomics:** Large thumb-friendly tap targets on mobile (minimum `72px × 72px` pads, `10px` gutter), crisp tabular dB/LUFS/timer readouts, and an always-pinned red **PANIC STOP ALL** bar so users can kill audio in under 0.5 seconds.

## 2. Semantic Color Tokens (`packages/shared-ui/src/styles/tokens.css`)
| Token | Value | Usage |
| :--- | :--- | :--- |
| `--bg-canvas` | `#090B0E` | Desktop app backdrop (OLED-friendly near-black) |
| `--bg-oled-pure` | `#000000` | Mobile PWA canvas & Battery Saver Dim mode |
| `--bg-surface` | `#12161D` | Panels, pad idle surfaces, mixer strips |
| `--bg-elevated` | `#1B222C` | Hover pads, modals, active drawer |
| `--text-primary` | `#F3F6FA` | Primary pad labels & headings (contrast > 14:1) |
| `--text-secondary` | `#8F9BAE` | LUFS badges, hotkeys, latency & timer metadata |
| `--border-default` | `#252E3D` | 1px hardware seam hairlines |
| `--accent-primary` | `#00D4A6` | Active playing pad ring, connected LAN/USB indicator |
| `--accent-hover` | `#1AE5B8` | Primary CTA hover |
| `--accent-clipper` | `#F59E0B` | Live Friend Clipper ("Clip Last 10s") & trim handles |
| `--bus-ambience` | `#38BDF8` | Looping ambience / music bus faders & badges |
| `--status-success` | `#22C55E` | Audio health check passed / VU safe zone |
| `--status-warning` | `#F59E0B` | Krisp warning / VU -6 dB to -1 dB |
| `--status-danger` | `#EF4444` | PANIC STOP ALL, clipping peak (> -1 dBTP), errors |

## 3. Typography Scale
- **UI & Pad Labels:** `Inter`, system-ui, sans-serif (`600` weight on pads, max 2 wrapped lines — NEVER single-line mid-word truncation like Kenku FM).
- **Audio Telemetry / Meters:** `JetBrains Mono`, ui-monospace (`font-variant-numeric: tabular-nums` mandatory for dB, LUFS, ms latency, and countdowns).

## 4. Spacing, Shape & Elevation
- **Spacing Scale:** `4px, 8px, 12px, 16px, 24px, 32px`
- **Border Radius:** `--radius-sm: 6px` (badges/inputs), `--radius-md: 12px` (sound pads & mixer channels), `--radius-lg: 16px` (modals/sheets)
- **Elevation:** Crisp `1px solid var(--border-default)` + subtle inner top bevel `inset 0 1px 0 rgba(255,255,255,0.06)` to evoke physical silicone pads rather than blurry drop shadows.

## 5. Motion & 5 Mandatory UI States
- **Motion:** `90ms cubic-bezier(0.2, 0, 0, 1)` tactile press-down (`scale(0.97)`) on pad tap; circular SVG progress ring synced smoothly to clip duration; respect `prefers-reduced-motion`.
- **Mandatory States:** Every view and pad component MUST implement **Default**, **Loading (skeleton)**, **Empty (guided drag-drop or import CTA)**, **Error (actionable audio/network recovery banner)**, and **Focus-Visible (2px `--accent-primary` ring)**.

## 6. Anti-AI-Slop Do / Don't Rules
- **DO:** Keep mobile pads square/chunky with clear 2-line titles, mode pills (`1-SHOT`, `LOOP`, `HOLD`, `TOGGLE`), and instant visual feedback when playing.
- **DON'T:** Never use purple/pink neon cyberpunk gradients, floating frosted glassmorphism blobs, tiny 24px icon-only buttons without labels, or nested card-inside-card boxes.

## 7. Starter `packages/shared-ui/src/styles/tokens.css`
```css
:root {
  --bg-canvas: #090b0e;
  --bg-oled-pure: #000000;
  --bg-surface: #12161d;
  --bg-elevated: #1b222c;
  --text-primary: #f3f6fa;
  --text-secondary: #8f9bae;
  --border-default: #252e3d;
  --accent-primary: #00d4a6;
  --accent-hover: #1ae5b8;
  --accent-clipper: #f59e0b;
  --bus-ambience: #38bdf8;
  --status-success: #22c55e;
  --status-warning: #f59e0b;
  --status-danger: #ef4444;
  --radius-sm: 6px;
  --radius-md: 12px;
  --radius-lg: 16px;
  --font-ui: 'Inter', system-ui, -apple-system, sans-serif;
  --font-mono: 'JetBrains Mono', ui-monospace, SFMono-Regular, monospace;
}
