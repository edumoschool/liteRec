//! Thin, allocation-light wrapper around the bundled FFmpeg sidecar.
//!
//! All heavy media work (capture, encode, decode, mux) happens inside a separate
//! FFmpeg process. The Rust side only builds arguments, parses text output and
//! supervises the process, so the UI process stays tiny and a crash in a codec
//! can never take the app down.

use serde::Serialize;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const PRIORITY_NORMAL: u32 = 0;
pub const PRIORITY_BELOW_NORMAL: u32 = 0x0000_4000;

static FFMPEG: OnceLock<PathBuf> = OnceLock::new();

/// Ties a child process to our lifetime. Every FFmpeg we start is put in a
/// Job Object flagged KILL_ON_JOB_CLOSE; only this process holds the job
/// handle, so when the app exits for any reason (crash, Task Manager kill,
/// panic=abort) Windows terminates the children instead of leaving an orphan
/// FFmpeg recording the screen forever.
#[cfg(windows)]
pub fn adopt(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    static JOB: OnceLock<usize> = OnceLock::new();
    let job = *JOB.get_or_init(|| unsafe {
        let Ok(h) = CreateJobObjectW(None, windows::core::PCWSTR::null()) else { return 0 };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            h,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok.is_err() { 0 } else { h.0 as usize } // handle intentionally never closed
    });
    if job != 0 {
        unsafe {
            let _ = AssignProcessToJobObject(HANDLE(job as *mut _), HANDLE(child.as_raw_handle() as *mut _));
        }
    }
}
#[cfg(not(windows))]
pub fn adopt(_child: &std::process::Child) {}

/// Location of ffmpeg.exe: next to our executable (installed / sidecar), else PATH.
pub fn path() -> PathBuf {
    FFMPEG
        .get_or_init(|| {
            if let Ok(exe) = std::env::current_exe() {
                if let Some(dir) = exe.parent() {
                    for name in ["ffmpeg.exe", "ffmpeg-x86_64-pc-windows-msvc.exe"] {
                        let p = dir.join(name);
                        if p.exists() {
                            return p;
                        }
                    }
                }
            }
            PathBuf::from("ffmpeg")
        })
        .clone()
}

/// A new FFmpeg command with no console window and the requested priority class.
pub fn base(priority: u32) -> Command {
    let mut c = Command::new(path());
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW | priority);
    #[cfg(not(windows))]
    let _ = priority;
    c.arg("-hide_banner");
    c
}

pub fn version() -> Option<String> {
    let out = base(PRIORITY_NORMAL)
        .arg("-version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let first = s.lines().next()?;
    // "ffmpeg version 9.0.2-full_build-www.gyan.dev Copyright ..."
    first
        .strip_prefix("ffmpeg version ")
        .map(|r| r.split_whitespace().next().unwrap_or("").to_string())
}

/// Reads a stream and calls `f` for every line, treating both `\r` and `\n` as
/// separators (FFmpeg uses `\r` for its live stats line).
pub fn for_each_line<R: Read>(mut r: R, mut f: impl FnMut(&str)) {
    let mut buf = [0u8; 4096];
    let mut line: Vec<u8> = Vec::with_capacity(256);
    loop {
        match r.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    if b == b'\n' || b == b'\r' {
                        if !line.is_empty() {
                            f(&String::from_utf8_lossy(&line));
                            line.clear();
                        }
                    } else if line.len() < 8192 {
                        line.push(b);
                    }
                }
            }
        }
    }
    if !line.is_empty() {
        f(&String::from_utf8_lossy(&line));
    }
}

/// Runs FFmpeg to completion (short jobs: thumbnails, probes). Returns stderr.
pub fn run_simple(args: &[OsString], timeout: Duration) -> Result<String, String> {
    let mut child = base(PRIORITY_BELOW_NORMAL)
        .arg("-nostdin")
        .arg("-y")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not start FFmpeg: {e}"))?;
    adopt(&child);
    let stderr = child.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = BufReader::new(stderr).read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("FFmpeg timed out".into());
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let err = reader.join().unwrap_or_default();
    if status.success() {
        Ok(err)
    } else {
        Err(tail(&err, 6))
    }
}

pub fn tail(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

#[derive(Serialize, Clone, Default, Debug)]
pub struct MediaInfo {
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub has_video: bool,
    pub has_audio: bool,
    pub vcodec: String,
    pub acodec: String,
    pub size: u64,
}

/// Probes a media file with `ffmpeg -i` (no ffprobe needed -> smaller install).
pub fn probe(path: &Path) -> Result<MediaInfo, String> {
    let out = base(PRIORITY_NORMAL)
        .arg("-nostdin")
        .arg("-i")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("Could not start FFmpeg: {e}"))?;
    let text = String::from_utf8_lossy(&out.stderr);
    let mut info = parse_probe(&text);
    info.size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if !info.has_video && !info.has_audio {
        return Err("Unsupported or unreadable media file".into());
    }
    Ok(info)
}

