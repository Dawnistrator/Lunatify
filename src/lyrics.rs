use std::time::Duration;

use serde::Deserialize;

use crate::cache::CacheManager;
use crate::catalog::format_lyric_stamp;

const LRCLIB_GET_URL: &str = "https://lrclib.net/api/get";
const LRCLIB_SEARCH_URL: &str = "https://lrclib.net/api/search";
const LRCLIB_USER_AGENT: &str =
    concat!("Lunatify/", env!("CARGO_PKG_VERSION"), " (https://github.com/Dawnistrator/Lunatify)");
const LRCLIB_TIMEOUT: Duration = Duration::from_secs(8);
const SEARCH_DURATION_TOLERANCE_SECS: f64 = 6.0;

const CACHE_HEADER_SYNCED: &str = "#LUNATIFY-LYRICS-V1:SYNCED";
const CACHE_HEADER_PLAIN: &str = "#LUNATIFY-LYRICS-V1:PLAIN";
const CACHE_HEADER_INSTRUMENTAL: &str = "#LUNATIFY-LYRICS-V1:INSTRUMENTAL";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricsQuery {
    pub track_uri: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LyricsKind {
    Synced,
    Plain,
    Instrumental,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedLyricLine {
    pub time_ms: i32,
    pub time_secs: i32,
    pub time_str: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackLyrics {
    pub kind: LyricsKind,
    pub lines: Vec<ParsedLyricLine>,
    pub from_cache: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LyricsOutcome {
    Loaded(TrackLyrics),
    NotFound,
    Error(String),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrclibRecord {
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    instrumental: bool,
    #[serde(default)]
    plain_lyrics: Option<String>,
    #[serde(default)]
    synced_lyrics: Option<String>,
}

/// Build a stable cache key for a track's lyrics, preferring its canonical Spotify URI.
#[must_use]
pub fn lyrics_cache_key(query: &LyricsQuery) -> String {
    let uri = query.track_uri.trim();
    if !uri.is_empty() {
        format!("lrc_{uri}")
    } else {
        format!(
            "lrc_{}|{}|{}",
            query.artist.trim().to_ascii_lowercase(),
            query.title.trim().to_ascii_lowercase(),
            query.duration_secs
        )
    }
}

/// Parse timestamped `.lrc` content into chronologically sorted lyric lines.
///
/// Supports `[mm:ss.xx]`, `[mm:ss.xxx]`, `[mm:ss]`, multi-timestamp lines, and `[offset:+/-ms]`.
#[must_use]
pub fn parse_lrc(raw: &str) -> Vec<ParsedLyricLine> {
    let mut offset_ms: i64 = 0;
    let mut entries: Vec<(u32, usize, String)> = Vec::new();
    let mut order: usize = 0;

    for raw_line in raw.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() {
            continue;
        }

        if let Some(parsed_offset) = parse_offset_tag(line) {
            offset_ms = parsed_offset;
            continue;
        }

        let (timestamps, remainder) = extract_leading_timestamps(line);
        if timestamps.is_empty() {
            continue;
        }

        let text = remainder.trim();
        if text.is_empty() {
            continue;
        }

        for ts_ms in timestamps {
            entries.push((ts_ms, order, text.to_owned()));
            order = order.saturating_add(1);
        }
    }

    let mut lines: Vec<(u32, usize, String)> = entries
        .into_iter()
        .map(|(ts_ms, seq, text)| {
            // Standard LRC offset: positive offset shifts lyrics earlier (subtracts from timestamp).
            let shifted = (i64::from(ts_ms) - offset_ms).clamp(0, i64::from(i32::MAX)) as u32;
            (shifted, seq, text)
        })
        .collect();

    lines.sort_by_key(|(ts_ms, seq, _)| (*ts_ms, *seq));

    lines
        .into_iter()
        .map(|(ts_ms, _, text)| {
            let secs = (ts_ms / 1000) as i32;
            ParsedLyricLine {
                time_ms: ts_ms as i32,
                time_secs: secs,
                time_str: format_lyric_stamp(secs),
                text,
            }
        })
        .collect()
}

/// Parse unsynced plain lyrics into display-only lines with `time_ms = -1` (non-seekable).
#[must_use]
pub fn parse_plain_lyrics(raw: &str) -> Vec<ParsedLyricLine> {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| ParsedLyricLine {
            time_ms: -1,
            time_secs: -1,
            time_str: String::new(),
            text: line.to_owned(),
        })
        .collect()
}

/// Locate the active synced lyric index at `position_ms` using binary search.
#[must_use]
pub fn active_lyric_index_ms(lines: &[ParsedLyricLine], position_ms: u32) -> i32 {
    if lines.is_empty() || lines[0].time_ms < 0 {
        return 0;
    }
    let pos = position_ms.min(i32::MAX as u32) as i32;
    let next_idx = lines.partition_point(|line| line.time_ms <= pos);
    next_idx.saturating_sub(1) as i32
}

/// Remove remaster, live, and featured-artist suffixes for looser fallback search queries.
#[must_use]
pub fn strip_track_noise(title: &str) -> String {
    let mut cleaned = title.trim().to_owned();

    // Trim trailing parenthetical or bracketed qualifiers such as "(feat. X)" or "(Remastered 2011)".
    for (open, close) in [('(', ')'), ('[', ']')] {
        loop {
            let trimmed = cleaned.trim_end();
            if !trimmed.ends_with(close) {
                break;
            }
            let Some(start) = trimmed.rfind(open) else {
                break;
            };
            let inside = trimmed[start + 1..trimmed.len() - 1].to_ascii_lowercase();
            let is_noise = [
                "feat.",
                "feat ",
                "ft.",
                "ft ",
                "remaster",
                "deluxe",
                "radio edit",
                "single version",
                "album version",
                "bonus track",
                "explicit",
                "mono",
                "stereo",
            ]
            .iter()
            .any(|needle| inside.contains(needle));

            if is_noise && start > 0 {
                cleaned = trimmed[..start].trim_end().to_owned();
            } else {
                break;
            }
        }
    }

    // Trim trailing " - Remastered ..." or " - Single Version" suffixes.
    if let Some((head, tail)) = cleaned.rsplit_once(" - ") {
        let lower_tail = tail.to_ascii_lowercase();
        let is_noise = [
            "remaster",
            "radio edit",
            "single version",
            "album version",
            "bonus track",
            "live",
            "deluxe",
            "acoustic",
            "mono",
            "stereo",
            "edit",
        ]
        .iter()
        .any(|needle| lower_tail.contains(needle));
        if is_noise && !head.trim().is_empty() {
            cleaned = head.trim().to_owned();
        }
    }

    cleaned
}

fn primary_artist(artist: &str) -> &str {
    artist
        .split([',', ';', '&'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| artist.trim())
}

fn encode_cached_lyrics(kind: LyricsKind, raw_body: &str) -> String {
    let header = match kind {
        LyricsKind::Synced => CACHE_HEADER_SYNCED,
        LyricsKind::Plain => CACHE_HEADER_PLAIN,
        LyricsKind::Instrumental => CACHE_HEADER_INSTRUMENTAL,
    };
    if raw_body.is_empty() {
        format!("{header}\n")
    } else {
        format!("{header}\n{raw_body}")
    }
}

fn decode_cached_lyrics(contents: &str) -> Option<TrackLyrics> {
    let trimmed = contents.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(rest) = contents.strip_prefix(CACHE_HEADER_INSTRUMENTAL) {
        let _ = rest;
        return Some(TrackLyrics {
            kind: LyricsKind::Instrumental,
            lines: Vec::new(),
            from_cache: true,
        });
    }
    if let Some(rest) = contents.strip_prefix(CACHE_HEADER_SYNCED) {
        let lines = parse_lrc(rest.trim_start_matches(['\r', '\n']));
        if !lines.is_empty() {
            return Some(TrackLyrics {
                kind: LyricsKind::Synced,
                lines,
                from_cache: true,
            });
        }
        return None;
    }
    if let Some(rest) = contents.strip_prefix(CACHE_HEADER_PLAIN) {
        let lines = parse_plain_lyrics(rest.trim_start_matches(['\r', '\n']));
        if !lines.is_empty() {
            return Some(TrackLyrics {
                kind: LyricsKind::Plain,
                lines,
                from_cache: true,
            });
        }
        return None;
    }

    // Support raw `.lrc` files stored directly without the Lunatify header.
    let synced = parse_lrc(contents);
    if !synced.is_empty() {
        return Some(TrackLyrics {
            kind: LyricsKind::Synced,
            lines: synced,
            from_cache: true,
        });
    }
    let plain = parse_plain_lyrics(contents);
    if !plain.is_empty() {
        return Some(TrackLyrics {
            kind: LyricsKind::Plain,
            lines: plain,
            from_cache: true,
        });
    }
    None
}

fn record_to_lyrics(record: &LrclibRecord) -> Option<(TrackLyrics, String)> {
    if let Some(synced) = record.synced_lyrics.as_deref() {
        let lines = parse_lrc(synced);
        if !lines.is_empty() {
            let encoded = encode_cached_lyrics(LyricsKind::Synced, synced);
            return Some((
                TrackLyrics {
                    kind: LyricsKind::Synced,
                    lines,
                    from_cache: false,
                },
                encoded,
            ));
        }
    }
    if record.instrumental {
        let encoded = encode_cached_lyrics(LyricsKind::Instrumental, "");
        return Some((
            TrackLyrics {
                kind: LyricsKind::Instrumental,
                lines: Vec::new(),
                from_cache: false,
            },
            encoded,
        ));
    }
    if let Some(plain) = record.plain_lyrics.as_deref() {
        let lines = parse_plain_lyrics(plain);
        if !lines.is_empty() {
            let encoded = encode_cached_lyrics(LyricsKind::Plain, plain);
            return Some((
                TrackLyrics {
                    kind: LyricsKind::Plain,
                    lines,
                    from_cache: false,
                },
                encoded,
            ));
        }
    }
    None
}

fn select_best_search_record<'a>(
    records: &'a [LrclibRecord],
    target_duration_secs: u32,
) -> Option<&'a LrclibRecord> {
    let target = f64::from(target_duration_secs);
    let mut best: Option<(i32, f64, &'a LrclibRecord)> = None;

    for record in records {
        let tier = if record
            .synced_lyrics
            .as_deref()
            .is_some_and(|s| !parse_lrc(s).is_empty())
        {
            0
        } else if record.instrumental {
            1
        } else if record
            .plain_lyrics
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            2
        } else {
            continue;
        };

        let delta = match record.duration {
            Some(dur) if target_duration_secs > 0 => {
                let diff = (dur - target).abs();
                if diff > SEARCH_DURATION_TOLERANCE_SECS {
                    continue;
                }
                diff
            }
            _ => 0.0,
        };

        let replace = match best {
            None => true,
            Some((best_tier, best_delta, _)) => {
                tier < best_tier || (tier == best_tier && delta < best_delta)
            }
        };
        if replace {
            best = Some((tier, delta, record));
        }
    }

    best.map(|(_, _, rec)| rec)
}

/// Fetch lyrics from the bounded disk cache first, then LRCLIB `/api/get` and `/api/search`.
pub async fn fetch_lyrics(
    http: &reqwest::Client,
    cache: &CacheManager,
    query: &LyricsQuery,
) -> LyricsOutcome {
    if query.title.trim().is_empty() || query.artist.trim().is_empty() {
        return LyricsOutcome::NotFound;
    }

    let key = lyrics_cache_key(query);
    let cache_read = cache.clone();
    let key_read = key.clone();
    if let Ok(Some(cached_text)) =
        tokio::task::spawn_blocking(move || cache_read.read_lyrics(&key_read)).await
        && let Some(parsed) = decode_cached_lyrics(&cached_text)
    {
        return LyricsOutcome::Loaded(parsed);
    }

    match query_lrclib_exact(http, query).await {
        Ok(Some((lyrics, cache_blob))) => {
            persist_cached_lyrics(cache, &key, cache_blob).await;
            return LyricsOutcome::Loaded(lyrics);
        }
        Ok(None) => {}
        Err(err) => {
            tracing::warn!(title = %query.title, error = %err, "LRCLIB exact lookup failed");
            return LyricsOutcome::Error(err);
        }
    }

    match query_lrclib_search(http, query).await {
        Ok(Some((lyrics, cache_blob))) => {
            persist_cached_lyrics(cache, &key, cache_blob).await;
            LyricsOutcome::Loaded(lyrics)
        }
        Ok(None) => LyricsOutcome::NotFound,
        Err(err) => {
            tracing::warn!(title = %query.title, error = %err, "LRCLIB fallback search failed");
            LyricsOutcome::Error(err)
        }
    }
}

async fn persist_cached_lyrics(cache: &CacheManager, key: &str, blob: String) {
    let cache_cl = cache.clone();
    let key_cl = key.to_owned();
    let _ = tokio::task::spawn_blocking(move || cache_cl.write_lyrics(&key_cl, &blob)).await;
}

async fn query_lrclib_exact(
    http: &reqwest::Client,
    query: &LyricsQuery,
) -> Result<Option<(TrackLyrics, String)>, String> {
    let mut params = vec![
        ("track_name", query.title.trim().to_owned()),
        ("artist_name", query.artist.trim().to_owned()),
    ];
    if !query.album.trim().is_empty() {
        params.push(("album_name", query.album.trim().to_owned()));
    }
    if query.duration_secs > 0 {
        params.push(("duration", query.duration_secs.to_string()));
    }

    let resp = http
        .get(LRCLIB_GET_URL)
        .header(reqwest::header::USER_AGENT, LRCLIB_USER_AGENT)
        .query(&params)
        .timeout(LRCLIB_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("LRCLIB network error: {e}"))?;

    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!("LRCLIB HTTP {}", resp.status().as_u16()));
    }

    let body = resp
        .text()
        .await
        .map_err(|e| format!("LRCLIB body read error: {e}"))?;
    let record: LrclibRecord =
        serde_json::from_str(&body).map_err(|e| format!("LRCLIB parse error: {e}"))?;
    Ok(record_to_lyrics(&record))
}

