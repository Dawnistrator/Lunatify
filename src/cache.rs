use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use thiserror::Error;

use crate::config::{cache_dir_path, ConfigError, MAX_CACHE_LIMIT_MB, MIN_CACHE_LIMIT_MB};

pub const BYTES_PER_MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheQuotas {
    pub total_bytes: u64,
    pub audio_bytes: u64,
    pub covers_bytes: u64,
    pub lyrics_bytes: u64,
}

impl CacheQuotas {
    /// Split total cache budget as 75% audio, 20% album art, and 5% lyrics/metadata.
    #[must_use]
    pub fn from_limit_mb(limit_mb: i32) -> Self {
        let clamped = limit_mb.clamp(MIN_CACHE_LIMIT_MB, MAX_CACHE_LIMIT_MB) as u64;
        let total_bytes = clamped * BYTES_PER_MIB;
        let audio_bytes = total_bytes * 75 / 100;
        let covers_bytes = total_bytes * 20 / 100;
        let lyrics_bytes = total_bytes.saturating_sub(audio_bytes + covers_bytes);
        Self {
            total_bytes,
            audio_bytes,
            covers_bytes,
            lyrics_bytes,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheUsage {
    pub audio_bytes: u64,
    pub covers_bytes: u64,
    pub lyrics_bytes: u64,
}

impl CacheUsage {
    /// Total bytes across all cache buckets.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.audio_bytes
            .saturating_add(self.covers_bytes)
            .saturating_add(self.lyrics_bytes)
    }

    /// Total usage rounded to the nearest MiB.
    #[must_use]
    pub fn total_mb_rounded(&self) -> i32 {
        let total = self.total_bytes();
        let rounded = (total + BYTES_PER_MIB / 2) / BYTES_PER_MIB;
        rounded.min(i32::MAX as u64) as i32
    }

    /// Human-readable breakdown line for the Settings modal.
    #[must_use]
    pub fn breakdown_text(&self) -> String {
        let audio_mb = self.audio_bytes as f64 / BYTES_PER_MIB as f64;
        let covers_mb = self.covers_bytes as f64 / BYTES_PER_MIB as f64;
        let lyrics_mb = self.lyrics_bytes as f64 / BYTES_PER_MIB as f64;
        format!(
            "Breakdown: Audio {audio_mb:.1} MB  •  Album Art {covers_mb:.1} MB  •  Synced Lyrics {lyrics_mb:.1} MB"
        )
    }
}

#[derive(Debug, Error)]
pub enum CacheManagerError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("cache I/O error: {0}")]
    Io(#[from] io::Error),
}

struct CacheManagerInner {
    root_dir: PathBuf,
    limit_mb: AtomicI32,
    io_lock: Mutex<()>,
}

/// Thread-safe bounded disk cache manager for audio chunks, album art, and lyrics/metadata.
#[derive(Clone)]
pub struct CacheManager {
    inner: Arc<CacheManagerInner>,
}

impl CacheManager {
    /// Initialize a cache manager rooted at `root_dir` with `limit_mb` clamped to `[100, 2048]`.
    pub fn new(root_dir: PathBuf, limit_mb: i32) -> io::Result<Self> {
        let clamped = limit_mb.clamp(MIN_CACHE_LIMIT_MB, MAX_CACHE_LIMIT_MB);
        let mgr = Self {
            inner: Arc::new(CacheManagerInner {
                root_dir,
                limit_mb: AtomicI32::new(clamped),
                io_lock: Mutex::new(()),
            }),
        };
        mgr.ensure_dirs()?;
        let _ = mgr.enforce_all_limits()?;
        Ok(mgr)
    }

    /// Initialize the cache manager in `%LOCALAPPDATA%\Lunatify\cache`.
    pub fn from_default_dir(limit_mb: i32) -> Result<Self, CacheManagerError> {
        let root_dir = cache_dir_path()?;
        Ok(Self::new(root_dir, limit_mb)?)
    }

