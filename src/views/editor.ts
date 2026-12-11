// Non-destructive editor. The source file is never modified: we keep a tiny
// edit list (clips / crop / texts / volume) and preview it live with the
// WebView's hardware video decoder. Rendering happens only on export (FFmpeg).

import { listen } from "@tauri-apps/api/event";
import { api, baseName, dirName, fileUrl, stem, type ExportProgress, type MediaInfo, type Rect, type TextOverlay } from "../api";
import { emit, goto, on, store } from "../store";
import { $, errMsg, fmtBytes, fmtTime, h, icon, modal, select, seg, toast, toggle } from "../ui";

interface EClip { id: number; start: number; end: number; speed: number }
interface EText extends TextOverlay { id: number }
interface Project { clips: EClip[]; crop: Rect | null; texts: EText[]; volume: number; mute: boolean }

const PAD = 14;
const MIN_CLIP = 0.1;

let root: HTMLElement;
let src: string | null = null;
let info: MediaInfo | null = null;
let duration = 0;
let p: Project = { clips: [], crop: null, texts: [], volume: 1, mute: false };
let undoStack: string[] = [];
let redoStack: string[] = [];
let selected: number | null = null;
let cropMode = false;
let cropAspect = 0; // 0 = free
let zoom = 1;
let nextId = 1;
let playing = false;
let raf = 0;
let scale = 1;
let textKey = "";

// DOM refs
let video: HTMLVideoElement;
let stage: HTMLElement;
let frame: HTMLElement;
let tl: HTMLElement;
let content: HTMLElement;
let ruler: HTMLElement;
let vtrack: HTMLElement;
let atrack: HTMLElement;
let clipsLayer: HTMLElement;
let head: HTMLElement;
let headGrab: HTMLElement;
let timeEl: HTMLElement;
let playBtn: HTMLButtonElement;
let insp: HTMLElement;
let undoBtn: HTMLButtonElement;
let redoBtn: HTMLButtonElement;
let cropBtn: HTMLButtonElement;

export function initEditor() {
  root = $("#view-editor");
  renderEmpty();
  document.addEventListener("keydown", onKey);
  on("view", (v: string) => {
    if (v !== "editor" && video && !video.paused) video.pause();
    if (v === "editor" && src) requestAnimationFrame(() => { layoutFrame(); renderTimeline(); });
  });
  window.addEventListener("resize", () => {
    if (src && store.view === "editor") { layoutFrame(); renderTimeline(); }
  });
}

function renderEmpty() {
  root.replaceChildren(
    h("div", { class: "ed-empty" },
      h("div", { class: "empty", style: { width: "520px" } },
        icon("scissors"),
        h("h2", null, "Nothing open"),
        h("div", null, "Open a recording from the Library, or any MP4 / MKV / WebM / MOV file. You can also drop a video onto this window."),
        h("div", { class: "row", style: { justifyContent: "center", marginTop: "18px" } },
          h("button", { class: "btn", onclick: () => goto("library") }, icon("grid"), "Library"),
          h("button", { class: "btn primary", onclick: pickAndOpen }, icon("import"), "Open video…")))),
  );
}

async function pickAndOpen() {
  const f = await api.pickVideo();
  if (f) openInEditor(f);
}

// ------------------------------------------------------------------ open

export async function openInEditor(path: string) {
  goto("editor");
  try {
    await api.allowPath(path);
    const mi = await api.mediaInfo(path);
    if (!mi.has_video) {
      toast("This file has no video track.", "err");
      return;
    }
    if (video) {
      video.pause();
      video.removeAttribute("src");
      video.load();
    }
    src = path;
    info = mi;
    duration = mi.duration > 0 ? mi.duration : 0;
    nextId = 1;
    p = { clips: duration > 0 ? [{ id: nextId++, start: 0, end: duration, speed: 1 }] : [], crop: null, texts: [], volume: 1, mute: false };
    selected = p.clips[0]?.id ?? null;
    undoStack = [];
    redoStack = [];
    cropMode = false;
    zoom = 1;
    textKey = "";
    build();
    video.src = fileUrl(path);
    loadAssets(path);
  } catch (e) {
    toast(errMsg(e), "err");
  }
}

async function loadAssets(path: string) {
  const count = Math.max(8, Math.min(40, Math.round(tl.clientWidth / 110)));
  api.mediaFilmstrip(path, duration, count)
    .then((f) => { if (src === path) vtrack.style.backgroundImage = `url("${fileUrl(f)}")`; })
    .catch(() => {});
  if (info?.has_audio) {
    api.mediaWaveform(path)
      .then((f) => { if (src === path) atrack.style.backgroundImage = `url("${fileUrl(f)}")`; })
      .catch(() => {});
  }
}

// ------------------------------------------------------------------ build

