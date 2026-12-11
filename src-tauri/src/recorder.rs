//! Recording state machine.
//!
//! idle -> countdown -> recording <-> paused -> finalizing -> idle
//!
//! * Video: one FFmpeg process per segment (pause = end segment, resume = new
//!   segment). Capture uses DXGI Desktop Duplication (`ddagrab`, GPU) with an
//!   automatic fallback to GDI (`gdigrab`) and from hardware to x264 encoding.
//! * Segments are written as Matroska, which stays playable even if the app or
//!   the PC crashes; a `session.json` lets us recover them on next launch.
//! * Audio: native WASAPI threads write WAV; the start offset between audio and
//!   video is measured and corrected when muxing.
//! * Stop: segments are muxed with the audio (video stream copied, never
//!   re-encoded) and concatenated into a fast-start MP4.

use crate::audio::{AudioCapture, AudioSource};
use crate::encoders::{self, EncoderInfo};
use crate::ffmpeg;
use crate::platform::{self, DisplayInfo, Rect};
use crate::settings::Settings;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Backend {
    Dda,
    Gdi,
}

impl Backend {
    fn label(self) -> &'static str {
        match self {
            Backend::Dda => "Desktop Duplication (GPU)",
            Backend::Gdi => "GDI (compatibility)",
        }
    }
}

#[derive(Clone, Debug)]
struct Plan {
    display: DisplayInfo,
    rect: Rect,
    out_w: u32,
    out_h: u32,
    fps: u32,
    quality: u8,
    cursor: bool,
    encoder: String,
    backend: Backend,
    system_audio: bool,
    mic: bool,
    mic_device: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct SegmentRec {
    video: PathBuf,
    sys: Option<PathBuf>,
    mic: Option<PathBuf>,
    sys_offset: f64,
    mic_offset: f64,
}

#[derive(Serialize, Deserialize)]
struct SessionFile {
    output_dir: PathBuf,
    segments: Vec<SegmentRec>,
}

struct Active {
    index: usize,
    child: Child,
    stdin: Option<ChildStdin>,
    stopping: Arc<AtomicBool>,
    sys: Option<AudioCapture>,
    mic: Option<AudioCapture>,
    reader: Option<JoinHandle<()>>,
}

struct Session {
    dir: PathBuf,
    output_dir: PathBuf,
    plan: Plan,
    segments: Vec<SegmentRec>,
    active: Option<Active>,
    restarts: u32,
}

#[derive(Serialize, Clone, Default, Debug)]
pub struct RecState {
    pub status: String,
    pub countdown: u32,
    pub elapsed_ms: u64,
    pub since_ms: Option<u64>,
    pub file: Option<String>,
    pub error: Option<String>,
    pub warning: Option<String>,
    pub encoder: Option<String>,
    pub backend: Option<String>,
    pub width: u32,
    pub height: u32,
}

#[derive(Serialize, Clone)]
struct RecStats {
    fps: f64,
    drop: u64,
    speed: f64,
}

struct Inner {
    state: RecState,
    session: Option<Session>,
    countdown_cancel: Option<Arc<AtomicBool>>,
}

pub struct Recorder {
    app: AppHandle,
    inner: Mutex<Inner>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn even(v: i32) -> i32 {
    v & !1
}

impl Recorder {
    pub fn new(app: AppHandle) -> Arc<Recorder> {
        Arc::new(Recorder {
            app,
            inner: Mutex::new(Inner {
                state: RecState {
                    status: "idle".into(),
                    ..Default::default()
                },
                session: None,
                countdown_cancel: None,
            }),
        })
    }

    pub fn state(&self) -> RecState {
        self.inner.lock().unwrap().state.clone()
    }

    pub fn is_busy(&self) -> bool {
        let s = &self.inner.lock().unwrap().state.status;
        s != "idle" && s != "error"
    }

    fn emit(&self, st: &RecState) {
        let _ = self.app.emit("rec-state", st.clone());
        crate::on_rec_state(&self.app, st);
    }

