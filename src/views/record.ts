import { listen } from "@tauri-apps/api/event";
import { api, baseName, fileUrl, type Rect, type WindowInfo } from "../api";
import { activeEncoder, emit, goto, isBusy, on, store, updateSettings } from "../store";
import { $, errMsg, fmtTime, h, icon, select, seg, toast, toggle } from "../ui";
import { openInEditor } from "./editor";

let windows: WindowInfo[] = [];
let lastFile: string | null = null;
let root: HTMLElement;

export function initRecord() {
  root = $("#view-record");
  render();
  on("settings", renderSummary);
  on("encoders", render);
  on("rec", () => {
    if (store.rec.status === "idle" && store.rec.file) lastFile = store.rec.file;
    renderCta();
  });
  listen<{ display: string | null; rect: Rect | null }>("region-selected", (e) => {
    if (e.payload.rect) {
      updateSettings({
        source: { ...store.settings.source, kind: "region", display: e.payload.display ?? store.settings.source.display, region: e.payload.rect },
      });
      render();
    }
  });
  if (store.settings.source.kind === "window") refreshWindows();
}

async function refreshWindows() {
  try {
    windows = await api.listWindows();
  } catch {
    windows = [];
  }
  render();
}

function currentDisplay() {
  const d = store.boot.displays;
  return d.find((x) => x.id === store.settings.source.display) ?? d.find((x) => x.primary) ?? d[0];
}

