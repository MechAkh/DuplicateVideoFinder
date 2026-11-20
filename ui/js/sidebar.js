// Sidebar: folder list (drop zone, Add, Remove, Delete key), options,
// theme, the FFmpeg line and the Scan / Cancel button.
import { $, h, icon } from "./dom.js";
import { state, subscribe } from "./state.js";
import { formatCount, formatSize } from "./format.js";

export function initSidebar(app) {
  const list = $("#folder-list");
  const removeBtn = $("#remove-folder");
  const scanBtn = $("#scan-btn");
  const recursive = $("#opt-recursive");
  const cache = $("#opt-cache");
  const cut = $("#opt-cut");
  const thr = $("#opt-threshold");
  const thrOut = $("#threshold-out");

  $("#add-folders").addEventListener("click", () => app.pickFolders());
  removeBtn.addEventListener("click", () => app.removeFolder(state.selectedFolder));
  $("#clear-cache").addEventListener("click", () => app.clearCache());
  scanBtn.addEventListener("click", () => (state.scanning ? app.cancelScan() : app.startScan()));

  recursive.addEventListener("change", () => app.changeSetting({ recursive: recursive.checked }));
  cache.addEventListener("change", () => app.changeSetting({ useCache: cache.checked }));
  cut.addEventListener("change", () => app.changeSetting({ findCutCopies: cut.checked }));
  thr.addEventListener("input", () => {
    paintThreshold(Number(thr.value));
    app.changeThreshold(Number(thr.value));
  });
  for (const r of document.querySelectorAll('input[name="theme"]')) {
    r.addEventListener("change", () => { if (r.checked) app.changeSetting({ theme: r.value }); });
  }

  // folder list: selection with the mouse and the arrows, Delete removes
  list.addEventListener("click", (e) => {
    const item = e.target.closest(".folder");
    if (!item) return;
    app.selectFolder(Number(item.dataset.i));
  });
  list.addEventListener("keydown", (e) => {
    const n = state.folders.length;
    if (!n) return;
    const i = state.selectedFolder;
    if (e.key === "ArrowDown") { e.preventDefault(); app.selectFolder(Math.min(n - 1, i + 1)); }
    else if (e.key === "ArrowUp") { e.preventDefault(); app.selectFolder(Math.max(0, i - 1)); }
    else if (e.key === "Home") { e.preventDefault(); app.selectFolder(0); }
    else if (e.key === "End") { e.preventDefault(); app.selectFolder(n - 1); }
    else if (e.key === "Delete" || e.key === "Backspace") { e.preventDefault(); e.stopPropagation(); if (i >= 0) app.removeFolder(i); }
  });
  list.addEventListener("focus", () => { if (state.selectedFolder < 0 && state.folders.length) app.selectFolder(0); });

  function paintThreshold(v) {
    thrOut.textContent = `${v}%`;
    const lo = Number(thr.min), hi = Number(thr.max);
    thr.style.setProperty("--fill", `${((v - lo) / (hi - lo)) * 100}%`);
  }

  function renderFolders() {
    $("#folder-count").textContent = state.folders.length ? formatCount(state.folders.length) : "";
    if (!state.folders.length) {
      list.replaceChildren(h("div", { class: "folders-empty" }, icon("drop", 22), h("span", null, "Drop folders here"), h("span", null, "or use Add folders")));
      list.removeAttribute("aria-activedescendant");
    } else {
      list.replaceChildren(...state.folders.map((f, i) => h("div", {
        class: "folder", role: "option", id: `folder-${i}`, title: f,
        "aria-selected": i === state.selectedFolder ? "true" : "false", dataset: { i: String(i) },
      }, f)));
      if (state.selectedFolder >= 0) {
        list.setAttribute("aria-activedescendant", `folder-${state.selectedFolder}`);
        document.getElementById(`folder-${state.selectedFolder}`)?.scrollIntoView({ block: "nearest" });
      }
    }
    removeBtn.disabled = state.selectedFolder < 0;
  }

  function renderSettings() {
    const s = state.settings;
    if (!s) return;
    recursive.checked = s.recursive;
    cache.checked = s.useCache;
    cut.checked = s.findCutCopies;
    if (document.activeElement !== thr) thr.value = String(s.threshold);
    paintThreshold(Number(thr.value));
    for (const r of document.querySelectorAll('input[name="theme"]')) r.checked = r.value === s.theme;
  }

  function renderCache() {
    const c = state.cache;
    $("#cache-stats").textContent = c.rows ? `${formatCount(c.rows)} files, ${formatSize(c.bytes)}` : "empty";
    $("#clear-cache").disabled = !c.rows || state.scanning;
  }

  function renderFfmpeg() {
    const el = $("#ffmpeg-line");
    const f = state.ffmpeg;
    if (!f) return;
    el.classList.toggle("missing", !f.found);
    if (f.found) {
      const v = (f.version || "").split("-")[0];
      el.textContent = `FFmpeg ${v}${state.settings?.ffmpegDir ? ", own folder" : ", found automatically"}`;
      el.title = `${f.ffmpegPath || ""}\n${f.ffprobePath || ""}`;
    } else {
      el.textContent = "FFmpeg not found";
      el.title = f.error || "";
    }
  }

  function renderScan() {
    $("#side-body").disabled = state.scanning;
    const n = state.folders.length;
    if (state.scanning) {
      scanBtn.textContent = "Cancel scan";
      scanBtn.className = "btn big cancel-scan";
      scanBtn.disabled = false;
    } else {
      scanBtn.className = "btn primary big";
      scanBtn.textContent = !n ? "Add a folder to scan" : `Scan ${n === 1 ? "1 folder" : `${formatCount(n)} folders`}`;
      scanBtn.disabled = !n || !state.ffmpeg?.found;
    }
  }

  subscribe((k) => {
    if (k.has("folders") || k.has("selectedFolder")) renderFolders();
    if (k.has("settings")) { renderSettings(); renderFfmpeg(); }
    if (k.has("cache") || k.has("scanning")) renderCache();
    if (k.has("ffmpeg")) renderFfmpeg();
    if (k.has("folders") || k.has("scanning") || k.has("ffmpeg")) renderScan();
  });
  renderFolders(); renderSettings(); renderCache(); renderFfmpeg(); renderScan();
}
