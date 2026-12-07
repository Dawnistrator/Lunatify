# Third-Party Licenses & Attributions

Lunatify is licensed under the **GNU General Public License v3.0 only** (`GPL-3.0-only`). See [LICENSE](LICENSE) for the full license text.

This document lists bundled fonts, assets, and direct crate dependencies used in Lunatify.

## Bundled Fonts (`assets/fonts/`)

| Font Family | Files | License | Source |
|---|---|---|---|
| **IBM Plex Sans** (`Regular`, `Medium`, `SemiBold`, `Bold`) | `assets/fonts/IBMPlexSans-{Regular,Medium,SemiBold,Bold}.ttf` | SIL Open Font License 1.1 (`OFL-1.1`) | https://github.com/IBM/plex |
| **JetBrains Mono** (`Regular`, `Medium`, `SemiBold`, `Bold`) | `assets/fonts/JetBrainsMono-{Regular,Medium,SemiBold,Bold}.ttf` | SIL Open Font License 1.1 (`OFL-1.1`) | https://www.jetbrains.com/lp/mono/ |

## Direct Rust Dependencies (`Cargo.toml`)

- **Slint (`1.19.1`)** & **`slint-build` (`1.19.1`)**: `GPL-3.0-only` (open-source license selected by Lunatify) / Royalty-free / Commercial.
- **`librespot-core`, `librespot-playback`, `librespot-connect`, `librespot-metadata`, `librespot-discovery`, `librespot-protocol` (`0.8.0`)**: MIT.
- **`rspotify` (`0.16.1`)**: MIT.
- **`souvlaki` (`0.9.3`)**: MIT.
- **`tray-icon` (`0.28.0`)**: MIT OR Apache-2.0.
- **`global-hotkey` (`0.11.0`)**: MIT OR Apache-2.0.
- **`keyring` (`4.2.0`)**: MIT OR Apache-2.0.
- **`winresource` (`0.1.34`, Windows build dependency)**: MIT.
- **`image` (`0.25`)**: MIT OR Apache-2.0.
- **`tokio` (`1`)**: MIT.
- **`futures-util` (`0.3`)**: MIT OR Apache-2.0.
- **`reqwest` (`0.12`)**: MIT OR Apache-2.0.
- **`serde` (`1`)**, **`serde_json` (`1`)**, **`toml` (`1`)**, **`url` (`2`)**, **`thiserror` (`2`)**, **`anyhow` (`1`)**, **`directories` (`6`)**, **`tracing` (`0.1`)**, **`tracing-subscriber` (`0.3`)**: MIT OR Apache-2.0 (or MIT).

## External Public Data Services

- **LRCLIB** (`https://lrclib.net`): Community synced lyrics service queried at runtime with attribution `User-Agent`.
- **Spotify Web API** (`https://api.spotify.com`): Accessed strictly using each user's personal Spotify Developer `Client ID` and active Spotify Premium session.