    fn set_state(&self, inner: &mut Inner, st: RecState) {
        inner.state = st;
        self.emit(&inner.state);
    }

    /// Starts the countdown and then the capture (non-blocking).
    pub fn begin(
        self: &Arc<Self>,
        settings: Settings,
        encs: Vec<EncoderInfo>,
        sessions_root: PathBuf,
    ) -> Result<(), String> {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut inner = self.inner.lock().unwrap();
            let s = inner.state.status.as_str();
            if s != "idle" && s != "error" {
                return Err("A recording is already in progress".into());
            }
            inner.countdown_cancel = Some(cancel.clone());
            let st = RecState {
                status: "countdown".into(),
                countdown: settings.countdown,
                ..Default::default()
            };
            self.set_state(&mut inner, st);
        }
        let me = self.clone();
        std::thread::spawn(move || {
            for n in (1..=settings.countdown).rev() {
                {
                    let mut inner = me.inner.lock().unwrap();
                    if cancel.load(Ordering::SeqCst) {
                        return;
                    }
                    let mut st = inner.state.clone();
                    st.countdown = n;
                    me.set_state(&mut inner, st);
                }
                for _ in 0..10 {
                    if cancel.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            if let Err(e) = me.start_session(&settings, &encs, &sessions_root, &cancel) {
                let mut inner = me.inner.lock().unwrap();
                inner.session = None;
                let st = RecState {
                    status: "error".into(),
                    error: Some(e),
                    ..Default::default()
                };
                me.set_state(&mut inner, st);
            }
        });
        Ok(())
    }

    fn start_session(
        self: &Arc<Self>,
        settings: &Settings,
        encs: &[EncoderInfo],
        root: &Path,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(), String> {
        let plan = resolve_plan(settings, encs)?;
        let output_dir = PathBuf::from(&settings.output_dir);
        std::fs::create_dir_all(&output_dir)
            .map_err(|e| format!("Cannot create output folder: {e}"))?;
        let dir = root.join(format!("rec-{}", now_ms()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let mut session = Session {
            dir,
            output_dir,
            plan,
            segments: Vec::new(),
            active: None,
            restarts: 0,
        };
        let mut inner = self.inner.lock().unwrap();
        if cancel.load(Ordering::SeqCst) {
            let _ = std::fs::remove_dir_all(&session.dir);
            return Ok(());
        }
        let (active, warning) = match self.start_segment(&mut session) {
            Ok(v) => v,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&session.dir);
                return Err(e);
            }
        };
        session.active = Some(active);
        write_session_file(&session);
        let st = RecState {
            status: "recording".into(),
            since_ms: Some(now_ms()),
            warning,
            encoder: Some(session.plan.encoder.clone()),
            backend: Some(session.plan.backend.label().into()),
            width: session.plan.out_w,
            height: session.plan.out_h,
            ..Default::default()
        };
        inner.session = Some(session);
        inner.countdown_cancel = None;
        self.set_state(&mut inner, st);
        Ok(())
    }

    /// Starts audio + one FFmpeg capture process. Tries GPU capture / hardware
    /// encoding first and falls back automatically.
    fn start_segment(
        self: &Arc<Self>,
        session: &mut Session,
    ) -> Result<(Active, Option<String>), String> {
        let k = session.segments.len();
        let dir = session.dir.clone();
        let video = dir.join(format!("seg_{k:03}.mkv"));
        let plan = session.plan.clone();
        let mut warnings: Vec<String> = Vec::new();

        let sys = if plan.system_audio {
            match AudioCapture::start(AudioSource::Loopback, dir.join(format!("sys_{k:03}.wav"))) {
                Ok(c) => Some(c),
                Err(e) => {
                    warnings.push(format!("System audio unavailable: {e}"));
                    None
                }
            }
        } else {
            None
        };
        let mic = if plan.mic {
            match AudioCapture::start(
                AudioSource::Mic(plan.mic_device.clone()),
                dir.join(format!("mic_{k:03}.wav")),
            ) {
                Ok(c) => Some(c),
                Err(e) => {
                    warnings.push(format!("Microphone unavailable: {e}"));
                    None
                }
            }
        } else {
            None
        };

        let mut attempts: Vec<(Backend, String)> = Vec::new();
        let mut add = |b: Backend, e: &str| {
            if !attempts.iter().any(|(ab, ae)| *ab == b && ae == e) {
                attempts.push((b, e.to_string()));
            }
        };
        add(plan.backend, &plan.encoder);
        add(Backend::Gdi, &plan.encoder);
        add(plan.backend, "libx264");
        add(Backend::Gdi, "libx264");

        let mut last_err = String::from("Could not start screen capture");
        for (backend, enc) in attempts {
            let args = capture_args(&plan, backend, &enc, &video);
            match self.spawn_capture(args, k) {
                Ok((child, stdin, stopping, reader, anchor)) => {
                    if backend != plan.backend || enc != plan.encoder {
                        session.plan.backend = backend;
                        session.plan.encoder = enc.clone();
                    }
                    let sys_offset = sys
                        .as_ref()
                        .map(|c| anchor.saturating_duration_since(c.started).as_secs_f64())
                        .unwrap_or(0.0);
                    let mic_offset = mic
                        .as_ref()
                        .map(|c| anchor.saturating_duration_since(c.started).as_secs_f64())
                        .unwrap_or(0.0);
                    session.segments.push(SegmentRec {
                        video: video.clone(),
                        sys: sys.as_ref().map(|c| c.path.clone()),
                        mic: mic.as_ref().map(|c| c.path.clone()),
                        sys_offset,
                        mic_offset,
                    });
                    let active = Active {
                        index: k,
                        child,
                        stdin,
                        stopping,
                        sys,
                        mic,
                        reader: Some(reader),
                    };
                    let w = if warnings.is_empty() {
                        None
                    } else {
                        Some(warnings.join(" · "))
                    };
                    return Ok((active, w));
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&video);
                    last_err = e;
                }
            }
        }
        if let Some(c) = sys {
            let _ = c.stop();
        }
        if let Some(c) = mic {
            let _ = c.stop();
        }
        Err(format!("Screen capture failed: {last_err}"))
    }

    #[allow(clippy::type_complexity)]
    fn spawn_capture(
        self: &Arc<Self>,
        args: Vec<OsString>,
        index: usize,
    ) -> Result<(Child, Option<ChildStdin>, Arc<AtomicBool>, JoinHandle<()>, Instant), String> {
        let mut child = ffmpeg::base(ffmpeg::PRIORITY_NORMAL)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Could not start FFmpeg: {e}"))?;
        ffmpeg::adopt(&child);
        let stdin = child.stdin.take();
        let stderr = child.stderr.take().unwrap();
        let stopping = Arc::new(AtomicBool::new(false));
        let armed = Arc::new(AtomicBool::new(false));
        let log: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));

