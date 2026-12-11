import { api, type Bootstrap, type EncoderInfo, type RecState, type Settings } from "./api";
import { debounce, errMsg, toast } from "./ui";

type Listener = (data?: any) => void;
const listeners = new Map<string, Set<Listener>>();

export function on(ev: string, fn: Listener) {
  if (!listeners.has(ev)) listeners.set(ev, new Set());
  listeners.get(ev)!.add(fn);
}
export function emit(ev: string, data?: any) {
  listeners.get(ev)?.forEach((f) => f(data));
}

export const store = {
  boot: null as unknown as Bootstrap,
  settings: null as unknown as Settings,
  encoders: null as EncoderInfo[] | null,
  rec: null as unknown as RecState,
  view: "record",
};

const persist = debounce(() => {
  api.saveSettings(store.settings).catch((e) => toast(errMsg(e), "err"));
}, 250);

export function updateSettings(patch: Partial<Settings>) {
  Object.assign(store.settings, patch);
  persist();
  emit("settings");
}

export function goto(view: string) {
  store.view = view;
  document.querySelectorAll<HTMLElement>(".nav").forEach((b) => b.classList.toggle("active", b.dataset.view === view));
  document.querySelectorAll<HTMLElement>(".view").forEach((v) => v.classList.toggle("active", v.id === `view-${view}`));
  emit("view", view);
}

export function activeEncoder(): EncoderInfo {
  const list = store.encoders ?? [];
  const pref = store.settings.encoder;
  return (
    list.find((e) => e.id === pref) ??
    list.find((e) => e.hardware) ??
    list.find((e) => e.id === "libx264") ?? { id: "libx264", label: "CPU (x264)", hardware: false }
  );
}

export function isBusy(): boolean {
  const s = store.rec?.status;
  return s === "countdown" || s === "recording" || s === "paused" || s === "finalizing";
}
