// Full-screen overlay for picking a recording area. Coordinates are reported in
// physical pixels relative to the display (CSS px × devicePixelRatio).
import "./selector.css";
import { api } from "./api";

const box = document.getElementById("sel-box")!;
const size = document.getElementById("sel-size")!;
const hint = document.getElementById("sel-hint")!;
let start: { x: number; y: number } | null = null;
let rect = { x: 0, y: 0, w: 0, h: 0 };
let done = false;

function finish(ok: boolean) {
  if (done) return;
  done = true;
  const dpr = window.devicePixelRatio || 1;
  const r = ok && rect.w >= 16 && rect.h >= 16
    ? {
        x: Math.round(rect.x * dpr),
        y: Math.round(rect.y * dpr),
        w: Math.round(rect.w * dpr) & ~1,
        h: Math.round(rect.h * dpr) & ~1,
      }
    : null;
  api.regionDone(r);
}

document.addEventListener("pointerdown", (e) => {
  if (e.button !== 0) return finish(false);
  start = { x: e.clientX, y: e.clientY };
  rect = { x: e.clientX, y: e.clientY, w: 0, h: 0 };
  document.body.classList.add("dragging");
  hint.style.display = "none";
  document.body.setPointerCapture(e.pointerId);
  draw();
});

document.addEventListener("pointermove", (e) => {
  if (!start) return;
  rect = {
    x: Math.min(start.x, e.clientX),
    y: Math.min(start.y, e.clientY),
    w: Math.abs(e.clientX - start.x),
    h: Math.abs(e.clientY - start.y),
  };
  draw();
});

document.addEventListener("pointerup", () => {
  if (!start) return;
  start = null;
  if (rect.w < 16 || rect.h < 16) {
    document.body.classList.remove("dragging");
    hint.style.display = "";
    box.style.display = "none";
    return;
  }
  finish(true);
});

document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") finish(false);
});
document.addEventListener("contextmenu", (e) => { e.preventDefault(); finish(false); });
window.addEventListener("blur", () => setTimeout(() => { if (!start) finish(false); }, 150));

function draw() {
  const dpr = window.devicePixelRatio || 1;
  Object.assign(box.style, { display: "block", left: `${rect.x}px`, top: `${rect.y}px`, width: `${rect.w}px`, height: `${rect.h}px` });
  size.textContent = `${Math.round(rect.w * dpr) & ~1} × ${Math.round(rect.h * dpr) & ~1}`;
}

window.focus();
