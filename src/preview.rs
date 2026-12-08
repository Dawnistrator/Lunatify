use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ComponentHandle, ModelRc, PhysicalSize, Rgb8Pixel, VecModel};

use crate::catalog::{active_lyric_index, build_catalog, format_secs, lyrics_for_track};
use crate::{AppWindow, MiniPlayerWindow, Theme, TrackItem};

struct PreviewPlatform {
    start: Instant,
    extra_time: Cell<Duration>,
    latest_window: RefCell<Option<Rc<MinimalSoftwareWindow>>>,
}

impl PreviewPlatform {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            extra_time: Cell::new(Duration::ZERO),
            latest_window: RefCell::new(None),
        }
    }

    fn advance(&self, delta: Duration) {
        self.extra_time.set(self.extra_time.get() + delta);
    }

    fn take_latest(&self) -> Option<Rc<MinimalSoftwareWindow>> {
        self.latest_window.borrow().clone()
    }
}

impl Platform for PreviewPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        *self.latest_window.borrow_mut() = Some(win.clone());
        Ok(win)
    }

    fn duration_since_start(&self) -> core::time::Duration {
        self.start.elapsed() + self.extra_time.get()
    }
}

fn render_window_to_png(
    platform: &PreviewPlatform,
    win_adapter: &Rc<MinimalSoftwareWindow>,
    window: &slint::Window,
    width: u32,
    height: u32,
    out_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    win_adapter.set_size(PhysicalSize::new(width, height));
    window.dispatch_event(slint::platform::WindowEvent::Resized {
        size: slint::LogicalSize::new(width as f32, height as f32),
    });
    slint::platform::update_timers_and_animations();
    platform.advance(Duration::from_millis(350));
    slint::platform::update_timers_and_animations();
    window.request_redraw();

    let mut buffer = vec![Rgb8Pixel { r: 0, g: 0, b: 0 }; (width * height) as usize];
    win_adapter.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, width as usize);
    });

    let mut raw = Vec::with_capacity((width * height * 3) as usize);
    for px in buffer {
        raw.push(px.r);
        raw.push(px.g);
        raw.push(px.b);
    }

    image::save_buffer(out_path, &raw, width, height, image::ColorType::Rgb8)?;
    Ok(())
}