function build() {
  video = h("video", { preload: "auto", playsinline: true }) as HTMLVideoElement;
  frame = h("div", { class: "frame" });
  stage = h("div", { class: "stage" }, video, frame);
  insp = h("aside", { class: "inspector" });

  playBtn = h("button", { class: "btn icon", title: "Play / Pause (Space)", onclick: togglePlay }, icon("play")) as HTMLButtonElement;
  timeEl = h("div", { class: "time" });
  undoBtn = h("button", { class: "btn ghost icon", title: "Undo (Ctrl+Z)", onclick: undo }, icon("undo")) as HTMLButtonElement;
  redoBtn = h("button", { class: "btn ghost icon", title: "Redo (Ctrl+Y)", onclick: redo }, icon("redo")) as HTMLButtonElement;
  cropBtn = h("button", { class: "btn ghost", title: "Crop (C)", onclick: toggleCrop }, icon("crop"), "Crop") as HTMLButtonElement;
  const zoomIn = h("input", { type: "range", class: "zoom", min: "1", max: "30", step: "0.5", value: "1", title: "Timeline zoom" }) as HTMLInputElement;
  zoomIn.addEventListener("input", () => setZoom(Number(zoomIn.value)));

  const transport = h("div", { class: "transport" },
    h("button", { class: "btn ghost icon", title: "Previous clip (Home)", onclick: () => jumpClip(-1) }, icon("prev")),
    playBtn,
    h("button", { class: "btn ghost icon", title: "Next clip (End)", onclick: () => jumpClip(1) }, icon("next")),
    timeEl,
    h("div", { class: "sep" }),
    h("button", { class: "btn ghost", title: "Split at playhead (S)", onclick: split }, icon("split"), "Split"),
    h("button", { class: "btn ghost", title: "Delete selected clip (Del)", onclick: deleteSelected }, icon("trash"), "Delete"),
    h("div", { class: "sep" }),
    cropBtn,
    h("button", { class: "btn ghost", title: "Add text", onclick: addText }, icon("text"), "Text"),
    h("div", { class: "sep" }),
    undoBtn, redoBtn,
    h("div", { class: "grow" }),
    h("span", { class: "mini" }, "Zoom"), zoomIn,
    h("button", { class: "btn primary", title: "Export (Ctrl+E)", onclick: openExport, style: { marginLeft: "8px" } }, icon("export"), "Export"),
  );

  ruler = h("div", { class: "tl-ruler" });
  vtrack = h("div", { class: "tl-track tl-video" });
  atrack = h("div", { class: "tl-track tl-audio" });
  clipsLayer = h("div");
  head = h("div", { class: "tl-head" });
  headGrab = h("div", { class: "tl-head-grab" });
  content = h("div", { class: "tl-content" }, ruler, vtrack, atrack, clipsLayer, head, headGrab);
  tl = h("div", { class: "timeline" }, content);
  content.addEventListener("pointerdown", onTimelineDown);
  tl.addEventListener("wheel", (e) => {
    if (e.ctrlKey) {
      e.preventDefault();
      const z = Math.max(1, Math.min(30, zoom * (e.deltaY < 0 ? 1.2 : 1 / 1.2)));
      zoomIn.value = String(z);
      setZoom(z, e.clientX);
    } else if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) {
      tl.scrollLeft += e.deltaY;
    }
  }, { passive: false });

  root.replaceChildren(h("div", { class: "ed" }, h("div", { class: "ed-top" }, stage, insp), transport, tl));

  video.addEventListener("loadedmetadata", () => {
    if (duration <= 0 && isFinite(video.duration)) {
      duration = video.duration;
      p.clips = [{ id: nextId++, start: 0, end: duration, speed: 1 }];
      selected = p.clips[0].id;
      renderAll();
    }
    layoutFrame();
  });
  video.addEventListener("play", () => { playing = true; playBtn.replaceChildren(icon("pause")); raf = requestAnimationFrame(tick); });
  video.addEventListener("pause", () => { playing = false; playBtn.replaceChildren(icon("play")); cancelAnimationFrame(raf); updateHead(); });
  video.addEventListener("seeked", onSeeked);
  video.addEventListener("timeupdate", () => { if (!playing) updateHead(); });
  video.addEventListener("error", () => {
    stage.append(h("div", { class: "msg" },
      h("div", null, "Preview is not available for this format (" + (info?.vcodec ?? "?") + ")."),
      h("div", { class: "mini" }, "Editing and export still work.")));
  });
  video.volume = Math.min(1, p.volume);

  new ResizeObserver(() => layoutFrame()).observe(stage);
  renderAll();
}

function renderAll() {
  renderTimeline();
  renderInspector();
  renderOverlay(true);
  updateHead();
  updateButtons();
}

function updateButtons() {
  undoBtn.disabled = undoStack.length === 0;
  redoBtn.disabled = redoStack.length === 0;
  cropBtn.classList.toggle("on", cropMode);
}

// ------------------------------------------------------------------ history

function snapshot(): string {
  return JSON.stringify(p);
}
function commit() {
  undoStack.push(snapshot());
  if (undoStack.length > 150) undoStack.shift();
  redoStack = [];
}
function undo() {
  const s = undoStack.pop();
  if (!s) return;
  redoStack.push(snapshot());
  p = JSON.parse(s);
  if (!p.clips.some((c) => c.id === selected)) selected = p.clips[0]?.id ?? null;
  renderAll();
}
function redo() {
  const s = redoStack.pop();
  if (!s) return;
  undoStack.push(snapshot());
  p = JSON.parse(s);
  if (!p.clips.some((c) => c.id === selected)) selected = p.clips[0]?.id ?? null;
  renderAll();
}

// ------------------------------------------------------------------ time mapping

function clipAt(t: number): EClip | undefined {
  return p.clips.find((c) => t >= c.start - 1e-4 && t < c.end - 1e-4);
}
function clipAfter(t: number): EClip | undefined {
  return p.clips.find((c) => c.start >= t - 1e-4);
}
function outDuration(): number {
  return p.clips.reduce((a, c) => a + (c.end - c.start) / c.speed, 0);
}
function srcToOut(t: number): number {
  let acc = 0;
  for (const c of p.clips) {
    if (t >= c.end) acc += (c.end - c.start) / c.speed;
    else {
      if (t > c.start) acc += (t - c.start) / c.speed;
      break;
    }
  }
  return acc;
}