async fn query_lrclib_search(
    http: &reqwest::Client,
    query: &LyricsQuery,
) -> Result<Option<(TrackLyrics, String)>, String> {
    let cleaned_title = strip_track_noise(&query.title);
    let main_artist = primary_artist(&query.artist);
    let params = [
        ("track_name", cleaned_title.as_str()),
        ("artist_name", main_artist),
    ];

    let resp = http
        .get(LRCLIB_SEARCH_URL)
        .header(reqwest::header::USER_AGENT, LRCLIB_USER_AGENT)
        .query(&params)
        .timeout(LRCLIB_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("LRCLIB search error: {e}"))?;

    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!("LRCLIB search HTTP {}", resp.status().as_u16()));
    }

    let body = resp
        .text()
        .await
        .map_err(|e| format!("LRCLIB search read error: {e}"))?;
    let records: Vec<LrclibRecord> =
        serde_json::from_str(&body).map_err(|e| format!("LRCLIB search parse error: {e}"))?;
    let Some(best) = select_best_search_record(&records, query.duration_secs) else {
        return Ok(None);
    };
    Ok(record_to_lyrics(best))
}

fn parse_offset_tag(line: &str) -> Option<i64> {
    let inner = line.strip_prefix('[')?.strip_suffix(']')?;
    let (tag, val) = inner.split_once(':')?;
    if !tag.trim().eq_ignore_ascii_case("offset") {
        return None;
    }
    val.trim().parse::<i64>().ok()
}

