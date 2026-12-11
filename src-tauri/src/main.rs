// Prevents an extra console window on Windows in release.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod encoders;
mod export;
mod ffmpeg;
mod media;
mod platform;
mod recorder;
mod settings;

use encoders::EncoderInfo;
use recorder::{RecState, Recorder};
use serde::Serialize;
use settings::Settings;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, State, WebviewUrl,
    WebviewWindowBuilder,
};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

pub struct AppState {
    settings: Mutex<Settings>,
    encoders: Mutex<Option<Vec<EncoderInfo>>>,
    recorder: Arc<Recorder>,
    export_cancel: Mutex<Option<Arc<AtomicBool>>>,
    selector_display: Mutex<Option<platform::DisplayInfo>>,
    config_dir: PathBuf,
    cache_dir: PathBuf,
    sessions_dir: PathBuf,
    work_dir: PathBuf,
}

impl AppState {
    fn encoders(&self) -> Vec<EncoderInfo> {
        self.encoders.lock().unwrap().clone().unwrap_or_else(|| {
            vec![EncoderInfo {
                id: "libx264".into(),
                label: "CPU (x264)".into(),
                hardware: false,
            }]
        })
    }
}

type Res<T> = Result<T, String>;

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Res<T> + Send + 'static) -> Res<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}

// ------------------------------------------------------------------ windows

/// Called by the recorder on every state change: manages the floating bar and
/// the main window.
///
/// Window work is done on one dedicated worker thread, in order. Building a
/// WebView on the main thread (event-loop callbacks, sync commands) deadlocks
/// on Windows, so it must never happen there.
pub fn on_rec_state(app: &AppHandle, st: &RecState) {
    static TX: std::sync::OnceLock<Mutex<std::sync::mpsc::Sender<String>>> = std::sync::OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let app = app.clone();
        std::thread::Builder::new()
            .name("window-worker".into())
            .spawn(move || {
                for status in rx {
                    match status.as_str() {
                        "countdown" | "recording" | "paused" | "finalizing" => show_bar(&app),
                        _ => {
                            if let Some(w) = app.get_webview_window("bar") {
                                let _ = w.close();
                            }
                            show_main(&app);
                        }
                    }
                }
            })
            .expect("window worker");
        Mutex::new(tx)
    });
    let _ = tx.lock().unwrap().send(st.status.clone());
}

fn show_bar(app: &AppHandle) {
    if app.get_webview_window("bar").is_some() {
        return;
    }
    let hide = app.state::<AppState>().settings.lock().unwrap().hide_on_record;
    let Ok(w) = WebviewWindowBuilder::new(app, "bar", WebviewUrl::App("bar.html".into()))
        .title("LiteRec")
        .inner_size(330.0, 56.0)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .content_protected(true) // invisible to the screen capture itself
        .visible(false)
        .focused(false)
        .build()
    else {
        return;
    };
    if let Ok(Some(mon)) = w.primary_monitor() {
        let scale = mon.scale_factor();
        let bw = (330.0 * scale) as i32;
        let x = mon.position().x + (mon.size().width as i32 - bw) / 2;
        let y = mon.position().y + (16.0 * scale) as i32;
        let _ = w.set_position(PhysicalPosition::new(x, y));
    }
    let _ = w.show();
    if hide {
        if let Some(m) = app.get_webview_window("main") {
            let _ = m.hide();
        }
    }
}

// ------------------------------------------------------------------ commands

#[derive(Serialize)]
struct Bootstrap {
    settings: Settings,
    displays: Vec<platform::DisplayInfo>,
    mics: Vec<audio::AudioDevice>,
    encoders: Option<Vec<EncoderInfo>>,
    ffmpeg_version: Option<String>,
    cpu_cores: usize,
    rec: RecState,
    version: String,
    open_file: Option<String>,
    start_view: Option<String>,
}

/// First command-line argument that is an existing media file ("Open with…").
fn cli_file(args: &[String]) -> Option<String> {
    args.iter().skip(1).find(|a| {
        let p = Path::new(a.as_str());
        p.is_file()
            && p.extension()
                .map(|e| media::VIDEO_EXT.contains(&e.to_string_lossy().to_lowercase().as_str()))
                .unwrap_or(false)
    }).cloned()
}