    #[must_use]
    pub fn limit_mb(&self) -> i32 {
        self.inner.limit_mb.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn quotas(&self) -> CacheQuotas {
        CacheQuotas::from_limit_mb(self.limit_mb())
    }

    #[must_use]
    pub fn audio_dir(&self) -> PathBuf {
        self.inner.root_dir.join("audio")
    }

    #[must_use]
    pub fn covers_dir(&self) -> PathBuf {
        self.inner.root_dir.join("covers")
    }

    #[must_use]
    pub fn lyrics_dir(&self) -> PathBuf {
        self.inner.root_dir.join("lyrics")
    }

    #[must_use]
    pub fn metadata_dir(&self) -> PathBuf {
        self.inner.root_dir.join("metadata")
    }

    fn ensure_dirs(&self) -> io::Result<()> {
        for dir in [
            self.audio_dir(),
            self.covers_dir(),
            self.lyrics_dir(),
            self.metadata_dir(),
        ] {
            fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    /// Build a `librespot` audio-only cache handle.
    ///
    /// Credentials and volume paths are always `None` so no plaintext credentials touch disk.
    pub fn librespot_cache(&self) -> Result<librespot_core::cache::Cache, librespot_core::Error> {
        let audio_limit = self.quotas().audio_bytes;
        librespot_core::cache::Cache::new(
            None::<PathBuf>,
            None::<PathBuf>,
            Some(self.audio_dir()),
            Some(audio_limit),
        )
    }

    /// Enforce LRU byte caps across audio, covers, and lyrics/metadata buckets.
    pub fn enforce_all_limits(&self) -> io::Result<CacheUsage> {
        let _guard = self.lock_io()?;
        self.ensure_dirs()?;
        let quotas = self.quotas();
        let audio_bytes = enforce_bucket_limit(&self.audio_dir(), quotas.audio_bytes)?;
        let covers_bytes = enforce_bucket_limit(&self.covers_dir(), quotas.covers_bytes)?;
        let lyrics_only = enforce_bucket_limit(&self.lyrics_dir(), quotas.lyrics_bytes)?;
        let remaining_meta = quotas.lyrics_bytes.saturating_sub(lyrics_only);
        let meta_bytes = enforce_bucket_limit(&self.metadata_dir(), remaining_meta)?;
        Ok(CacheUsage {
            audio_bytes,
            covers_bytes,
            lyrics_bytes: lyrics_only.saturating_add(meta_bytes),
        })
    }

    /// Enforce LRU byte cap on the `audio/` bucket and return updated total usage.
    pub fn enforce_audio_limit(&self) -> io::Result<CacheUsage> {
        let _guard = self.lock_io()?;
        self.ensure_dirs()?;
        let quotas = self.quotas();
        let _ = enforce_bucket_limit(&self.audio_dir(), quotas.audio_bytes)?;
        Ok(self.measure_usage_unlocked())
    }

    /// Update the total cache cap and immediately evict excess oldest entries.
    pub fn set_limit_mb(&self, limit_mb: i32) -> io::Result<CacheUsage> {
        let clamped = limit_mb.clamp(MIN_CACHE_LIMIT_MB, MAX_CACHE_LIMIT_MB);
        self.inner.limit_mb.store(clamped, Ordering::Relaxed);
        self.enforce_all_limits()
    }

    /// Remove all cached files across every bucket and return the remaining usage.
    pub fn clear_all(&self) -> io::Result<CacheUsage> {
        let _guard = self.lock_io()?;
        for dir in [
            self.audio_dir(),
            self.covers_dir(),
            self.lyrics_dir(),
            self.metadata_dir(),
        ] {
            clear_dir_contents(&dir)?;
        }
        self.ensure_dirs()?;
        Ok(self.measure_usage_unlocked())
    }

    /// Measure current disk usage across all cache buckets.
    #[must_use]
    pub fn measure_usage(&self) -> CacheUsage {
        let Ok(_guard) = self.lock_io() else {
            return CacheUsage::default();
        };
        self.measure_usage_unlocked()
    }

    /// Convert an arbitrary key or URL into a collision-resistant filename stem with no path separators.
    #[must_use]
    pub fn sanitize_key(raw: &str) -> String {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && trimmed.len() <= 48
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            trimmed.to_owned()
        } else {
            format!("{:016x}", fnv1a_64(trimmed.as_bytes()))
        }
    }

    /// Read cached cover bytes and refresh modification timestamp for LRU accuracy.
    #[must_use]
    pub fn read_cover(&self, key: &str) -> Option<Vec<u8>> {
        let path = self.covers_dir().join(format!("{}.img", Self::sanitize_key(key)));
        let _guard = self.lock_io().ok()?;
        let mut bytes = Vec::new();
        let mut file = File::open(&path).ok()?;
        file.read_to_end(&mut bytes).ok()?;
        drop(file);
        touch_mtime(&path);
        Some(bytes)
    }

    /// Atomically write cover bytes and enforce the 20% album-art LRU quota.
    pub fn write_cover(&self, key: &str, bytes: &[u8]) -> io::Result<PathBuf> {
        let path = self.covers_dir().join(format!("{}.img", Self::sanitize_key(key)));
        let _guard = self.lock_io()?;
        self.ensure_dirs()?;
        atomic_write_bytes(&path, bytes)?;
        let _ = enforce_bucket_limit(&self.covers_dir(), self.quotas().covers_bytes)?;
        Ok(path)
    }

    /// Read cached `.lrc` text and refresh modification timestamp for LRU accuracy.
    #[must_use]
    pub fn read_lyrics(&self, key: &str) -> Option<String> {
        let path = self.lyrics_dir().join(format!("{}.lrc", Self::sanitize_key(key)));
        let _guard = self.lock_io().ok()?;
        let text = fs::read_to_string(&path).ok()?;
        touch_mtime(&path);
        Some(text)
    }

    /// Atomically write `.lrc` text and enforce the 5% lyrics/metadata LRU quota.
    pub fn write_lyrics(&self, key: &str, contents: &str) -> io::Result<PathBuf> {
        let path = self.lyrics_dir().join(format!("{}.lrc", Self::sanitize_key(key)));
        let _guard = self.lock_io()?;
        self.ensure_dirs()?;
        atomic_write_bytes(&path, contents.as_bytes())?;
        let _ = enforce_bucket_limit(&self.lyrics_dir(), self.quotas().lyrics_bytes)?;
        Ok(path)
    }

    /// Read cached JSON metadata and refresh modification timestamp for LRU accuracy.
    #[must_use]
    pub fn read_metadata(&self, key: &str) -> Option<String> {
        let path = self
            .metadata_dir()
            .join(format!("{}.json", Self::sanitize_key(key)));
        let _guard = self.lock_io().ok()?;
        let text = fs::read_to_string(&path).ok()?;
        touch_mtime(&path);
        Some(text)
    }

    /// Atomically write JSON metadata and enforce the 5% lyrics/metadata LRU quota.
    pub fn write_metadata(&self, key: &str, contents: &str) -> io::Result<PathBuf> {
        let path = self
            .metadata_dir()
            .join(format!("{}.json", Self::sanitize_key(key)));
        let _guard = self.lock_io()?;
        self.ensure_dirs()?;
        atomic_write_bytes(&path, contents.as_bytes())?;
        let _ = enforce_bucket_limit(&self.metadata_dir(), self.quotas().lyrics_bytes)?;
        Ok(path)
    }

    /// Remove a cached metadata JSON file if it exists.
    pub fn remove_metadata(&self, key: &str) -> io::Result<()> {
        let path = self
            .metadata_dir()
            .join(format!("{}.json", Self::sanitize_key(key)));
        let _guard = self.lock_io()?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }

    fn lock_io(&self) -> io::Result<std::sync::MutexGuard<'_, ()>> {
        self.inner
            .io_lock
            .lock()
            .map_err(|_| io::Error::other("cache mutex poisoned"))
    }

    fn measure_usage_unlocked(&self) -> CacheUsage {
        CacheUsage {
            audio_bytes: dir_size_bytes(&self.audio_dir()),
            covers_bytes: dir_size_bytes(&self.covers_dir()),
            lyrics_bytes: dir_size_bytes(&self.lyrics_dir())
                .saturating_add(dir_size_bytes(&self.metadata_dir())),
        }
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn touch_mtime(path: &Path) {
    if let Ok(file) = OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    if let Err(err) = fs::rename(&tmp, path) {
        tracing::debug!(error = %err, "atomic cache rename failed; falling back to direct write");
        let _ = fs::remove_file(&tmp);
        fs::write(path, bytes)?;
    }
    Ok(())
}

fn collect_files_recursive(dir: &Path, out: &mut Vec<(PathBuf, u64, SystemTime)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            collect_files_recursive(&path, out);
        } else if ft.is_file()
            && let Ok(meta) = entry.metadata()
        {
            let ts = meta
                .modified()
                .or_else(|_| meta.created())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            out.push((path, meta.len(), ts));
        }
    }
}

fn prune_empty_subdirs(dir: &Path, is_root: bool) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            prune_empty_subdirs(&path, false);
        }
    }
    if !is_root {
        let _ = fs::remove_dir(dir);
    }
}