// ------------------------------------------------------------------ playback

let pendingSeek: number | null = null;
let seeking = false;
function seekTo(t: number) {
  t = Math.max(0, Math.min(duration, t));
  if (seeking) {
    pendingSeek = t;
  } else {
    seeking = true;
    video.currentTime = t;
  }
  updateHead(t);
}
function onSeeked() {
  seeking = false;
  if (pendingSeek !== null) {
    const t = pendingSeek;
    pendingSeek = null;
    seekTo(t);
  } else if (!playing) updateHead();
}

function togglePlay() {
  if (!src || !p.clips.length) return;
  if (!video.paused) return video.pause();
  const t = video.currentTime;
  const last = p.clips[p.clips.length - 1];
  if (!clipAt(t)) {
    const n = clipAfter(t);
    video.currentTime = (n ?? p.clips[0]).start;
  } else if (t >= last.end - 0.05) {
    video.currentTime = p.clips[0].start;
  }
  video.play().catch(() => {});
}

function tick() {
  if (!playing) return;
  const t = video.currentTime;
  const c = clipAt(t);
  if (!c) {
    const n = clipAfter(t);
    if (n) video.currentTime = n.start;
    else {
      video.pause();
      video.currentTime = p.clips[p.clips.length - 1]?.end ?? t;
    }
  } else if (video.playbackRate !== c.speed) {
    video.playbackRate = c.speed;
  }
  updateHead();
  raf = requestAnimationFrame(tick);
}

function jumpClip(dir: number) {
  if (!p.clips.length) return;
  const t = video.currentTime;
  if (dir < 0) {
    const prev = [...p.clips].reverse().find((c) => c.start < t - 0.3);
    seekTo((prev ?? p.clips[0]).start);
  } else {
    const n = p.clips.find((c) => c.start > t + 0.01);
    seekTo(n ? n.start : p.clips[p.clips.length - 1].end - 0.01);
  }
}

// ------------------------------------------------------------------ timeline

function contentWidth() {
  return Math.max(200, tl.clientWidth * zoom);
}
function pps() {
  return duration > 0 ? (contentWidth() - PAD * 2) / duration : 1;
}
function tx(t: number) {
  return PAD + t * pps();
}
function xToTime(clientX: number): number {
  const r = content.getBoundingClientRect();
  return Math.max(0, Math.min(duration, (clientX - r.left - PAD) / pps()));
}

function setZoom(z: number, anchorX?: number) {
  const t = anchorX !== undefined ? xToTime(anchorX) : video.currentTime;
  const screenX = anchorX !== undefined ? anchorX - tl.getBoundingClientRect().left : tx(t) - tl.scrollLeft;
  zoom = z;
  renderTimeline();
  tl.scrollLeft = tx(t) - screenX;
}

function renderTimeline() {
  if (!tl || !src) return;
  const w = contentWidth();
  content.style.width = `${w}px`;
  const trackStyle = { left: `${PAD}px`, width: `${w - PAD * 2}px`, right: "auto" };
  Object.assign(vtrack.style, trackStyle);
  Object.assign(atrack.style, trackStyle);
  atrack.style.display = info?.has_audio ? "" : "none";

  // ruler
  const steps = [0.1, 0.25, 0.5, 1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600];
  const step = steps.find((s) => s * pps() >= 80) ?? 3600;
  const ticks: HTMLElement[] = [];
  for (let t = 0; t <= duration + 1e-6; t += step) {
    ticks.push(h("div", { class: "tl-tick", style: { left: `${tx(t)}px` } }, fmtTime(t, step < 1)));
    if (ticks.length > 2000) break;
  }
  ruler.replaceChildren(...ticks);

  // gaps + clips
  const nodes: HTMLElement[] = [];
  let cursor = 0;
  for (const c of p.clips) {
    if (c.start > cursor + 1e-3) nodes.push(gapEl(cursor, c.start));
    cursor = c.end;
  }
  if (duration > cursor + 1e-3) nodes.push(gapEl(cursor, duration));
  p.clips.forEach((c) => {
    const el = h("div", {
      class: `tl-clip ${c.id === selected ? "sel" : ""}`,
      "data-id": String(c.id),
      style: { left: `${tx(c.start)}px`, width: `${Math.max(2, (c.end - c.start) * pps())}px` },
      title: `${fmtTime(c.start, true)} – ${fmtTime(c.end, true)}`,
    },
      h("div", { class: "hd l", "data-side": "l" }),
      h("div", { class: "hd r", "data-side": "r" }),
      c.speed !== 1 ? h("span", { class: "sp" }, `${c.speed}×`) : null);
    nodes.push(el);
  });
  clipsLayer.replaceChildren(...nodes);
  updateHead();
}

function gapEl(a: number, b: number) {
  return h("div", { class: "tl-gap", style: { left: `${tx(a)}px`, width: `${(b - a) * pps()}px` } });
}