        enum Ev {
            Anchor(Instant),
            Running,
        }
        let (tx, rx) = mpsc::channel::<Ev>();
        let me = self.clone();
        let (stopping2, armed2, log2) = (stopping.clone(), armed.clone(), log.clone());
        let reader = std::thread::Builder::new()
            .name("ffmpeg-capture".into())
            .spawn(move || {
                let mut anchored = false;
                let mut running = false;
                let mut last_emit = Instant::now() - Duration::from_secs(5);
                ffmpeg::for_each_line(stderr, |l| {
                    if !anchored && l.contains("Press [q]") {
                        anchored = true;
                        let _ = tx.send(Ev::Anchor(Instant::now()));
                    }
                    if l.starts_with("frame=") {
                        if !running {
                            running = true;
                            let _ = tx.send(Ev::Running);
                        }
                        if last_emit.elapsed() >= Duration::from_millis(1000) {
                            last_emit = Instant::now();
                            let _ = me.app.emit("rec-stats", parse_stats(l));
                        }
                    } else {
                        let mut q = log2.lock().unwrap();
                        if q.len() >= 30 {
                            q.pop_front();
                        }
                        q.push_back(l.to_string());
                    }
                });
                drop(tx);
                if armed2.load(Ordering::SeqCst) && !stopping2.load(Ordering::SeqCst) {
                    let msg = {
                        let q = log2.lock().unwrap();
                        q.iter().rev().take(3).cloned().collect::<Vec<_>>().join(" | ")
                    };
                    let me2 = me.clone();
                    std::thread::spawn(move || me2.on_segment_died(index, msg));
                }
            })
            .map_err(|e| e.to_string())?;

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut anchor: Option<Instant> = None;
        let fail = |mut child: Child, reader: JoinHandle<()>, why: String| -> String {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            let q = log.lock().unwrap();
            let detail: Vec<&String> = q
                .iter()
                .filter(|l| {
                    let l = l.to_lowercase();
                    l.contains("error") || l.contains("fail") || l.contains("invalid") || l.contains("not ")
                })
                .collect();
            let start = detail.len().saturating_sub(2);
            let d: Vec<&str> = detail[start..].iter().map(|s| s.as_str()).collect();
            if d.is_empty() { why } else { d.join(" | ") }
        };
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Ev::Anchor(t)) => anchor = Some(t),
                Ok(Ev::Running) => {
                    armed.store(true, Ordering::SeqCst);
                    let a = anchor.unwrap_or_else(|| Instant::now() - Duration::from_millis(400));
                    return Ok((child, stdin, stopping, reader, a));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(fail(child, reader, "FFmpeg exited".into()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(fail(child, reader, "FFmpeg did not start in time".into()));
                }
            }
        }
    }

