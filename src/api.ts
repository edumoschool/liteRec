import { invoke, convertFileSrc } from "@tauri-apps/api/core";

export interface Rect { x: number; y: number; w: number; h: number }

export interface SourceSpec {
  kind: "display" | "region" | "window";
  display: string;
  region: Rect | null;
  window: number | null;
  window_title: string | null;
}

export interface Settings {
  output_dir: string;
  fps: number;
  quality: number;
  max_height: number;
  encoder: string;
  cursor: boolean;
  countdown: number;
  hide_on_record: boolean;
  system_audio: boolean;
  mic: boolean;
  mic_device: string | null;
  low_end: boolean;
  source: SourceSpec;
}

export interface DisplayInfo { id: string; name: string; gpu: string; adapter: number; output: number; x: number; y: number; width: number; height: number; primary: boolean }
export interface WindowInfo { hwnd: number; title: string }
export interface AudioDevice { id: string; name: string; default: boolean }
export interface EncoderInfo { id: string; label: string; hardware: boolean }

export interface RecState {
  status: "idle" | "countdown" | "recording" | "paused" | "finalizing" | "error";
  countdown: number;
  elapsed_ms: number;
  since_ms: number | null;
  file: string | null;
  error: string | null;
  warning: string | null;
  encoder: string | null;
  backend: string | null;
  width: number;
  height: number;
}

export interface Bootstrap {
  settings: Settings;
  displays: DisplayInfo[];
  mics: AudioDevice[];
  encoders: EncoderInfo[] | null;
  ffmpeg_version: string | null;
  cpu_cores: number;
  rec: RecState;
  version: string;
  open_file: string | null;
  start_view: string | null;
}

export interface MediaInfo { duration: number; width: number; height: number; fps: number; has_video: boolean; has_audio: boolean; vcodec: string; acodec: string; size: number }
export interface LibraryItem { path: string; name: string; size: number; modified: number }

export interface Clip { start: number; end: number; speed: number }
export interface TextOverlay { text: string; pos: string; size: number; color: string; bg: boolean; start: number; end: number | null }
export interface ExportJob {
  source: string; output: string; clips: Clip[]; crop: Rect | null; volume: number; mute: boolean;
  texts: TextOverlay[]; format: string; height: number; fps: number; quality: number; fast: boolean; encoder: string;
}
export interface ExportProgress { fraction: number; speed: number; stage: string }

export const api = {
  bootstrap: () => invoke<Bootstrap>("bootstrap"),
  listDisplays: () => invoke<DisplayInfo[]>("list_displays"),
  listMics: () => invoke<AudioDevice[]>("list_mics"),
  listWindows: () => invoke<WindowInfo[]>("list_windows"),
  saveSettings: (settings: Settings) => invoke<void>("save_settings", { settings }),
  reprobeEncoders: () => invoke<EncoderInfo[]>("reprobe_encoders"),
  pickFolder: () => invoke<string | null>("pick_folder"),
  pickVideo: () => invoke<string | null>("pick_video"),
  pickSave: (defaultPath: string, ext: string) => invoke<string | null>("pick_save", { defaultPath, ext }),
  allowPath: (path: string) => invoke<void>("allow_path", { path }),
  startRecording: (settings: Settings) => invoke<void>("start_recording", { settings }),
  pause: () => invoke<void>("pause_recording"),
  resume: () => invoke<void>("resume_recording"),
  stop: () => invoke<void>("stop_recording"),
  discard: () => invoke<void>("discard_recording"),
  recState: () => invoke<RecState>("rec_state"),
  openRegionSelector: (displayId: string) => invoke<void>("open_region_selector", { displayId }),
  regionDone: (rect: Rect | null) => invoke<void>("region_done", { rect }),
  library: () => invoke<LibraryItem[]>("library"),
  mediaInfo: (path: string) => invoke<MediaInfo>("media_info", { path }),
  mediaThumb: (path: string, duration: number) => invoke<string>("media_thumb", { path, duration }),
  mediaFilmstrip: (path: string, duration: number, count: number) => invoke<string>("media_filmstrip", { path, duration, count }),
  mediaWaveform: (path: string) => invoke<string>("media_waveform", { path }),
  clearCache: () => invoke<void>("clear_cache"),
  reveal: (path: string) => invoke<void>("reveal", { path }),
  openExternal: (path: string) => invoke<void>("open_external", { path }),
  deleteFile: (path: string) => invoke<void>("delete_file", { path }),
  renameFile: (path: string, newName: string) => invoke<string>("rename_file", { path, newName }),
  exportStart: (job: ExportJob) => invoke<string>("export_start", { job }),
  exportCancel: () => invoke<void>("export_cancel"),
};

export const fileUrl = (p: string) => convertFileSrc(p);

export function baseName(p: string): string {
  return p.split(/[\\/]/).pop() ?? p;
}
export function dirName(p: string): string {
  const i = Math.max(p.lastIndexOf("\\"), p.lastIndexOf("/"));
  return i >= 0 ? p.slice(0, i) : p;
}
export function stem(p: string): string {
  const b = baseName(p);
  const i = b.lastIndexOf(".");
  return i > 0 ? b.slice(0, i) : b;
}