function render() {
  const s = store.settings;
  const src = s.source;
  const displays = store.boot.displays;

  const tile = (kind: typeof src.kind, ic: string, label: string) =>
    h("button", {
      class: `tile ${src.kind === kind ? "active" : ""}`,
      onclick: () => {
        updateSettings({ source: { ...src, kind } });
        if (kind === "window") refreshWindows();
        render();
      },
    }, icon(ic), label);

  const displaySel = select(
    displays.map((d) => [d.id, d.name]),
    currentDisplay()?.id ?? "",
    (v) => {
      updateSettings({ source: { ...store.settings.source, display: v, region: src.kind === "region" ? null : src.region } });
      render();
    },
  );

  let sourceExtra: Node | null = null;
  if (src.kind === "region") {
    const r = src.region;
    sourceExtra = h("div", { class: "field" },
      h("label", null, "Area"),
      h("div", { class: "area-info" },
        icon("region"),
        h("div", { style: { flex: "1" } }, r ? h("span", null, h("b", null, `${r.w} × ${r.h}`), ` at ${r.x}, ${r.y}`) : "No area selected yet"),
        h("button", { class: "btn sm primary", onclick: selectRegion }, r ? "Reselect" : "Select area…")));
  } else if (src.kind === "window") {
    const opts: [string, string][] = windows.map((w) => [String(w.hwnd), w.title.length > 70 ? w.title.slice(0, 70) + "…" : w.title]);
    const cur = src.window && windows.some((w) => w.hwnd === src.window) ? String(src.window) : "";
    if (!cur) opts.unshift(["", windows.length ? "Choose a window…" : "Loading windows…"]);
    sourceExtra = h("div", { class: "field" },
      h("label", null, "Window"),
      h("div", { class: "row" },
        select(opts, cur, (v) => {
          const w = windows.find((x) => String(x.hwnd) === v);
          updateSettings({ source: { ...store.settings.source, window: w ? w.hwnd : null, window_title: w?.title ?? null } });
        }, { style: { flex: "1" } }),
        h("button", { class: "btn icon", title: "Refresh list", onclick: refreshWindows }, icon("refresh"))),
      h("div", { class: "mini", style: { marginTop: "4px" } }, "The window is brought to front and its area is recorded. Keep it on top while recording."));
  }

  const mics = store.boot.mics;
  const micSel = select(
    mics.length ? mics.map((m) => [m.id, m.name + (m.default ? " (default)" : "")]) : [["", "No microphone found"]],
    s.mic_device && mics.some((m) => m.id === s.mic_device) ? s.mic_device : mics[0]?.id ?? "",
    (v) => updateSettings({ mic_device: v || null }),
    { style: { width: "100%" }, disabled: !s.mic || !mics.length },
  );

  const enc = activeEncoder();
  const cores = store.boot.cpu_cores;
  const weak = cores <= 4 && !enc.hardware;

  root.replaceChildren(
    h("div", { class: "page" },
      h("div", { class: "page-head" },
        h("h1", null, "Record"),
        h("div", { class: "grow" }),
        store.encoders === null
          ? h("span", { class: "badge" }, h("span", { class: "dot" }), "Detecting GPU encoder…")
          : h("span", { class: `badge ${enc.hardware ? "ok" : ""}`, title: "Video encoder used for recording" }, icon("cpu"), enc.label),
        h("span", { class: "badge", title: "Logical CPU cores" }, `${cores} CPU threads`)),
      weak && !s.low_end
        ? h("div", { class: "toast warn", style: { marginBottom: "16px", boxShadow: "none" } },
            h("div", { class: "grow" }, "No hardware encoder was found and this CPU is modest. Low-end mode caps recording at 720p / 24 fps for smooth, drop-free captures."),
            h("button", { class: "btn sm", onclick: () => { updateSettings({ low_end: true }); render(); } }, "Enable low-end mode"))
        : null,
      h("div", { class: "rec-grid" },
        h("div", { class: "col" },
          h("div", { class: "card" },
            h("h3", null, "Capture"),
            h("div", { class: "tiles" },
              tile("display", "monitor", "Full screen"),
              tile("region", "region", "Area"),
              tile("window", "window", "Window")),
            src.kind !== "window" ? h("div", { class: "field" }, h("label", null, "Display"), displaySel) : null,
            sourceExtra),
          h("div", { class: "card" },
            h("h3", null, "Audio"),
            h("div", { class: "opt" },
              h("div", { class: "row" }, icon("speaker"), h("div", { class: "t" }, "System audio", h("small", null, "Everything you hear (loopback)"))),
              toggle(s.system_audio, (v) => updateSettings({ system_audio: v }))),
            h("div", { class: "opt" },
              h("div", { class: "row" }, icon("mic"), h("div", { class: "t" }, "Microphone", h("small", null, "Mixed with system audio"))),
              toggle(s.mic, (v) => { updateSettings({ mic: v }); render(); })),
            h("div", { style: { marginTop: "4px" } }, micSel))),
        h("div", { class: "col" },
          h("div", { class: "card" },
            h("h3", null, "Video"),
            h("div", { class: "field", style: { marginTop: "0" } }, h("label", null, "Frame rate"),
              seg<number>([[15, "15"], [24, "24"], [30, "30"], [60, "60 fps"]], s.fps, (v) => updateSettings({ fps: v }))),
            h("div", { class: "field" }, h("label", null, "Resolution"),
              select([["0", "Native"], ["1440", "Up to 1440p"], ["1080", "Up to 1080p"], ["720", "Up to 720p"], ["480", "Up to 480p"]],
                String(s.max_height), (v) => updateSettings({ max_height: Number(v) }))),
            h("div", { class: "field" }, h("label", null, "Quality"),
              seg<number>([[0, "Small file"], [1, "Balanced"], [2, "High"]], s.quality, (v) => updateSettings({ quality: v }))),
            h("div", { class: "opt", style: { marginTop: "12px" } },
              h("div", { class: "t" }, "Show mouse cursor"),
              toggle(s.cursor, (v) => updateSettings({ cursor: v }))),
            h("div", { class: "opt" },
              h("div", { class: "t" }, "Low-end mode", h("small", null, "Caps at 720p / 24 fps")),
              toggle(s.low_end, (v) => { updateSettings({ low_end: v }); render(); }))))),
      h("div", { class: "cta", id: "rec-cta" }),
      h("div", { id: "rec-last" })),
  );
  renderCta();
}

