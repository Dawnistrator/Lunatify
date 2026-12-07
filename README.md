<div align="center">

<img src="assets/icons/lunatify.svg" alt="Lunatify logo" width="88" height="88" />

<h1>Lunatify</h1>

<p>
  <strong>A native desktop Spotify music client for Windows 11, written in pure Rust and Slint.</strong><br />
  No Electron, no WebView, no podcasts: built around album art, synced karaoke lyrics, and direct WASAPI playback.
</p>

<p>
  <img src="https://img.shields.io/badge/Rust-Edition%202024-000000?style=flat-square&logo=rust&logoColor=white" alt="Rust Edition 2024" />
  <img src="https://img.shields.io/badge/UI-Slint%201.19.1-111111?style=flat-square" alt="Slint 1.19.1" />
  <img src="https://img.shields.io/badge/Platform-Windows%2011%20x64-0C0A14?style=flat-square" alt="Windows 11 x64" />
  <img src="https://img.shields.io/badge/Audio-librespot%200.8.0%20WASAPI-151124?style=flat-square" alt="librespot 0.8.0 WASAPI" />
  <img src="https://img.shields.io/badge/License-GPL--3.0--only-9D6BFF?style=flat-square" alt="GPL-3.0-only" />
</p>

<p>
  <a href="#visual-tour">Visual Tour</a> ·
  <a href="#what-lunatify-does">Features</a> ·
  <a href="#six-dynamic-themes">Themes</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="#shortcuts-and-controls">Shortcuts</a> ·
  <a href="#architecture">Architecture</a>
</p>

<br />

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/previews/05-home-paper-swiss.png" />
  <img src="docs/previews/01-home-pitch-black.png" alt="Lunatify Home view with Cover Flow and Your Rotation" width="100%" />
</picture>

</div>

---

> [!IMPORTANT]
> **Spotify Premium and your own `Spotify Client ID` are required.**
> Lunatify authenticates via OAuth 2.0 PKCE loopback (`http://127.0.0.1:8888/callback`), verifies `product == "premium"` on `/v1/me`, and stores tokens only in Windows Credential Manager. No credentials, tokens, or secrets live in this repository or in compiled binaries. Lunatify is strictly a streaming client and does not support downloading, exporting, or decrypting audio.

## Visual Tour

<table>
  <tr>
    <td width="50%" align="center">
      <img src="docs/previews/13-lyrics-drawer-wide.png" alt="Lunar theme with widened Synced Lyrics drawer" />
      <br />
      <sub><strong>Lunar theme + Resizable Lyrics Drawer</strong> (dragged to 440px)</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/previews/06-karaoke-pitch-black.png" alt="Full Karaoke synced lyrics view in Pitch Black" />
      <br />
      <sub><strong>Full Karaoke Stage (<code>K</code>)</strong> with click-to-seek timestamps</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/previews/14-library-tracks-cmd.png" alt="Library track list in CMD Green theme" />
      <br />
      <sub><strong>Library Track Table</strong> in CMD Green (click any row to play)</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/previews/07-settings-themes.png" alt="Settings modal with disk cache meter, 6 themes, and Spotify auth" />
      <br />
      <sub><strong>Settings Modal (<code>,</code>)</strong> with bounded cache meter and Spotify auth</sub>
    </td>
  </tr>
</table>

### Always-on-Top Mini-Player (`M`)

A draggable `380x154` companion window with transport controls, interactive seek bar, pin toggle, and a live 1-line synced lyric strip.

<p align="center">
  <img src="docs/previews/08-mini-player-pitch-black.png" alt="Mini-Player in Pitch Black" width="32%" />
  <img src="docs/previews/09-mini-player-amber.png" alt="Mini-Player in Amber CRT" width="32%" />
  <img src="docs/previews/12-mini-player-lunar.png" alt="Mini-Player in Lunar" width="32%" />
</p>

