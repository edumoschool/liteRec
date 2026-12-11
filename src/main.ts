import "./styles.css";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { api, baseName, type EncoderInfo, type RecState } from "./api";
import { emit, goto, store } from "./store";
import { errMsg, hydrateIcons, toast } from "./ui";
import { initRecord } from "./views/record";
import { initLibrary } from "./views/library";
import { initEditor, openInEditor } from "./views/editor";
import { initSettings } from "./views/settings";

// Disable the default browser context menu / reload shortcuts for an app feel.
document.addEventListener("contextmenu", (e) => {
  const t = e.target as HTMLElement;
  if (!t.closest("input, textarea")) e.preventDefault();
});
document.addEventListener("keydown", (e) => {
  if (e.key === "F5" || (e.ctrlKey && e.key.toLowerCase() === "r")) e.preventDefault();
});

async function main() {
  hydrateIcons();
  try {
    const boot = await api.bootstrap();
    store.boot = boot;
    store.settings = boot.settings;
    store.encoders = boot.encoders;
    store.rec = boot.rec;
  } catch (e) {
    document.body.textContent = "Failed to start: " + errMsg(e);
    await getCurrentWindow().show();
    return;
  }

  initRecord();
  initLibrary();
  initEditor();
  initSettings();

  document.querySelectorAll<HTMLElement>(".nav").forEach((b) =>
    b.addEventListener("click", () => goto(b.dataset.view!)));

  await listen<RecState>("rec-state", (e) => {
    const prev = store.rec?.status;
    store.rec = e.payload;
    emit("rec", e.payload);
    if (e.payload.status === "idle" && e.payload.file && prev === "finalizing") {
      toast(`Saved ${baseName(e.payload.file)}`, "ok");
      emit("library-changed");
    } else if (e.payload.status === "error" && e.payload.error) {
      toast(e.payload.error, "err", 10000);
    } else if (e.payload.warning && e.payload.status === "recording") {
      toast(e.payload.warning, "warn", 7000);
    }
  });
  await listen<EncoderInfo[]>("encoders", (e) => {
    store.encoders = e.payload;
    emit("encoders");
  });
  await listen<string[]>("recovered", (e) => {
    toast(`Recovered ${e.payload.length} unfinished recording(s) after an unexpected shutdown.`, "warn", 10000);
    emit("library-changed");
  });

  // Open files passed on the command line / drag & drop onto the window.
  await getCurrentWindow().onDragDropEvent(async (ev) => {
    if (ev.payload.type === "drop" && ev.payload.paths.length) {
      const p = ev.payload.paths[0];
      if (/\.(mp4|mkv|webm|mov|m4v|avi)$/i.test(p)) {
        await api.allowPath(p);
        openInEditor(p);
      }
    }
  });

  await listen<string>("open-file", (e) => openInEditor(e.payload));

  goto(store.boot.start_view ?? "record");
  await getCurrentWindow().show();
  if (store.boot.open_file) openInEditor(store.boot.open_file);
}

main();
