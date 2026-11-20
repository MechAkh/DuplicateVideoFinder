// Boot and app-level actions: settings, folders, scan, events, drag and drop.
import { initApi, invoke, listen, onDragDrop, mockExtras, isMock, errText } from "./api.js";
import { $, icon, debounce } from "./dom.js";
import { state, set, subscribe } from "./state.js";
import { formatSize, formatDuration, plural } from "./format.js";
import { initSidebar } from "./sidebar.js";
import { initPanels } from "./panels.js";
import { initResults } from "./results.js";
import { info, toast } from "./dialogs.js";
import "./contextmenu.js";

let results = null;

// ---------- settings ----------
const saveSettings = debounce(async () => {
  try {
    const s = await invoke("save_settings", { settings: { ...state.settings } });
    // keep values the user changed while the save was in flight (the two sliders)
    set({ settings: { ...s, threshold: state.settings.threshold, tileSize: state.settings.tileSize ?? s.tileSize } });
  } catch (e) { toast({ kind: "error", text: `Could not save the settings: ${errText(e)}` }); }
}, 300);

function applyTheme(theme) {
  document.documentElement.dataset.theme = theme === "light" || theme === "system" ? theme : "dark";
}

const regroupSoon = debounce(() => results.regroup(true), 150);

const app = {
  changeSetting(patch) {
    set({ settings: { ...state.settings, ...patch } });
    if (patch.theme) applyTheme(patch.theme);
    saveSettings();
  },
  changeThreshold(v) {
    state.settings = { ...state.settings, threshold: v };
    regroupSoon();
    saveSettings();
  },
  setFilter(text) {
    if (!text) results.clearFilterInput();
    set({ filter: text });
  },

  // ---------- folders ----------
  addFolders(paths) {
    const have = new Set(state.folders.map((f) => f.toLowerCase()));
    const add = paths.filter((p) => p && !have.has(p.toLowerCase()) && (have.add(p.toLowerCase()), true));
    if (!add.length) return 0;
    const folders = [...state.folders, ...add];
    set({ folders, selectedFolder: folders.length - 1 });
    return add.length;
  },
  async pickFolders() {
    if (state.scanning) return;
    try {
      const paths = await invoke("pick_folders");
      if (paths.length) app.addFolders(paths);
    } catch (e) { toast({ kind: "error", text: `Could not open the folder dialog: ${errText(e)}` }); }
  },
  removeFolder(i) {
    if (state.scanning || i < 0 || i >= state.folders.length) return;
    const folders = state.folders.filter((_, k) => k !== i);
    set({ folders, selectedFolder: folders.length ? Math.min(i, folders.length - 1) : -1 });
  },
  selectFolder(i) { set({ selectedFolder: i }); },

  async clearCache() {
    try {
      const c = await invoke("clear_cache");
      set({ cache: c });
      toast({ text: "Cache cleared. The next scan reads every file again." });
    } catch (e) { toast({ kind: "error", text: `Could not clear the cache: ${errText(e)}` }); }
  },

  // ---------- scan ----------
  async startScan() {
    if (state.scanning || !state.folders.length) return;
    saveSettings.flush();
    const s = state.settings;
    try {
      await invoke("start_scan", {
        folders: state.folders.slice(), recursive: s.recursive, useCache: s.useCache,
        findCutCopies: s.findCutCopies, threshold: s.threshold,
      });
      state.ticked.clear();
      set({ scanning: true, progress: null, scanCut: s.findCutCopies, results: null, filter: "", focus: null, lastSummary: null });
      results.clearFilterInput();
    } catch (e) { toast({ kind: "error", text: `The scan did not start: ${errText(e)}` }); }
  },
  async cancelScan() {
    try { await invoke("cancel_scan"); } catch (e) { toast({ kind: "error", text: `Could not cancel: ${errText(e)}` }); }
  },
  async showErrors() {
    try {
      const errs = await invoke("get_errors");
      const kind = { unreadable: "Unreadable", no_video: "No video stream", no_duration: "No duration", too_few_frames: "Too few frames", timeout: "Timed out", io: "Read error", other: "Other" };
      await info(errs.length ? plural(errs.length, "file could not be read", "files could not be read") : "No unreadable files",
        errs.length ? "These files were skipped. The rest of the scan is not affected." : null,
        errs.map((e) => ({ main: e.path, sub: `${kind[e.kind] || e.kind}: ${e.message}` })));
    } catch (e) { toast({ kind: "error", text: `Could not load the list: ${errText(e)}` }); }
  },

  // ---------- ffmpeg ----------
  async chooseFfmpeg() {
    try {
      const paths = await invoke("pick_folders");
      if (!paths.length) return;
      set({ settings: { ...state.settings, ffmpegDir: paths[0] } });
      saveSettings.cancel();
      const s = await invoke("save_settings", { settings: { ...state.settings } });
      set({ settings: s });
      await app.recheckFfmpeg();
    } catch (e) { toast({ kind: "error", text: errText(e) }); }
  },
  async recheckFfmpeg() {
    try {
      const st = await invoke("get_app_state");
      set({ ffmpeg: st.ffmpeg });
      toast(st.ffmpeg.found ? { kind: "success", text: `FFmpeg found: ${st.ffmpeg.version || st.ffmpeg.ffmpegPath}` } : { kind: "error", text: st.ffmpeg.error || "FFmpeg is still not found." });
    } catch (e) { toast({ kind: "error", text: errText(e) }); }
  },

  onStageMode(mode) {
    if (results) results.show(mode === "list");
  },
};

