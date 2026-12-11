# LiteRec Studio

A lightweight screen recorder and video editor for Windows 10/11, built with Tauri 2, Rust and FFmpeg.
It is designed to run well on low-end PCs (dual/quad-core CPUs, integrated graphics).

Installer: `release/LiteRec Studio_1.0.0_x64-setup.exe` (per-user install, no admin needed).

## Features

**Recorder**
- Full screen (any monitor), a dragged area, or a single window
- System audio (WASAPI loopback) + microphone, mixed
- Pause / resume, countdown, global hotkeys (Ctrl+Alt+R start/stop, Ctrl+Alt+P pause)
- Floating control bar that is excluded from the recording itself
- 15–60 fps, resolution cap (1440p…480p), 3 quality levels, low-end mode (720p / 24 fps)
- GPU encoding (NVIDIA NVENC, Intel Quick Sync, AMD AMF) auto-detected; x264 ultrafast fallback
- Crash-safe: recordings are written as Matroska segments and recovered automatically after a crash or power loss
- Tray icon, single instance

**Editor** (non-destructive)
- Timeline with filmstrip + waveform, zoom, scrubbing
- Split, delete, trim (drag clip edges), per-clip speed 0.25×–4×
- Crop with aspect presets (16:9, 9:16, 1:1, 4:3)
- Text overlays (titles / captions / watermark) with position, size, colour, box, time range
- Volume / remove audio, undo/redo, keyboard shortcuts
- Export to MP4 (GPU or CPU), WebM (VP9), GIF (two-pass palette), MP3
- Fast export: lossless stream copy when only cuts are made

**Library**: thumbnails, play, show in folder, rename, delete to Recycle Bin, open any video.

## Architecture (why it is light)

```
 WebView2 UI (vanilla TS, ~80 KB)      Rust core (Tauri, ~4 MB exe)            FFmpeg sidecar
 ─────────────────────────────         ──────────────────────────────         ──────────────────────
 Record / Editor / Library views  ──►  recorder.rs  state machine      ──►    ddagrab (GPU capture)
 floating bar, area selector           audio.rs     WASAPI → WAV              → hwdownload → encoder
 <video> preview (HW decode)           export.rs    filter-graph builder ──►  trim/speed/crop/text
                                       media.rs     cached thumbs/strips      thumbnails, waveforms
                                       platform.rs  DXGI displays, windows
```

- Frames never cross IPC or touch the UI: capture + encode happen entirely in the FFmpeg process.
- DXGI Desktop Duplication (`ddagrab`) is used for capture, with automatic fallback to GDI (`gdigrab`)
  and from GPU to CPU encoding, so it works on every machine.
- The editor keeps only an edit list; preview uses the WebView's hardware video decoder. Export opens each
  kept clip with fast input seeking, so removed parts of long recordings are never decoded.
- Export, thumbnails and finalising run at below-normal priority so the PC stays responsive.
- Filmstrips for long videos decode keyframes only.
- Idle CPU is zero: no polling and no animations except while recording.

## Build from source

Requirements: Rust (stable, MSVC), Node.js 20+, and an `ffmpeg.exe` (with `ddagrab`, e.g. a gyan.dev build).

```powershell
npm install
Copy-Item path\to\ffmpeg.exe src-tauri\binaries\ffmpeg-x86_64-pc-windows-msvc.exe
npx tauri build
```

The installer is written to `src-tauri/target/release/bundle/nsis/`.

Debug-only end-to-end test (records with pause/resume, then exports MP4/GIF/MP3/fast):

```powershell
cd src-tauri; cargo build; $env:LITEREC_SELFTEST=1; .\target\debug\literec.exe
```

## Licensing note

The bundled FFmpeg build is GPL v3. If you distribute this app, you must comply with the GPL
(provide the FFmpeg source or a link to it, and license the app compatibly). An LGPL FFmpeg build has no
libx264, so CPU-only machines would then need another software H.264 encoder (e.g. libopenh264) wired into
`encoders.rs`.