function updateHead(t = video?.currentTime ?? 0) {
  if (!head) return;
  const x = tx(t);
  head.style.transform = `translateX(${x}px)`;
  headGrab.style.transform = `translateX(${x}px)`;
  timeEl.replaceChildren(
    h("b", null, fmtTime(srcToOut(t), true)),
    ` / ${fmtTime(outDuration(), true)}`,
  );
  if (playing) {
    const visL = tl.scrollLeft;
    const visR = visL + tl.clientWidth;
    if (x > visR - 40 || x < visL) tl.scrollLeft = x - 60;
  }
  if (p.texts.length) renderOverlay(false);
}

function onTimelineDown(e: PointerEvent) {
  if (!src || e.button !== 0) return;
  const target = e.target as HTMLElement;
  const clipEl = target.closest<HTMLElement>(".tl-clip");
  const side = target.dataset.side as "l" | "r" | undefined;
  content.setPointerCapture(e.pointerId);
  if (!video.paused) video.pause();

  if (clipEl && side) {
    const id = Number(clipEl.dataset.id);
    const idx = p.clips.findIndex((c) => c.id === id);
    const c = p.clips[idx];
    selected = id;
    const lo = side === "l" ? (p.clips[idx - 1]?.end ?? 0) : c.start + MIN_CLIP;
    const hi = side === "l" ? c.end - MIN_CLIP : (p.clips[idx + 1]?.start ?? duration);
    let committed = false;
    const move = (ev: PointerEvent) => {
      if (!committed) { commit(); committed = true; }
      const t = Math.max(lo, Math.min(hi, xToTime(ev.clientX)));
      if (side === "l") c.start = t; else c.end = t;
      renderTimeline();
      seekTo(side === "l" ? t : Math.max(c.start, t - 0.02));
    };
    const up = () => {
      content.removeEventListener("pointermove", move);
      content.removeEventListener("pointerup", up);
      renderInspector();
      updateButtons();
    };
    content.addEventListener("pointermove", move);
    content.addEventListener("pointerup", up);
    renderTimeline();
    return;
  }

  if (clipEl) {
    const id = Number(clipEl.dataset.id);
    if (selected !== id) {
      selected = id;
      renderTimeline();
      renderInspector();
    }
  }
  seekTo(xToTime(e.clientX));
  const move = (ev: PointerEvent) => seekTo(xToTime(ev.clientX));
  const up = () => {
    content.removeEventListener("pointermove", move);
    content.removeEventListener("pointerup", up);
  };
  content.addEventListener("pointermove", move);
  content.addEventListener("pointerup", up);
}

// ------------------------------------------------------------------ edit ops

function split() {
  const t = video.currentTime;
  const c = clipAt(t);
  if (!c || t - c.start < MIN_CLIP || c.end - t < MIN_CLIP) {
    toast("Move the playhead inside a clip to split it", "warn", 2500);
    return;
  }
  commit();
  const i = p.clips.indexOf(c);
  const b: EClip = { id: nextId++, start: t, end: c.end, speed: c.speed };
  c.end = t;
  p.clips.splice(i + 1, 0, b);
  selected = b.id;
  renderAll();
}

function deleteSelected() {
  const i = p.clips.findIndex((c) => c.id === selected);
  if (i < 0) return toast("Select a clip on the timeline first", "warn", 2500);
  if (p.clips.length === 1) return toast("Can't delete the only clip — split it first", "warn", 3000);
  commit();
  p.clips.splice(i, 1);
  selected = (p.clips[i] ?? p.clips[i - 1]).id;
  renderAll();
}

function setSpeed(v: number) {
  const c = p.clips.find((x) => x.id === selected);
  if (!c) return;
  commit();
  c.speed = v;
  renderAll();
}

function addText() {
  commit();
  const t = srcToOut(video.currentTime);
  p.texts.push({ id: nextId++, text: "Your text", pos: "bc", size: 6, color: "#ffffff", bg: true, start: Math.max(0, Math.floor(t * 10) / 10), end: null });
  textKey = "";
  renderAll();
}

// ------------------------------------------------------------------ crop / overlay

function layoutFrame() {
  if (!info || !stage) return;
  const sw = stage.clientWidth, sh = stage.clientHeight;
  const vw = info.width || video.videoWidth || 16;
  const vh = info.height || video.videoHeight || 9;
  scale = Math.min(sw / vw, sh / vh);
  const dw = vw * scale, dh = vh * scale;
  Object.assign(frame.style, { left: `${(sw - dw) / 2}px`, top: `${(sh - dh) / 2}px`, width: `${dw}px`, height: `${dh}px` });
  renderOverlay(true);
}

function toggleCrop() {
  if (!info) return;
  if (!cropMode) {
    cropMode = true;
    if (!p.crop) {
      commit();
      p.crop = { x: 0, y: 0, w: info.width, h: info.height };
    }
  } else {
    cropMode = false;
    const c = p.crop;
    if (c && c.x === 0 && c.y === 0 && c.w >= info.width - 1 && c.h >= info.height - 1) p.crop = null;
  }
  renderAll();
}

function applyAspect(a: number) {
  cropAspect = a;
  if (!info || !a) return renderInspector();
  commit();
  const base = p.crop ?? { x: 0, y: 0, w: info.width, h: info.height };
  let w = base.w, hh = Math.round(w / a);
  if (hh > base.h) { hh = base.h; w = Math.round(hh * a); }
  p.crop = { x: Math.round(base.x + (base.w - w) / 2), y: Math.round(base.y + (base.h - hh) / 2), w, h: hh };
  cropMode = true;
  renderAll();
}

