# LUNATIFY — Blueprint Desktop Client Spotify Berbasis Pure Rust + Slint

> Disusun pada **7 Desember 2026** sebagai dokumen arsitektur, spesifikasi teknis, kepatuhan rilis GitHub, dan roadmap implementasi utama proyek **Lunatify**.
> Seluruh desain UI telah divalidasi melalui antarmuka interaktif Slint di root repositori ini (`ui/`, `src/`, & `docs/previews/`).

---

## 1. Ringkasan Proyek & Keputusan Terkunci

| Atribut | Keputusan Terkunci |
|---|---|
| **Nama Aplikasi** | **Lunatify** |
| **Tipe Aplikasi** | Native Desktop Spotify Music Client (*Music-Only*: **tanpa Podcast** dan **tanpa Visualizer**) |
| **Bahasa & UI Engine** | **100% Pure Rust (Edition 2024)** + **Slint `1.19.1`** (tanpa Electron / WebView) |
| **Lisensi Repository** | **`GPL-3.0-only`** *(wajib agar penggunaan open-source Slint 1.19.1 gratis & patuh lisensi)* |
| **Syarat Akun** | **Wajib Spotify Premium aktif** (divalidasi di login via `GET /v1/me` + protokol streaming `librespot`) |
| **Model Kredensial** | **User-Provided `Spotify Client ID`** (OAuth 2.0 PKCE, tanpa Client Secret, tanpa hardcode Client ID di repo/binary) |
| **Target OS Utama** | **Windows 11 (`x86_64`)** dengan integrasi native DWM/SMTC/Tray/Media Keys *(lintas platform Linux/macOS siap didukung)* |
| **Acuan Desain UI** | Layout *album-art-first* dengan Cover Flow 5 kartu, 6 tema dinamis, Karaoke Synced Lyrics (`LRCLIB`), & Mini-Player `always-on-top` |

### Prinsip Produk Lunatify
1. **Ringan & Instan:** Start di bawah 1 detik dan pemakaian RAM jauh lebih hemat dari client resmi berbasis Electron/Chromium.
2. **Visual Berkarakter, Bukan Tiruan Spotify:** Tampilan monokrom *high-contrast* / *terminal phosphor* / *Lunar violet* membuat warna asli sampul album (*Album Art*) menjadi titik fokus utama.
3. **Murni Musik:** Fitur difokuskan pada **Home (Cover Flow + Rotation)**, **Library**, **Artists**, **Playlists**, **Search**, **Queue**, **Karaoke Synced Lyrics**, dan **Bounded Disk Cache**.
4. **Siap Rilis Publik GitHub:** Tanpa kredensial tertanam, tanpa fitur pengunduhan/ekstraksi file audio mentah, serta lengkap dengan tutorial pengaturan `Spotify Client ID` di dalam aplikasi.

---

## 2. Arsitektur Sistem & Pemisahan Thread

Lunatify memisahkan **Slint GUI Event Loop (Main Thread)** dari **Async Runtime (`tokio`)** menggunakan pola *command/event channel* berbatas (*bounded `mpsc`* + `slint::invoke_from_event_loop`). GUI tidak pernah melakukan *blocking I/O* jaringan, disk, atau audio secara langsung.

```text
+------------------------------------------------------------------------------------+
|  UI Thread — Slint 1.19.1 (AppWindow & MiniPlayerWindow, Frameless + DWM Win11)    |
|  Cover Flow | Library/Search | Karaoke Auto-Scroll | Queue | Settings & Tutorial   |
+------------------------+------------------------------------+----------------------+
                         | UiCommand (mpsc::Sender)           ^ slint::invoke_from_event_loop
                         v                                    | (State Snapshot / Tick)
+------------------------------------------------------------------------------------+
|  Core Coordinator — Tokio Multi-Thread Runtime                                     |
|  +-----------------------+  +------------------------+  +-----------------------+  |
|  | Auth & Premium Guard  |  | Playback & Connect     |  | Catalog & Search      |  |
|  | - OAuth PKCE Loopback |  | - librespot-core/play  |  | - rspotify 0.16.1     |  |
|  | - /v1/me == "premium" |  | - librespot-connect    |  | - Metadata LRU Cache  |  |
|  | - OS Keyring (Token)  |  | - Rodio/WASAPI Sink    |  | - Cover Art Disk LRU  |  |
|  +-----------------------+  +------------------------+  +-----------------------+  |
|  +-----------------------+  +------------------------+  +-----------------------+  |
|  | Synced Lyrics Engine  |  | Bounded Cache Manager  |  | Desktop Native Bridge |  |
|  | - LRCLIB API + .lrc   |  | - Size Cap (100M–2G)   |  | - Windows SMTC        |  |
|  | - Timestamp Sync      |  | - Audio+Cover+Lyrics   |  | - System Tray & Keys  |  |
|  +-----------------------+  +------------------------+  +-----------------------+  |
+------------------------------------------------------------------------------------+
```