#[tauri::command]
async fn bootstrap(app: AppHandle, state: State<'_, AppState>) -> Res<Bootstrap> {
    let settings = state.settings.lock().unwrap().clone();
    let encoders = state.encoders.lock().unwrap().clone();
    let rec = state.recorder.state();
    let version = app.package_info().version.to_string();
    let args: Vec<String> = std::env::args().collect();
    let open_file = cli_file(&args);
    if let Some(f) = &open_file {
        let _ = app.asset_protocol_scope().allow_file(f);
    }
    let start_view = args.iter().find_map(|a| a.strip_prefix("--view=").map(|v| v.to_string()));
    blocking(move || {
        Ok(Bootstrap {
            settings,
            displays: platform::list_displays(),
            mics: audio::list_mics(),
            encoders,
            ffmpeg_version: ffmpeg::version(),
            cpu_cores: platform::cpu_cores(),
            rec,
            version,
            open_file,
            start_view,
        })
    })
    .await
}

#[tauri::command]
async fn list_displays() -> Res<Vec<platform::DisplayInfo>> {
    blocking(|| Ok(platform::list_displays())).await
}

#[tauri::command]
async fn list_mics() -> Res<Vec<audio::AudioDevice>> {
    blocking(|| Ok(audio::list_mics())).await
}

#[tauri::command]
async fn list_windows() -> Res<Vec<platform::WindowInfo>> {
    blocking(|| Ok(platform::list_windows())).await
}

#[tauri::command]
fn save_settings(app: AppHandle, state: State<'_, AppState>, mut settings: Settings) -> Res<()> {
    settings.sanitize();
    let old_out = state.settings.lock().unwrap().output_dir.clone();
    if settings.output_dir.trim().is_empty() {
        settings.output_dir = old_out.clone(); // never lose the folder to a blank value
    }
    if settings.output_dir != old_out {
        let _ = std::fs::create_dir_all(&settings.output_dir);
        let _ = app
            .asset_protocol_scope()
            .allow_directory(&settings.output_dir, true);
    }
    settings.save(&state.config_dir)?;
    *state.settings.lock().unwrap() = settings;
    Ok(())
}

#[tauri::command]
async fn reprobe_encoders(app: AppHandle) -> Res<Vec<EncoderInfo>> {
    let list = blocking(|| Ok(encoders::probe_all())).await?;
    *app.state::<AppState>().encoders.lock().unwrap() = Some(list.clone());
    let _ = app.emit("encoders", list.clone());
    Ok(list)
}

#[tauri::command]
async fn pick_folder(app: AppHandle) -> Res<Option<String>> {
    blocking(move || {
        Ok(app
            .dialog()
            .file()
            .blocking_pick_folder()
            .and_then(|p| p.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned()))
    })
    .await
}

#[tauri::command]
async fn pick_video(app: AppHandle) -> Res<Option<String>> {
    blocking(move || {
        let picked = app
            .dialog()
            .file()
            .add_filter("Video", media::VIDEO_EXT)
            .blocking_pick_file()
            .and_then(|p| p.into_path().ok());
        if let Some(p) = &picked {
            let _ = app.asset_protocol_scope().allow_file(p);
        }
        Ok(picked.map(|p| p.to_string_lossy().into_owned()))
    })
    .await
}

#[tauri::command]
async fn pick_save(app: AppHandle, default_path: String, ext: String) -> Res<Option<String>> {
    blocking(move || {
        let p = Path::new(&default_path);
        let mut d = app.dialog().file().add_filter(ext.to_uppercase(), &[ext.as_str()]);
        if let Some(dir) = p.parent() {
            d = d.set_directory(dir);
        }
        if let Some(name) = p.file_name() {
            d = d.set_file_name(name.to_string_lossy());
        }
        Ok(d.blocking_save_file()
            .and_then(|p| p.into_path().ok())
            .map(|p| {
                let mut p = p;
                if p.extension().map(|e| e.to_string_lossy().to_lowercase()) != Some(ext.clone()) {
                    p.set_extension(&ext);
                }
                p.to_string_lossy().into_owned()
            }))
    })
    .await
}

#[tauri::command]
fn allow_path(app: AppHandle, path: String) -> Res<()> {
    app.asset_protocol_scope()
        .allow_file(&path)
        .map_err(|e| e.to_string())
}

// ---- recording

fn persist_source(state: &AppState, settings: &Settings) {
    let mut s = state.settings.lock().unwrap();
    *s = settings.clone();
    let _ = s.save(&state.config_dir);
}