function renderOverlay(force: boolean) {
  if (!frame || !info) return;
  const tOut = srcToOut(video?.currentTime ?? 0);
  const vis = p.texts.filter((t) => tOut >= t.start && (t.end === null || tOut <= t.end));
  const key = `${cropMode}|${JSON.stringify(p.crop)}|${scale.toFixed(4)}|` + vis.map((t) => JSON.stringify(t)).join("|");
  if (!force && key === textKey) return;
  textKey = key;

  const nodes: HTMLElement[] = [];
  const W = info.width, H = info.height;
  const c = p.crop;
  if (cropMode && c) {
    nodes.push(cropBox(c, W, H));
  } else if (c) {
    nodes.push(h("div", { class: "crop-dim", style: { left: `${c.x * scale}px`, top: `${c.y * scale}px`, width: `${c.w * scale}px`, height: `${c.h * scale}px` } }));
  }
  frame.classList.toggle("cropping", cropMode);

  const R = c ?? { x: 0, y: 0, w: W, h: H };
  const rx = R.x * scale, ry = R.y * scale, rw = R.w * scale, rh = R.h * scale;
  for (const t of vis) {
    const fs = (t.size / 100) * rh;
    const m = 0.04 * rh;
    const st: Record<string, string> = {
      fontSize: `${fs}px`,
      color: t.color,
      background: t.bg ? "rgba(0,0,0,.55)" : "transparent",
      padding: t.bg ? `${fs * 0.35}px` : "0",
      textShadow: t.bg ? "none" : "2px 2px 0 rgba(0,0,0,.6)",
    };
    const col = t.pos[1] ?? t.pos[0];
    const row = t.pos[0];
    let tr = "";
    if (t.pos === "c") { st.left = `${rx + rw / 2}px`; st.top = `${ry + rh / 2}px`; tr = "translate(-50%,-50%)"; }
    else {
      if (col === "l") st.left = `${rx + m}px`;
      else if (col === "r") st.left = `${rx + rw - m}px`, tr += "translateX(-100%) ";
      else st.left = `${rx + rw / 2}px`, tr += "translateX(-50%) ";
      if (row === "t") st.top = `${ry + m}px`;
      else if (row === "b") st.top = `${ry + rh - m}px`, tr += "translateY(-100%)";
      else st.top = `${ry + rh / 2}px`, tr += "translateY(-50%)";
    }
    st.transform = tr;
    nodes.push(h("div", { class: "txt-prev", style: st }, t.text));
  }
  frame.replaceChildren(...nodes);
}

function cropBox(c: Rect, W: number, H: number): HTMLElement {
  const box = h("div", {
    class: "crop-box",
    style: { left: `${c.x * scale}px`, top: `${c.y * scale}px`, width: `${c.w * scale}px`, height: `${c.h * scale}px` },
  }, h("div", { class: "grid3" }), ...["nw", "ne", "sw", "se"].map((k) => h("div", { class: `h ${k}`, "data-h": k })));
  box.addEventListener("pointerdown", (e) => {
    e.stopPropagation();
    const mode = (e.target as HTMLElement).dataset.h ?? "move";
    const start = { x: e.clientX, y: e.clientY, c: { ...c } };
    commit();
    box.setPointerCapture(e.pointerId);
    const move = (ev: PointerEvent) => {
      const dx = (ev.clientX - start.x) / scale;
      const dy = (ev.clientY - start.y) / scale;
      const o = start.c;
      let { x, y, w, h: hh } = o;
      const MIN = 32;
      if (mode === "move") {
        x = Math.max(0, Math.min(W - w, o.x + dx));
        y = Math.max(0, Math.min(H - hh, o.y + dy));
      } else {
        let l = o.x, t = o.y, r = o.x + o.w, b = o.y + o.h;
        if (mode.includes("w")) l = Math.max(0, Math.min(r - MIN, l + dx));
        if (mode.includes("e")) r = Math.min(W, Math.max(l + MIN, r + dx));
        if (mode.includes("n")) t = Math.max(0, Math.min(b - MIN, t + dy));
        if (mode.includes("s")) b = Math.min(H, Math.max(t + MIN, b + dy));
        w = r - l; hh = b - t;
        if (cropAspect) {
          hh = w / cropAspect;
          if (mode.includes("n")) t = b - hh; else b = t + hh;
          if (t < 0 || b > H) {
            hh = mode.includes("n") ? b : H - t;
            w = hh * cropAspect;
            if (mode.includes("w")) l = r - w; else r = l + w;
            if (mode.includes("n")) t = b - hh;
          }
        }
        x = l; y = t;
      }
      p.crop = { x: Math.round(x), y: Math.round(y), w: Math.round(w), h: Math.round(hh) };
      Object.assign(box.style, { left: `${p.crop.x * scale}px`, top: `${p.crop.y * scale}px`, width: `${p.crop.w * scale}px`, height: `${p.crop.h * scale}px` });
    };
    const up = () => {
      box.removeEventListener("pointermove", move);
      box.removeEventListener("pointerup", up);
      if (p.crop) {
        p.crop.w &= ~1;
        p.crop.h &= ~1;
      }
      renderOverlay(true);
      renderInspector();
      updateButtons();
    };
    box.addEventListener("pointermove", move);
    box.addEventListener("pointerup", up);
  });
  return box;
}

// ------------------------------------------------------------------ inspector