pub fn parse_probe(text: &str) -> MediaInfo {
    let mut info = MediaInfo::default();
    for line in text.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("Duration: ") {
            let d = rest.split(',').next().unwrap_or("");
            info.duration = parse_hms(d).unwrap_or(0.0);
        } else if l.starts_with("Stream #") {
            if let Some(idx) = l.find("Video: ") {
                if info.has_video || l.contains("(attached pic)") {
                    continue;
                }
                let v = &l[idx + 7..];
                info.has_video = true;
                info.vcodec = v
                    .split(|c: char| c == ' ' || c == ',')
                    .next()
                    .unwrap_or("")
                    .to_string();
                for tok in v.split(|c: char| c == ' ' || c == ',') {
                    if let Some((a, b)) = tok.split_once('x') {
                        if a.starts_with('0') || a.is_empty() {
                            continue;
                        }
                        if let (Ok(w), Ok(h)) = (a.parse::<u32>(), b.parse::<u32>()) {
                            if w >= 2 && h >= 2 {
                                info.width = w;
                                info.height = h;
                                break;
                            }
                        }
                    }
                }
                let mut fps = 0.0;
                for part in v.split(", ") {
                    if let Some(n) = part.strip_suffix(" fps") {
                        fps = parse_rate(n);
                        break;
                    }
                }
                if fps <= 0.0 {
                    for part in v.split(", ") {
                        if let Some(n) = part.strip_suffix(" tbr") {
                            fps = parse_rate(n);
                            break;
                        }
                    }
                }
                info.fps = fps;
            } else if let Some(idx) = l.find("Audio: ") {
                if info.has_audio {
                    continue;
                }
                info.has_audio = true;
                info.acodec = l[idx + 7..]
                    .split(|c: char| c == ' ' || c == ',')
                    .next()
                    .unwrap_or("")
                    .to_string();
            }
        }
    }
    info
}

fn parse_rate(s: &str) -> f64 {
    let s = s.trim();
    if let Some(k) = s.strip_suffix('k') {
        return k.parse::<f64>().map(|v| v * 1000.0).unwrap_or(0.0);
    }
    s.parse::<f64>().unwrap_or(0.0)
}

pub fn parse_hms(s: &str) -> Option<f64> {
    let mut parts = s.trim().split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let sec: f64 = parts.next()?.parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + sec)
}

/// Escapes a path for use inside an FFmpeg filter option value wrapped in single quotes.
pub fn filter_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let s = s.replace('\'', "'\\\\\\''").replace(':', "\\:");
    format!("'{s}'")
}

/// Path for an FFmpeg concat-demuxer list entry.
pub fn concat_entry(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/").replace('\'', "'\\''");
    format!("file '{s}'")
}

pub struct Progress {
    pub fraction: f64,
    pub speed: f64,
}

/// Runs a long FFmpeg job (export/finalize) at below-normal priority, reporting
/// progress (0..1 of `total_secs`) and honouring a cancel flag.
pub fn run_progress(
    args: Vec<OsString>,
    cwd: Option<&Path>,
    total_secs: f64,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(Progress),
) -> Result<(), String> {
    let mut cmd = base(PRIORITY_BELOW_NORMAL);
    cmd.args(["-nostdin", "-y", "-nostats", "-progress", "pipe:1"]);
    cmd.args(&args);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not start FFmpeg: {e}"))?;
    adopt(&child);

    let log: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let log2 = log.clone();
    let stderr = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        for_each_line(stderr, |l| {
            let mut q = log2.lock().unwrap();
            if q.len() >= 40 {
                q.pop_front();
            }
            q.push_back(l.to_string());
        });
    });

    let (tx, rx) = mpsc::channel::<(f64, f64)>();
    let stdout = child.stdout.take().unwrap();
    let out_thread = std::thread::spawn(move || {
        let mut t = 0.0f64;
        let mut speed = 0.0f64;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(v) = line.strip_prefix("out_time_us=") {
                if let Ok(us) = v.trim().parse::<i64>() {
                    t = us.max(0) as f64 / 1_000_000.0;
                }
            } else if let Some(v) = line.strip_prefix("speed=") {
                speed = v.trim().trim_end_matches('x').parse().unwrap_or(0.0);
            } else if line.starts_with("progress=") {
                let _ = tx.send((t, speed));
            }
        }
    });

    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = out_thread.join();
            let _ = err_thread.join();
            return Err("Cancelled".into());
        }
        while let Ok((t, speed)) = rx.try_recv() {
            let fraction = if total_secs > 0.0 {
                (t / total_secs).clamp(0.0, 1.0)
            } else {
                0.0
            };
            on_progress(Progress { fraction, speed });
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let _ = out_thread.join();
    let _ = err_thread.join();
    if status.success() {
        on_progress(Progress {
            fraction: 1.0,
            speed: 0.0,
        });
        Ok(())
    } else {
        let q = log.lock().unwrap();
        let lines: Vec<&String> = q
            .iter()
            .filter(|l| !l.starts_with("frame=") && !l.starts_with("size="))
            .collect();
        let start = lines.len().saturating_sub(6);
        Err(lines[start..]
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn probe_parse() {
        let t = "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'a.mp4':\n  Duration: 00:01:02.50, start: 0.000000, bitrate: 1000 kb/s\n  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(tv, bt709, progressive), 1920x1080 [SAR 1:1 DAR 16:9], 900 kb/s, 29.97 fps, 30 tbr, 15360 tbn (default)\n  Stream #0:1[0x2](und): Audio: aac (LC) (mp4a / 0x6134706D), 48000 Hz, stereo, fltp, 128 kb/s (default)";
        let i = parse_probe(t);
        assert_eq!(i.width, 1920);
        assert_eq!(i.height, 1080);
        assert!((i.fps - 29.97).abs() < 0.001);
        assert!((i.duration - 62.5).abs() < 0.001);
        assert!(i.has_audio && i.has_video);
        assert_eq!(i.vcodec, "h264");
    }
}
