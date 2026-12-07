# Security & Privacy Policy

Lunatify is built as a transparent, open-source desktop Spotify music client (`GPL-3.0-only`). Every file in this repository can be inspected and compiled directly from source.

## Credential & Account Safety

- **Zero Hardcoded Credentials:** This repository and its release binaries never contain an embedded `Spotify Client ID`, `Client Secret`, OAuth token, or private API key.
- **User-Provided `Spotify Client ID`:** Users supply their own `Spotify Client ID` from the official Spotify Developer Dashboard and authenticate directly through Spotify's official **OAuth 2.0 PKCE** loopback flow (`http://127.0.0.1:8888/callback`).
- **Secure Token Storage (Phase 1+):** OAuth refresh tokens and `librespot` credentials are stored via the operating system credential store (`keyring` / Windows Credential Manager), never as plaintext token files in the repository directory.
- **Mandatory Spotify Premium Verification:** Before initializing playback, Lunatify checks `GET /v1/me` (`product == "premium"`). Non-Premium accounts are rejected cleanly.

## Strict Policy & Anti-Ripping Commitments

- **No Audio Downloading or DRM Bypass:** Lunatify strictly prohibits adding features that rip, decode-to-MP3/OGG/FLAC, export raw cached audio chunks, strip DRM, or fall back to unauthorized third-party streaming sources.
- **Bounded Disk Cache:** Local caching exists solely for smooth playback, album artwork, and synced lyrics inside `%LOCALAPPDATA%\Lunatify\cache\` with a user-configurable capacity limit (`100 MB` – `2 GB`) and an instant **Clear Cache** action.
- **Music-Only Scope:** Only music catalog, playback, queue, and lyrics scopes/endpoints are used. Podcasts and non-music feeds are out of scope.
- **LRCLIB Privacy:** Synced lyrics lookups query the public `https://lrclib.net/api/get` endpoint using track metadata and a compliant `User-Agent` header without sending personal user account data.

## Windows Integrations

- **Windows 11 DWM Chrome (`src/desktop/win_dwm.rs`):** Uses standard `DwmSetWindowAttribute` calls on Lunatify's own `HWND` for dynamic rounded corners and border colors.
- **Planned Desktop Bridges (Phase 4):** Windows SMTC (`souvlaki`), System Tray (`tray-icon`), and hardware media keys (`global-hotkey`) operate purely on Lunatify playback state without reading external process memory or injecting input into other applications.

## Reporting a Security Issue

If you discover a vulnerability, credential leak risk, or unexpected behavior in Lunatify, please open a private **Security Advisory** via the repository's **Security -> Advisories -> Report a vulnerability** tab (or contact maintainer **Dawnistrator**) instead of posting exploit details in public issues.