function renderInspector() {
  if (!insp || !info || !src) return;
  const sel = p.clips.find((c) => c.id === selected);
  const idx = sel ? p.clips.indexOf(sel) : -1;

  const clipSec = h("div", { class: "insp-sec" },
    h("h4", null, "Clip", h("span", { class: "grow" }), sel ? h("span", { class: "mini" }, `${idx + 1} of ${p.clips.length}`) : null),
    sel
      ? h("div", null,
          h("div", { class: "kv" },
            h("span", null, "Start"), h("span", null, fmtTime(sel.start, true)),
            h("span", null, "End"), h("span", null, fmtTime(sel.end, true)),
            h("span", null, "Length"), h("span", null, fmtTime((sel.end - sel.start) / sel.speed, true))),
          h("div", { class: "field" }, h("label", null, "Speed"),
            select([["0.25", "0.25×"], ["0.5", "0.5×"], ["0.75", "0.75×"], ["1", "1× (normal)"], ["1.25", "1.25×"], ["1.5", "1.5×"], ["2", "2×"], ["3", "3×"], ["4", "4×"]],
              String(sel.speed), (v) => setSpeed(Number(v)))))
      : h("div", { class: "mini" }, "Click a clip on the timeline to select it."));

  const crop = p.crop;
  const cropSec = h("div", { class: "insp-sec" },
    h("h4", null, "Crop", h("span", { class: "grow" }),
      crop ? h("button", { class: "btn ghost sm", onclick: () => { commit(); p.crop = null; cropMode = false; renderAll(); } }, "Reset") : null),
    h("div", { class: "row", style: { flexWrap: "wrap" } },
      h("button", { class: `btn sm ${cropMode ? "on" : ""}`, onclick: toggleCrop }, icon("crop"), cropMode ? "Done" : crop ? "Adjust" : "Crop video"),
      crop ? h("span", { class: "mini" }, `${crop.w} × ${crop.h}`) : null),
    h("div", { style: { marginTop: "10px" } },
      seg<number>([[0, "Free"], [16 / 9, "16:9"], [9 / 16, "9:16"], [1, "1:1"], [4 / 3, "4:3"]], cropAspect, applyAspect)));

  const textSec = h("div", { class: "insp-sec" },
    h("h4", null, "Text", h("span", { class: "grow" }), h("button", { class: "btn ghost sm", onclick: addText }, icon("plus"), "Add")),
    p.texts.length ? p.texts.map(textItem) : h("div", { class: "mini" }, "Add titles, captions or a watermark."));

  const vol = h("input", { type: "range", min: "0", max: "2", step: "0.05", value: String(p.volume), disabled: !info.has_audio || p.mute }) as HTMLInputElement;
  const volLbl = h("span", { class: "mini" }, `${Math.round(p.volume * 100)}%`);
  vol.addEventListener("pointerdown", () => commit());
  vol.addEventListener("input", () => {
    p.volume = Number(vol.value);
    volLbl.textContent = `${Math.round(p.volume * 100)}%`;
    video.volume = Math.min(1, p.volume);
  });
  const audioSec = h("div", { class: "insp-sec" },
    h("h4", null, "Audio"),
    info.has_audio
      ? h("div", null,
          h("div", { class: "row" }, h("span", { class: "lbl", style: { width: "60px" } }, "Volume"), vol, volLbl),
          h("div", { class: "opt", style: { marginTop: "6px" } }, h("div", { class: "t" }, "Remove audio"),
            toggle(p.mute, (v) => { commit(); p.mute = v; video.muted = v; renderInspector(); })))
      : h("div", { class: "mini" }, "This video has no audio track."));

  const srcSec = h("div", { class: "insp-sec" },
    h("h4", null, "Source"),
    h("div", { class: "mini", style: { marginBottom: "8px", wordBreak: "break-all", color: "var(--text)" } }, baseName(src)),
    h("div", { class: "kv" },
      h("span", null, "Resolution"), h("span", null, `${info.width} × ${info.height}`),
      h("span", null, "Frame rate"), h("span", null, info.fps ? `${Math.round(info.fps * 100) / 100} fps` : "–"),
      h("span", null, "Duration"), h("span", null, fmtTime(duration, true)),
      h("span", null, "Codecs"), h("span", null, [info.vcodec, info.acodec].filter(Boolean).join(" / ")),
      h("span", null, "Size"), h("span", null, fmtBytes(info.size))),
    h("div", { class: "row", style: { marginTop: "12px" } },
      h("button", { class: "btn sm", onclick: pickAndOpen }, icon("import"), "Open other…"),
      h("button", { class: "btn sm ghost", onclick: () => api.reveal(src!) }, icon("folder"), "Show")));

  insp.replaceChildren(clipSec, cropSec, textSec, audioSec, srcSec);
}