fn dir_size_bytes(dir: &Path) -> u64 {
    let mut files = Vec::new();
    collect_files_recursive(dir, &mut files);
    files
        .into_iter()
        .fold(0u64, |acc, (_, len, _)| acc.saturating_add(len))
}

fn enforce_bucket_limit(dir: &Path, limit_bytes: u64) -> io::Result<u64> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut files = Vec::new();
    collect_files_recursive(dir, &mut files);

    let mut total: u64 = files.iter().map(|(_, len, _)| *len).sum();
    if total <= limit_bytes {
        return Ok(total);
    }

    // Oldest timestamp first for LRU eviction.
    files.sort_by_key(|(_, _, ts)| *ts);

    for (path, len, _) in files {
        if total <= limit_bytes {
            break;
        }
        match fs::remove_file(&path) {
            Ok(()) => {
                total = total.saturating_sub(len);
            }
            Err(err) => {
                tracing::debug!(path = %path.display(), error = %err, "skipping locked cache file during eviction");
            }
        }
    }
    prune_empty_subdirs(dir, true);
    Ok(total)
}

fn clear_dir_contents(dir: &Path) -> io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let mut files = Vec::new();
    collect_files_recursive(dir, &mut files);
    for (path, _, _) in files {
        if let Err(err) = fs::remove_file(&path) {
            tracing::debug!(path = %path.display(), error = %err, "skipping locked cache file during clear");
        }
    }
    prune_empty_subdirs(dir, true);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "lunatify_cache_test_{label}_{}_{}",
                std::process::id(),
                nanos
            ));
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_with_age(path: &Path, size: usize, age_secs: u64) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, vec![0xABu8; size]).expect("write test blob");
        let ts = SystemTime::now() - Duration::from_secs(age_secs);
        let file = OpenOptions::new().write(true).open(path).expect("open for mtime");
        file.set_modified(ts).expect("set mtime");
    }

    #[test]
    fn quotas_split_75_20_5_and_clamp_bounds() {
        let low = CacheQuotas::from_limit_mb(10);
        assert_eq!(low.total_bytes, 100 * BYTES_PER_MIB);
        assert_eq!(low.audio_bytes, 75 * BYTES_PER_MIB);
        assert_eq!(low.covers_bytes, 20 * BYTES_PER_MIB);
        assert_eq!(low.lyrics_bytes, 5 * BYTES_PER_MIB);

        let high = CacheQuotas::from_limit_mb(9999);
        assert_eq!(high.total_bytes, 2048 * BYTES_PER_MIB);
        assert_eq!(
            high.audio_bytes + high.covers_bytes + high.lyrics_bytes,
            high.total_bytes
        );
    }

    #[test]
    fn lru_eviction_removes_oldest_files_when_limit_exceeded() {
        let guard = TempDirGuard::new("lru_oldest");
        let oldest = guard.0.join("oldest.bin");
        let middle = guard.0.join("sub").join("middle.bin");
        let newest = guard.0.join("newest.bin");

        write_with_age(&oldest, 400, 300);
        write_with_age(&middle, 400, 150);
        write_with_age(&newest, 400, 10);

        let remaining = enforce_bucket_limit(&guard.0, 800).expect("enforce bucket");
        assert_eq!(remaining, 800);
        assert!(!oldest.exists());
        assert!(middle.exists());
        assert!(newest.exists());
    }

    #[test]
    fn reading_cached_cover_refreshes_lru_order() {
        let guard = TempDirGuard::new("cover_touch");
        let mgr = CacheManager::new(guard.0.clone(), 100).expect("init cache");

        let cover_a = mgr.covers_dir().join("cover_a.img");
        let cover_b = mgr.covers_dir().join("cover_b.img");
        write_with_age(&cover_a, 600, 200);
        write_with_age(&cover_b, 600, 100);

        // Reading cover_a refreshes its mtime so cover_b becomes the oldest.
        let bytes = mgr.read_cover("cover_a").expect("read cover_a");
        assert_eq!(bytes.len(), 600);

        let remaining = enforce_bucket_limit(&mgr.covers_dir(), 600).expect("prune covers");
        assert_eq!(remaining, 600);
        assert!(cover_a.exists());
        assert!(!cover_b.exists());
    }

    #[test]
    fn clear_all_empties_all_buckets_and_reports_zero_usage() {
        let guard = TempDirGuard::new("clear_all");
        let mgr = CacheManager::new(guard.0.clone(), 250).expect("init cache");

        write_with_age(&mgr.audio_dir().join("ab").join("chunk1"), 2048, 50);
        mgr.write_cover("https://i.scdn.co/image/test123", b"pngbytes")
            .expect("write cover");
        mgr.write_lyrics("track_1", "[00:01.00] Hello")
            .expect("write lyrics");

        assert!(mgr.measure_usage().total_bytes() > 2048);

        let after = mgr.clear_all().expect("clear all");
        assert_eq!(after.total_bytes(), 0);
        assert!(mgr.audio_dir().is_dir());
        assert!(mgr.covers_dir().is_dir());
        assert!(mgr.lyrics_dir().is_dir());
        assert!(mgr.metadata_dir().is_dir());
    }

    #[test]
    fn shrink_limit_evicts_excess_immediately() {
        let guard = TempDirGuard::new("shrink");
        let mgr = CacheManager::new(guard.0.clone(), 500).expect("init cache");
        let chunk_old = mgr.audio_dir().join("00").join("old_chunk");
        let chunk_new = mgr.audio_dir().join("01").join("new_chunk");

        // 45 MiB + 45 MiB = 90 MiB (> 75 MiB audio quota for 100 MiB total limit)
        write_with_age(&chunk_old, 45 * BYTES_PER_MIB as usize, 120);
        write_with_age(&chunk_new, 45 * BYTES_PER_MIB as usize, 5);

        let usage = mgr.set_limit_mb(100).expect("shrink limit to 100 MB");
        assert!(usage.audio_bytes <= 75 * BYTES_PER_MIB);
        assert!(!chunk_old.exists());
        assert!(chunk_new.exists());
    }

    #[test]
    fn sanitize_key_prevents_path_traversal() {
        let clean = CacheManager::sanitize_key("spotify_track-123");
        assert_eq!(clean, "spotify_track-123");

        let traversal = CacheManager::sanitize_key("../../etc/passwd");
        assert!(!traversal.contains('/'));
        assert!(!traversal.contains('\\'));
        assert!(!traversal.contains('.'));
        assert_eq!(traversal.len(), 16);

        let url_key = CacheManager::sanitize_key("https://i.scdn.co/image/abc");
        assert_eq!(
            url_key,
            CacheManager::sanitize_key("https://i.scdn.co/image/abc")
        );
        assert_eq!(url_key.len(), 16);
    }

    #[test]
    fn metadata_roundtrip_and_removal() {
        let guard = TempDirGuard::new("metadata_roundtrip");
        let mgr = CacheManager::new(guard.0.clone(), 100).expect("init cache");

        let payload = r#"{"tracks":["a","b"]}"#;
        mgr.write_metadata("catalog_user1", payload)
            .expect("write metadata");

        assert_eq!(
            mgr.read_metadata("catalog_user1").as_deref(),
            Some(payload)
        );
        assert_eq!(mgr.measure_usage().lyrics_bytes, payload.len() as u64);

        mgr.remove_metadata("catalog_user1")
            .expect("remove metadata");
        assert!(mgr.read_metadata("catalog_user1").is_none());
        assert_eq!(mgr.measure_usage().lyrics_bytes, 0);

        // Removing a non-existent key succeeds cleanly.
        mgr.remove_metadata("catalog_user1")
            .expect("idempotent metadata remove");
    }
}