    /// FFmpeg exited on its own (display mode change, GPU reset, secure desktop…).
    /// Close the segment and transparently start a new one.
    fn on_segment_died(self: &Arc<Self>, index: usize, msg: String) {
        let mut inner = self.inner.lock().unwrap();
        if inner.state.status != "recording" {
            return;
        }
        let Some(session) = inner.session.as_mut() else { return };
        match &session.active {
            Some(a) if a.index == index => {}
            _ => return,
        }
        let a = session.active.take().unwrap();
        stop_active(a);
        session.restarts += 1;
        eprintln!("capture segment {index} ended unexpectedly: {msg}");
        if session.restarts <= 5 {
            match self.start_segment(session) {
                Ok((active, _)) => {
                    session.active = Some(active);
                    write_session_file(session);
                    let mut st = inner.state.clone();
                    st.warning = Some("Capture was interrupted and resumed automatically".into());
                    self.set_state(&mut inner, st);
                    return;
                }
                Err(e) => eprintln!("restart failed: {e}"),
            }
        }
        drop(inner);
        let _ = self.stop();
    }

    pub fn pause(self: &Arc<Self>) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap();
        if inner.state.status != "recording" {
            return Ok(());
        }
        if let Some(session) = inner.session.as_mut() {
            if let Some(a) = session.active.take() {
                stop_active(a);
            }
        }
        let mut st = inner.state.clone();
        if let Some(since) = st.since_ms.take() {
            st.elapsed_ms += now_ms().saturating_sub(since);
        }
        st.status = "paused".into();
        self.set_state(&mut inner, st);
        Ok(())
    }

    pub fn resume(self: &Arc<Self>) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap();
        if inner.state.status != "paused" {
            return Ok(());
        }
        let session = inner.session.as_mut().ok_or("No active session")?;
        let (active, warning) = self.start_segment(session)?;
        session.active = Some(active);
        write_session_file(session);
        let mut st = inner.state.clone();
        st.status = "recording".into();
        st.since_ms = Some(now_ms());
        if warning.is_some() {
            st.warning = warning;
        }
        self.set_state(&mut inner, st);
        Ok(())
    }

    pub fn toggle_pause(self: &Arc<Self>) -> Result<(), String> {
        let status = self.state().status;
        match status.as_str() {
            "recording" => self.pause(),
            "paused" => self.resume(),
            _ => Ok(()),
        }
    }

    /// Stops and saves. Finalizing runs in the background.
    pub fn stop(self: &Arc<Self>) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap();
        match inner.state.status.as_str() {
            "countdown" => {
                if let Some(c) = inner.countdown_cancel.take() {
                    c.store(true, Ordering::SeqCst);
                }
                self.set_state(
                    &mut inner,
                    RecState {
                        status: "idle".into(),
                        ..Default::default()
                    },
                );
                Ok(())
            }
            "recording" | "paused" => {
                let mut session = inner.session.take().ok_or("No active session")?;
                if let Some(a) = session.active.take() {
                    stop_active(a);
                }
                let mut st = inner.state.clone();
                if let Some(since) = st.since_ms.take() {
                    st.elapsed_ms += now_ms().saturating_sub(since);
                }
                st.status = "finalizing".into();
                self.set_state(&mut inner, st);
                drop(inner);
                let me = self.clone();
                std::thread::spawn(move || {
                    let app = me.app.clone();
                    let result = finalize(&session, "Recording", |p| {
                        let _ = app.emit("rec-finalize", p);
                    });
                    let mut inner = me.inner.lock().unwrap();
                    let st = match result {
                        Ok(file) => {
                            let _ = std::fs::remove_dir_all(&session.dir);
                            RecState {
                                status: "idle".into(),
                                file: Some(file.to_string_lossy().into_owned()),
                                ..Default::default()
                            }
                        }
                        Err(e) => RecState {
                            status: "error".into(),
                            error: Some(format!(
                                "Saving failed: {e}. Raw segments kept in {}",
                                session.dir.display()
                            )),
                            ..Default::default()
                        },
                    };
                    me.set_state(&mut inner, st);
                });
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Stops and throws the recording away.
    pub fn discard(self: &Arc<Self>) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(c) = inner.countdown_cancel.take() {
            c.store(true, Ordering::SeqCst);
        }
        if let Some(mut session) = inner.session.take() {
            if let Some(a) = session.active.take() {
                stop_active(a);
            }
            let _ = std::fs::remove_dir_all(&session.dir);
        }
        self.set_state(
            &mut inner,
            RecState {
                status: "idle".into(),
                ..Default::default()
            },
        );
        Ok(())
    }

    pub fn toggle(self: &Arc<Self>, settings: Settings, encs: Vec<EncoderInfo>, root: PathBuf) {
        let status = self.state().status;
        let r = match status.as_str() {
            "idle" | "error" => self.begin(settings, encs, root),
            "countdown" | "recording" | "paused" => self.stop(),
            _ => Ok(()),
        };
        if let Err(e) = r {
            eprintln!("toggle failed: {e}");
        }
    }
}