#[tauri::command]
fn start_recording(state: State<'_, AppState>, settings: Settings) -> Res<()> {
    let mut settings = settings;
    settings.sanitize();
    if settings.output_dir.trim().is_empty() {
        settings.output_dir = state.settings.lock().unwrap().output_dir.clone();
    }
    persist_source(&state, &settings);
    state
        .recorder
        .begin(settings, state.encoders(), state.sessions_dir.clone())
}

#[tauri::command]
async fn pause_recording(state: State<'_, AppState>) -> Res<()> {
    let r = state.recorder.clone();
    blocking(move || r.pause()).await
}

#[tauri::command]
async fn resume_recording(state: State<'_, AppState>) -> Res<()> {
    let r = state.recorder.clone();
    blocking(move || r.resume()).await
}

#[tauri::command]
async fn stop_recording(state: State<'_, AppState>) -> Res<()> {
    let r = state.recorder.clone();
    blocking(move || r.stop()).await
}

#[tauri::command]
async fn discard_recording(state: State<'_, AppState>) -> Res<()> {
    let r = state.recorder.clone();
    blocking(move || r.discard()).await
}

#[tauri::command]
fn rec_state(state: State<'_, AppState>) -> RecState {
    state.recorder.state()
}

// ---- region selector

#[tauri::command]
async fn open_region_selector(app: AppHandle, state: State<'_, AppState>, display_id: String) -> Res<()> {
    let displays = platform::list_displays();
    let d = displays
        .iter()
        .find(|d| d.id == display_id)
        .or_else(|| displays.first())
        .cloned()
        .ok_or("No display found")?;
    *state.selector_display.lock().unwrap() = Some(d.clone());
    if let Some(w) = app.get_webview_window("selector") {
        let _ = w.close();
    }
    let w = WebviewWindowBuilder::new(&app, "selector", WebviewUrl::App("selector.html".into()))
        .title("Select area")
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .visible(false)
        .build()
        .map_err(|e| e.to_string())?;
    let _ = w.set_position(PhysicalPosition::new(d.x, d.y));
    let _ = w.set_size(PhysicalSize::new(d.width as u32, d.height as u32));
    if let Some(m) = app.get_webview_window("main") {
        let _ = m.hide();
    }
    let _ = w.show();
    let _ = w.set_focus();
    Ok(())
}

#[tauri::command]
fn region_done(app: AppHandle, state: State<'_, AppState>, rect: Option<platform::Rect>) -> Res<()> {
    let display = state.selector_display.lock().unwrap().take();
    if let Some(w) = app.get_webview_window("selector") {
        let _ = w.close();
    }
    #[derive(Serialize, Clone)]
    struct Sel {
        display: Option<String>,
        rect: Option<platform::Rect>,
    }
    let _ = app.emit_to(
        "main",
        "region-selected",
        Sel {
            display: display.map(|d| d.id),
            rect,
        },
    );
    if let Some(m) = app.get_webview_window("main") {
        let _ = m.show();
        let _ = m.set_focus();
    }
    Ok(())
}

// ---- library / media

#[tauri::command]
async fn library(state: State<'_, AppState>) -> Res<Vec<media::LibraryItem>> {
    let dir = PathBuf::from(&state.settings.lock().unwrap().output_dir);
    blocking(move || Ok(media::list(&dir))).await
}

#[tauri::command]
async fn media_info(path: String) -> Res<ffmpeg::MediaInfo> {
    blocking(move || ffmpeg::probe(Path::new(&path))).await
}

#[tauri::command]
async fn media_thumb(state: State<'_, AppState>, path: String, duration: f64) -> Res<String> {
    let cache = state.cache_dir.clone();
    blocking(move || {
        media::thumbnail(&cache, Path::new(&path), duration).map(|p| p.to_string_lossy().into_owned())
    })
    .await
}

#[tauri::command]
async fn media_filmstrip(state: State<'_, AppState>, path: String, duration: f64, count: u32) -> Res<String> {
    let cache = state.cache_dir.clone();
    blocking(move || {
        media::filmstrip(&cache, Path::new(&path), duration, count)
            .map(|p| p.to_string_lossy().into_owned())
    })
    .await
}

#[tauri::command]
async fn media_waveform(state: State<'_, AppState>, path: String) -> Res<String> {
    let cache = state.cache_dir.clone();
    blocking(move || media::waveform(&cache, Path::new(&path)).map(|p| p.to_string_lossy().into_owned())).await
}

