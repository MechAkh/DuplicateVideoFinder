// The stage panels that are not the group list: first run, ready to scan,
// scanning progress, no results, and the missing-FFmpeg banner.
import { $, h, icon } from "./dom.js";
import { state, subscribe } from "./state.js";
import { formatCount, formatDuration, formatSize, formatPercent, plural, elideMiddle } from "./format.js";

const PHASES = [
  ["discovering", "Finding files"],
  ["hashing", "Exact copies"],
  ["fingerprinting", "Fingerprints"],
  ["audio", "Soundtracks"],
  ["comparing", "Comparing"],
];
const PHASE_TITLE = {
  discovering: "Finding video files",
  hashing: "Checking for exact copies",
  fingerprinting: "Fingerprinting videos",
  audio: "Matching soundtracks",
  comparing: "Comparing videos",
};

export function initPanels(app) {
  const panel = $("#panel");
  const banner = $("#banner");
  let mode = null;
  let scanEls = null;

  function firstRun() {
    const add = h("button", { class: "btn primary", type: "button" }, icon("plus", 16), "Add folders");
    add.addEventListener("click", () => app.pickFolders());
    return h("div", { class: "panel" },
      h("div", { class: "hero" },
        icon("drop", 52),
        h("h1", null, "Drop folders here to find duplicate videos"),
        h("p", null, "Folders, drives and network shares all work. Dropping a file adds the folder it is in."),
        add),
      h("ol", { class: "steps" },
        h("li", null, h("strong", null, "Add folders"), h("span", null, "Everything inside them is searched.")),
        h("li", null, h("strong", null, "Scan"), h("span", null, "A second scan reuses the cache and is much faster.")),
        h("li", null, h("strong", null, "Review and recycle"), h("span", null, "Ticked copies go to the Recycle Bin, with Undo."))));
  }

  function ready() {
    const s = state.settings;
    const n = state.folders.length;
    const scan = h("button", { class: "btn primary", type: "button", disabled: !state.ffmpeg?.found || null }, "Scan now");
    scan.addEventListener("click", () => app.startScan());
    return h("div", { class: "panel" }, h("div", { class: "card" },
      h("h1", null, `Scan ${n === 1 ? "1 folder" : `${formatCount(n)} folders`} for duplicate videos`),
      h("dl", { class: "kv" },
        h("dt", null, "Subfolders"), h("dd", null, s.recursive ? "Included" : "Not included"),
        h("dt", null, "Cache"), h("dd", null, s.useCache ? (state.cache.rows ? `On, ${formatCount(state.cache.rows)} files known` : "On") : "Off, every file is read again"),
        h("dt", null, "Cut copies"), h("dd", null, s.findCutCopies ? "On, slower: checks the soundtracks too" : "Off"),
        h("dt", null, "Min match"), h("dd", null, `${s.threshold}%, can be changed after the scan`)),
      h("div", { class: "row" }, scan, h("span", { class: "hint" }, "You can drop more folders anywhere on the window."))));
  }

  function noResults() {
    const sum = state.lastSummary;
    const filtered = state.results && state.results.groups.length > 0;
    if (filtered) {
      const clear = h("button", { class: "btn", type: "button" }, "Clear the filter");
      clear.addEventListener("click", () => app.setFilter(""));
      return h("div", { class: "panel" }, h("div", { class: "card" },
        h("h1", null, "No groups match the filter"),
        h("p", null, `No file path in the ${plural(state.results.groups.length, "group", "groups")} contains “${state.filter}”.`),
        h("div", { class: "row" }, clear)));
    }
    const thr = state.settings.threshold;
    return h("div", { class: "panel" }, h("div", { class: "card" },
      h("h1", null, "No duplicates found"),
      h("p", null, sum
        ? `${plural(sum.videos, "video was", "videos were")} compared in ${formatDuration(sum.elapsedSecs)}. None match at ${thr}% or more.`
        : `No videos match at ${thr}% or more.`),
      thr > 60 ? h("p", null, "Lower Min match to see looser matches. The groups are rebuilt at once, without a new scan.") : null,
      sum && sum.skippedOnline ? h("p", null, `${plural(sum.skippedOnline, "online-only file was", "online-only files were")} skipped. Make them available on this PC to include them.`) : null,
      sum && sum.errors ? errorsLink(sum.errors) : null));
  }

  function errorsLink(n) {
    const b = h("button", { class: "link-btn", type: "button" }, `Show the ${plural(n, "unreadable file", "unreadable files")}`);
    b.addEventListener("click", () => app.showErrors());
    return h("div", null, b);
  }

  function scanning() {
    const title = h("div", { class: "scan-title" }, "Starting the scan");
    const step = h("div", { class: "scan-step" }, " ");
    const pct = h("div", { class: "scan-pct" }, "");
    const phases = h("ol", { class: "phases", "aria-label": "Scan steps" });
    const barFill = h("b", { style: { width: "0%" } });
    const bar = h("div", { class: "bar indeterminate", role: "progressbar", "aria-label": "Scan progress", "aria-valuemin": "0", "aria-valuemax": "100" }, barFill);
    const counts = h("span", null, " ");
    const online = h("span", { class: "online", hidden: true, title: "Cloud files that are not on this PC (for example OneDrive “online-only” files). They are not downloaded or read." });
    const bytes = h("span", { class: "bytes" }, "");
    const fps = h("strong", null, "—"), mbs = h("strong", null, "—"), eta = h("strong", null, "—"), errs = h("strong", null, "0");
    const errBtn = h("button", { class: "link-btn", type: "button", hidden: true }, "Show list");
    errBtn.addEventListener("click", () => app.showErrors());
    const errBox = h("div", { class: "stat-box" }, h("span", null, "Unreadable files"), h("div", { class: "row" }, errs, errBtn));
    const current = h("div", { class: "current", "aria-live": "off" }, " ");
    const cancel = h("button", { class: "btn", type: "button" }, "Cancel scan");
    cancel.addEventListener("click", () => app.cancelScan());
    scanEls = { title, step, pct, phases, bar, barFill, counts, online, bytes, fps, mbs, eta, errs, errBtn, errBox, current };
    return h("div", { class: "panel", style: { maxWidth: "780px" } }, h("div", { class: "card scan" },
      h("div", { class: "scan-head" }, h("div", null, step, title), pct),
      phases,
      h("div", null, bar, h("div", { class: "bar-meta" }, counts, online, bytes)),
      h("div", { class: "stats" },
        h("div", { class: "stat-box" }, h("span", null, "Files per second"), fps),
        h("div", { class: "stat-box" }, h("span", null, "Read speed"), mbs),
        h("div", { class: "stat-box" }, h("span", null, "Time left"), eta),
        errBox),
      current,
      h("div", { class: "row" }, cancel)));
  }

  function updateScan() {
    if (!scanEls) return;
    const p = state.progress;
    const list = PHASES.filter(([k]) => k !== "audio" || state.scanCut);
    const idx = p ? list.findIndex(([k]) => k === p.phase) : -1;
    scanEls.phases.replaceChildren(...list.map(([, label], i) =>
      h("li", { class: i < idx ? "done" : i === idx ? "now" : "", "aria-current": i === idx ? "step" : null }, label)));
    if (!p) return;
    scanEls.step.textContent = `Step ${idx + 1} of ${list.length}`;
    scanEls.title.textContent = PHASE_TITLE[p.phase] || p.phase;
    const known = p.total > 0;
    const frac = known ? Math.min(1, p.done / p.total) : 0;
    scanEls.bar.classList.toggle("indeterminate", !known);
    scanEls.barFill.style.width = `${frac * 100}%`;
    if (known) scanEls.bar.setAttribute("aria-valuenow", String(Math.round(frac * 100)));
    else scanEls.bar.removeAttribute("aria-valuenow");
    scanEls.pct.textContent = known ? `${Math.floor(frac * 100)}%` : "";
    const unit = p.phase === "comparing" ? "pairs" : "files";
    scanEls.counts.textContent = known ? `${formatCount(p.done)} of ${formatCount(p.total)} ${unit}` : `${formatCount(p.done)} ${unit} found`;
    scanEls.bytes.textContent = p.bytesDone ? `${formatSize(p.bytesDone)} read` : "";
    const skipped = p.skipped || 0;
    scanEls.online.hidden = !skipped;
    scanEls.online.textContent = skipped ? plural(skipped, "online-only file skipped", "online-only files skipped") : "";
    scanEls.fps.textContent = p.filesPerSec ? p.filesPerSec.toFixed(1) : "—";
    scanEls.mbs.textContent = p.mbPerSec ? `${Math.round(p.mbPerSec)} MB/s` : "—";
    scanEls.eta.textContent = p.etaSecs == null ? "Estimating" : formatDuration(p.etaSecs);
    scanEls.errs.textContent = formatCount(p.errors);
    scanEls.errBtn.hidden = !p.errors;
    scanEls.errBox.classList.toggle("has-errors", p.errors > 0);
    const w = scanEls.current.clientWidth - 20;
    scanEls.current.textContent = p.current ? elideMiddle(p.current, w > 0 ? w : 600, `400 12px "Segoe UI Variable Text", "Segoe UI", system-ui, sans-serif`) : " ";
    scanEls.current.title = p.current || "";
  }

  function wantedMode() {
    if (state.scanning) return "scanning";
    if (state.results && state.view.length) return "list";
    if (state.results) return "none";
    return state.folders.length ? "ready" : "first";
  }

  function render(force) {
    const m = wantedMode();
    if (m === mode && !force) { if (m === "scanning") updateScan(); return; }
    mode = m;
    scanEls = null;
    if (m === "first") panel.replaceChildren(firstRun());
    else if (m === "ready") panel.replaceChildren(ready());
    else if (m === "none") panel.replaceChildren(noResults());
    else if (m === "scanning") { panel.replaceChildren(scanning()); updateScan(); }
    else panel.replaceChildren();
    app.onStageMode(m);
  }

  function renderBanner() {
    const f = state.ffmpeg;
    if (!f || f.found) { banner.replaceChildren(); banner.className = ""; return; }
    const choose = h("button", { class: "btn", type: "button" }, "Choose FFmpeg folder…");
    choose.addEventListener("click", () => app.chooseFfmpeg());
    const again = h("button", { class: "btn", type: "button" }, "Check again");
    again.addEventListener("click", () => app.recheckFfmpeg());
    banner.className = "banner";
    banner.setAttribute("role", "alert");
    banner.replaceChildren(icon("warn", 22),
      h("div", { class: "banner-text" },
        h("strong", null, "FFmpeg is needed to scan"),
        h("span", null, "Put ", h("code", null, "ffmpeg.exe"), " and ", h("code", null, "ffprobe.exe"), " next to the app or on PATH, or choose the folder that holds them."),
        f.error ? h("span", null, f.error) : null),
      h("div", { class: "banner-actions" }, choose, again));
  }

  subscribe((k) => {
    if (k.has("ffmpeg")) renderBanner();
    if (k.has("progress") && mode === "scanning") updateScan();
    // these change what the ready / empty panels say
    const content = k.has("folders") || k.has("settings") || k.has("cache") || k.has("ffmpeg") || k.has("lastSummary") || k.has("filter");
    if (k.has("scanning") || k.has("view") || k.has("results") || content) render(content && mode !== "list" && mode !== "scanning");
  });
  renderBanner();
  render(true);
}