<details>
<summary><strong>Browse all 6 theme presets and the built-in Client ID tutorial</strong></summary>
<br />
<table>
  <tr>
    <td width="50%" align="center">
      <img src="docs/previews/01-home-pitch-black.png" alt="Pitch Black theme" />
      <br /><sub><strong>0. Pitch Black</strong> (Default, IBM Plex Sans, Rounded)</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/previews/11-home-lunar.png" alt="Lunar theme" />
      <br /><sub><strong>5. Lunar</strong> (Obsidian + Violet, IBM Plex Sans, Rounded)</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/previews/02-home-cmd-green.png" alt="CMD Green theme" />
      <br /><sub><strong>1. CMD Green</strong> (JetBrains Mono, Sharp 0px)</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/previews/03-home-amber-crt.png" alt="Amber CRT theme" />
      <br /><sub><strong>2. Amber CRT</strong> (JetBrains Mono, Sharp 0px)</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/previews/04-home-cyan-matrix.png" alt="Cyan Matrix theme" />
      <br /><sub><strong>3. Cyan Matrix</strong> (JetBrains Mono, Sharp 0px)</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/previews/05-home-paper-swiss.png" alt="Paper Swiss theme" />
      <br /><sub><strong>4. Paper Swiss</strong> (Light mode, IBM Plex Sans, Rounded)</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2" align="center">
      <img src="docs/previews/10-settings-tutorial.png" alt="Built-in 5-step Spotify Client ID Setup Tutorial" width="76%" />
      <br /><sub><strong>Built-in Spotify Client ID Setup Tutorial</strong> with one-click Dashboard launcher and Redirect URI copy</sub>
    </td>
  </tr>
</table>
</details>

## What Lunatify Does

### Playback and Spotify Catalog

Lunatify connects directly to Spotify audio and metadata without spawning a browser runtime:

- Streams `320 kbps` audio over Windows WASAPI through `librespot 0.8.0` (`RodioSink` + `SoftMixer`), with gapless playback, dynamic volume normalization, and a Spotify Connect endpoint named `Lunatify (PC)`.
- Supports dual playback authorization: direct `Authorize Audio` grant (`127.0.0.1:8898/login`) and automatic Zeroconf mDNS pairing (`_spotify-connect._tcp`), with reusable credentials stored in Windows Credential Manager.
- Syncs Home rotation, Saved Tracks, Saved Albums (with album drill-down), Followed Artists, Playlists (lazy-loaded), debounced Search (`250 ms`), direct Spotify URI/URL playback, and optimistic Like/Unlike mutations via `rspotify 0.16.1`.
- Filters out podcasts, episodes, audiobooks, and unplayable local files at the API boundary so the interface stays focused on music.

### Workspace, Cover Flow, and Synced Lyrics

- Opens to a 5-card Cover Flow carousel with horizontal glide and hover lift, paired with mood/recency filter chips and a responsive multi-row track grid.
- Lets you drag the left sidebar splitter (`170px` to `380px`) or collapse it into a `72px` icon and playlist-art rail, and drag the right Lyrics/Queue drawer (`240px` to `680px`, double-click toggles `284px`/`420px`) while keeping the header and search bar responsive down to `980px`. Both widths persist in `config.toml`.
- Click any row in Library, Album, Playlist, Search, or Queue to start playback immediately while keeping dedicated Like, `+ Queue`, and `Play`/`Playing` actions aligned on the right.
- Fetches timed `.lrc` lyrics automatically from LRCLIB (`/api/get` with `/api/search` fallback and title cleanup), tracks active lines every `200 ms`, supports click-to-seek in both the side drawer and Full Karaoke stage, and falls back cleanly for plain-text or instrumental tracks.

### Windows 11 Native Integration and Bounded Cache

- Renders a frameless window with 8-way `winit` resize handles, native Windows 11 DWM rounded/sharp corners and matching border color (`DwmSetWindowAttribute`), embedded multi-resolution `lunatify.ico`, and zero console window in release builds (`~34 MiB` LTO binary).
- Publishes track metadata, album art, and timeline state to Windows SMTC (`souvlaki 0.9.3`) so Windows 11 Media Flyout, Lock Screen, and Windhawk Dynamic Island stay in sync and can control playback.
- Runs in the Windows System Tray (`tray-icon 0.28.0`) so closing the main window minimizes to tray without stopping audio, paired with background global hotkeys (`global-hotkey 0.11.0`).
- Caps local disk usage between `100 MB` and `2 GB` under `%LOCALAPPDATA%\Lunatify\cache` using NTFS-safe LRU eviction split across 75% audio, 20% album art, and 5% lyrics and metadata, with a live breakdown meter and one-click Clear Cache in Settings.