pub fn render_all_previews(
    out_dir: &Path,
    covers_dir: &Path,
    sans_font: &str,
    mono_font: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if out_dir.is_dir() {
        for entry in std::fs::read_dir(out_dir)?.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("png") {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    std::fs::create_dir_all(out_dir)?;

    let platform = Rc::new(PreviewPlatform::new());
    struct SharedPlatform(Rc<PreviewPlatform>);
    impl Platform for SharedPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            self.0.create_window_adapter()
        }
        fn duration_since_start(&self) -> core::time::Duration {
            self.0.duration_since_start()
        }
    }

    slint::platform::set_platform(Box::new(SharedPlatform(platform.clone())))
        .map_err(|e| format!("failed to install preview platform: {e}"))?;

    let catalog = build_catalog(covers_dir);
    let seeds = catalog.seeds;
    let tracks = catalog.tracks;
    let playlists = catalog.playlists;
    let albums = catalog.albums;
    let artists = catalog.artists;

    let app = AppWindow::new()?;
    let app_adapter = platform
        .take_latest()
        .ok_or("missing app software window adapter")?;

    let theme = app.global::<Theme>();
    theme.set_sans_font(sans_font.into());
    theme.set_mono_font(mono_font.into());
    theme.set_theme_id(0);

    // Populate initial state
    let current = tracks[0].clone();
    let lyrics = lyrics_for_track(&seeds, current.id);
    let elapsed = 59;
    let active_idx = active_lyric_index(&lyrics, elapsed);

    app.set_current_track(current.clone());
    app.set_is_playing(true);
    app.set_elapsed_secs(elapsed);
    app.set_elapsed_str(format_secs(elapsed).into());
    app.set_progress(elapsed as f32 / current.duration_secs as f32);
    app.set_active_lyric_index(active_idx);

    app.set_flow_outer_left(tracks[4].clone());
    app.set_flow_inner_left(tracks[5].clone());
    app.set_flow_center(tracks[0].clone());
    app.set_flow_inner_right(tracks[1].clone());
    app.set_flow_outer_right(tracks[2].clone());

    app.set_all_tracks(ModelRc::new(VecModel::from(tracks.clone())));
    app.set_visible_tracks(ModelRc::new(VecModel::from(tracks.clone())));
    app.set_queue_tracks(ModelRc::new(VecModel::from(vec![
        tracks[1].clone(),
        tracks[3].clone(),
        tracks[5].clone(),
    ])));
    app.set_playlists(ModelRc::new(VecModel::from(playlists)));
    app.set_saved_albums(ModelRc::new(VecModel::from(albums)));
    app.set_artists(ModelRc::new(VecModel::from(artists)));
    app.set_active_playlist_name("Pitch Black Rotation".into());
    app.set_lyrics(ModelRc::new(VecModel::from(lyrics.clone())));

    app.set_auth_state(2);
    app.set_user_display_name("Dawn".into());
    app.set_auth_badge_text("PREMIUM".into());
    app.set_auth_status_detail("Signed in as Dawn • Spotify Premium verified".into());
    app.set_spotify_client_id("".into());
    app.set_redirect_uri("http://127.0.0.1:8888/callback".into());
    app.set_connect_ready(true);
    app.set_live_playback_active(false);
    app.set_connect_device_label("Connect: Lunatify (PC)".into());
    app.set_cache_breakdown_text(
        "Breakdown: Audio 142.0 MB  •  Album Art 24.0 MB  •  Synced Lyrics 2.0 MB".into(),
    );

    // 1. Home — Pitch Black (TeX Gyre Heros + Rounded)
    render_window_to_png(
        &platform,
        &app_adapter,
        app.window(),
        1280,
        760,
        &out_dir.join("01-home-pitch-black.png"),
    )?;

    // 2. Home — CMD Green (JetBrains Mono + Sharp 0px)
    app.global::<Theme>().set_theme_id(1);
    render_window_to_png(
        &platform,
        &app_adapter,
        app.window(),
        1280,
        760,
        &out_dir.join("02-home-cmd-green.png"),
    )?;

    // 3. Home — Amber CRT (JetBrains Mono + Sharp 0px)
    app.global::<Theme>().set_theme_id(2);
    render_window_to_png(
        &platform,
        &app_adapter,
        app.window(),
        1280,
        760,
        &out_dir.join("03-home-amber-crt.png"),
    )?;

    // 4. Home — Cyan Matrix (JetBrains Mono + Sharp 0px)
    app.global::<Theme>().set_theme_id(3);
    render_window_to_png(
        &platform,
        &app_adapter,
        app.window(),
        1280,
        760,
        &out_dir.join("04-home-cyan-matrix.png"),
    )?;

    // 5. Home — Paper Swiss (TeX Gyre Heros + Light + Rounded)
    app.global::<Theme>().set_theme_id(4);
    render_window_to_png(
        &platform,
        &app_adapter,
        app.window(),
        1280,
        760,
        &out_dir.join("05-home-paper-swiss.png"),
    )?;

    // 6. Full Karaoke Mode — Pitch Black (elapsed 114s so active line #7 auto-scrolls near center)
    let karaoke_elapsed = 114;
    let karaoke_idx = active_lyric_index(&lyrics, karaoke_elapsed);
    let mut karaoke_track = current.clone();
    karaoke_track.uri = "spotify:track:preview000000000000000".into();
    app.global::<Theme>().set_theme_id(0);
    app.set_current_track(karaoke_track);
    app.set_elapsed_secs(karaoke_elapsed);
    app.set_elapsed_str(format_secs(karaoke_elapsed).into());
    app.set_progress(karaoke_elapsed as f32 / current.duration_secs as f32);
    app.set_active_lyric_index(karaoke_idx);
    app.set_karaoke_full(true);
    app.set_right_panel(0);
    render_window_to_png(
        &platform,
        &app_adapter,
        app.window(),
        1280,
        760,
        &out_dir.join("06-karaoke-pitch-black.png"),
    )?;
    app.set_current_track(current.clone());

    // 7. Settings Modal (6 Theme Presets + Bounded Cache + Spotify Client ID + Auth Row)
    app.set_karaoke_full(false);
    app.set_auth_state(0);
    app.set_user_display_name("Not Signed In".into());
    app.set_auth_badge_text("SIGN IN".into());
    app.set_connect_ready(false);
    app.set_connect_device_label("Audio: Preview Mode".into());
    app.set_spotify_client_id("".into());
    app.set_auth_status_detail(
        "Ready • Enter your Client ID & click Login with Spotify (Premium required)".into(),
    );
    app.set_playback_auth_state(0);
    app.set_playback_status_detail(
        "Sign in to link audio engine (Authorize Audio or Spotify Connect).".into(),
    );
    app.set_audio_bitrate(320);
    app.set_show_settings(true);
    app.set_show_client_id_tutorial(false);
    render_window_to_png(
        &platform,
        &app_adapter,
        app.window(),
        1280,
        760,
        &out_dir.join("07-settings-themes.png"),
    )?;

    // 10. Settings Modal — Spotify Client ID Setup Tutorial Section
    app.set_show_client_id_tutorial(true);
    render_window_to_png(
        &platform,
        &app_adapter,
        app.window(),
        1280,
        760,
        &out_dir.join("10-settings-tutorial.png"),
    )?;
    app.set_show_client_id_tutorial(false);
    app.set_show_settings(false);
    app.set_auth_state(2);
    app.set_user_display_name("Dawn".into());
    app.set_auth_badge_text("PREMIUM".into());
    app.set_connect_ready(true);
    app.set_connect_device_label("Connect: Lunatify (PC)".into());
    app.set_auth_status_detail("Signed in as Dawn • Spotify Premium verified".into());
    app.set_playback_auth_state(2);
    app.set_playback_status_detail("Lunatify (PC) ready • Saved in Windows Credential Manager".into());

    // 8 & 9. Separate Always-on-Top Draggable Mini-Player Window (Pitch Black + Amber CRT)
    let mini = MiniPlayerWindow::new()?;
    let mini_adapter = platform
        .take_latest()
        .ok_or("missing mini software window adapter")?;
    let active_line_text = lyrics
        .get(active_idx as usize)
        .map(|l| l.text.clone())
        .unwrap_or_default();

    mini.set_current_track(TrackItem { ..current });
    mini.set_is_playing(true);
    mini.set_pinned(true);
    mini.set_progress(0.26);
    mini.set_current_lyric(active_line_text);

    mini.global::<Theme>().set_sans_font(sans_font.into());
    mini.global::<Theme>().set_mono_font(mono_font.into());
    mini.global::<Theme>().set_theme_id(0);
    render_window_to_png(
        &platform,
        &mini_adapter,
        mini.window(),
        380,
        154,
        &out_dir.join("08-mini-player-pitch-black.png"),
    )?;

    mini.global::<Theme>().set_theme_id(2);
    render_window_to_png(
        &platform,
        &mini_adapter,
        mini.window(),
        380,
        154,
        &out_dir.join("09-mini-player-amber.png"),
    )?;

    // 11. Home — Lunar (TeX Gyre Heros + Obsidian #06050B + Lunar Violet #9D6BFF + Rounded)
    app.global::<Theme>().set_theme_id(5);
    app.set_elapsed_secs(elapsed);
    app.set_elapsed_str(format_secs(elapsed).into());
    app.set_progress(elapsed as f32 / current.duration_secs as f32);
    app.set_active_lyric_index(active_idx);
    app.set_karaoke_full(false);
    app.set_show_settings(false);
    render_window_to_png(
        &platform,
        &app_adapter,
        app.window(),
        1280,
        760,
        &out_dir.join("11-home-lunar.png"),
    )?;

    // 12. Mini-Player — Lunar
    mini.global::<Theme>().set_theme_id(5);
    render_window_to_png(
        &platform,
        &mini_adapter,
        mini.window(),
        380,
        154,
        &out_dir.join("12-mini-player-lunar.png"),
    )?;

    // 13. Widened Resizable Right Lyrics Drawer — Lunar (440px drawer with responsive header)
    app.global::<Theme>().set_theme_id(5);
    app.set_karaoke_full(false);
    app.set_show_settings(false);
    app.set_right_panel(1);
    app.set_right_drawer_width(440.0);
    render_window_to_png(
        &platform,
        &app_adapter,
        app.window(),
        1280,
        760,
        &out_dir.join("13-lyrics-drawer-wide.png"),
    )?;
    app.set_right_panel(0);
    app.set_right_drawer_width(284.0);

    // 14. Library Track Table — CMD Green (verifies symmetric row actions & fixed Play/Playing columns)
    app.global::<Theme>().set_theme_id(1);
    app.set_active_nav(1);
    app.set_library_tab(0);
    app.set_active_album_uri("".into());
    render_window_to_png(
        &platform,
        &app_adapter,
        app.window(),
        1280,
        760,
        &out_dir.join("14-library-tracks-cmd.png"),
    )?;
    app.set_active_nav(0);

    println!("RENDERED_PREVIEWS_OK: {}", out_dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_buffer(
        platform: &PreviewPlatform,
        adapter: &Rc<MinimalSoftwareWindow>,
        window: &slint::Window,
        width: u32,
        height: u32,
        advance: Duration,
    ) -> Vec<u8> {
        adapter.set_size(PhysicalSize::new(width, height));
        window.dispatch_event(slint::platform::WindowEvent::Resized {
            size: slint::LogicalSize::new(width as f32, height as f32),
        });
        platform.advance(advance);
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        let mut buf = vec![Rgb8Pixel { r: 0, g: 0, b: 0 }; (width * height) as usize];
        adapter.draw_if_needed(|renderer| {
            renderer.render(&mut buf, width as usize);
        });
        buf.into_iter().flat_map(|p| [p.r, p.g, p.b]).collect()
    }

    #[test]
    fn marquee_and_slim_scrollbar_regressions() {
        let platform = Rc::new(PreviewPlatform::new());
        struct Shared(Rc<PreviewPlatform>);
        impl Platform for Shared {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                self.0.create_window_adapter()
            }
            fn duration_since_start(&self) -> core::time::Duration {
                self.0.duration_since_start()
            }
        }
        let _ = slint::platform::set_platform(Box::new(Shared(platform.clone())));

        // --- A. MarqueeText regression ---
        let mini = MiniPlayerWindow::new().expect("create mini window");
        let adapter = platform.take_latest().expect("mini adapter");
        mini.global::<Theme>().set_theme_id(0);

        // 1. Short text fits without overflowing -> pixels stay identical over time.
        let short_track = TrackItem {
            title: "Stay Away".into(),
            artist: "ARMNHMR".into(),
            ..Default::default()
        };
        mini.set_current_track(short_track);
        let short_a = render_buffer(&platform, &adapter, mini.window(), 380, 154, Duration::from_millis(200));
        let short_b = render_buffer(&platform, &adapter, mini.window(), 380, 154, Duration::from_millis(4000));
        assert_eq!(short_a, short_b, "short title/artist should stay static");

        // 2. Long text overflows -> stays static during 2.2s dwell, then scrolls smoothly.
        let long_track = TrackItem {
            title: "Stay Away (Extended Midnight VIP Mix)".into(),
            artist: "ARMNHMR, Whales, Adalaide Adams".into(),
            ..Default::default()
        };
        mini.set_current_track(long_track);
        let long_dwell = render_buffer(&platform, &adapter, mini.window(), 380, 154, Duration::from_millis(200));
        let long_scrolled = render_buffer(&platform, &adapter, mini.window(), 380, 154, Duration::from_millis(4000));
        assert_ne!(
            long_dwell, long_scrolled,
            "overflowing title/artist should scroll smoothly after dwell"
        );

        // --- B. Overflowing SlimScrollBar regression (collapsed sidebar + long track table) ---
        let app = AppWindow::new().expect("create app window");
        let app_adapter = platform.take_latest().expect("app adapter");
        let catalog = build_catalog(Path::new("assets/covers"));
        let mut many_playlists = Vec::with_capacity(18);
        for i in 0..18 {
            let mut pl = catalog.playlists[i % catalog.playlists.len()].clone();
            pl.id = i as i32;
            pl.name = format!("Playlist #{:02} - {}", i + 1, pl.name).into();
            pl.track_count = 100;
            many_playlists.push(pl);
        }
        let mut many_tracks = Vec::with_capacity(36);
        for i in 0..36 {
            let mut tr = catalog.tracks[i % catalog.tracks.len()].clone();
            tr.id = i as i32;
            tr.uri = format!("spotify:track:test{i}").into();
            many_tracks.push(tr);
        }

        app.global::<Theme>().set_theme_id(0);
        app.set_current_track(many_tracks[0].clone());
        app.set_playlists(ModelRc::new(VecModel::from(many_playlists)));
        app.set_visible_tracks(ModelRc::new(VecModel::from(many_tracks)));
        app.set_active_nav(3);
        app.set_active_playlist_id(0);
        app.set_active_playlist_name("Playlist #01 - Pitch Black Rotation".into());
        app.set_playlists_expanded(true);
        app.set_sidebar_collapsed(true);
        app.set_auth_state(2);
        app.set_user_display_name("Dawn".into());
        app.set_auth_badge_text("PREMIUM".into());
        app.set_track_table_content_y(0.0);

        let top_buf = render_buffer(&platform, &app_adapter, app.window(), 1280, 760, Duration::from_millis(200));

        if let Ok(dump_dir) = std::env::var("LUNATIFY_TEST_DUMP_DIR") {
            let dir = Path::new(&dump_dir);
            let _ = std::fs::create_dir_all(dir);
            let _ = image::save_buffer(
                dir.join("overflow-collapsed-pitch.png"),
                &top_buf,
                1280,
                760,
                image::ColorType::Rgb8,
            );
        }

        // Scroll track table and verify viewport + custom scroll pill update cleanly.
        app.set_track_table_content_y(-420.0);
        let scrolled_buf = render_buffer(&platform, &app_adapter, app.window(), 1280, 760, Duration::from_millis(200));
        assert_ne!(
            top_buf, scrolled_buf,
            "scrolling overflowing track table should update rows and SlimScrollBar"
        );

        if let Ok(dump_dir) = std::env::var("LUNATIFY_TEST_DUMP_DIR") {
            let dir = Path::new(&dump_dir);
            let _ = image::save_buffer(
                dir.join("overflow-scrolled-pitch.png"),
                &scrolled_buf,
                1280,
                760,
                image::ColorType::Rgb8,
            );
            app.set_sidebar_collapsed(false);
            app.set_track_table_content_y(0.0);
            let exp_buf = render_buffer(&platform, &app_adapter, app.window(), 1280, 760, Duration::from_millis(200));
            let _ = image::save_buffer(
                dir.join("overflow-expanded-pitch.png"),
                &exp_buf,
                1280,
                760,
                image::ColorType::Rgb8,
            );
            app.global::<Theme>().set_theme_id(1);
            app.set_sidebar_collapsed(true);
            let cmd_buf = render_buffer(&platform, &app_adapter, app.window(), 1280, 760, Duration::from_millis(200));
            let _ = image::save_buffer(
                dir.join("overflow-collapsed-cmd.png"),
                &cmd_buf,
                1280,
                760,
                image::ColorType::Rgb8,
            );
        }
    }
}