### Aturan Konkurensi Inti
- **`Main Thread` eksklusif Slint + `winit`:** seluruh pembaruan properti UI, animasi, DWM window chrome, `drag_window()`, dan `drag_resize_window()` dipanggil di Main Thread.
- **Channel Terbatas (`tokio::sync::mpsc`):** mencegah penumpukan event seek/volume atau lonjakan request pencarian saat user mengetik cepat (gunakan *debounce* `250 ms` untuk Search).
- **Pembatalan Tugas (*Cancellation*):** saat user mengganti lagu cepat, request pengambilan lirik atau cover lagu sebelumnya langsung dibatalkan agar tidak menimpa state lagu terbaru.

---

## 3. Tech Stack & Versi Crate Terverifikasi (2026)

Seluruh versi crate di bawah ini telah diverifikasi terhadap indeks `crates.io` pada **Desember 2026**:

| Komponen | Crate & Versi | Peran |
|---|---|---|
| **UI Toolkit** | `slint = "1.19.1"`, `slint-build = "1.19.1"` | UI deklaratif `.slint`, `unstable-winit-030`, font embedded, software/GPU renderer |
| **Streaming & Connect** | `librespot-core = "0.8.0"`, `librespot-playback = "0.8.0"`, `librespot-connect = "0.8.0"`, `librespot-oauth = "0.8.0"` | Autentikasi sesi Spotify Connect, dekode Vorbis/audio stream, normalisasi, gapless playback |
| **Spotify Web API** | `rspotify = "0.16.1"` | Search katalog, Library, Saved Albums, Followed Artists, Playlists, User Profile (`/v1/me`) |
| **Media Controls (SMTC)** | `souvlaki = "0.9.3"` | Integrasi Windows System Media Transport Controls (terbaca Windows OSD & **Windhawk Dynamic Island**) |
| **System Tray** | `tray-icon = "0.28.0"` | Ikon tray Windows, menu klik kanan (*Show/Hide, Play/Pause, Next, Quit*), minimize-to-tray |
| **Global Hotkeys** | `global-hotkey = "0.11.0"` | Shortcut global meski jendela tidak fokus (Play/Pause, Next/Prev, Toggle Mini-Player) |
| **Credential Storage** | `keyring = "4.2.0"` | Menyimpan OAuth refresh token aman di **Windows Credential Manager** (bukan file teks polos) |
| **Async, HTTP & Data** | `tokio`, `reqwest`, `serde`, `toml`, `image = "0.25"`, `directories`, `thiserror`, `anyhow`, `tracing` | Runtime async, HTTP client LRCLIB & cover art, konfigurasi lokal, dekode PNG/JPEG, logging |

> **Catatan Toolchain Windows:** Proyek dapat dikompilasi di `stable-x86_64-pc-windows-gnu` (MinGW64 + `libdwmapi.a` untuk Windows 11 DWM rounded corners) maupun `x86_64-pc-windows-msvc`.

---

## 4. Autentikasi Wajib Spotify Premium & Alur `Spotify Client ID`

Berdasarkan kebijakan **Spotify for Developers** terbaru (2026):
- Pemilik aplikasi Developer Mode **wajib memiliki akun Spotify Premium aktif** dan dibatasi **1 Client ID** (maksimal **5 user *whitelist***).
- Aplikasi pihak ketiga open-source **dilarang** mendistribusikan `Client ID` / `Client Secret` tunggal secara publik di dalam kode sumber maupun binary rilis.

### Alur Login & Setup Lunatify
1. **Onboarding & Tutorial Bawaan UI:**
   - Di Settings (atau layar awal jika `Spotify Client ID` masih kosong), tersedia input **`Spotify Client ID:`** + tombol **`Tutorial`**.
   - Halaman **Spotify Client ID — Setup Tutorial** memandu user dalam 5 langkah ringkas, disertai tombol langsung **`Open Spotify Dashboard`** (`https://developer.spotify.com/dashboard`) dan **`Copy Redirect URI: http://127.0.0.1:8888/callback`**.