fn extract_leading_timestamps(mut rest: &str) -> (Vec<u32>, &str) {
    let mut timestamps = Vec::new();
    while let Some(after_open) = rest.strip_prefix('[') {
        let Some(close_idx) = after_open.find(']') else {
            break;
        };
        let tag = &after_open[..close_idx];
        let Some(ms) = parse_lrc_timestamp(tag) else {
            break;
        };
        timestamps.push(ms);
        rest = &after_open[close_idx + 1..];
    }
    (timestamps, rest)
}

fn parse_lrc_timestamp(tag: &str) -> Option<u32> {
    let (min_str, sec_part) = tag.trim().split_once(':')?;
    let minutes: u32 = min_str.trim().parse().ok()?;

    let (sec_str, frac_ms) = if let Some((s, frac)) = sec_part.split_once('.') {
        (s, parse_fraction_ms(frac)?)
    } else if let Some((s, frac)) = sec_part.split_once(':') {
        (s, parse_fraction_ms(frac)?)
    } else {
        (sec_part, 0)
    };

    let seconds: u32 = sec_str.trim().parse().ok()?;
    if seconds >= 60 {
        return None;
    }

    minutes
        .checked_mul(60_000)?
        .checked_add(seconds.checked_mul(1000)?)?
        .checked_add(frac_ms)
}

