//! Library listing and cached preview assets (thumbnails, filmstrips, waveforms).
//!
//! Everything is generated lazily, one FFmpeg job at a time, at below-normal
//! priority, and cached on disk keyed by (path, size, mtime) so it is only ever
//! computed once. Filmstrips decode keyframes only (`-skip_frame nokey`), which
//! is ~10-50x cheaper than decoding every frame.

use crate::ffmpeg;
use serde::Serialize;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, UNIX_EPOCH};

static GEN_LOCK: Mutex<()> = Mutex::new(());

pub const VIDEO_EXT: &[&str] = &["mp4", "mkv", "webm", "mov", "m4v", "avi", "gif"];

#[derive(Serialize, Clone)]
pub struct LibraryItem {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub modified: u64,
}

pub fn list(dir: &Path) -> Vec<LibraryItem> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        let ext = p
            .extension()
            .map(|x| x.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if !VIDEO_EXT.contains(&ext.as_str()) {
            continue;
        }
        let Ok(m) = e.metadata() else { continue };
        if !m.is_file() {
            continue;
        }
        out.push(LibraryItem {
            path: p.to_string_lossy().into_owned(),
            name: p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            size: m.len(),
            modified: m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
        });
    }
    out.sort_by(|a, b| b.modified.cmp(&a.modified));
    out
}

fn key(path: &Path, extra: &str) -> String {
    // FNV-1a over path + size + mtime: stable, dependency-free cache key.
    let mut h: u64 = 0xcbf29ce484222325;
    let meta = std::fs::metadata(path).ok();
    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let mt = meta
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let s = format!("{}|{size}|{mt}|{extra}", path.to_string_lossy());
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn cached(cache: &Path, path: &Path, extra: &str, ext: &str, gen: impl FnOnce(&Path) -> Result<(), String>) -> Result<PathBuf, String> {
    let out = cache.join(format!("{}.{ext}", key(path, extra)));
    if out.exists() {
        return Ok(out);
    }
    std::fs::create_dir_all(cache).map_err(|e| e.to_string())?;
    let _g = GEN_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if out.exists() {
        return Ok(out);
    }
    let tmp = cache.join(format!("{}.tmp.{ext}", key(path, extra)));
    gen(&tmp)?;
    std::fs::rename(&tmp, &out).map_err(|e| e.to_string())?;
    Ok(out)
}

pub fn thumbnail(cache: &Path, path: &Path, duration: f64) -> Result<PathBuf, String> {
    cached(cache, path, "thumb", "jpg", |tmp| {
        let at = if duration > 4.0 { 1.5 } else { 0.0 };
        let args: Vec<OsString> = vec![
            "-ss".into(), format!("{at}").into(), "-i".into(), path.as_os_str().to_owned(),
            "-frames:v".into(), "1".into(), "-vf".into(), "scale=320:-2:flags=bilinear".into(),
            "-q:v".into(), "5".into(), tmp.as_os_str().to_owned(),
        ];
        ffmpeg::run_simple(&args, Duration::from_secs(30)).map(|_| ())
    })
}

/// A horizontal strip of `count` frames, each 160px wide.
pub fn filmstrip(cache: &Path, path: &Path, duration: f64, count: u32) -> Result<PathBuf, String> {
    let count = count.clamp(4, 60);
    cached(cache, path, &format!("strip3-{count}"), "jpg", |tmp| {
        let d = duration.max(0.5);
        // sample slightly inside the end so the last tile always gets a frame
        let rate = (count as f64) / (d * 0.92);
        // Long videos: decode keyframes only (huge saving). Short videos: decode
        // everything so the strip has enough distinct frames to fill every tile.
        let mut args: Vec<OsString> = Vec::new();
        if d > 120.0 {
            args.extend(["-skip_frame".into(), "nokey".into()]);
        }
        args.extend([
            "-i".into(), path.as_os_str().to_owned(),
            "-an".into(),
            "-vf".into(),
            format!("fps={rate:.6}:round=down,scale=160:90:force_original_aspect_ratio=decrease:flags=fast_bilinear,pad=160:90:(ow-iw)/2:(oh-ih)/2,tile={count}x1").into(),
            "-fps_mode".into(), "passthrough".into(),
            "-frames:v".into(), "1".into(), "-q:v".into(), "6".into(), tmp.as_os_str().to_owned(),
        ]);
        ffmpeg::run_simple(&args, Duration::from_secs(180)).map(|_| ())
    })
}

pub fn waveform(cache: &Path, path: &Path) -> Result<PathBuf, String> {
    cached(cache, path, "wave", "png", |tmp| {
        let args: Vec<OsString> = vec![
            "-i".into(), path.as_os_str().to_owned(), "-vn".into(),
            "-filter_complex".into(),
            "aresample=8000,aformat=channel_layouts=mono,showwavespic=s=2000x80:colors=0x6ea8ff:scale=sqrt:draw=full".into(),
            "-frames:v".into(), "1".into(), tmp.as_os_str().to_owned(),
        ];
        ffmpeg::run_simple(&args, Duration::from_secs(180)).map(|_| ())
    })
}

pub fn clear_cache(cache: &Path) {
    let _ = std::fs::remove_dir_all(cache);
}
