# Layra

A small native desktop app (Rust + [egui](https://github.com/emilk/egui)) to calculate the
real cost and a selling price for 3D prints. Built for Mirra's PrintLab. Runs on Windows and Linux.

The UI is in German; code and docs are in English.

## What it calculates

| Item | Formula |
|---|---|
| Filament | Σ grams × (spool price ÷ spool weight), multi-material supported |
| Electricity | avg. power (W) ÷ 1000 × print hours × price per kWh |
| Printer depreciation | printer price ÷ lifetime hours × print hours |
| Maintenance | maintenance €/h × print hours (nozzles, belts, build plates, ...) |
| Failure surcharge | failure rate % × (filament + electricity + depreciation + maintenance) |
| Labor | manual minutes ÷ 60 × hourly rate |
| Extras | fixed amount (packaging, magnets, heat inserts, ...) |
| **Total cost** | sum of all above (break-even) |
| **Selling price** | total cost × (1 + margin %) |

With a quantity > 1 (several parts on one plate) the per-piece cost and price are shown as well.
Prices are shown without VAT (small business rule, § 19 UStG).

## Features

- Live calculation while typing, German number format (`0,35`)
- Editable filament profiles (name, spool price, spool weight)
- Several filaments per job (multi-material / multi-toolhead)
- All settings and the last job are saved automatically
- "Zusammenfassung kopieren" copies a plain-text breakdown to the clipboard
- Light / dark / system theme

## Build

Requires a current stable Rust toolchain (egui 0.38 needs Rust ≥ 1.95).

```bash
cargo build --release
# Linux:   target/release/layra
# Windows: target\release\layra.exe
```

Linux runtime needs X11 or Wayland and OpenGL (Mesa) – present on any normal desktop.
On Windows the release build has no console window.

Run the tests:

```bash
cargo test
```

## Release

Actions → **Release** → *Run workflow* → enter the version number.
The workflow builds Linux and Windows binaries and publishes them as release `v<version>`.

## Project layout

```
src/calc.rs   pure cost model + unit tests (no GUI dependency)
src/main.rs   egui GUI, persistence, formatting
```

## Where settings are stored

eframe's persistence directory:

- Linux: `~/.local/share/layra/`
- Windows: `%APPDATA%\Layra\data\`

Delete it to reset everything to defaults.