function outputSize(): string {
  const s = store.settings;
  const src = s.source;
  const d = currentDisplay();
  let w = d?.width ?? 1920;
  let hh = d?.height ?? 1080;
  if (src.kind === "region" && src.region) {
    w = src.region.w;
    hh = src.region.h;
  } else if (src.kind === "window") {
    return "window size";
  }
  let maxH = s.max_height;
  if (s.low_end) maxH = maxH === 0 ? 720 : Math.min(maxH, 720);
  if (maxH > 0 && hh > maxH) {
    w = Math.round((w * maxH) / hh) & ~1;
    hh = maxH;
  }
  return `${w & ~1} × ${hh & ~1}`;
}

function renderSummary() {
  const el = $("#rec-summary");
  if (!el) return;
  const s = store.settings;
  const fps = s.low_end ? Math.min(s.fps, 24) : s.fps;
  const audio = [s.system_audio && "system audio", s.mic && "microphone"].filter(Boolean).join(" + ") || "no audio";
  el.replaceChildren(
    h("b", null, `${outputSize()} · ${fps} fps · MP4`),
    h("span", { class: "sub" }, `${activeEncoder().label} · ${audio}`),
  );
}

function renderCta() {
  const cta = $("#rec-cta");
  if (!cta) return;
  const busy = isBusy();
  const st = store.rec;
  let label = "Start recording";
  if (st.status === "countdown") label = "Cancel countdown";
  else if (st.status === "recording" || st.status === "paused") label = "Stop recording";
  else if (st.status === "finalizing") label = "Saving…";
  const btn = h("button", {
    class: `rec-btn ${busy ? "busy" : ""}`,
    disabled: st.status === "finalizing",
    onclick: () => (busy ? api.stop() : start()).catch((e: unknown) => toast(errMsg(e), "err")),
  }, h("span", { class: "dot" }), label);
  cta.replaceChildren(
    btn,
    h("div", { class: "summary", id: "rec-summary" }),
    h("div", { class: "sub", style: { textAlign: "right", lineHeight: "1.9" } },
      h("div", null, h("span", { class: "kbd" }, "Ctrl+Alt+R"), " start / stop"),
      h("div", null, h("span", { class: "kbd" }, "Ctrl+Alt+P"), " pause / resume")),
  );
  renderSummary();
  renderLast();
}

async function renderLast() {
  const box = $("#rec-last");
  if (!box) return;
  if (!lastFile) return box.replaceChildren();
  const file = lastFile;
  const img = h("img", { alt: "" }) as HTMLImageElement;
  box.replaceChildren(
    h("div", { class: "last" },
      img,
      h("div", { class: "grow" },
        h("div", { class: "sub" }, "Last recording"),
        h("div", { class: "name" }, baseName(file))),
      h("button", { class: "btn", onclick: () => api.openExternal(file) }, icon("play"), "Play"),
      h("button", { class: "btn", onclick: () => api.reveal(file) }, icon("folder"), "Show"),
      h("button", { class: "btn primary", onclick: () => openInEditor(file) }, icon("scissors"), "Edit")),
  );
  try {
    const info = await api.mediaInfo(file);
    const t = await api.mediaThumb(file, info.duration);
    img.src = fileUrl(t);
    img.title = fmtTime(info.duration);
  } catch {
    /* thumbnail is optional */
  }
}

async function start() {
  const s = store.settings;
  if (s.source.kind === "region" && !s.source.region) {
    toast("Select an area to record first", "warn");
    return selectRegion();
  }
  if (s.source.kind === "window" && !s.source.window) {
    toast("Choose a window to record first", "warn");
    return;
  }
  if (!s.source.display) s.source.display = currentDisplay()?.id ?? "";
  await api.startRecording(s);
}

async function selectRegion() {
  const d = currentDisplay();
  if (!d) return;
  if (!store.settings.source.display) updateSettings({ source: { ...store.settings.source, display: d.id } });
  try {
    await api.openRegionSelector(d.id);
  } catch (e) {
    toast(errMsg(e), "err");
  }
}

export function gotoRecord() {
  goto("record");
  emit("settings");
}