2. **OAuth 2.0 PKCE Loopback (Tanpa Client Secret):**
   - App memulai server HTTP loopback sementara di `http://127.0.0.1:8888/callback` (atau fallback port terkonfigurasi jika dipakai ulang) dan membuka halaman otorisasi resmi Spotify di browser.
   - Scope yang diminta (murni musik, tanpa scope podcast/episode yang tidak diperlukan):
     - `user-read-private` *(wajib untuk memverifikasi status Premium)*
     - `user-read-email`
     - `user-library-read`, `user-library-modify`
     - `playlist-read-private`, `playlist-read-collaborative`
     - `user-follow-read`
     - `user-read-recently-played`, `user-top-read`
     - `user-read-playback-state`, `user-modify-playback-state`, `user-read-currently-playing`
     - `streaming` *(dibutuhkan untuk sesi `librespot` OAuth)*
3. **Gerbang Wajib Premium (*Hard Gate*):**
   - Segera setelah mendapatkan token akses, aplikasi memanggil `GET /v1/me`.
   - Jika field `product != "premium"` (mis. `"free"` atau `"open"`), sesi langsung ditolak dengan pesan jelas *"Lunatify memerlukan akun Spotify Premium aktif"* dan tidak menginisialisasi sesi audio `librespot`.
4. **Penyimpanan Aman:**
   - Hanya `Spotify Client ID` (publik) dan preferensi non-sensitif (tema, batas cache, volume) yang disimpan di `config.toml` (`%APPDATA%\Lunatify\config.toml`).
   - Token OAuth & *credentials* `librespot` disimpan terenkripsi via `keyring` (`Windows Credential Manager`), **tidak pernah** sebagai JSON/teks polos.

---

## 5. Mesin Playback, Spotify Connect, & Bounded Disk Cache

### A. Playback Engine (`librespot`)
- **Decoder & Audio Sink:** `librespot-playback` memutar stream Spotify langsung melalui audio backend native Windows (Rodio / WASAPI), mendukung *gapless playback*, *audio normalization*, kontrol volume presisi, dan seek real-time.
- **Spotify Connect:** Lunatify mendaftarkan diri sebagai perangkat Spotify Connect resmi bernama `Lunatify (PC)` sehingga user dapat berpindah perangkat pemutaran mulus dari HP maupun mengontrol playback dari Lunatify.
- **Queue Hybrid:** Antrean internal menyelaraskan *Up Next* dari `librespot`/UI dengan penambahan manual `+ Queue` dan toggle Shuffle / Repeat (`Off` → `All` → `One`).

