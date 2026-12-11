//! Hardware encoder detection and per-encoder argument presets.
//!
//! On low-end PCs the biggest win is offloading H.264 encoding to the GPU's
//! fixed-function encoder (NVENC / Quick Sync / AMF). We probe each one with a
//! tiny test encode once at startup (in the background) and fall back to x264
//! `ultrafast`, which is the cheapest software path.

use crate::ffmpeg;
use serde::Serialize;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[derive(Serialize, Clone, Debug)]
pub struct EncoderInfo {
    pub id: String,
    pub label: String,
    pub hardware: bool,
}

const HW: &[(&str, &str)] = &[
    ("h264_nvenc", "NVIDIA NVENC"),
    ("h264_qsv", "Intel Quick Sync"),
    ("h264_amf", "AMD AMF"),
];

fn test_encoder(id: &str) -> bool {
    let child = ffmpeg::base(ffmpeg::PRIORITY_NORMAL)
        .args([
            "-nostdin", "-v", "error", "-f", "lavfi", "-i",
            "color=c=black:s=640x360:r=30", "-frames:v", "5", "-vf", "format=nv12", "-c:v", id,
            "-f", "null", "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return false };
    crate::ffmpeg::adopt(&child);
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.success(),
            Ok(None) if start.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(40))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

pub fn probe_all() -> Vec<EncoderInfo> {
    let mut out: Vec<EncoderInfo> = HW
        .iter()
        .filter(|(id, _)| test_encoder(id))
        .map(|(id, label)| EncoderInfo {
            id: id.to_string(),
            label: label.to_string(),
            hardware: true,
        })
        .collect();
    out.push(EncoderInfo {
        id: "libx264".into(),
        label: "CPU (x264)".into(),
        hardware: false,
    });
    out
}

/// Picks the encoder for a preference ("auto" or an explicit id).
pub fn choose(pref: &str, available: &[EncoderInfo]) -> String {
    if pref != "auto" && available.iter().any(|e| e.id == pref) {
        return pref.to_string();
    }
    available
        .iter()
        .find(|e| e.hardware)
        .map(|e| e.id.clone())
        .unwrap_or_else(|| "libx264".into())
}

pub fn is_hw(enc: &str) -> bool {
    enc != "libx264"
}

/// Pixel format the filter graph should hand to the encoder.
pub fn pix_fmt(enc: &str) -> &'static str {
    if is_hw(enc) {
        "nv12"
    } else {
        "yuv420p"
    }
}

/// quality: 0 = small file, 1 = balanced, 2 = high quality.
/// realtime: true for live capture (latency/CPU first), false for export.
pub fn video_args(enc: &str, quality: u8, fps: u32, realtime: bool) -> Vec<String> {
    let q = quality.min(2) as usize;
    let gop = (fps.max(1) * 2).to_string();
    let mut a: Vec<String> = vec!["-c:v".into(), enc.into()];
    let push = |a: &mut Vec<String>, items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));
    match enc {
        "h264_nvenc" => {
            let cq = ["32", "26", "21"][q];
            if realtime {
                push(&mut a, &["-preset", "p2", "-tune", "ll", "-rc", "vbr", "-cq", cq, "-b:v", "0", "-bf", "0"]);
            } else {
                push(&mut a, &["-preset", "p5", "-tune", "hq", "-rc", "vbr", "-cq", cq, "-b:v", "0"]);
            }
        }
        "h264_qsv" => {
            let gq = ["30", "25", "21"][q];
            let preset = if realtime { "veryfast" } else { "medium" };
            push(&mut a, &["-preset", preset, "-global_quality", gq]);
        }
        "h264_amf" => {
            let qp = ["30", "25", "21"][q];
            if realtime {
                push(&mut a, &["-usage", "lowlatency", "-quality", "speed"]);
            } else {
                push(&mut a, &["-usage", "transcoding", "-quality", "balanced"]);
            }
            push(&mut a, &["-rc", "cqp", "-qp_i", qp, "-qp_p", qp, "-qp_b", qp]);
        }
        _ => {
            if realtime {
                let preset = ["ultrafast", "ultrafast", "superfast"][q];
                let crf = ["30", "25", "21"][q];
                push(&mut a, &["-preset", preset, "-tune", "zerolatency", "-crf", crf]);
            } else {
                let preset = ["veryfast", "veryfast", "faster"][q];
                let crf = ["28", "23", "19"][q];
                push(&mut a, &["-preset", preset, "-crf", crf]);
            }
        }
    }
    push(&mut a, &["-g", &gop]);
    a
}
