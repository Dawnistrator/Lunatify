# Contributing to Lunatify

Thank you for your interest in contributing to **Lunatify**!

## License & Scope Guardrails

1. **`GPL-3.0-only` Compliance:** All contributions are licensed under **GNU General Public License v3.0 only** (`GPL-3.0-only`) to match open-source Slint licensing.
2. **Music-Only Scope:** Lunatify is strictly focused on **Music**, **Album Art**, **Library**, **Artists**, **Playlists**, **Search**, **Queue**, **Synced Lyrics (`LRCLIB`)**, and **Bounded Disk Cache**. Pull requests adding podcasts, audiobooks, or audio visualizers will not be accepted.
3. **Strict Spotify Premium & Policy Compliance:**
   - Do **not** remove or weaken the mandatory `product == "premium"` check.
   - Do **not** hardcode any `Spotify Client ID`, `Client Secret`, token, or API key anywhere in source code, tests, or assets.
   - Do **not** add audio downloading, raw cache export, DRM circumvention, or unauthorized third-party streaming fallbacks.

## Required Checks Before Opening a PR

Run these commands from the repository root and confirm zero errors and zero warnings:

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo build
```

When modifying `.slint` UI layout, themes, fonts, or rendering, re-render screenshots and inspect them visually:

```powershell
.\target\debug\lunatify.exe --render-preview docs\previews
```