fn parse_stats(l: &str) -> RecStats {
    // frame=  123 fps= 30 q=-0.0 size= 1024KiB time=00:00:04.10 bitrate=... dup=0 drop=0 speed=1.0x
    let mut s = RecStats {
        fps: 0.0,
        drop: 0,
        speed: 0.0,
    };
    let norm = l.replace("= ", "=").replace("=  ", "=");
    for tok in norm.split_whitespace() {
        if let Some(v) = tok.strip_prefix("fps=") {
            s.fps = v.parse().unwrap_or(0.0);
        } else if let Some(v) = tok.strip_prefix("drop=") {
            s.drop = v.parse().unwrap_or(0);
        } else if let Some(v) = tok.strip_prefix("speed=") {
            s.speed = v.trim_end_matches('x').parse().unwrap_or(0.0);
        }
    }
    s
}

fn stop_active(mut a: Active) {
    a.stopping.store(true, Ordering::SeqCst);
    if let Some(mut s) = a.stdin.take() {
        let _ = s.write_all(b"q");
        let _ = s.flush();
        drop(s);
    }
    let start = Instant::now();
    loop {
        match a.child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(30))
            }
            _ => {
                let _ = a.child.kill();
                let _ = a.child.wait();
                break;
            }
        }
    }
    if let Some(r) = a.reader.take() {
        let _ = r.join();
    }
    if let Some(c) = a.sys.take() {
        if let Err(e) = c.stop() {
            eprintln!("system audio: {e}");
        }
    }
    if let Some(c) = a.mic.take() {
        if let Err(e) = c.stop() {
            eprintln!("mic: {e}");
        }
    }
}

