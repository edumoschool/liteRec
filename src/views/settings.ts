import { api } from "../api";
import { on, store, updateSettings } from "../store";
import { $, errMsg, h, icon, select, seg, toast, toggle } from "../ui";

let root: HTMLElement;

export function initSettings() {
  root = $("#view-settings");
  render();
  on("encoders", render);
}

function render() {
  const s = store.settings;
  const encs = store.encoders;
  const encOpts: [string, string][] = [["auto", "Automatic (best available)"], ...(encs ?? []).map((e) => [e.id, e.label] as [string, string])];
  const outInput = h("input", { type: "text", value: s.output_dir, readonly: true }) as HTMLInputElement;

  root.replaceChildren(
    h("div", { class: "page" },
      h("div", { class: "page-head" }, h("h1", null, "Settings")),
      h("div", { class: "set-grid" },
        h("div", { class: "card" },
          h("h3", null, "Storage"),
          h("div", { class: "field", style: { marginTop: 0 } }, h("label", null, "Save recordings to"),
            h("div", { class: "path-row" }, outInput,
              h("button", { class: "btn", onclick: async () => {
                const f = await api.pickFolder();
                if (f) { updateSettings({ output_dir: f }); render(); }
              } }, "Change…"),
              h("button", { class: "btn icon", title: "Open folder", onclick: () => api.reveal(s.output_dir) }, icon("folder")))),
          h("div", { class: "opt", style: { marginTop: "12px", borderTop: "1px solid var(--line)" } },
            h("div", { class: "t" }, "Preview cache", h("small", null, "Thumbnails, filmstrips and waveforms. Safe to clear.")),
            h("button", { class: "btn sm", onclick: async () => { await api.clearCache(); toast("Cache cleared", "ok", 2000); } }, "Clear"))),
        h("div", { class: "card" },
          h("h3", null, "Recording"),
          h("div", { class: "opt" },
            h("div", { class: "t" }, "Countdown before recording"),
            seg<number>([[0, "Off"], [3, "3 s"], [5, "5 s"]], s.countdown, (v) => updateSettings({ countdown: v }))),
          h("div", { class: "opt" },
            h("div", { class: "t" }, "Hide main window while recording", h("small", null, "A small control bar stays on top — it never appears in your recording")),
            toggle(s.hide_on_record, (v) => updateSettings({ hide_on_record: v }))),
          h("div", { class: "opt" },
            h("div", { class: "t" }, "Video encoder",
              h("small", null, encs === null ? "Detecting hardware encoders…" :
                encs.some((e) => e.hardware) ? "GPU encoding keeps CPU usage very low." : "No GPU encoder found — using fast CPU encoding.")),
            h("div", { class: "row" },
              select(encOpts, s.encoder, (v) => updateSettings({ encoder: v }), { style: { width: "220px" } }),
              h("button", { class: "btn icon", title: "Detect again", onclick: async (e: Event) => {
                const b = e.currentTarget as HTMLButtonElement;
                b.disabled = true;
                try { store.encoders = await api.reprobeEncoders(); render(); } catch (err) { toast(errMsg(err), "err"); }
                b.disabled = false;
              } }, icon("refresh"))))),
        h("div", { class: "card" },
          h("h3", null, "Keyboard shortcuts"),
          h("div", { class: "kv", style: { fontSize: "13px", gap: "8px 20px" } },
            h("span", null, "Start / stop recording (global)"), h("span", null, h("span", { class: "kbd" }, "Ctrl+Alt+R")),
            h("span", null, "Pause / resume (global)"), h("span", null, h("span", { class: "kbd" }, "Ctrl+Alt+P")),
            h("span", null, "Editor: play / pause"), h("span", null, h("span", { class: "kbd" }, "Space")),
            h("span", null, "Editor: split · delete clip"), h("span", null, h("span", { class: "kbd" }, "S"), " ", h("span", { class: "kbd" }, "Del")),
            h("span", null, "Editor: frame step · 1 s step"), h("span", null, h("span", { class: "kbd" }, "← →"), " ", h("span", { class: "kbd" }, "Shift+← →")),
            h("span", null, "Editor: crop · undo · redo · export"), h("span", null, h("span", { class: "kbd" }, "C"), " ", h("span", { class: "kbd" }, "Ctrl+Z"), " ", h("span", { class: "kbd" }, "Ctrl+Y"), " ", h("span", { class: "kbd" }, "Ctrl+E")))),
        h("div", { class: "card" },
          h("h3", null, "About"),
          h("div", { class: "kv", style: { fontSize: "13px", gap: "6px 20px" } },
            h("span", null, "LiteRec Studio"), h("span", null, store.boot.version),
            h("span", null, "FFmpeg"), h("span", null, store.boot.ffmpeg_version ?? "not found"),
            h("span", null, "Displays"), h("span", null, String(store.boot.displays.length)),
            h("span", null, "CPU threads"), h("span", null, String(store.boot.cpu_cores))),
          h("p", { class: "mini", style: { marginTop: "12px" } },
            "This software uses FFmpeg (https://ffmpeg.org), licensed under the GNU GPL v3. FFmpeg is a trademark of Fabrice Bellard.")))),
  );
}
