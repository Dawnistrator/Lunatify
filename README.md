# Lunatify

A lightweight desktop Spotify music client written in pure Rust (**Edition 2024**) and **Slint `1.19.1`** with zero Electron or WebView overhead, built for album-art-first browsing, synced karaoke lyrics, and native Windows 11 desktop integration.

> **Spotify Premium Required:** Lunatify requires an **active Spotify Premium account** and a **user-provided `Spotify Client ID`** (OAuth 2.0 PKCE loopback at `http://127.0.0.1:8888/callback`). Zero credentials or tokens are stored in the repository or compiled binary.

---

## Key Features

- **Music-Only Client:** Focused on Album Art, Cover Flow, Home Rotation, Library (`Saved Tracks` & `Saved Albums`), Artists, Playlists, debounced Search (`250 ms`), Queue, Synced Lyrics, and Bounded Disk Cache (no Podcasts, no Visualizer).
- **Direct Audio Streaming & Spotify Connect (`librespot 0.8.0`):** Plays Spotify streams directly over Windows WASAPI (`320 kbps`, gapless playback, dynamic normalization) and registers as a Spotify Connect device named `Lunatify (PC)`.
- **Spotify Web API Catalog (`rspotify 0.16.1`):** Syncs Home rotation, Saved Tracks, Saved Albums, Followed Artists, Playlists, Search, and Like/Unlike mutations with optimistic updates and rollback.
- **Resizable & Collapsible Navigation Sidebar + Resizable Right Drawer:** Drag the left splitter to resize (`170px` to `380px`) or collapse into a `72px` icon and playlist-art rail, and drag the right drawer splitter left (`240px` to `680px`, double-click toggles `284px`/`420px`, or press `[` / `]`) to read long Synced Lyrics and Queue titles without truncation (persisted in `config.toml`).
- **Album-Art-First Cover Flow:** Interactive 5-card Cover Flow carousel with horizontal glide and hover-lift transitions.
- **6 Dynamic Themes with 4-Weight TrueType Typography:**
  | ID | Preset | Background | Text / Accent | Font | Window Corners |
  |---|---|---|---|---|---|
  | `0` | **Pitch Black** *(Default)* | `#000000` | `#FFFFFF` | IBM Plex Sans | Rounded |
  | `1` | **CMD Green** | `#000000` | `#00FF41` | JetBrains Mono | Sharp `0px` |
  | `2` | **Amber CRT** | `#000000` | `#FFB000` | JetBrains Mono | Sharp `0px` |
  | `3` | **Cyan Matrix** | `#000000` | `#00F0FF` | JetBrains Mono | Sharp `0px` |
  | `4` | **Paper Swiss** | `#FFFFFF` | `#000000` | IBM Plex Sans | Rounded |
  | `5` | **Lunar** | `#06050B` | `#F2ECFF` / `#9D6BFF` | IBM Plex Sans | Rounded |
- **Karaoke Synced Lyrics (`LRCLIB`):** Automatic `.lrc` lookup and local disk caching with millisecond highlighting (`200 ms` tracking), click-to-seek, Full Karaoke view (`K`), side Lyrics Drawer (`L`), plain/instrumental fallbacks, and live 1-line Mini-Player strip.
- **Bounded Disk Cache (`100 MB` to `2 GB`):** Enforces LRU size caps across `%LOCALAPPDATA%\Lunatify\cache` (75% audio, 20% album art, 5% lyrics and metadata) with live breakdown and one-click **Clear Cache**.
- **Native Windows 11 Integrations:**
  - Frameless titlebar with 8-way resize (`winit`) and dynamic DWM rounded corners & border colors (`DwmSetWindowAttribute`).
  - **Windows SMTC** (`souvlaki`): publishes metadata, album art, and playback controls to Windows 11 Media Flyout, Lock Screen, and **Windhawk Dynamic Island**.
  - **System Tray** (`tray-icon`): minimize-to-tray keeps audio and SMTC active in the background with quick playback menu controls.
  - **Global Hotkeys** (`global-hotkey`): background controls via `Ctrl+Alt+Space`, `Ctrl+Alt+Left/Right`, and `Ctrl+Alt+M`.
  - **Always-on-Top Mini-Player (`M`):** Draggable `380×154` companion window with transport controls, seek bar, pin toggle, and live lyric strip.
- **Built-in Spotify Client ID Setup Tutorial:** 5-step guide inside Settings with **Open Spotify Dashboard** and **Copy Redirect URI** actions.

## Visual Previews

| Pitch Black (Default) | Lunar Theme |
|---|---|
| ![Home Pitch Black](docs/previews/01-home-pitch-black.png) | ![Home Lunar](docs/previews/11-home-lunar.png) |

| Full Karaoke Mode | Spotify Client ID Setup Tutorial |
|---|---|
| ![Full Karaoke Pitch Black](docs/previews/06-karaoke-pitch-black.png) | ![Settings Tutorial](docs/previews/10-settings-tutorial.png) |

## Quick Start

### Prerequisites

- **Rust** toolchain (Edition 2024; verified on Windows `1.99.1` with `stable-x86_64-pc-windows-gnu` MinGW64 + `windres` + `libdwmapi.a`, or `x86_64-pc-windows-msvc`)
- **Active Spotify Premium account** and a personal `Spotify Client ID` (see the in-app **Tutorial** inside Settings)

### Build & Run

```powershell
# Production release binary (LTO, no console window, embedded icon)
cargo build --release
.\target\release\lunatify.exe
```

Or double-click [start-lunatify.bat](start-lunatify.bat) on Windows (launches `target\release\lunatify.exe` directly, or builds it automatically on first run; pass `--rebuild` or `--debug` as needed).

### Render Static UI Previews

```powershell
cargo build
.\target\debug\lunatify.exe --render-preview docs\previews
```

## Keyboard Shortcuts

### In-App Shortcuts (When Focused)

| Shortcut | Action |
|---|---|
| `Space` | Play / Pause |
| `Left` / `Right` | Previous / Next track |
| `/` | Focus Search bar |
| `K` | Toggle Full Karaoke view |
| `L` | Toggle Synced Lyrics drawer |
| `Q` | Toggle Queue drawer |
| `[` / `]` | Widen / narrow open Right Drawer (`Lyrics` or `Queue`) |
| `M` | Toggle Always-on-Top Mini-Player window |
| `T` | Cycle across all 6 Themes |
| `,` | Open / Close Settings |
| `Esc` | Close tutorial / modal / drawer / Karaoke view |

### Global Shortcuts (When in Background)

| Shortcut | Action |
|---|---|
| `Ctrl + Alt + Space` | Play / Pause |
| `Ctrl + Alt + Left` | Previous track |
| `Ctrl + Alt + Right` | Next track |
| `Ctrl + Alt + M` | Toggle Always-on-Top Mini-Player |

## Architecture

See [docs/BLUEPRINT.md](docs/BLUEPRINT.md) for the thread separation model (`Slint` UI thread <-> `Tokio` core coordinator), cache quotas, and security boundaries.

## License, Security & Attribution

- **License:** [GNU General Public License v3.0 only (`GPL-3.0-only`)](LICENSE), matching open-source Slint licensing requirements.
- **Third-Party Fonts & Crates:** See [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) (*IBM Plex Sans* and *JetBrains Mono* under SIL OFL 1.1).
- **Security & Policy:** See [SECURITY.md](SECURITY.md).
- **Contributing:** See [CONTRIBUTING.md](CONTRIBUTING.md).

> *Lunatify is an independent open-source project and is not affiliated with, endorsed by, or sponsored by Spotify AB.*