function textItem(t: EText): HTMLElement {
  const ta = h("textarea", { rows: "2", value: t.text }) as HTMLTextAreaElement;
  ta.value = t.text;
  ta.addEventListener("focus", () => commit());
  ta.addEventListener("input", () => { t.text = ta.value; renderOverlay(true); });
  const posGrid = h("div", { class: "posgrid" }, ...["tl", "tc", "tr", "ml", "c", "mr", "bl", "bc", "br"].map((k) =>
    h("button", { class: t.pos === k ? "active" : "", title: k, onclick: () => { commit(); t.pos = k; renderInspector(); renderOverlay(true); } })));
  const size = h("input", { type: "range", min: "2", max: "20", step: "0.5", value: String(t.size) }) as HTMLInputElement;
  size.addEventListener("pointerdown", () => commit());
  size.addEventListener("input", () => { t.size = Number(size.value); renderOverlay(true); });
  const color = h("input", { type: "color", value: t.color }) as HTMLInputElement;
  color.addEventListener("focus", () => commit());
  color.addEventListener("input", () => { t.color = color.value; renderOverlay(true); });
  const bg = h("input", { type: "checkbox", checked: t.bg }) as HTMLInputElement;
  bg.addEventListener("change", () => { commit(); t.bg = bg.checked; renderOverlay(true); });
  const num = (v: number | null, ph: string, set: (n: number | null) => void) => {
    const i = h("input", { type: "number", min: "0", step: "0.1", value: v === null ? "" : String(v), placeholder: ph }) as HTMLInputElement;
    i.addEventListener("focus", () => commit());
    i.addEventListener("change", () => { set(i.value === "" ? null : Math.max(0, Number(i.value))); renderOverlay(true); });
    return i;
  };
  const here = () => Math.round(srcToOut(video.currentTime) * 10) / 10;
  return h("div", { class: "txt-item" },
    ta,
    h("div", { class: "row between" },
      h("div", { class: "row" }, posGrid),
      h("div", { style: { display: "flex", flexDirection: "column", gap: "6px", alignItems: "flex-end" } },
        h("div", { class: "row" }, color, h("label", { class: "row mini" }, bg, "Box")),
        h("button", { class: "btn ghost sm danger", onclick: () => { commit(); p.texts = p.texts.filter((x) => x.id !== t.id); renderAll(); } }, icon("trash"), "Remove"))),
    h("div", { class: "row" }, h("span", { class: "mini", style: { width: "34px" } }, "Size"), size),
    h("div", { class: "row" },
      h("span", { class: "mini", style: { width: "34px" } }, "From"), num(t.start, "0", (n) => (t.start = n ?? 0)),
      h("button", { class: "btn ghost sm", title: "Set to playhead", onclick: () => { commit(); t.start = here(); renderInspector(); renderOverlay(true); } }, "⤓"),
      h("span", { class: "mini" }, "to"), num(t.end, "end", (n) => (t.end = n)),
      h("button", { class: "btn ghost sm", title: "Set to playhead", onclick: () => { commit(); t.end = here(); renderInspector(); renderOverlay(true); } }, "⤓")),
  );
}

// ------------------------------------------------------------------ keyboard

function onKey(e: KeyboardEvent) {
  if (store.view !== "editor" || !src) return;
  if ($("#modal-root").childElementCount) return;
  const tag = (e.target as HTMLElement).tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
  const k = e.key;
  const ctrl = e.ctrlKey || e.metaKey;
  const fps = info?.fps || 30;
  let handled = true;
  if (k === " ") togglePlay();
  else if (ctrl && k.toLowerCase() === "z" && !e.shiftKey) undo();
  else if (ctrl && (k.toLowerCase() === "y" || (k.toLowerCase() === "z" && e.shiftKey))) redo();
  else if (ctrl && k.toLowerCase() === "e") openExport();
  else if (!ctrl && k.toLowerCase() === "s") split();
  else if (!ctrl && k.toLowerCase() === "c") toggleCrop();
  else if (k === "Delete" || k === "Backspace") deleteSelected();
  else if (k === "ArrowLeft") seekTo(video.currentTime - (e.shiftKey ? 1 : 1 / fps));
  else if (k === "ArrowRight") seekTo(video.currentTime + (e.shiftKey ? 1 : 1 / fps));
  else if (k === "Home") seekTo(p.clips[0]?.start ?? 0);
  else if (k === "End") seekTo((p.clips[p.clips.length - 1]?.end ?? duration) - 0.01);
  else handled = false;
  if (handled) e.preventDefault();
}

// ------------------------------------------------------------------ export

function fastEligible(fmt: string, height: number, fps: number): boolean {
  return fmt === "mp4" && /\.(mp4|mov|mkv|m4v)$/i.test(src ?? "") && !p.crop && p.texts.length === 0 && height === 0 && fps === 0 &&
    !p.mute && Math.abs(p.volume - 1) < 1e-3 && p.clips.every((c) => c.speed === 1);
}

