// Floating recording control bar. It is excluded from screen capture
// (WDA_EXCLUDEFROMCAPTURE) so it never shows up in the video.
import "./bar.css";
import { listen } from "@tauri-apps/api/event";
import { api, type RecState } from "./api";
import { errMsg, fmtTime, h, icon } from "./ui";

const root = document.getElementById("bar")!;
let st: RecState | null = null;
let timer = 0;
let slowCount = 0;
let lastDrop = 0;
let warn = "";
let finalizePct = 0;

function elapsed(): number {
  if (!st) return 0;
  let ms = st.elapsed_ms;
  if (st.since_ms) ms += Date.now() - st.since_ms;
  return ms / 1000;
}

function act(fn: () => Promise<unknown>) {
  return (e: Event) => {
    e.stopPropagation();
    fn().catch((err) => (warn = errMsg(err)));
  };
}

function render() {
  if (!st) return;
  const s = st.status;
  clearInterval(timer);
  if (s === "countdown") {
    root.replaceChildren(
      h("div", { class: "pill", "data-tauri-drag-region": true },
        h("span", { class: "count" }, String(st.countdown || "")),
        h("span", { class: "lbl", "data-tauri-drag-region": true }, "Recording starts…"),
        h("button", { class: "b", title: "Cancel", onclick: act(api.stop) }, icon("close"))));
    return;
  }
  if (s === "finalizing") {
    root.replaceChildren(
      h("div", { class: "pill", "data-tauri-drag-region": true },
        h("span", { class: "spin" }),
        h("span", { class: "lbl", "data-tauri-drag-region": true }, `Saving… ${Math.round(finalizePct * 100)}%`)));
    return;
  }
  if (s !== "recording" && s !== "paused") return;
  const paused = s === "paused";
  const time = h("span", { class: "time", "data-tauri-drag-region": true }, fmtTime(elapsed()));
  root.replaceChildren(
    h("div", { class: "pill", "data-tauri-drag-region": true },
      h("span", { class: `rec ${paused ? "paused" : ""}`, "data-tauri-drag-region": true }),
      time,
      warn ? h("span", { class: "warn", title: warn }, icon("warn")) : null,
      h("span", { class: "grow", "data-tauri-drag-region": true }),
      h("button", { class: "b", title: paused ? "Resume (Ctrl+Alt+P)" : "Pause (Ctrl+Alt+P)", onclick: act(paused ? api.resume : api.pause) }, icon(paused ? "play" : "pause")),
      h("button", { class: "b stop", title: "Stop and save (Ctrl+Alt+R)", onclick: act(api.stop) }, icon("stop")),
      h("button", { class: "b", title: "Discard recording", onclick: act(async () => {
        if (confirm("Discard this recording?")) await api.discard();
      }) }, icon("trash"))));
  if (!paused) timer = window.setInterval(() => (time.textContent = fmtTime(elapsed())), 500);
}

listen<RecState>("rec-state", (e) => {
  st = e.payload;
  if (st.status === "countdown" || st.status === "idle") { warn = ""; slowCount = 0; lastDrop = 0; finalizePct = 0; }
  if (st.warning) warn = st.warning;
  render();
});
listen<{ fps: number; drop: number; speed: number }>("rec-stats", (e) => {
  const { speed, drop } = e.payload;
  slowCount = speed > 0 && speed < 0.92 ? slowCount + 1 : 0;
  const dropping = drop > lastDrop + 5;
  lastDrop = drop;
  const w = slowCount >= 3 || dropping ? "Your PC can't keep up. Try a lower frame rate, resolution or enable Low-end mode." : "";
  if (w && w !== warn) { warn = w; render(); }
});
listen<number>("rec-finalize", (e) => {
  finalizePct = e.payload;
  if (st?.status === "finalizing") render();
});

api.recState().then((s) => { st = s; render(); });
