//! Non-destructive editor export.
//!
//! The editor only keeps a tiny edit decision list in the UI (clips, crop,
//! text, volume). Export turns it into one FFmpeg command:
//!
//! * every kept clip is opened as its own input with fast input seeking
//!   (`-ss/-t` before `-i`), so removed parts of a long recording are never
//!   decoded — important on slow CPUs;
//! * clips are concatenated in a single filter graph (speed via setpts/atempo),
//!   then cropped, scaled and annotated once;
//! * "Fast export" skips re-encoding entirely (concat demuxer + stream copy);
//! * GIF uses a two-pass palette so memory stays bounded.

use crate::encoders;
use crate::ffmpeg::{self, Progress};
use crate::platform::Rect;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[derive(Deserialize, Clone, Debug)]
pub struct Clip {
    pub start: f64,
    pub end: f64,
    pub speed: f64,
}

#[derive(Deserialize, Clone, Debug)]
pub struct TextOverlay {
    pub text: String,
    /// tl tc tr ml c mr bl bc br
    pub pos: String,
    /// Font size in % of output height.
    pub size: f64,
    pub color: String,
    pub bg: bool,
    pub start: f64,
    pub end: Option<f64>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct ExportJob {
    pub source: String,
    pub output: String,
    pub clips: Vec<Clip>,
    pub crop: Option<Rect>,
    pub volume: f64,
    pub mute: bool,
    pub texts: Vec<TextOverlay>,
    /// mp4 | webm | gif | mp3
    pub format: String,
    /// 0 = original
    pub height: u32,
    /// 0 = original
    pub fps: u32,
    pub quality: u8,
    pub fast: bool,
    /// "auto" or encoder id
    pub encoder: String,
}

#[derive(Serialize, Clone)]
pub struct ExportProgress {
    pub fraction: f64,
    pub speed: f64,
    pub stage: String,
}

fn atempo_chain(speed: f64) -> String {
    let mut parts = Vec::new();
    let mut s = speed;
    while s > 2.0 {
        parts.push("atempo=2.0".to_string());
        s /= 2.0;
    }
    while s < 0.5 {
        parts.push("atempo=0.5".to_string());
        s /= 0.5;
    }
    if (s - 1.0).abs() > 1e-6 {
        parts.push(format!("atempo={s:.5}"));
    }
    if parts.is_empty() {
        "anull".into()
    } else {
        parts.join(",")
    }
}

fn hex_color(c: &str) -> String {
    let c = c.trim().trim_start_matches('#');
    if c.len() == 6 && c.chars().all(|ch| ch.is_ascii_hexdigit()) {
        format!("0x{c}")
    } else {
        "white".into()
    }
}

fn font_file() -> PathBuf {
    let win = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let fonts = Path::new(&win).join("Fonts");
    for f in ["segoeuib.ttf", "arialbd.ttf", "arial.ttf", "segoeui.ttf"] {
        let p = fonts.join(f);
        if p.exists() {
            return p;
        }
    }
    fonts.join("arial.ttf")
}

pub fn output_duration(job: &ExportJob) -> f64 {
    job.clips
        .iter()
        .map(|c| (c.end - c.start).max(0.0) / c.speed.clamp(0.25, 4.0))
        .sum()
}

/// Whether the job can be done by stream copy (no re-encode).
pub fn fast_eligible(job: &ExportJob) -> bool {
    let src_ext = Path::new(&job.source)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    job.format == "mp4"
        && matches!(src_ext.as_str(), "mp4" | "mov" | "mkv" | "m4v")
        && job.crop.is_none()
        && job.texts.is_empty()
        && job.height == 0
        && job.fps == 0
        && !job.mute
        && (job.volume - 1.0).abs() < 1e-3
        && job.clips.iter().all(|c| (c.speed - 1.0).abs() < 1e-3)
}

pub fn run(
    job: &ExportJob,
    has_audio: bool,
    src_w: u32,
    src_h: u32,
    available: &[encoders::EncoderInfo],
    work_dir: &Path,
    cancel: &AtomicBool,
    mut on: impl FnMut(ExportProgress),
) -> Result<(), String> {
    if job.clips.is_empty() {
        return Err("Nothing to export: the timeline is empty".into());
    }
    std::fs::create_dir_all(work_dir).map_err(|e| e.to_string())?;
    let total = output_duration(job);
    let out = PathBuf::from(&job.output);
    if out == PathBuf::from(&job.source) {
        return Err("Choose a different file name than the source".into());
    }

    if job.fast && fast_eligible(job) {
        let mut list = String::new();
        for c in &job.clips {
            list.push_str(&ffmpeg::concat_entry(Path::new(&job.source)));
            list.push_str(&format!("\ninpoint {:.3}\noutpoint {:.3}\n", c.start, c.end));
        }
        let lp = work_dir.join("fast.txt");
        std::fs::write(&lp, list).map_err(|e| e.to_string())?;
        let args: Vec<OsString> = vec![
            "-f".into(), "concat".into(), "-safe".into(), "0".into(), "-i".into(), lp.into_os_string(),
            "-map".into(), "0:v?".into(), "-map".into(), "0:a?".into(),
            "-c".into(), "copy".into(), "-avoid_negative_ts".into(), "make_zero".into(),
            "-movflags".into(), "+faststart".into(), out.as_os_str().to_owned(),
        ];
        return ffmpeg::run_progress(args, None, total, cancel, |p: Progress| {
            on(ExportProgress { fraction: p.fraction, speed: p.speed, stage: "Copying".into() })
        });
    }

    let audio_only = job.format == "mp3";
    let want_audio = has_audio && !job.mute && job.format != "gif";
    if audio_only && !want_audio {
        return Err("This video has no audio to export".into());
    }

    // ---- inputs: one per clip, with fast input seeking
    let mut args: Vec<OsString> = Vec::new();
    for c in &job.clips {
        args.extend([
            "-ss".into(), format!("{:.3}", c.start).into(),
            "-t".into(), format!("{:.3}", (c.end - c.start).max(0.05)).into(),
            "-i".into(), OsString::from(&job.source),
        ]);
    }

    // ---- filter graph
    let n = job.clips.len();
    let mut fc = String::new();
    for (i, c) in job.clips.iter().enumerate() {
        let sp = c.speed.clamp(0.25, 4.0);
        if !audio_only {
            fc.push_str(&format!("[{i}:v]setpts=(PTS-STARTPTS)/{sp:.5}[v{i}];"));
        }
        if want_audio {
            fc.push_str(&format!(
                "[{i}:a]aresample=async=1:first_pts=0,asetpts=PTS-STARTPTS,{}[a{i}];",
                atempo_chain(sp)
            ));
        }
    }
    let (vlab, alab) = if n == 1 {
        ("[v0]".to_string(), "[a0]".to_string())
    } else {
        let mut ins = String::new();
        for i in 0..n {
            if !audio_only {
                ins.push_str(&format!("[v{i}]"));
            }
            if want_audio {
                ins.push_str(&format!("[a{i}]"));
            }
        }
        let v = if audio_only { 0 } else { 1 };
        let a = if want_audio { 1 } else { 0 };
        let mut outs = String::new();
        if v == 1 {
            outs.push_str("[vc]");
        }
        if a == 1 {
            outs.push_str("[ac]");
        }
        fc.push_str(&format!("{ins}concat=n={n}:v={v}:a={a}{outs};"));
        ("[vc]".to_string(), "[ac]".to_string())
    };

    // video post-processing
    if !audio_only {
        let out_h: u32;
        let mut chain: Vec<String> = Vec::new();
        let (mut cw, mut ch) = (src_w as i32, src_h as i32);
        if let Some(r) = job.crop {
            let w = (r.w.min(src_w as i32 - r.x.max(0))) & !1;
            let h = (r.h.min(src_h as i32 - r.y.max(0))) & !1;
            if w >= 16 && h >= 16 {
                chain.push(format!("crop={w}:{h}:{}:{}", r.x.max(0), r.y.max(0)));
                cw = w;
                ch = h;
            }
        }
        let default_h = if job.format == "gif" { 480 } else { 0 };
        let want_h = if job.height > 0 { job.height } else { default_h };
        if want_h > 0 && (want_h as i32) < ch {
            let th = (want_h as i32) & !1;
            chain.push(format!("scale=-2:{th}:flags=bicubic,setsar=1"));
            out_h = th as u32;
        } else {
            if cw % 2 == 1 || ch % 2 == 1 {
                chain.push("scale=trunc(iw/2)*2:trunc(ih/2)*2,setsar=1".into());
            }
            out_h = ch as u32;
        }
        let fps = if job.fps > 0 {
            job.fps
        } else if job.format == "gif" {
            12
        } else {
            0
        };
        if fps > 0 {
            chain.push(format!("fps={fps}"));
        }
        // text overlays use relative files in the work dir -> no escaping issues
        let font = ffmpeg::filter_path(&font_file());
        for (i, t) in job.texts.iter().enumerate() {
            if t.text.trim().is_empty() {
                continue;
            }
            let name = format!("text{i}.txt");
            std::fs::write(work_dir.join(&name), t.text.as_bytes()).map_err(|e| e.to_string())?;
            let size = ((out_h as f64) * t.size.clamp(1.0, 30.0) / 100.0).round().max(8.0);
            // drawtext's box grows outward from the text; the preview pads
            // inward, so push the text in by the border to match it.
            let border = if t.bg { (size * 0.35).round() } else { 0.0 };
            let m = ((out_h as f64) * 0.04).round() + border;
            let x = match t.pos.as_str() {
                "tl" | "ml" | "bl" => format!("{m}"),
                "tr" | "mr" | "br" => format!("w-text_w-{m}"),
                _ => "(w-text_w)/2".into(),
            };
            let y = match t.pos.as_str() {
                "tl" | "tc" | "tr" => format!("{m}"),
                "bl" | "bc" | "br" => format!("h-text_h-{m}"),
                _ => "(h-text_h)/2".into(),
            };
            let mut dt = format!(
                "drawtext=fontfile={font}:textfile={name}:expansion=none:fontsize={size}:fontcolor={}:x={x}:y={y}",
                hex_color(&t.color)
            );
            if t.bg {
                dt.push_str(&format!(":box=1:boxcolor=black@0.55:boxborderw={border}"));
            } else {
                dt.push_str(":shadowcolor=black@0.6:shadowx=2:shadowy=2");
            }
            let end = t.end.unwrap_or(f64::INFINITY);
            if t.start > 0.0 || end.is_finite() {
                let e = if end.is_finite() { end } else { 1e9 };
                dt.push_str(&format!(":enable='between(t,{:.3},{:.3})'", t.start.max(0.0), e));
            }
            chain.push(dt);
        }
        if job.format != "gif" {
            let pf = if job.format == "mp4" {
                encoders::pix_fmt(&encoders::choose(&job.encoder, available))
            } else {
                "yuv420p"
            };
            chain.push(format!("format={pf}"));
        }
        if chain.is_empty() {
            chain.push("null".into());
        }
        fc.push_str(&format!("{vlab}{}[vout];", chain.join(",")));
    }
    if want_audio {
        let vol = job.volume.clamp(0.0, 4.0);
        fc.push_str(&format!("{alab}volume={vol:.3}[aout];"));
    }
    let fc = fc.trim_end_matches(';').to_string();

    let fps_hint = if job.fps > 0 { job.fps } else { 30 };
    let stage = |s: &str| s.to_string();

    match job.format.as_str() {
        "gif" => {
            // pass 1: palette
            let palette = work_dir.join("palette.png");
            let mut a1 = args.clone();
            a1.extend([
                "-filter_complex".into(),
                format!("{fc};[vout]palettegen=max_colors=128:stats_mode=diff[p]").into(),
                "-map".into(), "[p]".into(), "-frames:v".into(), "1".into(), "-update".into(), "1".into(),
                palette.as_os_str().to_owned(),
            ]);
            ffmpeg::run_progress(a1, Some(work_dir), total, cancel, |p| {
                on(ExportProgress { fraction: p.fraction * 0.4, speed: p.speed, stage: stage("Analyzing colors") })
            })?;
            let mut a2 = args;
            let pal_idx = n;
            a2.extend(["-i".into(), palette.as_os_str().to_owned()]);
            a2.extend([
                "-filter_complex".into(),
                format!("{fc};[vout][{pal_idx}:v]paletteuse=dither=bayer:bayer_scale=4:diff_mode=rectangle[g]").into(),
                "-map".into(), "[g]".into(), "-loop".into(), "0".into(), out.as_os_str().to_owned(),
            ]);
            ffmpeg::run_progress(a2, Some(work_dir), total, cancel, |p| {
                on(ExportProgress { fraction: 0.4 + p.fraction * 0.6, speed: p.speed, stage: stage("Encoding GIF") })
            })
        }
        "mp3" => {
            args.extend([
                "-filter_complex".into(), fc.into(), "-map".into(), "[aout]".into(),
                "-c:a".into(), "libmp3lame".into(), "-q:a".into(), ["5", "2", "0"][job.quality.min(2) as usize].into(),
                out.as_os_str().to_owned(),
            ]);
            ffmpeg::run_progress(args, Some(work_dir), total, cancel, |p| {
                on(ExportProgress { fraction: p.fraction, speed: p.speed, stage: stage("Encoding audio") })
            })
        }
        "webm" => {
            args.extend(["-filter_complex".into(), fc.into(), "-map".into(), "[vout]".into()]);
            let crf = ["40", "33", "26"][job.quality.min(2) as usize];
            args.extend(
                ["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-row-mt", "1", "-crf", crf, "-b:v", "0"]
                    .map(OsString::from),
            );
            if want_audio {
                args.extend(["-map", "[aout]", "-c:a", "libopus", "-b:a", "128k"].map(OsString::from));
            }
            args.push(out.as_os_str().to_owned());
            ffmpeg::run_progress(args, Some(work_dir), total, cancel, |p| {
                on(ExportProgress { fraction: p.fraction, speed: p.speed, stage: stage("Encoding WebM") })
            })
        }
        _ => {
            let enc = encoders::choose(&job.encoder, available);
            let mut base = args.clone();
            base.extend(["-filter_complex".into(), fc.clone().into(), "-map".into(), "[vout]".into()]);
            let mut tail: Vec<OsString> = Vec::new();
            if want_audio {
                tail.extend(["-map", "[aout]", "-c:a", "aac", "-b:a", "192k"].map(OsString::from));
            }
            tail.extend(["-movflags", "+faststart"].map(OsString::from));
            tail.push(out.as_os_str().to_owned());

            let mut a = base.clone();
            a.extend(encoders::video_args(&enc, job.quality, fps_hint, false).into_iter().map(OsString::from));
            a.extend(tail.clone());
            let label = if encoders::is_hw(&enc) { "Encoding (GPU)" } else { "Encoding" };
            let r = ffmpeg::run_progress(a, Some(work_dir), total, cancel, |p| {
                on(ExportProgress { fraction: p.fraction, speed: p.speed, stage: stage(label) })
            });
            match r {
                Err(e) if encoders::is_hw(&enc) && e != "Cancelled" => {
                    // Hardware encoder refused (resolution limits, busy GPU...) -> CPU.
                    let fc_cpu = fc.replace("format=nv12[vout]", "format=yuv420p[vout]");
                    let mut a = args;
                    a.extend(["-filter_complex".into(), fc_cpu.into(), "-map".into(), "[vout]".into()]);
                    a.extend(encoders::video_args("libx264", job.quality, fps_hint, false).into_iter().map(OsString::from));
                    a.extend(tail);
                    ffmpeg::run_progress(a, Some(work_dir), total, cancel, |p| {
                        on(ExportProgress { fraction: p.fraction, speed: p.speed, stage: stage("Encoding (CPU)") })
                    })
                }
                other => other,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tempo() {
        assert_eq!(atempo_chain(1.0), "anull");
        assert_eq!(atempo_chain(4.0), "atempo=2.0,atempo=2.00000");
        assert_eq!(atempo_chain(0.25), "atempo=0.5,atempo=0.50000");
    }
}