function openExport() {
  if (!src || !info) return;
  if (!video.paused) video.pause();
  if (cropMode) toggleCrop();
  const source = src;
  const job = { format: "mp4", height: 0, fps: 0, quality: 1, fast: false };
  let output = `${dirName(source)}\\${stem(source)} (edited).mp4`;

  const body = h("div");
  const outLabel = h("div", { class: "mini", style: { wordBreak: "break-all", flex: "1", color: "var(--text)" } });
  const setExt = () => {
    output = output.replace(/\.[^.\\/]+$/, "") + "." + job.format;
    outLabel.textContent = output;
  };
  const renderForm = () => {
    const isGif = job.format === "gif";
    const isAudio = job.format === "mp3";
    const fpsOpts: [string, string][] = isGif
      ? [["10", "10 fps"], ["12", "12 fps"], ["15", "15 fps"], ["20", "20 fps"]]
      : [["0", "Same as source"], ["24", "24 fps"], ["30", "30 fps"], ["60", "60 fps"]];
    if (isGif && ![10, 12, 15, 20].includes(job.fps)) job.fps = 12;
    if (!isGif && ![0, 24, 30, 60].includes(job.fps)) job.fps = 0;
    const resOpts: [string, string][] = [["0", isGif ? "480p (default)" : "Same as source"], ["2160", "2160p"], ["1440", "1440p"], ["1080", "1080p"], ["720", "720p"], ["480", "480p"], ["360", "360p"]];
    const eligible = fastEligible(job.format, job.height, job.fps);
    if (!eligible) job.fast = false;
    body.replaceChildren(h("div", null,
      h("div", { class: "field" }, h("label", null, "Format"),
        seg<string>([["mp4", "MP4"], ["webm", "WebM"], ["gif", "GIF"], ["mp3", "MP3 audio"]], job.format, (v) => { job.format = v; setExt(); renderForm(); })),
      !isAudio ? h("div", { class: "row", style: { gap: "12px" } },
        h("div", { class: "field", style: { flex: "1" } }, h("label", null, "Resolution"),
          select(resOpts, String(job.height), (v) => { job.height = Number(v); renderForm(); })),
        h("div", { class: "field", style: { flex: "1" } }, h("label", null, "Frame rate"),
          select(fpsOpts, String(job.fps), (v) => { job.fps = Number(v); renderForm(); }))) : null,
      !isGif ? h("div", { class: "field" }, h("label", null, "Quality"),
        seg<number>([[0, "Smaller file"], [1, "Balanced"], [2, "Best"]], job.quality, (v) => (job.quality = v))) : null,
      job.format === "mp4" ? h("div", { class: "opt", style: { marginTop: "12px", borderTop: "1px solid var(--line)" } },
        h("div", { class: "t" }, "Fast export (no re-encoding)",
          h("small", null, eligible ? "Instant and lossless. Cuts snap to the nearest keyframe." : "Only available for plain cuts (no crop, text, speed, resize or volume).")),
        eligible ? toggle(job.fast, (v) => (job.fast = v)) : h("span", { class: "mini" }, "—")) : null,
      h("div", { class: "field" }, h("label", null, "Save to"),
        h("div", { class: "row" }, outLabel,
          h("button", { class: "btn sm", onclick: async () => {
            const r = await api.pickSave(output, job.format);
            if (r) { output = r; outLabel.textContent = output; }
          } }, "Change…"))),
      h("div", { class: "mini", style: { marginTop: "12px" } },
        `Output length ${fmtTime(outDuration(), true)} · ${p.clips.length} clip${p.clips.length > 1 ? "s" : ""}` +
        (job.format === "mp4" ? ` · ${store.encoders?.find((e) => e.hardware) && store.settings.encoder !== "libx264" ? "GPU encoder" : "CPU encoder"}` : "")),
    ));
  };
  setExt();
  renderForm();

  const startBtn = h("button", { class: "btn primary", onclick: () => run() }, icon("export"), "Export");
  const m = modal("Export video", body, [h("button", { class: "btn", onclick: () => m.close() }, "Cancel"), startBtn]);

  async function run() {
    const bar = h("div");
    const stage = h("div", { class: "sub" }, "Starting…");
    const pct = h("b", null, "0%");
    body.replaceChildren(
      h("div", { style: { padding: "12px 0 4px" } },
        h("div", { class: "row between", style: { marginBottom: "8px" } }, stage, pct),
        h("div", { class: "progress" }, bar),
        h("div", { class: "mini", style: { marginTop: "10px", wordBreak: "break-all" } }, output)));
    m.setTitle("Exporting…");
    const cancelBtn = h("button", { class: "btn", onclick: () => api.exportCancel() }, "Cancel");
    m.footer.replaceChildren(cancelBtn);
    const un = await listen<ExportProgress>("export-progress", (e) => {
      const f = Math.round(e.payload.fraction * 100);
      bar.style.width = `${f}%`;
      pct.textContent = `${f}%`;
      stage.textContent = e.payload.stage + (e.payload.speed > 0 ? ` · ${e.payload.speed.toFixed(1)}× realtime` : "");
    });
    try {
      const out = await api.exportStart({
        source,
        output,
        clips: p.clips.map(({ start, end, speed }) => ({ start, end, speed })),
        crop: p.crop,
        volume: p.volume,
        mute: p.mute,
        texts: p.texts.map(({ id: _id, ...t }) => t),
        format: job.format,
        height: job.height,
        fps: job.fps,
        quality: job.quality,
        fast: job.fast,
        encoder: store.settings.encoder,
      });
      un();
      emit("library-changed");
      m.setTitle("Export complete");
      body.replaceChildren(h("div", { class: "row", style: { padding: "14px 0" } },
        h("span", { style: { color: "var(--ok)" } }, icon("check")),
        h("div", { style: { wordBreak: "break-all" } }, out)));
      m.footer.replaceChildren(
        h("button", { class: "btn", onclick: () => api.reveal(out) }, icon("folder"), "Show in folder"),
        h("button", { class: "btn", onclick: () => api.openExternal(out) }, icon("play"), "Play"),
        h("button", { class: "btn primary", onclick: () => m.close() }, "Done"));
    } catch (e) {
      un();
      const msg = errMsg(e);
      if (msg === "Cancelled") {
        m.close();
        toast("Export cancelled", "info", 2500);
        return;
      }
      m.setTitle("Export failed");
      body.replaceChildren(h("pre", { style: { whiteSpace: "pre-wrap", fontSize: "12px", color: "#ff9b9b", userSelect: "text", maxHeight: "260px", overflow: "auto" } }, msg));
      m.footer.replaceChildren(h("button", { class: "btn", onclick: () => m.close() }, "Close"));
    }
  }
}