## Six Dynamic Themes

Every preset bundles four static TrueType weights (`Regular`, `Medium`, `SemiBold`, `Bold`) for crisp legibility on HiDPI displays and switches window corner geometry and DWM border color live when toggled (`T`).

| ID | Preset | Background | Text / Accent | Bundled Font | Corners |
| :---: | :--- | :---: | :---: | :--- | :---: |
| `0` | **Pitch Black** *(default)* | `#000000` | `#FFFFFF` | IBM Plex Sans | Rounded |
| `1` | **CMD Green** | `#000000` | `#00FF41` | JetBrains Mono | Sharp `0px` |
| `2` | **Amber CRT** | `#000000` | `#FFB000` | JetBrains Mono | Sharp `0px` |
| `3` | **Cyan Matrix** | `#000000` | `#00F0FF` | JetBrains Mono | Sharp `0px` |
| `4` | **Paper Swiss** | `#FFFFFF` | `#000000` | IBM Plex Sans | Rounded |
| `5` | **Lunar** | `#06050B` | `#F2ECFF` / `#9D6BFF` | IBM Plex Sans | Rounded |

## Quick Start

### Download Prebuilt Windows 11 Packages

Download either package from the [Releases](https://github.com/Dawnistrator/Lunatify/releases) page (both include `lunatify.exe`, bundled fonts, preview covers, and licenses, with no extra runtime or VC++ Redistributable required):

- **Installer (`Lunatify-1.0.0-windows-x86_64-setup.exe`):** Installs per-user by default (or system-wide via dialog) with Start Menu / Desktop shortcuts and a standard Windows uninstaller.
- **Portable (`Lunatify-1.0.0-windows-x86_64-portable.zip`):** Extract anywhere and run `lunatify.exe` directly.

### Build from Source

#### Prerequisites

- **Rust toolchain (Edition 2024):** Verified on Windows 11 with `rustc 1.99.1` (`stable-x86_64-pc-windows-gnu` MinGW64 + `windres` + `libdwmapi.a`, or `x86_64-pc-windows-msvc`).
- **Spotify Premium account** and a personal `Spotify Client ID`.

### Build and Run

```powershell
# Build the optimized release binary (thin LTO, no console window, embedded icon)
cargo build --release
.\target\release\lunatify.exe
```

You can also run [start-lunatify.bat](start-lunatify.bat) on Windows. It launches `target\release\lunatify.exe` directly, builds it automatically on first run, and accepts `--rebuild` or `--debug`.

To package both the Portable ZIP and Inno Setup Windows installer into `dist\`:

```powershell
.\packaging\build-dist.ps1 -Rebuild
```

### First-Run Spotify Setup

1. Launch Lunatify and open **Settings** (`,`), then click **Tutorial** if you do not have a Client ID yet.
2. Open the Spotify Developer Dashboard, create an app, and add `http://127.0.0.1:8888/callback` as a Redirect URI with **Web API** enabled.
3. Paste your 32-character `Spotify Client ID` into Settings and click **Login with Spotify** to sign in with your Premium account.
4. Click **Authorize Audio** (or select `Lunatify (PC)` once from any official Spotify client on the same LAN) to pair the local `librespot` engine.

### Regenerate Headless UI Previews

```powershell
cargo build
.\target\debug\lunatify.exe --render-preview docs\previews
```

## Shortcuts and Controls

| Context | Input | Action |
| :--- | :--- | :--- |
| **In-App** | `Space` | Play or pause |
| **In-App** | `Left` / `Right` | Previous or next track |
| **In-App** | `/` | Focus the Search / Spotify URL input |
| **In-App** | `K` | Toggle Full Karaoke stage |
| **In-App** | `L` / `Q` | Toggle Synced Lyrics drawer or Queue drawer |
| **In-App** | `[` / `]` | Widen or narrow the open Right Drawer (`24px` steps) |
| **In-App** | `M` | Toggle Always-on-Top Mini-Player |
| **In-App** | `T` | Cycle across all 6 themes |
| **In-App** | `,` / `Esc` | Open Settings / close overlays and drawers |
| **Global** | `Ctrl + Alt + Space` | Background play or pause |
| **Global** | `Ctrl + Alt + Left` / `Right` | Background previous or next track |
| **Global** | `Ctrl + Alt + M` | Show or hide Mini-Player from any app |
| **Mouse** | Drag or double-click splitters | Resize or collapse Sidebar; resize or toggle Right Drawer (`284px`/`420px`) |

## Architecture

Lunatify keeps the Slint event loop free of blocking I/O by running all network, audio, disk cache, and credential operations on a dedicated Tokio worker thread (`lunatify-core`).

```mermaid
flowchart LR
    UI["Slint UI Thread (AppWindow & MiniPlayer)"] -->|"CoreCommand (mpsc)"| Core["Tokio Coordinator (lunatify-core)"]
    Core -->|"UiUpdate + invoke_from_event_loop"| UI
    Core --> Auth["OAuth 2.0 PKCE & Windows Credential Manager"]
    Core --> API["Spotify Web API (rspotify 0.16.1)"]
    Core --> Audio["Audio Engine & Connect (librespot 0.8.0 WASAPI)"]
    Core --> Lyrics["Synced Lyrics (LRCLIB + .lrc Parser)"]
    Core --> Cache["Bounded LRU Cache (100 MB to 2 GB)"]
    UI <--> Win["Windows 11 Bridges (DWM, SMTC, Tray, Hotkeys)"]
```

Read [docs/BLUEPRINT.md](docs/BLUEPRINT.md) for the full design specification, thread contracts, cache quota ratios, and compliance rules.

### Project Structure

```text
Lunatify/
├── src/
│   ├── main.rs            # Slint UI bootstrap, state sync, timers, window & shortcut wiring
│   ├── state.rs           # Tokio coordinator, background tasks, cover pipeline, hybrid queue
│   ├── auth.rs            # OAuth 2.0 PKCE loopback, Premium check, Windows Credential Manager
│   ├── spotify_api.rs     # Music-only Spotify Web API client (rspotify 0.16.1)
│   ├── player.rs          # librespot 0.8.0 WASAPI sink, SoftMixer, Spirc & Zeroconf pairing
│   ├── lyrics.rs          # Async LRCLIB client, millisecond .lrc parser, binary-search tracker
│   ├── cache.rs           # Bounded LRU disk cache (audio / covers / lyrics & metadata)
│   ├── config.rs          # Non-secret TOML preferences persisted in %APPDATA%\Lunatify
│   ├── preview.rs         # Headless software renderer for docs/previews/
│   └── desktop/           # Windows 11 DWM chrome, SMTC, System Tray, and Global Hotkeys
├── ui/                    # Declarative Slint 1.19.1 views, components, icons, and 6 themes
├── assets/                # Bundled IBM Plex Sans, JetBrains Mono, lunatify.ico/svg, preview covers
├── docs/                  # Architecture blueprint and 14 headless preview renders
├── packaging/             # Inno Setup 6 installer script (lunatify.iss) & dist packager
└── start-lunatify.bat     # Windows release launcher (--rebuild / --debug)
```

## License, Security, and Attribution

- Licensed under [GNU General Public License v3.0 only (`GPL-3.0-only`)](LICENSE), matching open-source Slint licensing requirements.
- Third-party crate licenses and bundled fonts (*IBM Plex Sans* and *JetBrains Mono*, SIL OFL 1.1) are listed in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
- Security boundaries and reporting guidelines live in [SECURITY.md](SECURITY.md), and contributor guidelines live in [CONTRIBUTING.md](CONTRIBUTING.md).

> *Lunatify is an independent open-source project and is not affiliated with, endorsed by, or sponsored by Spotify AB.*