fn write_session_file(s: &Session) {
    let f = SessionFile {
        output_dir: s.output_dir.clone(),
        segments: s.segments.clone(),
    };
    if let Ok(json) = serde_json::to_vec_pretty(&f) {
        let _ = std::fs::write(s.dir.join("session.json"), json);
    }
}

fn resolve_plan(s: &Settings, encs: &[EncoderInfo]) -> Result<Plan, String> {
    let displays = platform::list_displays();
    if displays.is_empty() {
        return Err("No display found".into());
    }
    let by_id = |id: &str| {
        displays
            .iter()
            .find(|d| d.id == id)
            .or_else(|| displays.iter().find(|d| d.primary))
            .unwrap_or(&displays[0])
            .clone()
    };
    let (display, mut rect) = match s.source.kind.as_str() {
        "window" => {
            let hwnd = s.source.window.ok_or("Choose a window to record")?;
            let (r, mon) = platform::prepare_window(hwnd)?;
            let d = displays
                .iter()
                .find(|d| d.hmonitor == mon)
                .unwrap_or(&displays[0])
                .clone();
            let x0 = r.x.max(d.x);
            let y0 = r.y.max(d.y);
            let x1 = (r.x + r.w).min(d.x + d.width);
            let y1 = (r.y + r.h).min(d.y + d.height);
            if x1 - x0 < 16 || y1 - y0 < 16 {
                return Err("The selected window is not visible on screen".into());
            }
            let rect = Rect {
                x: x0 - d.x,
                y: y0 - d.y,
                w: x1 - x0,
                h: y1 - y0,
            };
            (d, rect)
        }
        "region" => {
            let d = by_id(&s.source.display);
            let r = s.source.region.ok_or("Select an area to record first")?;
            let x = r.x.clamp(0, d.width - 16);
            let y = r.y.clamp(0, d.height - 16);
            let w = r.w.min(d.width - x);
            let h = r.h.min(d.height - y);
            if w < 16 || h < 16 {
                return Err("The selected area is too small".into());
            }
            (d, Rect { x, y, w, h })
        }
        _ => {
            let d = by_id(&s.source.display);
            let r = Rect {
                x: 0,
                y: 0,
                w: d.width,
                h: d.height,
            };
            (d, r)
        }
    };
    rect.w = even(rect.w);
    rect.h = even(rect.h);
    let max_h = s.effective_max_height() as i32;
    let (out_w, out_h) = if max_h > 0 && rect.h > max_h {
        let oh = even(max_h);
        let ow = even(((rect.w as f64) * (oh as f64) / (rect.h as f64)).round() as i32);
        (ow.max(2) as u32, oh as u32)
    } else {
        (rect.w as u32, rect.h as u32)
    };
    Ok(Plan {
        display,
        rect,
        out_w,
        out_h,
        fps: s.effective_fps(),
        quality: s.quality,
        cursor: s.cursor,
        encoder: encoders::choose(&s.encoder, encs),
        backend: Backend::Dda,
        system_audio: s.system_audio,
        mic: s.mic,
        mic_device: s.mic_device.clone(),
    })
}

