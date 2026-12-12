# CURRENT_TASK.md — Milestone 0: Workspace Scaffold & Design Token Lock

## Execution Mode
- **Mode:** Single Agent (`agy` CLI, `Acc1`, `Gemini 4 Hydrogen`, `/effort Medium`)
- **Rule:** Do NOT implement business logic, audio DSP, or full views yet — compile-clean workspace stubs and design tokens only.

## Exact File Ownership & Deliverables
1. **Rust Cargo Workspace:**
   - Root `Cargo.toml` with members: `crates/klipdeck-core`, `crates/klipdeck-audio`, `crates/klipdeck-server`, `src-tauri`.
   - Use exact crate versions from `DOCS_REFERENCE.md`.
   - Gate `pipewire = "0.10.1"` under `[target.'cfg(target_os = "linux")'.dependencies]` and `wasapi = "0.21.0"` under `[target.'cfg(target_os = "windows")'.dependencies]` so Linux Mint compiles cleanly without Windows COM errors.
   - Minimal stub `src/lib.rs` (and `src-tauri/src/main.rs`, `src-tauri/tauri.conf.json`, `src-tauri/capabilities/default.json`) so `cargo check --workspace` passes.
2. **pnpm Workspace:**
   - `pnpm-workspace.yaml` and root `package.json` with `packages/shared-ui`, `apps/desktop` (Vite 6 + React 19 + TS), and `apps/mobile-pwa` (Vite 6 + React 19 + TS + `public/manifest.webmanifest`).
   - Root scripts: `pnpm typecheck`, `pnpm lint`, `pnpm test`, `pnpm build`.
3. **Design Tokens:**
   - Create `packages/shared-ui/src/styles/tokens.css` using the exact `:root` tokens from `DESIGN_SYSTEM.md`.

## MUST NOT Touch
- `AGENTS.md`, `ARCHITECTURE.md`, `DESIGN_SYSTEM.md`, `DOCS_REFERENCE.md`, `.cargo/config.toml`, `.gitignore`, `.rooignore`.

## Verification Gate (All Must Exit 0)
```bash
CARGO_BUILD_JOBS=2 cargo check --workspace && pnpm typecheck && pnpm lint && pnpm build
