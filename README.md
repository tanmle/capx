# CapX — 10x Lightshot in Rust

Fast, privacy-first screenshot & annotation tool for **Windows** and **macOS**, built in Rust with non-destructive vector annotations, hybrid project organization, and branded short URLs on `https://www.myday.io.vn/`.

## Workspace Crates

- `capx-core` — Geometry, HiDPI scaling, non-destructive vector annotation model, Undo/Redo command history, Hybrid Project registry.
- `capx-capture` — Cross-platform screen capture (`xcap` for Windows & macOS) + pixel color sampler.
- `capx-render` — Anti-aliased vector compositor (`tiny-skia`), Blur/Pixelate redaction, Beautify framing, PNG/WebP/JPEG export.
- `capx-sync` — Local project storage, offline upload queue, `personal-timesheet` / `myday.io.vn` API client & URL regeneration.
- `capx-app` — Interactive fullscreen overlay (`eframe`/`egui`), system tray, global hotkeys, and CLI (`capx capture`, `capx projects`).

## Quick Start

```bash
cargo test --workspace
cargo run -p capx-app -- --help
```