fn capture_args(plan: &Plan, backend: Backend, enc: &str, out: &Path) -> Vec<OsString> {
    let mut a: Vec<String> = Vec::new();
    let r = plan.rect;
    let d = &plan.display;
    let scaled = plan.out_w != r.w as u32 || plan.out_h != r.h as u32;
    let scale = if scaled {
        format!("scale={}:{}:flags=bilinear,", plan.out_w, plan.out_h)
    } else {
        String::new()
    };
    let pf = encoders::pix_fmt(enc);
    let full = r.x == 0 && r.y == 0 && r.w == even(d.width) && r.h == even(d.height) && d.width % 2 == 0 && d.height % 2 == 0;
    match backend {
        Backend::Dda => {
            a.extend([
                "-init_hw_device".into(),
                format!("d3d11va=dda:{}", d.adapter),
                "-filter_hw_device".into(),
                "dda".into(),
            ]);
            let mut src = format!(
                "ddagrab=output_idx={}:framerate={}:draw_mouse={}",
                d.output, plan.fps, plan.cursor as u8
            );
            if !full {
                src.push_str(&format!(
                    ":video_size={}x{}:offset_x={}:offset_y={}",
                    r.w, r.h, r.x, r.y
                ));
            }
            a.extend([
                "-filter_complex".into(),
                format!("{src},hwdownload,format=bgra,{scale}format={pf}[v]"),
                "-map".into(),
                "[v]".into(),
            ]);
        }
        Backend::Gdi => {
            a.extend([
                "-thread_queue_size".into(),
                "512".into(),
                "-f".into(),
                "gdigrab".into(),
                "-framerate".into(),
                plan.fps.to_string(),
                "-draw_mouse".into(),
                (plan.cursor as u8).to_string(),
                "-offset_x".into(),
                (d.x + r.x).to_string(),
                "-offset_y".into(),
                (d.y + r.y).to_string(),
                "-video_size".into(),
                format!("{}x{}", r.w, r.h),
                "-i".into(),
                "desktop".into(),
                "-vf".into(),
                format!("{scale}format={pf}"),
            ]);
        }
    }
    a.extend(encoders::video_args(enc, plan.quality, plan.fps, true));
    a.extend(["-f".into(), "matroska".into()]);
    let mut v: Vec<OsString> = a.into_iter().map(OsString::from).collect();
    v.push("-y".into());
    v.push(out.as_os_str().to_owned());
    v
}

fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let base = dir.join(format!("{stem}.{ext}"));
    if !base.exists() {
        return base;
    }
    for i in 2..1000 {
        let p = dir.join(format!("{stem} ({i}).{ext}"));
        if !p.exists() {
            return p;
        }
    }
    base
}

fn file_ok(p: &Option<PathBuf>, min: u64) -> Option<&PathBuf> {
    p.as_ref()
        .filter(|p| std::fs::metadata(p).map(|m| m.len() > min).unwrap_or(false))
}

/// Muxes one segment's video (stream copy) with its audio tracks.
fn mux_segment(
    s: &SegmentRec,
    out: &Path,
    mp4: bool,
    on: &mut dyn FnMut(f64),
) -> Result<(), String> {
    let mut audio: Vec<(&PathBuf, f64)> = Vec::new();
    if let Some(p) = file_ok(&s.sys, 4096) {
        audio.push((p, s.sys_offset));
    }
    if let Some(p) = file_ok(&s.mic, 4096) {
        audio.push((p, s.mic_offset));
    }
    let vdur = ffmpeg::probe(&s.video).map(|i| i.duration).unwrap_or(0.0);
    let mut args: Vec<OsString> = vec!["-i".into(), s.video.as_os_str().to_owned()];
    if audio.is_empty() {
        args.extend(["-map".into(), "0:v".into(), "-c".into(), "copy".into()]);
    } else {
        let mut fc = String::new();
        for (j, (p, off)) in audio.iter().enumerate() {
            args.extend(["-ignore_length".into(), "1".into(), "-i".into(), p.as_os_str().to_owned()]);
            if *off >= 0.0 {
                fc.push_str(&format!("[{}:a]atrim=start={:.3},asetpts=PTS-STARTPTS[a{}];", j + 1, off, j));
            } else {
                fc.push_str(&format!("[{}:a]adelay={}:all=1[a{}];", j + 1, (-off * 1000.0) as i64, j));
            }
        }
        if audio.len() == 2 {
            fc.push_str("[a0][a1]amix=inputs=2:duration=longest:normalize=0");
        } else {
            fc.push_str("[a0]anull");
        }
        fc.push_str(",aresample=48000");
        if vdur > 0.0 {
            fc.push_str(&format!(",apad=whole_dur={vdur:.3},atrim=end={vdur:.3}"));
        }
        fc.push_str("[aout]");
        args.extend([
            "-filter_complex".into(),
            fc.into(),
            "-map".into(),
            "0:v".into(),
            "-map".into(),
            "[aout]".into(),
            "-c:v".into(),
            "copy".into(),
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            "160k".into(),
        ]);
        if vdur <= 0.0 {
            args.push("-shortest".into());
        }
    }
    if mp4 {
        args.extend(["-movflags".into(), "+faststart".into()]);
    }
    args.push(out.as_os_str().to_owned());
    let cancel = AtomicBool::new(false);
    ffmpeg::run_progress(args, None, vdur, &cancel, |p| on(p.fraction))
}

