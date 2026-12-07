use std::path::Path;

use crate::{AlbumItem, ArtistItem, LyricLine, PlaylistItem, TrackItem};

#[derive(Clone)]
pub struct TrackSeed {
    pub id: i32,
    pub title: &'static str,
    pub artist: &'static str,
    pub album: &'static str,
    pub category: &'static str,
    pub duration_secs: i32,
    pub cover_file: &'static str,
    pub liked: bool,
    pub lyrics: &'static [(i32, &'static str)],
}

pub fn format_secs(secs: i32) -> String {
    let clamped = secs.max(0);
    let mins = clamped / 60;
    let rem = clamped % 60;
    format!("{mins}:{rem:02}")
}

pub fn format_lyric_stamp(secs: i32) -> String {
    let clamped = secs.max(0);
    let mins = clamped / 60;
    let rem = clamped % 60;
    format!("{mins:02}:{rem:02}")
}

pub fn load_cover(covers_dir: &Path, filename: &str) -> slint::Image {
    let path = covers_dir.join(filename);
    slint::Image::load_from_path(&path).unwrap_or_default()
}

pub fn active_lyric_index(lyrics: &[LyricLine], elapsed_secs: i32) -> i32 {
    let mut active = 0i32;
    for (idx, line) in lyrics.iter().enumerate() {
        if elapsed_secs >= line.time_secs {
            active = idx as i32;
        } else {
            break;
        }
    }
    active
}

pub struct PreviewCatalog {
    pub seeds: Vec<TrackSeed>,
    pub tracks: Vec<TrackItem>,
    pub playlists: Vec<PlaylistItem>,
    pub albums: Vec<AlbumItem>,
    pub artists: Vec<ArtistItem>,
}

