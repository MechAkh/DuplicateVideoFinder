// Results: the summary toolbar, the selection bar (auto-select, Select all,
// Clear, Undo, Delete), the group list, the context menu and the delete flow.
import { $, h, debounce } from "./dom.js";
import { invoke, errText } from "./api.js";
import { state, set, touch, subscribe, pruneTicks, memberIndex, tickedSummary } from "./state.js";
import { formatSize, formatCount, plural } from "./format.js";
import { GroupList } from "./grouplist.js";
import { installKeyboard } from "./keyboard.js";
import { openMenu, menuOpen } from "./contextmenu.js";
import { ask, toast } from "./dialogs.js";
import { stopPlayback } from "./tile.js";

export const CRITERIA = [
  ["smaller_size", "Smaller file size"], ["larger_size", "Larger file size"],
  ["lower_resolution", "Lower resolution"], ["higher_resolution", "Higher resolution"],
  ["shorter_duration", "Shorter duration"], ["longer_duration", "Longer duration"],
  ["older_date", "Older date"], ["newer_date", "Newer date"],
  ["lower_bitrate", "Lower bit rate"], ["higher_bitrate", "Higher bit rate"],
];

export function initResults(app) {
  const scroller = $("#glist");
  const toolbar = $("#toolbar");
  const actionbar = $("#actionbar");
  const sortSel = $("#sort");
  const critSel = $("#criterion");
  const filter = $("#filter");
  const delBtn = $("#delete-btn");
  const undoBtn = $("#undo-btn");
  critSel.replaceChildren(...CRITERIA.map(([v, l]) => h("option", { value: v }, l)));

  let busy = false;
  let lastFocusEl = null;

  const isTicked = (id) => state.ticked.has(id);

  function toggle(id) {
    if (state.ticked.has(id)) state.ticked.delete(id); else state.ticked.add(id);
    touch("ticked");
  }

  function setFocus(pos, el) {
    state.focus = pos;
    lastFocusEl = el;
    el.focus({ preventScroll: true });
  }

  const memberById = (id) => memberIndex().get(id)?.m;
  const open = (id) => invoke("open_file", { id }).catch((e) => toast({ kind: "error", text: `Could not open the file: ${errText(e)}` }));
  const reveal = (id) => invoke("reveal_file", { id }).catch((e) => toast({ kind: "error", text: `Could not show the file: ${errText(e)}` }));
  const copyPath = (id) => {
    const m = memberById(id);
    if (!m) return;
    invoke("copy_text", { text: m.path })
      .then(() => toast({ text: "Path copied" }))
      .catch((e) => toast({ kind: "error", text: `Could not copy the path: ${errText(e)}` }));
  };

  function menuAt(id, x, y, returnTo) {
    const on = state.ticked.has(id);
    openMenu(x, y, [
      { label: "Open", hint: "Enter", run: () => open(id) },
      { label: "Show in Explorer", run: () => reveal(id) },
      { label: "Copy path", run: () => copyPath(id) },
      { label: on ? "Untick" : "Tick", hint: "Space", run: () => toggle(id) },
    ], returnTo || lastFocusEl);
  }

  const list = new GroupList(scroller, {
    ticked: isTicked,
    toggle,
    open,
    menu: (id, x, y) => menuAt(id, x, y, document.activeElement),
    focusTile: (el) => setFocus({ g: Number(el.dataset.g), m: Number(el.dataset.m) }, el),
  });

  installKeyboard({
    scroller, list,
    getGroups: () => state.view,
    getFocus: () => state.focus,
    setFocus, toggle, open, menuAt,
    stopPlayback,
  });

  // Delete opens the confirmation from anywhere in the results (not in inputs or the folder list).
  document.addEventListener("keydown", (e) => {
    if (e.key !== "Delete" || menuOpen() || document.querySelector("dialog[open]")) return;
    const t = e.target;
    if (t.closest && (t.closest("input, select, textarea, #folder-list"))) return;
    if (!state.results || state.scanning) return;
    e.preventDefault();
    requestDelete();
  });

  // ---- toolbar ----
  sortSel.addEventListener("change", () => { app.changeSetting({ sort: sortSel.value }); regroup(false); });
  critSel.addEventListener("change", () => app.changeSetting({ autoselect: critSel.value }));
  const applyFilter = debounce(() => app.setFilter(filter.value), 120);
  filter.addEventListener("input", applyFilter);
  filter.addEventListener("keydown", (e) => { if (e.key === "Escape" && filter.value) { e.preventDefault(); filter.value = ""; app.setFilter(""); } });

  $("#apply-auto").addEventListener("click", async () => {
    try {
      const ids = await invoke("autoselect", { criterion: critSel.value, threshold: state.settings.threshold });
      state.ticked = new Set(ids);
      pruneTicks();
      touch("ticked");
      const label = CRITERIA.find(([v]) => v === critSel.value)[1].toLowerCase();
      toast({ text: `Ticked ${plural(state.ticked.size, "file", "files")} with ${label}. Each group keeps one file.` });
    } catch (e) { toast({ kind: "error", text: `Auto-select failed: ${errText(e)}` }); }
  });
  $("#select-all").addEventListener("click", () => {
    for (const g of state.view) for (const m of g.members) if (m.relation !== "reference") state.ticked.add(m.id);
    touch("ticked");
  });
  $("#clear-sel").addEventListener("click", () => { state.ticked.clear(); touch("ticked"); });
  delBtn.addEventListener("click", () => requestDelete());
  undoBtn.addEventListener("click", () => undo());

  // ---- regroup (Min match, sort) ----
  let regroupSeq = 0;
  async function regroup(keepScroll = true) {
    if (!state.results || state.scanning) return;
    const seq = ++regroupSeq;
    try {
      const r = await invoke("get_results", { threshold: state.settings.threshold, sort: state.settings.sort });
      if (seq !== regroupSeq) return;
      applyResults(r, keepScroll);
    } catch (e) { toast({ kind: "error", text: `Could not rebuild the groups: ${errText(e)}` }); }
  }

  function applyResults(r, keepScroll = true) {
    // keep the focus on the same file when it is still there
    const f = state.focus && state.view[state.focus.g]?.members[state.focus.m];
    const focusId = f ? f.id : null;
    set({ results: r, errorCount: r.errorCount });
    pruneTicks();
    let pos = null;
    if (focusId != null) {
      state.view.some((g, gi) => g.members.some((m, mi) => (m.id === focusId ? (pos = { g: gi, m: mi }) : false)));
    }
    state.focus = pos;
    list.setGroups(state.view, keepScroll);
    touch("ticked");
  }

  // ---- delete flow ----
  async function requestDelete() {
    if (busy || !state.results) return;
    const idx = memberIndex();
    const ids = [...state.ticked].filter((id) => idx.has(id));
    if (!ids.length) { toast({ text: "Tick the files to move to the Recycle Bin first." }); return; }
    const whole = state.results.groups.filter((g) => g.members.every((m) => state.ticked.has(m.id)));
    if (whole.length) {
      const ok = await ask({
        title: whole.length === 1 ? "Every file in 1 group is ticked" : `Every file in ${formatCount(whole.length)} groups is ticked`,
        warn: whole.length === 1 ? "Nothing would be kept from this group." : "Nothing would be kept from these groups.",
        items: whole.slice(0, 6).map((g) => ({ main: g.members[0].name, sub: `${plural(g.members.length, "file", "files")}, all ticked` })),
        more: whole.length > 6 ? `and ${formatCount(whole.length - 6)} more groups` : null,
        cancelText: "Go back", okText: "Continue anyway",
      });
      if (!ok) return;
    }
    const sum = tickedSummary();
    const tickedMembers = [];
    for (const g of state.results.groups) for (const m of g.members) if (state.ticked.has(m.id)) tickedMembers.push(m);
    const ok = await ask({
      title: `Move ${plural(sum.n, "file", "files")} (${formatSize(sum.bytes)}) to the Recycle Bin?`,
      text: "You can undo this until the next scan. A file that cannot go to the Recycle Bin stays where it is.",
      items: tickedMembers.slice(0, 5).map((m) => ({ main: m.name, sub: m.folder })),
      more: tickedMembers.length > 5 ? `and ${formatCount(tickedMembers.length - 5)} more` : null,
      okText: "Move to Recycle Bin", danger: true,
    });
    if (!ok) return;
    busy = true; delBtn.disabled = true;
    stopPlayback();
    try {
      const res = await invoke("recycle", { ids });
      applyResults(res.results, true);
      const details = res.refused.map((r) => `${r.path.split("\\").pop()}: ${r.reason}`);
      if (res.recycled) {
        toast({
          kind: res.refused.length ? "error" : "success",
          text: `Moved ${plural(res.recycled, "file", "files")} (${formatSize(res.freedBytes)}) to the Recycle Bin.` +
            (res.refused.length ? ` ${plural(res.refused.length, "file was", "files were")} left in place:` : ""),
          details, action: res.results.undoAvailable ? { label: "Undo", run: undo } : null,
        });
      } else {
        toast({ kind: "error", text: `No files were moved. ${plural(res.refused.length, "file was", "files were")} left in place:`, details });
      }
    } catch (e) {
      toast({ kind: "error", text: `Could not move the files: ${errText(e)}` });
    } finally { busy = false; renderSelection(); }
  }

  async function undo() {
    if (busy) return;
    busy = true;
    try {
      const res = await invoke("undo_recycle");
      applyResults(res.results, true);
      toast({
        kind: res.failed.length ? "error" : "success",
        text: `Restored ${plural(res.restored, "file", "files")} from the Recycle Bin.` + (res.failed.length ? ` ${plural(res.failed.length, "file", "files")} could not be restored:` : ""),
        details: res.failed.map((f) => `${f.path.split("\\").pop()}: ${f.reason}`),
      });
    } catch (e) {
      toast({ kind: "error", text: `Undo failed: ${errText(e)}` });
    } finally { busy = false; renderSelection(); }
  }

  // ---- rendering ----
  function renderSummary() {
    const r = state.results;
    if (!r) return;
    const groups = r.groups.length;
    const dups = r.groups.reduce((a, g) => a + g.members.length - 1, 0);
    const filtered = state.filter.trim() && state.view.length !== groups;
    const parts = [
      h("span", null, h("span", { class: "big-num" }, formatCount(filtered ? state.view.length : groups)), " ", filtered ? `of ${formatCount(groups)} groups` : groups === 1 ? "group" : "groups"),
      h("span", { class: "stat" }, h("strong", null, formatCount(dups)), dups === 1 ? " duplicate" : " duplicates"),
      h("span", { class: "stat" }, h("strong", null, formatSize(r.totalReclaimableBytes)), " reclaimable"),
    ];
    if (state.errorCount) {
      const b = h("button", { class: "link-btn", type: "button" }, plural(state.errorCount, "unreadable file", "unreadable files"));
      b.addEventListener("click", () => app.showErrors());
      parts.push(b);
    }
    $("#summary").replaceChildren(...parts);
  }

  function renderSelection() {
    const sum = tickedSummary();
    $("#sel-summary").replaceChildren(...(sum.n ? [h("strong", null, plural(sum.n, "file", "files")), ` ticked, ${formatSize(sum.bytes)}`] : ["Nothing ticked"]));
    delBtn.disabled = busy || !sum.n;
    $("#delete-label").textContent = sum.n ? `Delete ${formatCount(sum.n)}` : "Delete";
    delBtn.title = "Move the ticked files to the Recycle Bin (Delete)";
    const r = state.results;
    undoBtn.disabled = busy || !r || !r.undoAvailable;
    undoBtn.title = r && r.undoAvailable ? `Restore the ${plural(r.undoCount, "file", "files")} of the last delete` : "Nothing to undo";
  }

  function renderSettings() {
    const s = state.settings;
    if (!s) return;
    sortSel.value = s.sort;
    critSel.value = s.autoselect;
  }

  subscribe((k) => {
    if (k.has("settings")) renderSettings();
    if (k.has("results") || k.has("view") || k.has("errorCount")) renderSummary();
    if (k.has("ticked")) { list.refreshTicks(isTicked); renderSelection(); }
    if (k.has("results")) renderSelection();
    if (k.has("filter") && !k.has("results")) { state.focus = null; list.setGroups(state.view, false); }
  });
  renderSettings();

  return {
    regroup,
    applyResults,
    show(on) {
      scroller.hidden = !on;
      toolbar.hidden = !state.results || state.scanning;
      actionbar.hidden = !state.results || state.scanning;
      if (on) list.onResize();
    },
    clearFilterInput() { filter.value = ""; },
    list,
  };
}
