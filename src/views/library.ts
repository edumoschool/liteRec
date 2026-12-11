import { api, fileUrl, type LibraryItem } from "../api";
import { on, store } from "../store";
import { $, confirmDialog, errMsg, fmtBytes, fmtDate, fmtTime, h, icon, promptDialog, toast } from "../ui";
import { openInEditor } from "./editor";

let root: HTMLElement;
let items: LibraryItem[] = [];
let loaded = false;
let observer: IntersectionObserver | null = null;
const durations = new Map<string, number>();

export function initLibrary() {
  root = $("#view-library");
  on("view", (v: string) => {
    if (v === "library" && !loaded) refresh();
  });
  on("library-changed", () => {
    loaded = false;
    if (store.view === "library") refresh();
  });
  on("settings", () => {
    // output folder may have changed
    if (store.view === "library") refresh();
  });
  renderShell();
}

async function refresh() {
  loaded = true;
  try {
    items = await api.library();
  } catch (e) {
    toast(errMsg(e), "err");
    items = [];
  }
  renderShell();
}

function renderShell() {
  observer?.disconnect();
  observer = new IntersectionObserver((entries) => {
    for (const en of entries) {
      if (!en.isIntersecting) continue;
      const card = en.target as HTMLElement;
      observer!.unobserve(card);
      loadThumb(card);
    }
  }, { root, rootMargin: "200px" });

  const grid = h("div", { class: "lib-grid" }, ...items.map(card));
  root.replaceChildren(
    h("div", { class: "page" },
      h("div", { class: "page-head" },
        h("h1", null, "Library"),
        h("span", { class: "sub", style: { overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" } }, store.settings?.output_dir ?? ""),
        h("div", { class: "grow" }),
        h("button", { class: "btn", onclick: () => api.reveal(store.settings.output_dir) }, icon("folder"), "Open folder"),
        h("button", { class: "btn", onclick: importVideo }, icon("import"), "Open video…"),
        h("button", { class: "btn icon", title: "Refresh", onclick: refresh }, icon("refresh"))),
      items.length
        ? grid
        : h("div", { class: "empty" },
            icon("film"),
            h("h2", null, "No recordings yet"),
            h("div", null, "Recordings you make are saved here. You can also open any video to edit it."),
            h("div", { style: { marginTop: "16px" } }, h("button", { class: "btn primary", onclick: importVideo }, icon("import"), "Open video…")))),
  );
  grid.querySelectorAll<HTMLElement>(".lib-card").forEach((c) => observer!.observe(c));
}

function card(it: LibraryItem): HTMLElement {
  const dur = durations.get(it.path);
  return h("div", { class: "lib-card", "data-path": it.path },
    h("div", { class: "lib-thumb", onclick: () => openInEditor(it.path), title: "Open in editor" },
      h("img", { alt: "", loading: "lazy" }),
      h("span", { class: "dur" }, dur !== undefined ? fmtTime(dur) : "–"),
      h("div", { class: "play" }, h("span", { class: "btn primary" }, icon("scissors"), "Edit"))),
    h("div", { class: "lib-meta" },
      h("div", { class: "name", title: it.name }, it.name),
      h("div", { class: "info" }, `${fmtBytes(it.size)} · ${fmtDate(it.modified)}`)),
    h("div", { class: "lib-actions" },
      h("button", { class: "btn ghost sm icon", title: "Play", onclick: () => api.openExternal(it.path) }, icon("play")),
      h("button", { class: "btn ghost sm icon", title: "Show in folder", onclick: () => api.reveal(it.path) }, icon("folder")),
      h("button", { class: "btn ghost sm icon", title: "Rename", onclick: () => rename(it) }, icon("rename")),
      h("div", { class: "grow" }),
      h("button", { class: "btn ghost sm icon danger", title: "Move to Recycle Bin", onclick: () => remove(it) }, icon("trash"))),
  );
}

async function loadThumb(cardEl: HTMLElement) {
  const path = cardEl.dataset.path!;
  try {
    const info = await api.mediaInfo(path);
    durations.set(path, info.duration);
    const d = cardEl.querySelector(".dur");
    if (d) d.textContent = fmtTime(info.duration);
    if (!info.has_video) return;
    const thumb = await api.mediaThumb(path, info.duration);
    const img = cardEl.querySelector("img") as HTMLImageElement;
    img.src = fileUrl(thumb);
  } catch {
    /* unreadable file: leave placeholder */
  }
}

async function rename(it: LibraryItem) {
  const name = await promptDialog("Rename recording", it.name, "Rename");
  if (!name || name === it.name) return;
  try {
    await api.renameFile(it.path, name);
    refresh();
  } catch (e) {
    toast(errMsg(e), "err");
  }
}

async function remove(it: LibraryItem) {
  const ok = await confirmDialog("Delete recording?", `"${it.name}" will be moved to the Recycle Bin.`, "Delete", true);
  if (!ok) return;
  try {
    await api.deleteFile(it.path);
    items = items.filter((x) => x.path !== it.path);
    renderShell();
  } catch (e) {
    toast(errMsg(e), "err");
  }
}

export async function importVideo() {
  const p = await api.pickVideo();
  if (p) openInEditor(p);
}