### B. Sistem Bounded Disk Cache (Dapat Dibatasi User)
Sesuai kebutuhan pengguna, seluruh cache disk berada di `%LOCALAPPDATA%\Lunatify\cache\` dengan **total kapasitas maksimal yang dapat dipilih** (`100 MB`, `250 MB`, `500 MB`, `1 GB`, `2 GB`) plus tombol **`Clear Cache`**:

| Komponen Cache | Proporsi Alokasi Default | Mekanisme Pembersihan |
|---|---|---|
| **Audio Chunk Cache (`librespot`)** | ~75% dari batas total | `librespot_core::cache::Cache::new(..., Some(audio_limit_bytes))` (eviksi otomatis bawaan `librespot`) |
| **Album Art Cache (`.png`/`.jpg`)** | ~20% dari batas total | Indeks LRU lokal (`cache_index.toml`/SQLite ringan) menghapus cover terlama saat melewati batas |
| **Synced Lyrics & Metadata Cache** | ~5% dari batas total | File `.lrc` & JSON metadata berumur; dibersihkan otomatis secara LRU & melalui **`Clear Cache`** |

### C. Kepatuhan Endpoint Spotify Web API (2026)
- Hanya memanggil endpoint yang stabil di *Development Mode* 2026: `/v1/me`, `/v1/search`, `/v1/me/tracks`, `/v1/me/albums`, `/v1/me/following?type=artist`, `/v1/me/playlists`, `/v1/playlists/{id}/items`, `/v1/me/player/*`.
- **Tidak bergantung** pada endpoint yang telah dibatasi/deprecated (*Audio Features*, *Audio Analysis*, *Recommendations*, atau endpoint internal `open.spotify.com/get_access_token`).

---

## 6. Karaoke Synced Lyrics (`LRCLIB`)

- **Sumber Data:** API publik gratis & open-source **LRCLIB** (`https://lrclib.net/api/get`), dengan parameter `track_name`, `artist_name`, `album_name`, dan `duration`.
- **Kepatuhan Header:** Setiap request menyertakan header `User-Agent: Lunatify/<version> (https://github.com/<owner>/lunatify)` sesuai panduan LRCLIB.
- **Parsing & Sinkronisasi:**
  - Mem-parse tag waktu `[mm:ss.xx]` menjadi daftar terurut `LyricLine { time_ms, time_str, text }`.
  - Menghitung `active_lyric_index` setiap perubahan posisi putar (resolusi `200 ms`) untuk kedua tampilan:
    1. **Lyrics Drawer (`L`)** — panel samping ringkas dengan auto-scroll ke tengah daftar.
    2. **Full Karaoke View (`K`)** — layar penuh 2 kolom (Cover Art besar + `LRCLIB SYNCED` di kiri; lirik karaoke `20 px` bold dengan auto-scroll halus + klik baris mana saja untuk langsung *seek*).
  - **Mini-Player Strip:** menampilkan 1 baris lirik aktif secara real-time di bagian bawah Mini-Player.
  - **Fallback:** Jika `syncedLyrics` tidak tersedia, tampilkan `plainLyrics` (tanpa highlight timestamp) atau status *"Lyrics not available for this track"*.

---

## 7. Integrasi Desktop Windows Native

| Fitur Integrasi | Implementasi Teknis |
|---|---|
| **Frameless Integrated Titlebar** | `no-frame: true` di Slint, titlebar menyatu menampilkan logo `Lunatify` di kiri, **judul lagu aktif saja** (`Theme.fg`, `12 px` semibold) di tengah, tombol `— □ ×` di kanan, drag & double-click maximize, serta resize 8 arah tepi/sudut via `winit`. |
| **Windows 11 DWM Rounded Corners** | `src/win_dwm.rs` memanggil `DwmSetWindowAttribute` (`DWMWA_WINDOW_CORNER_PREFERENCE` & `DWMWA_BORDER_COLOR`) pada jendela utama & Mini-Player. Otomatis **rounded (`DWMWCP_ROUND`)** di `Pitch Black`, `Paper Swiss`, `Lunar`, dan otomatis **lancip `0px` (`DWMWCP_DONOTROUND`)** di tema terminal (`CMD Green`, `Amber CRT`, `Cyan Matrix`) maupun saat `Maximize`. |
| **Windows SMTC (`souvlaki`)** | Memperbarui judul, artis, album, status Play/Pause, durasi, dan path/data album art ke OS Windows secara real-time—otomatis terbaca di **Windows Media Flyout / OSD** dan **Windhawk Dynamic Island** serta menerima perintah balik Play/Pause/Next/Prev/Seek. |
| **System Tray (`tray-icon`)** | Tombol Close (`×`) dapat dikonfigurasi untuk *minimize to tray* agar audio tetap jalan di background; klik ganda ikon tray memulihkan jendela. |
| **Global Media Keys & Shortcuts** | Media keys hardware (`MediaPlayPause`, `MediaNextTrack`, `MediaPrevTrack`) aktif global via `souvlaki`/`global-hotkey`, ditambah shortcut internal saat fokus (`Space`, `Left/Right`, `/`, `K`, `L`, `Q`, `M`, `T`, `,`, `Esc`). |
| **Mini-Player (`always-on-top`)** | Jendela kedua Slint (`380×154`, `no-frame: true`, `always-on-top: root.pinned`), mendukung drag bebas via `drag_window()`, pin/unpin, expand ke jendela utama, kontrol transport, seek bar, dan 1 baris lirik karaoke aktif. |

---

## 8. Sistem Desain, 6 Tema Dinamis, & Tipografi

Seluruh desain mempertahankan prinsip *high-contrast*: latar murni gelap/terang, border `1px` tegas, tanpa gradien dekoratif, sehingga warna sampul album selalu menonjol.

### A. Matriks 6 Tema Dinamis

| ID | Nama Tema | Tag | Background | Surface | Text (`fg`) | Muted (`fg-muted`) | Border | Active Fill / Text | Font & Sudut |
|---|---|---|---|---|---|---|---|---|---|
| `0` | **Pitch Black** *(Default)* | `PITCH` | `#000000` | `#050505` | `#FFFFFF` | `#C4C4C4` *(12.0:1)* | `#FFFFFF` | `#FFFFFF` / `#000000` | Sans (`TeX Gyre Heros`), **Rounded** |
| `1` | **CMD Green** | `CMD` | `#000000` | `#000802` | `#00FF41` | `#33D95C` *(11.2:1)* | `#00FF41` | `#00FF41` / `#000000` | Mono (`JetBrains Mono`), **Sharp `0px`** |
| `2` | **Amber CRT** | `AMBER` | `#000000` | `#0A0600` | `#FFB000` | `#E0A020` *(9.2:1)* | `#FFB000` | `#FFB000` / `#000000` | Mono (`JetBrains Mono`), **Sharp `0px`** |
| `3` | **Cyan Matrix** | `CYAN` | `#000000` | `#00080A` | `#00F0FF` | `#38C8D6` *(10.4:1)* | `#00F0FF` | `#00F0FF` / `#000000` | Mono (`JetBrains Mono`), **Sharp `0px`** |
| `4` | **Paper Swiss** | `PAPER` | `#FFFFFF` | `#F6F6F6` | `#000000` | `#404040` | `#000000` | `#000000` / `#FFFFFF` | Sans (`TeX Gyre Heros`), **Rounded** |
| `5` | **Lunar** | `LUNAR` | `#06050B` | `#0C0A14` | `#F2ECFF` *(17.6:1)* | `#C2B3EB` *(10.6:1)* | `#9D6BFF` *(5.8:1)* | `#A87BFF` / `#06050B` *(6.7:1)* | Sans (`TeX Gyre Heros`), **Rounded** |

### B. Tipografi & Bobot Font
- **Sans-Serif Utama:** Deteksi runtime `Helvetica Neue` / `Helvetica` jika terinstal di Windows; jika tidak ada, gunakan font ter-bundle **TeX Gyre Heros** (`Regular` + `Bold`, GUST Font License — kembaran metrik Helvetica yang 100% legal untuk repo GitHub).
- **Monospace Terminal:** Ter-bundle **JetBrains Mono** lengkap 4 bobot (`Regular 400`, `Medium 500`, `SemiBold 600`, `Bold 700` — SIL OFL-1.1) sehingga teks mode terminal tajam dan tidak tipis.
- **Bobot Default UI:** `default-font-weight: 500` pada kedua jendela, dengan minimal `500`–`700` pada label navigasi, timestamp, lirik, dan kartu lagu agar terbaca tegas di latar hitam pekat maupun layar HiDPI.

---

## 9. Kepatuhan Rilis GitHub, Lisensi, & Keamanan

Checklist wajib sebelum repo publik di-push ke GitHub:
1. **Lisensi Kode (`GPL-3.0-only`):** Menyertakan file `LICENSE` GPLv3 di root repo agar selaras dengan syarat open-source Slint, sekaligus mencantumkan atribusi lisensi font (`GUST Font License` untuk TeX Gyre Heros, `SIL OFL 1.1` untuk JetBrains Mono) di `NOTICE` / `THIRD_PARTY_LICENSES.md`.
2. **Zero Hardcoded Credentials:** Tidak pernah menyimpan `Client ID`, `Client Secret`, atau token pribadi di source code, `.env` ter-commit, maupun binary rilis.
3. **Strict Premium & No-Ripping Policy:**
   - Memverifikasi `product == "premium"` sebelum playback.
   - **Dilarang keras** menambahkan fitur unduh MP3/OGG, ekspor audio dari cache, penghapusan proteksi DRM, atau fallback streaming dari YouTube/sumber tidak resmi.
4. **Atribusi & Merek Dagang:**
   - Menyertakan tombol/tautan **"Open in Spotify"** pada detail lagu/album/playlist.
   - Mencantumkan disclaimer eksplisit di `README.md` & About: *"Lunatify is an independent open-source project and is not affiliated with, endorsed by, or sponsored by Spotify AB."*
   - Menggunakan ikon orisinal Lunatify (bulan sabit + soundbar) dan menghindari ikon/logo resmi Spotify.
   - *Catatan Merek Dagang:* Akhiran `-tify` pada `Lunatify` sah untuk proyek pribadi/awal, namun bila repo menjadi sangat populer di GitHub, pertimbangkan nama alternatif non-`-tify` (mis. `Lunastream` / `Lunaplayer`) jika sewaktu-waktu Spotify meminta penyesuaian merek.

---

## 10. Struktur Repository & Roadmap Implementasi

### Struktur Repository Target (`lunatify/`)
```text
lunatify/
├── Cargo.toml
├── build.rs
├── LICENSE                    # GPL-3.0-only
├── THIRD_PARTY_LICENSES.md    # Font & crate attributions
├── README.md
├── assets/
│   ├── fonts/                 # TeX Gyre Heros (OTF) + JetBrains Mono (TTF 400/500/600/700)
│   └── icons/                 # App icon (.ico / .png) untuk Windows & System Tray
├── ui/
│   ├── theme.slint            # 6 Tema Dinamis + Token Warna & Radius
│   ├── types.slint            # TrackItem, PlaylistItem, ArtistItem, LyricLine, SearchState
│   ├── icons.slint            # Ikon vektor Slint Path
│   ├── components.slint       # CoverFlowCarousel, TrackRowCard, ProgressSlider, BorderedPill
│   └── app.slint              # AppWindow (Frameless + Titlebar) & MiniPlayerWindow
└── src/
    ├── main.rs                # Entrypoint, event loop wiring, shortcuts
    ├── config.rs              # Load/save config.toml (Client ID, tema, batas cache, tray pref)
    ├── auth.rs                # OAuth 2.0 PKCE loopback + keyring + gerbang wajib Premium
    ├── spotify_api.rs         # rspotify wrapper: Home, Library, Playlists, Artists, Search
    ├── player.rs              # librespot session, Connect, audio playback, queue & gapless
    ├── cache.rs               # Bounded LRU cache manager (audio limit + cover art + lyrics)
    ├── lyrics.rs              # LRCLIB async client, .lrc parser, local lyrics cache
    ├── desktop/
    │   ├── mod.rs
    │   ├── win_dwm.rs         # Windows 11 DWM rounded corners & border color sync
    │   ├── smtc.rs            # souvlaki Windows SMTC + album art bridge
    │   ├── tray.rs            # tray-icon System Tray & menu cepat
    │   └── hotkeys.rs         # global-hotkey handler
    └── state.rs               # Domain state & channel coordinator
```

### Roadmap Bertahap (Phase 1 – Phase 5)

| Fase | Fokus Utama | Kriteria Selesai (*Definition of Done*) |
|---|---|---|
| **Phase 1 — Fondasi, Auth & Gerbang Premium** | Fondasi kode UI di repo mandiri `Lunatify/`, `config.rs`, OAuth 2.0 PKCE (`127.0.0.1:8888/callback`), `keyring`, dan validasi `/v1/me` `product == "premium"`. | User dapat memasukkan `Spotify Client ID` (atau mengikuti Tutorial), login di browser, akun Free ditolak rapi, akun Premium tersimpan aman di Credential Manager. |
| **Phase 2 — Mesin Audio `librespot` & Bounded Cache** | Integrasi `librespot-core/playback/connect`, audio sink WASAPI/Rodio, Spotify Connect device `Lunatify`, serta `cache.rs` dengan cap `100 MB` – `2 GB` & `Clear Cache`. | Lagu asli Spotify berputar stabil tanpa app Spotify terbuka, seek/volume/next/prev/queue responsif, dan ukuran folder cache tidak melebihi batas yang dipilih. |
| **Phase 3 — Katalog Web API Nyata** | Integrasi `rspotify` ke Cover Flow (Recently Played / Top Tracks), Filter Chips kategori lokal, Saved Tracks, Albums, Playlists, Followed Artists, Search (`250 ms` debounce), & Like/Unlike. | Seluruh halaman (`Home`, `Library`, `Artists`, `Playlists`, `Search`) terisi data nyata akun Premium dengan cover art ter-cache halus tanpa UI freeze. |
| **Phase 4 — Karaoke `LRCLIB` & Integrasi Windows** | Client `LRCLIB` + `.lrc` cache, `souvlaki` SMTC (terverifikasi terbaca di Windows OSD & **Windhawk Dynamic Island**), `tray-icon`, `global-hotkey`, & Mini-Player sinkron penuh. | Lirik karaoke ter-sinkron otomatis saat lagu berganti, tombol media hardware & Dynamic Island mengontrol Lunatify mulus, minimize-to-tray menjaga audio tetap hidup. |
| **Phase 5 — Pengujian, Build Release, & Rilis GitHub** | Uji unit parser `.lrc` & LRU cache evictor, `cargo clippy --all-targets`, profil release LTO (`cargo build --release`), pembuatan ikon `.exe` (`winresource`), dan paket rilis GPLv3. | Binary Windows `lunatify.exe` ringan & bebas error, seluruh checklist kepatuhan Spotify/GPLv3 terpenuhi, siap dipublikasikan ke GitHub. |