#[tauri::command]
async fn clear_cache(state: State<'_, AppState>) -> Res<()> {
    let cache = state.cache_dir.clone();
    blocking(move || {
        media::clear_cache(&cache);
        Ok(())
    })
    .await
}

#[tauri::command]
fn reveal(path: String) -> Res<()> {
    use std::os::windows::process::CommandExt;
    let p = Path::new(&path);
    let mut c = std::process::Command::new("explorer.exe");
    if p.is_dir() {
        c.arg(p);
    } else {
        c.raw_arg(format!("/select,\"{}\"", path));
    }
    c.spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[tauri::command]
fn open_external(path: String) -> Res<()> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("cmd")
        .args(["/C", "start", ""])
        .arg(&path)
        .creation_flags(ffmpeg::CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn delete_file(path: String) -> Res<()> {
    blocking(move || platform::recycle(&path)).await
}

#[tauri::command]
fn rename_file(path: String, new_name: String) -> Res<String> {
    let name = new_name.trim();
    if name.is_empty() || name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
        return Err("Invalid file name".into());
    }
    let p = Path::new(&path);
    let ext = p.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    let mut target = p.with_file_name(name);
    if !ext.is_empty() && target.extension().is_none() {
        target.set_extension(&ext);
    }
    if target.exists() {
        return Err("A file with that name already exists".into());
    }
    std::fs::rename(p, &target).map_err(|e| e.to_string())?;
    Ok(target.to_string_lossy().into_owned())
}

// ---- export

#[tauri::command]
async fn export_start(app: AppHandle, state: State<'_, AppState>, job: export::ExportJob) -> Res<String> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut slot = state.export_cancel.lock().unwrap();
        if slot.is_some() {
            return Err("An export is already running".into());
        }
        *slot = Some(cancel.clone());
    }
    let encs = state.encoders();
    let work = state.work_dir.join(format!(
        "export-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    let app2 = app.clone();
    let result = blocking(move || {
        let info = ffmpeg::probe(Path::new(&job.source))?;
        let mut last = std::time::Instant::now() - std::time::Duration::from_secs(1);
        let r = export::run(
            &job,
            info.has_audio,
            info.width,
            info.height,
            &encs,
            &work,
            &cancel,
            |p| {
                if last.elapsed().as_millis() >= 150 || p.fraction >= 1.0 {
                    last = std::time::Instant::now();
                    let _ = app2.emit("export-progress", p);
                }
            },
        );
        let _ = std::fs::remove_dir_all(&work);
        if r.is_err() {
            let _ = std::fs::remove_file(&job.output);
        }
        r.map(|_| job.output.clone())
    })
    .await;
    *state.export_cancel.lock().unwrap() = None;
    if let Ok(out) = &result {
        let _ = app.asset_protocol_scope().allow_file(out);
    }
    result
}

#[tauri::command]
fn export_cancel(state: State<'_, AppState>) {
    if let Some(c) = state.export_cancel.lock().unwrap().as_ref() {
        c.store(true, Ordering::SeqCst);
    }
}

// ------------------------------------------------------------------ setup

fn show_main(app: &AppHandle) {
    if let Some(m) = app.get_webview_window("main") {
        let _ = m.show();
        let _ = m.unminimize();
        let _ = m.set_focus();
    }
}

fn hotkey_toggle(app: &AppHandle) {
    let state = app.state::<AppState>();
    let settings = state.settings.lock().unwrap().clone();
    let encs = state.encoders();
    let rec = state.recorder.clone();
    let root = state.sessions_dir.clone();
    std::thread::spawn(move || rec.toggle(settings, encs, root));
}

fn hotkey_pause(app: &AppHandle) {
    let rec = app.state::<AppState>().recorder.clone();
    std::thread::spawn(move || {
        let _ = rec.toggle_pause();
    });
}

/// Debug-only end-to-end test: record (with pause/resume), finalize, export.
#[cfg(debug_assertions)]
fn selftest(app: AppHandle) {
    use std::time::Duration;
    std::thread::spawn(move || {
        let log = |m: String| {
            println!("[selftest] {m}");
        };
        let state = app.state::<AppState>();
        for _ in 0..100 {
            if state.encoders.lock().unwrap().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        log(format!("encoders: {:?}", state.encoders()));
        log(format!("displays: {:?}", platform::list_displays()));
        log(format!("mics: {:?}", audio::list_mics()));
        log(format!("windows: {}", platform::list_windows().len()));
        let mut s = state.settings.lock().unwrap().clone();
        s.countdown = 1;
        s.system_audio = true;
        s.mic = std::env::var("LITEREC_SELFTEST_MIC").is_ok();
        if let Ok(kind) = std::env::var("LITEREC_SELFTEST_KIND") {
            s.source.kind = kind;
            s.source.region = Some(platform::Rect { x: 100, y: 100, w: 641, h: 481 });
        }
        let rec = state.recorder.clone();
        rec.begin(s, state.encoders(), state.sessions_dir.clone()).unwrap();
        std::thread::sleep(Duration::from_millis(4000));
        log(format!("state: {:?}", rec.state()));
        rec.pause().unwrap();
        std::thread::sleep(Duration::from_millis(1000));
        rec.resume().unwrap();
        std::thread::sleep(Duration::from_millis(3000));
        rec.stop().unwrap();
        let mut st = rec.state();
        for _ in 0..300 {
            st = rec.state();
            if st.status == "idle" || st.status == "error" {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        log(format!("final: {st:?}"));
        if let Some(file) = st.file {
            log(format!("probe: {:?}", ffmpeg::probe(Path::new(&file))));
            let out = format!("{file}.export.mp4");
            let job = export::ExportJob {
                source: file.clone(),
                output: out.clone(),
                clips: vec![
                    export::Clip { start: 0.5, end: 2.0, speed: 1.0 },
                    export::Clip { start: 3.0, end: 5.0, speed: 2.0 },
                ],
                crop: Some(platform::Rect { x: 10, y: 10, w: 501, h: 301 }),
                volume: 1.5,
                mute: false,
                texts: vec![export::TextOverlay {
                    text: "Self-test".into(),
                    pos: "tl".into(),
                    size: 8.0,
                    color: "#ffcc00".into(),
                    bg: true,
                    start: 0.0,
                    end: None,
                }],
                format: "mp4".into(),
                height: 240,
                fps: 0,
                quality: 1,
                fast: false,
                encoder: "auto".into(),
            };
            let info = ffmpeg::probe(Path::new(&file)).unwrap_or_default();
            let cancel = AtomicBool::new(false);
            let r = export::run(&job, info.has_audio, info.width, info.height, &state.encoders(),
                &state.work_dir.join("selftest"), &cancel, |_| {});
            log(format!("export: {r:?} -> {:?}", ffmpeg::probe(Path::new(&out))));
            let mut gif = job.clone();
            gif.format = "gif".into();
            gif.output = format!("{file}.export.gif");
            gif.height = 0;
            let r = export::run(&gif, info.has_audio, info.width, info.height, &state.encoders(),
                &state.work_dir.join("selftest-gif"), &cancel, |_| {});
            log(format!("gif: {r:?}"));
            let mut fast = job.clone();
            fast.crop = None; fast.texts.clear(); fast.height = 0; fast.volume = 1.0; fast.fast = true;
            for c in fast.clips.iter_mut() { c.speed = 1.0; }
            fast.output = format!("{file}.fast.mp4");
            let r = export::run(&fast, info.has_audio, info.width, info.height, &state.encoders(),
                &state.work_dir.join("selftest-fast"), &cancel, |_| {});
            log(format!("fast: {r:?} -> {:?}", ffmpeg::probe(Path::new(&fast.output)).map(|i| i.duration)));
            let mut mp3 = job.clone();
            mp3.format = "mp3".into();
            mp3.output = format!("{file}.export.mp3");
            let r = export::run(&mp3, info.has_audio, info.width, info.height, &state.encoders(),
                &state.work_dir.join("selftest-mp3"), &cancel, |_| {});
            log(format!("mp3: {r:?}"));
            let cache = state.cache_dir.clone();
            log(format!("thumb: {:?}", media::thumbnail(&cache, Path::new(&file), info.duration)));
            log(format!("strip: {:?}", media::filmstrip(&cache, Path::new(&file), info.duration, 20)));
            log(format!("wave: {:?}", media::waveform(&cache, Path::new(&file))));
        }
        log("done".into());
        app.exit(0);
    });
}

fn main() {
    let rec_key = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyR);
    let pause_key = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyP);

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            show_main(app);
            if let Some(f) = cli_file(&args) {
                let _ = app.asset_protocol_scope().allow_file(&f);
                let _ = app.emit_to("main", "open-file", f);
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(move |app, shortcut, event| {
                    if event.state() != ShortcutState::Pressed {
                        return;
                    }
                    if shortcut == &rec_key {
                        hotkey_toggle(app);
                    } else if shortcut == &pause_key {
                        hotkey_pause(app);
                    }
                })
                .build(),
        )
        .setup(move |app| {
            let handle = app.handle().clone();
            let config_dir = app.path().app_config_dir()?;
            let local = app.path().app_local_data_dir()?;
            let cache_dir = local.join("cache");
            let sessions_dir = local.join("sessions");
            let work_dir = local.join("work");
            for d in [&config_dir, &cache_dir, &sessions_dir, &work_dir] {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::remove_dir_all(&work_dir);
            let default_out = app
                .path()
                .video_dir()
                .unwrap_or_else(|_| local.clone())
                .join("LiteRec");
            let settings = Settings::load(&config_dir, default_out);
            let _ = std::fs::create_dir_all(&settings.output_dir);

            let scope = app.asset_protocol_scope();
            let _ = scope.allow_directory(&settings.output_dir, true);
            let _ = scope.allow_directory(&cache_dir, true);

            app.manage(AppState {
                settings: Mutex::new(settings),
                encoders: Mutex::new(None),
                recorder: Recorder::new(handle.clone()),
                export_cancel: Mutex::new(None),
                selector_display: Mutex::new(None),
                config_dir,
                cache_dir,
                sessions_dir: sessions_dir.clone(),
                work_dir,
            });

            // Background: hardware encoder detection + crash recovery.
            let h2 = handle.clone();
            std::thread::spawn(move || {
                let list = encoders::probe_all();
                *h2.state::<AppState>().encoders.lock().unwrap() = Some(list.clone());
                let _ = h2.emit("encoders", list);
                let saved = recorder::recover_sessions(&sessions_dir);
                if !saved.is_empty() {
                    let names: Vec<String> =
                        saved.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                    let _ = h2.emit("recovered", names);
                }
            });

            // Global hotkeys (ignore failures: another app may own them).
            let gs = app.global_shortcut();
            if let Err(e) = gs.register(rec_key) {
                eprintln!("hotkey Ctrl+Alt+R unavailable: {e}");
            }
            if let Err(e) = gs.register(pause_key) {
                eprintln!("hotkey Ctrl+Alt+P unavailable: {e}");
            }

            // Tray
            let open = MenuItem::with_id(app, "open", "Open LiteRec Studio", true, None::<&str>)?;
            let toggle = MenuItem::with_id(app, "toggle", "Start / Stop recording\tCtrl+Alt+R", true, None::<&str>)?;
            let pause = MenuItem::with_id(app, "pause", "Pause / Resume\tCtrl+Alt+P", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &toggle, &pause, &quit])?;
            let mut tray = TrayIconBuilder::with_id("main")
                .tooltip("LiteRec Studio")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "open" => show_main(app),
                    "toggle" => hotkey_toggle(app),
                    "pause" => hotkey_pause(app),
                    "quit" => {
                        let rec = app.state::<AppState>().recorder.clone();
                        if rec.is_busy() {
                            let _ = rec.stop();
                            show_main(app);
                        } else {
                            app.exit(0);
                        }
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, e| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = e
                    {
                        show_main(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;

            #[cfg(debug_assertions)]
            if std::env::var("LITEREC_SELFTEST").is_ok() {
                selftest(handle.clone());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the main window while recording just hides it.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    let rec = window.app_handle().state::<AppState>().recorder.clone();
                    if rec.is_busy() {
                        api.prevent_close();
                        let _ = window.hide();
                    } else {
                        window.app_handle().exit(0);
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            bootstrap,
            list_displays,
            list_mics,
            list_windows,
            save_settings,
            reprobe_encoders,
            pick_folder,
            pick_video,
            pick_save,
            allow_path,
            start_recording,
            pause_recording,
            resume_recording,
            stop_recording,
            discard_recording,
            rec_state,
            open_region_selector,
            region_done,
            library,
            media_info,
            media_thumb,
            media_filmstrip,
            media_waveform,
            clear_cache,
            reveal,
            open_external,
            delete_file,
            rename_file,
            export_start,
            export_cancel,
        ])
        .run(tauri::generate_context!())
        .expect("error while running LiteRec Studio");
}