fn parse_fraction_ms(frac: &str) -> Option<u32> {
    let digits = frac.trim();
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match digits.len() {
        1 => digits.parse::<u32>().ok().map(|v| v * 100),
        2 => digits.parse::<u32>().ok().map(|v| v * 10),
        3 => digits.parse::<u32>().ok(),
        _ => digits[..3].parse::<u32>().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "lunatify_lrc_test_{label}_{}_{}",
                std::process::id(),
                nanos
            ));
            std::fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parse_lrc_handles_centiseconds_millis_multi_tags_and_metadata() {
        let raw = "\
            [ar:Tame Impala]\n\
            [ti:New Person, Same Old Mistakes]\n\
            [00:12.50]I can just hear them now\n\
            [01:02.125][02:10.00]Feel like a brand new person\n\
            [00:05]Intro breath\n\
            [00:30.00]\n";

        let lines = parse_lrc(raw);
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0].time_ms, 5_000);
        assert_eq!(lines[0].time_str, "00:05");
        assert_eq!(lines[0].text, "Intro breath");

        assert_eq!(lines[1].time_ms, 12_500);
        assert_eq!(lines[1].time_secs, 12);
        assert_eq!(lines[1].text, "I can just hear them now");

        assert_eq!(lines[2].time_ms, 62_125);
        assert_eq!(lines[2].time_str, "01:02");
        assert_eq!(lines[2].text, "Feel like a brand new person");

        assert_eq!(lines[3].time_ms, 130_000);
        assert_eq!(lines[3].time_str, "02:10");
        assert_eq!(lines[3].text, "Feel like a brand new person");
    }

    #[test]
    fn parse_lrc_applies_offset_and_clamps_to_zero() {
        let raw = "[offset:500]\n[00:00.20]Opening\n[00:10.75]Verse one\n";
        let lines = parse_lrc(raw);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].time_ms, 0);
        assert_eq!(lines[1].time_ms, 10_250);
    }

    #[test]
    fn active_lyric_index_ms_tracks_exact_millisecond_boundaries() {
        let lines = parse_lrc("[00:10.00]First\n[00:10.50]Second\n[00:25.00]Third\n");
        assert_eq!(active_lyric_index_ms(&lines, 0), 0);
        assert_eq!(active_lyric_index_ms(&lines, 10_000), 0);
        assert_eq!(active_lyric_index_ms(&lines, 10_499), 0);
        assert_eq!(active_lyric_index_ms(&lines, 10_500), 1);
        assert_eq!(active_lyric_index_ms(&lines, 24_999), 1);
        assert_eq!(active_lyric_index_ms(&lines, 25_000), 2);
        assert_eq!(active_lyric_index_ms(&lines, 99_000), 2);
    }

    #[test]
    fn plain_lyrics_are_marked_non_seekable() {
        let lines = parse_plain_lyrics("First line\n\nSecond line\n");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].time_ms, -1);
        assert_eq!(lines[0].time_secs, -1);
        assert!(lines[0].time_str.is_empty());
        assert_eq!(active_lyric_index_ms(&lines, 15_000), 0);
    }

    #[test]
    fn strip_track_noise_cleans_remaster_and_featured_suffixes() {
        assert_eq!(
            strip_track_noise("Let It Happen - Remastered 2020"),
            "Let It Happen"
        );
        assert_eq!(
            strip_track_noise("Colors (feat. sennoh)"),
            "Colors"
        );
        assert_eq!(
            strip_track_noise("New Person, Same Old Mistakes"),
            "New Person, Same Old Mistakes"
        );
    }

    #[test]
    fn cached_lyrics_roundtrip_preserves_synced_plain_and_instrumental() {
        let guard = TempDirGuard::new("cache_roundtrip");
        let cache = CacheManager::new(guard.0.clone(), 100).expect("init cache");

        let synced_blob = encode_cached_lyrics(LyricsKind::Synced, "[00:04.20]Hello night");
        cache.write_lyrics("track_sync", &synced_blob).expect("write synced");
        let loaded_sync = decode_cached_lyrics(&cache.read_lyrics("track_sync").expect("read synced"))
            .expect("decode synced");
        assert_eq!(loaded_sync.kind, LyricsKind::Synced);
        assert!(loaded_sync.from_cache);
        assert_eq!(loaded_sync.lines[0].time_ms, 4_200);

        let plain_blob = encode_cached_lyrics(LyricsKind::Plain, "Plain verse\nSecond line");
        cache.write_lyrics("track_plain", &plain_blob).expect("write plain");
        let loaded_plain = decode_cached_lyrics(&cache.read_lyrics("track_plain").expect("read plain"))
            .expect("decode plain");
        assert_eq!(loaded_plain.kind, LyricsKind::Plain);
        assert_eq!(loaded_plain.lines.len(), 2);

        let inst_blob = encode_cached_lyrics(LyricsKind::Instrumental, "");
        cache.write_lyrics("track_inst", &inst_blob).expect("write instrumental");
        let loaded_inst = decode_cached_lyrics(&cache.read_lyrics("track_inst").expect("read inst"))
            .expect("decode instrumental");
        assert_eq!(loaded_inst.kind, LyricsKind::Instrumental);
        assert!(loaded_inst.lines.is_empty());
    }

    #[test]
    fn search_selector_prefers_synced_within_duration_tolerance() {
        let records = vec![
            LrclibRecord {
                duration: Some(240.0),
                instrumental: false,
                plain_lyrics: Some("Plain only".to_owned()),
                synced_lyrics: None,
            },
            LrclibRecord {
                duration: Some(243.0),
                instrumental: false,
                plain_lyrics: None,
                synced_lyrics: Some("[00:10.00]Synced match".to_owned()),
            },
            LrclibRecord {
                duration: Some(300.0),
                instrumental: false,
                plain_lyrics: None,
                synced_lyrics: Some("[00:10.00]Wrong duration".to_owned()),
            },
        ];

        let best = select_best_search_record(&records, 240).expect("select best");
        assert_eq!(best.duration, Some(243.0));
    }
}