async function onFinished(f) {
  set({ scanning: false, progress: null });
  if (f.status === "done") {
    try {
      const r = await invoke("get_results", { threshold: state.settings.threshold, sort: state.settings.sort });
      set({ lastSummary: f.summary });
      results.applyResults(r, false);
      const s = f.summary;
      if (s) {
        toast({ kind: "success", text: s.groups
          ? `Found ${plural(s.groups, "group", "groups")} with ${plural(s.duplicates, "duplicate", "duplicates")} in ${plural(s.videos, "video", "videos")}. ${formatSize(s.reclaimableBytes)} can be freed.`
          : `No duplicates in ${plural(s.videos, "video", "videos")}. The scan took ${formatDuration(s.elapsedSecs)}.` });
      }
    } catch (e) { toast({ kind: "error", text: `Could not load the results: ${errText(e)}` }); }
    invoke("get_app_state").then((st) => set({ cache: st.cache })).catch(() => {});
  } else if (f.status === "cancelled") {
    toast({ text: "Scan cancelled. Nothing was changed." });
  } else {
    await info("The scan failed", f.message || "The scan stopped with an unknown error.");
  }
}

// ---------- drag and drop ----------
function installDrop() {
  const veil = $("#drop-veil");
  onDragDrop(async (p) => {
    if (p.type === "enter" || p.type === "over") { if (!state.scanning) veil.hidden = false; return; }
    veil.hidden = true;
    if (p.type !== "drop" || !p.paths?.length) return;
    if (state.scanning) { toast({ text: "Wait for the scan to finish, then drop the folders again." }); return; }
    try {
      const dirs = await invoke("normalize_dropped", { paths: p.paths });
      const n = app.addFolders(dirs);
      toast({ text: n ? `Added ${plural(n, "folder", "folders")}.` : "These folders are already in the list." });
    } catch (e) { toast({ kind: "error", text: `Could not add the dropped items: ${errText(e)}` }); }
  });
}

function fillIcons() {
  for (const el of document.querySelectorAll("[data-icon]")) {
    el.replaceChildren(icon(el.dataset.icon, el.classList.contains("veil-ico") ? 40 : 16));
  }
}

async function boot() {
  fillIcons();
  await initApi();
  const st = await invoke("get_app_state");
  applyTheme(st.settings.theme);
  $("#app-version").textContent = `Version ${st.appVersion}`;
  set({
    appVersion: st.appVersion, ffmpeg: st.ffmpeg, settings: st.settings, cache: st.cache,
    scanning: st.scanning, scanCut: st.settings.findCutCopies,
    folders: mockExtras()?.initialFolders || [], selectedFolder: -1,
  });
  initSidebar(app);
  results = initResults(app);
  initPanels(app);

  await listen("scan://progress", (p) => set({ progress: p, scanning: true }));
  await listen("scan://finished", onFinished);
  installDrop();

  if (st.hasResults && !st.scanning) {
    try { results.applyResults(await invoke("get_results", { threshold: st.settings.threshold, sort: st.settings.sort }), false); }
    catch (e) { toast({ kind: "error", text: `Could not load the results: ${errText(e)}` }); }
  }

  if (isMock) {
    window.addEventListener("mock-action", (e) => {
      const m = mockExtras().memberById(e.detail.id);
      const what = e.detail.cmd === "open_file" ? "open in the default player" : "show in Explorer";
      toast({ text: `Mock backend: would ${what}: ${m ? m.name : e.detail.id}` });
    });
  }
}

subscribe(() => {});
boot().catch((e) => {
  console.error(e);
  toast({ kind: "error", text: `The app could not start: ${errText(e)}` });
});