pub fn build_catalog(covers_dir: &Path) -> PreviewCatalog {
    let seeds = vec![
        TrackSeed {
            id: 1,
            title: "Echoes of Midnight",
            artist: "Jon Hickman",
            album: "Crimson Speaker Sessions",
            category: "Late Night",
            duration_secs: 238,
            cover_file: "cover-01.png",
            liked: true,
            lyrics: &[
                (0, "[Intro — Analog Pulse]"),
                (14, "Speakers hum behind the obsidian glass"),
                (28, "Counting every shadow as the subways pass"),
                (44, "Cyan light cutting through the midnight haze"),
                (58, "Lost inside the echo of the studio phase"),
                (74, "Hold the frequency until the city wakes"),
                (90, "Every quiet rhythm is a vow we make"),
                (112, "Static clears the static in the pitch black room"),
                (132, "Turn the dial higher till the basslines bloom"),
                (156, "No neon distraction, just the pulse and frame"),
                (184, "Echoes of midnight calling out your name"),
                (212, "[Outro — Sub Bass Fade]"),
            ],
        },
        TrackSeed {
            id: 2,
            title: "Neon Rain in Shibuya",
            artist: "Kuro & Aya",
            album: "2:14 AM Crossing",
            category: "Synthwave",
            duration_secs: 214,
            cover_file: "cover-02.png",
            liked: true,
            lyrics: &[
                (0, "[Rain on Asphalt]"),
                (12, "Cobalt puddles mirror every passing train"),
                (26, "Amber lanterns flicker in the midnight rain"),
                (42, "Footsteps fade along the empty crosswalk line"),
                (57, "Every frequency aligns in 4/4 time"),
                (75, "Ripples break the skyline into liquid gold"),
                (94, "Stories in the static waiting to be told"),
                (118, "Headphones on, the avenue begins to glow"),
                (142, "Drift between the stations where the night winds blow"),
                (170, "Shibuya rain keeps falling on the stereo"),
                (196, "[Fade Out]"),
            ],
        },
        TrackSeed {
            id: 3,
            title: "Velvet Horizon",
            artist: "Sora Vance",
            album: "Emerald Monolith",
            category: "Chill",
            duration_secs: 205,
            cover_file: "cover-03.png",
            liked: false,
            lyrics: &[
                (0, "[Warm Pad Swell]"),
                (16, "Burnt orange light across the emerald stone"),
                (34, "Quiet silhouette where the wind has blown"),
                (52, "Halfway to the skyline, slow the tempo down"),
                (70, "Leave the heavy noise outside the edge of town"),
                (92, "Velvet on the faders, breathing in the space"),
                (116, "Nothing left to hurry, nothing left to chase"),
                (144, "Golden rings turning in the evening air"),
                (172, "Stillness in the stereo, suspended there"),
            ],
        },
        TrackSeed {
            id: 4,
            title: "Glass Cathedral",
            artist: "Mirei",
            album: "Brutalist Choir",
            category: "Indie",
            duration_secs: 249,
            cover_file: "cover-04.png",
            liked: true,
            lyrics: &[
                (0, "[Choir & Sub Drone]"),
                (18, "Silver pillars rising in the violet dark"),
                (36, "Every distant echo leaves a glowing spark"),
                (55, "Arches made of silence, windows made of sound"),
                (76, "Reverb falling softly to the marble ground"),
                (102, "Through the prism beam we hear the chords divide"),
                (128, "Nowhere left to hide beneath the open tide"),
                (158, "Raise the final cadence in the glass arcade"),
                (190, "Till the silver shadows slowly start to fade"),
            ],
        },
        TrackSeed {
            id: 5,
            title: "Solar Drift",
            artist: "Hana Solis",
            album: "Dune Eclipse",
            category: "Chill",
            duration_secs: 196,
            cover_file: "cover-05.png",
            liked: false,
            lyrics: &[
                (0, "[Desert Tape Loop]"),
                (15, "Ochre dust rising as the sun turns black"),
                (33, "Footprints disappear along the canyon track"),
                (50, "Heatwaves shimmer over terracotta sand"),
                (72, "Analog horizons stretching cross the land"),
                (96, "Drift into the shadow of the golden ring"),
                (124, "Listen to the quiet desert chorus sing"),
                (154, "Cool air settles when the eclipse rolls by"),
                (176, "Only stars remaining in the pitch black sky"),
            ],
        },
        TrackSeed {
            id: 6,
            title: "Static Bloom",
            artist: "Vespera",
            album: "Ultraviolet Flora",
            category: "Synthwave",
            duration_secs: 224,
            cover_file: "cover-06.png",
            liked: true,
            lyrics: &[
                (0, "[Arpeggio Intro]"),
                (14, "Dewdrops catch magenta in the studio night"),
                (30, "Teal leaves shimmer under ultraviolet light"),
                (48, "Every petal opens to the bassline sweep"),
                (66, "Waking up the garden from a winter sleep"),
                (88, "Pulse inside the circuit, velvet on the stem"),
                (112, "Static starts to bloom at two a.m."),
                (140, "Hold the high harmonic till the morning breaks"),
                (172, "Ultraviolet echo in the leaves awakes"),
            ],
        },
    ];

    let tracks: Vec<TrackItem> = seeds
        .iter()
        .map(|s| TrackItem {
            id: s.id,
            uri: "".into(),
            title: s.title.into(),
            artist: s.artist.into(),
            album: s.album.into(),
            category: s.category.into(),
            duration_secs: s.duration_secs,
            duration_str: format_secs(s.duration_secs).into(),
            cover: load_cover(covers_dir, s.cover_file),
            liked: s.liked,
        })
        .collect();

    let playlists = vec![
        PlaylistItem {
            id: 1,
            uri: "".into(),
            name: "Pitch Black Rotation".into(),
            track_count: 18,
            cover: tracks[0].cover.clone(),
        },
        PlaylistItem {
            id: 2,
            uri: "".into(),
            name: "Late Night Karaoke".into(),
            track_count: 24,
            cover: tracks[1].cover.clone(),
        },
        PlaylistItem {
            id: 3,
            uri: "".into(),
            name: "Terminal Focus".into(),
            track_count: 32,
            cover: tracks[3].cover.clone(),
        },
        PlaylistItem {
            id: 4,
            uri: "".into(),
            name: "After Hours Drive".into(),
            track_count: 14,
            cover: tracks[5].cover.clone(),
        },
    ];

    let albums: Vec<AlbumItem> = seeds
        .iter()
        .enumerate()
        .map(|(i, s)| AlbumItem {
            id: s.id,
            uri: "".into(),
            name: s.album.into(),
            artist: s.artist.into(),
            release_year: (2020 + (i % 5)).to_string().into(),
            track_count: 8 + (i as i32 * 2),
            cover: tracks[i].cover.clone(),
        })
        .collect();

    let artists = seeds
        .iter()
        .enumerate()
        .map(|(i, s)| ArtistItem {
            uri: "".into(),
            name: s.artist.into(),
            genre: s.category.into(),
            tracks: 12 + (i as i32 * 3),
            cover: tracks[i].cover.clone(),
        })
        .collect();

    PreviewCatalog {
        seeds,
        tracks,
        playlists,
        albums,
        artists,
    }
}

pub fn lyrics_for_track(seeds: &[TrackSeed], track_id: i32) -> Vec<LyricLine> {
    seeds
        .iter()
        .find(|s| s.id == track_id)
        .map(|s| {
            s.lyrics
                .iter()
                .map(|(sec, text)| LyricLine {
                    time_ms: *sec * 1000,
                    time_secs: *sec,
                    time_str: format_lyric_stamp(*sec).into(),
                    text: (*text).into(),
                })
                .collect()
        })
        .unwrap_or_default()
}