fn finalize(session: &Session, prefix: &str, emit: impl Fn(f64)) -> Result<PathBuf, String> {
    finalize_segments(&session.dir, &session.output_dir, &session.segments, prefix, emit)
}

fn finalize_segments(
    dir: &Path,
    output_dir: &Path,
    segments: &[SegmentRec],
    prefix: &str,
    emit: impl Fn(f64),
) -> Result<PathBuf, String> {
    let segs: Vec<&SegmentRec> = segments
        .iter()
        .filter(|s| std::fs::metadata(&s.video).map(|m| m.len() > 2048).unwrap_or(false))
        .collect();
    if segs.is_empty() {
        return Err("Nothing was recorded".into());
    }
    std::fs::create_dir_all(output_dir).map_err(|e| e.to_string())?;
    let out = unique_path(output_dir, &format!("{prefix} {}", platform::local_stamp()), "mp4");
    let n = segs.len() as f64;
    if segs.len() == 1 {
        mux_segment(segs[0], &out, true, &mut |f| emit(f))?;
    } else {
        let mut list = String::new();
        for (i, s) in segs.iter().enumerate() {
            let part = dir.join(format!("part_{i:03}.mkv"));
            mux_segment(s, &part, false, &mut |f| emit((i as f64 + f) / (n + 1.0)))?;
            list.push_str(&ffmpeg::concat_entry(&part));
            list.push('\n');
        }
        let list_path = dir.join("concat.txt");
        std::fs::write(&list_path, list).map_err(|e| e.to_string())?;
        let args: Vec<OsString> = vec![
            "-f".into(),
            "concat".into(),
            "-safe".into(),
            "0".into(),
            "-i".into(),
            list_path.into_os_string(),
            "-c".into(),
            "copy".into(),
            "-movflags".into(),
            "+faststart".into(),
            out.as_os_str().to_owned(),
        ];
        let cancel = AtomicBool::new(false);
        if let Err(e) = ffmpeg::run_progress(args, None, 0.0, &cancel, |_| {}) {
            let _ = std::fs::remove_file(&out);
            return Err(e);
        }
    }
    emit(1.0);
    Ok(out)
}

/// Finalizes recordings left behind by a crash / power loss. Returns saved files.
pub fn recover_sessions(root: &Path) -> Vec<PathBuf> {
    let mut saved = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else { return saved };
    for entry in rd.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let parsed: Option<SessionFile> = std::fs::read_to_string(dir.join("session.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        match parsed {
            Some(sf) => match finalize_segments(&dir, &sf.output_dir, &sf.segments, "Recovered", |_| {}) {
                Ok(p) => {
                    saved.push(p);
                    if std::fs::remove_dir_all(&dir).is_err() {
                        // Something still holds a file; make sure this session is
                        // never recovered twice. The leftover folder is swept on a
                        // later launch (no session.json -> removed).
                        let _ = std::fs::remove_file(dir.join("session.json"));
                    }
                }
                Err(e) => {
                    eprintln!("recovery of {} failed: {e}", dir.display());
                    if e == "Nothing was recorded" {
                        let _ = std::fs::remove_dir_all(&dir);
                    }
                }
            },
            None => {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }
    saved
}
