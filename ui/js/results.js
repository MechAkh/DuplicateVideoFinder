// Results: the summary toolbar, the selection bar (Keep rule, Auto-select,
// Select exact copies, Select all, Clear, Undo, Delete permanently, Delete),
// the group list, the context menu and the delete flows.
import { $, h, debounce } from "./dom.js";
import { invoke, errText } from "./api.js";
import { state, set, touch, subscribe, pruneTicks, memberIndex, tickedSummary } from "./state.js";
import { formatSize, formatCount, plural } from "./format.js";
import { GroupList } from "./grouplist.js";
import { TILE, normTileSize } from "./layout.js";
import { installKeyboard } from "./keyboard.js";
import { openMenu, menuOpen } from "./contextmenu.js";
import { ask, toast } from "./dialogs.js";
import { stopPlayback } from "./tile.js";

// KeepRule values and labels, in the order of docs/api.md.
export const KEEP_RULES = [
  ["largest_file", "Largest file"], ["smallest_file", "Smallest file"],
  ["highest_resolution", "Highest resolution"], ["lowest_resolution", "Lowest resolution"],
  ["longest", "Longest"], ["shortest", "Shortest"],
  ["newest", "Newest"], ["oldest", "Oldest"],
  ["highest_bitrate", "Highest bit rate"], ["lowest_bitrate", "Lowest bit rate"],
  ["prefer_folder", "Prefer a folder…"],
];
const KEEP_DEFAULT = "largest_file";
// What the toast says each group kept.
const KEPT = {
  largest_file: "its largest file", smallest_file: "its smallest file",
  highest_resolution: "its highest resolution", lowest_resolution: "its lowest resolution",
  longest: "its longest file", shortest: "its shortest file",
  newest: "its newest file", oldest: "its oldest file",
  highest_bitrate: "its highest bit rate", lowest_bitrate: "its lowest bit rate",
};

export function initResults(app) {
  const scroller = $("#glist");
  const toolbar = $("#toolbar");
  const actionbar = $("#actionbar");
  const sortSel = $("#sort");
  const keepSel = $("#keep-rule");
  const filter = $("#filter");
  const delBtn = $("#delete-btn");
  const permBtn = $("#delete-perm-btn");
  const undoBtn = $("#undo-btn");
  const sizeIn = $("#tile-size");
  keepSel.replaceChildren(...KEEP_RULES.map(([v, l]) => h("option", { value: v }, l)));

  let busy = false;
  // "bin" (Delete, Undo) or "perm" (Delete permanently): which button shows the busy state
  let busyKind = null;
  let lastFocusEl = null;
  // The rule shown in the Keep select. "prefer_folder" lives only here: it is never stored.
  let keepChoice = null;
  // The folder of "Prefer a folder…", chosen when that rule was picked.
  let keepFolder = null;
  // The file names of each recycle batch, most recent last, to name them in the Undo tooltip.
  // It mirrors the backend's undo stack; when the two disagree, the tooltip uses undoCount alone.
  let undoNames = [];

  const isTicked = (id) => state.ticked.has(id);

  function toggle(id) {
    if (state.ticked.has(id)) state.ticked.delete(id); else state.ticked.add(id);
    touch("ticked");
  }

  // ---- bulk ticks: one mutation pass, one touch ----
  function keepBest(g) {
    g.members.forEach((m, i) => { if (i === 0) state.ticked.delete(m.id); else state.ticked.add(m.id); });
    touch("ticked");
  }
  function clearGroup(g) {
    for (const m of g.members) state.ticked.delete(m.id);
    touch("ticked");
  }
  function keepThisOne(id) {
    const hit = memberIndex().get(id);
    if (!hit) return;
    for (const m of hit.g.members) { if (m.id === id) state.ticked.delete(m.id); else state.ticked.add(m.id); }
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
    const n = on ? tickedIds().length : 1;
    openMenu(x, y, [
      { label: "Open", hint: "Enter", run: () => open(id) },
      { label: "Show in Explorer", run: () => reveal(id) },
      { label: "Copy path", run: () => copyPath(id) },
      { label: "Keep this one", run: () => keepThisOne(id) },
      { label: on ? "Untick" : "Tick", hint: "Space", run: () => toggle(id) },
      // a ticked tile acts on every ticked file, another tile on itself
      { label: n > 1 ? `Delete ${formatCount(n)} files permanently…` : "Delete permanently…", hint: "Shift+Del",
        run: () => requestDeletePermanent(on ? undefined : id) },
    ], returnTo || lastFocusEl);
  }
  // The ticked files of the result (also those the filter hides).
  function tickedIds() {
    const idx = memberIndex();
    return [...state.ticked].filter((t) => idx.has(t));
  }

  const list = new GroupList(scroller, {
    ticked: isTicked,
    toggle,
    open,
    keepBest,
    clearGroup,
    menu: (id, x, y) => menuAt(id, x, y, document.activeElement),
    focusTile: (el) => setFocus({ g: Number(el.dataset.g), m: Number(el.dataset.m) }, el),
  }, normTileSize(state.settings?.tileSize));

  installKeyboard({
    scroller, list,
    getGroups: () => state.view,
    getFocus: () => state.focus,
    setFocus, toggle, open, menuAt,
    stopPlayback,
  });

  const isTextField = (t) => t instanceof HTMLTextAreaElement || (t && t.isContentEditable) ||
    (t instanceof HTMLInputElement && ["text", "search", "url", "email", "number", "password", ""].includes(t.type));
  const resultsShown = () => !!state.results && !state.scanning && !toolbar.hidden;

  document.addEventListener("keydown", (e) => {
    if (menuOpen() || document.querySelector("dialog[open]")) return;
    const t = e.target;
    const ctrl = (e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey;
    // Ctrl+F: the filter box
    if (ctrl && (e.key === "f" || e.key === "F")) {
      e.preventDefault();
      if (resultsShown()) { filter.focus(); filter.select(); }
      return;
    }
    // Ctrl+Z: Undo, except in a text field (there it stays text undo)
    if (ctrl && (e.key === "z" || e.key === "Z")) {
      if (isTextField(t)) return;
      e.preventDefault();
      if (resultsShown() && state.results.undoDepth > 0) undo();
      return;
    }
    // Delete opens the confirmation from anywhere in the results (not in inputs or the folder list);
    // Shift+Delete opens the permanent delete's confirmation.
    if (e.key !== "Delete" || e.ctrlKey || e.altKey || e.metaKey) return;
    if (t.closest && (t.closest("input, select, textarea, #folder-list"))) return;
    if (!state.results || state.scanning) return;
    e.preventDefault();
    if (e.shiftKey) requestDeletePermanent(); else requestDelete();
  });

  // ---- toolbar ----
  sortSel.addEventListener("change", () => { app.changeSetting({ sort: sortSel.value }); regroup(false); });
  // The Keep rule also picks Best (member 0) of every group: a change fetches the results
  // under the new rule and re-renders like a regroup. Ticks do not change.
  keepSel.addEventListener("change", async () => {
    const prev = keepChoice;
    const rule = keepSel.value;
    if (rule === "prefer_folder") {
      // the folder is chosen now, so Best can follow it; cancel keeps the previous rule
      let folder = null;
      try { folder = await invoke("pick_folder"); }
      catch (e) { toast({ kind: "error", text: `Could not open the folder dialog: ${errText(e)}` }); }
      if (!folder) { keepSel.value = prev ?? KEEP_DEFAULT; return; }
      keepFolder = folder;
    }
    keepChoice = rule;
    // "Prefer a folder…" is never stored: the saved setting keeps the previous rule.
    if (rule !== "prefer_folder") app.changeSetting({ keepRule: rule });
    regroup(true);
  });
  /** The arguments of get_results: Min match, sort, and the Keep rule that picks Best. */
  function resultArgs() {
    const rule = keepChoice ?? keepSel.value ?? KEEP_DEFAULT;
    return {
      threshold: state.settings.threshold, sort: state.settings.sort,
      rule, folder: rule === "prefer_folder" ? keepFolder : null,
    };
  }
  const applyFilter = debounce(() => app.setFilter(filter.value), 120);
  filter.addEventListener("input", applyFilter);
  filter.addEventListener("keydown", (e) => { if (e.key === "Escape" && filter.value) { e.preventDefault(); filter.value = ""; app.setFilter(""); } });

  // tile size: the list follows at once (at most once a frame); the setting saves debounced
  function paintSize(v) {
    sizeIn.style.setProperty("--fill", `${((v - TILE.min) / (TILE.max - TILE.min)) * 100}%`);
    sizeIn.setAttribute("aria-valuetext", `Tiles up to ${v} px wide`);
    sizeIn.parentElement.title = `Tile size: up to ${v} px wide`;
  }
  sizeIn.addEventListener("input", () => {
    const v = normTileSize(sizeIn.value);
    paintSize(v);
    list.setTileMax(v);
    app.changeSetting({ tileSize: v });
  });

  let autoBusy = false;
  $("#apply-auto").addEventListener("click", async () => {
    if (autoBusy || !state.results) return;
    const rule = keepSel.value;
    let folder = rule === "prefer_folder" ? keepFolder : null;
    autoBusy = true;
    try {
      if (rule === "prefer_folder" && !folder) {
        try { folder = await invoke("pick_folder"); }
        catch (e) { toast({ kind: "error", text: `Could not open the folder dialog: ${errText(e)}` }); return; }
        if (!folder) return; // cancel does nothing
        keepFolder = folder;
      }
      const ids = await invoke("autoselect", { rule, folder, threshold: state.settings.threshold });
      state.ticked = new Set(ids);
      pruneTicks();
      touch("ticked");
      const kept = rule === "prefer_folder" ? `a file from ${folder} when it has one` : KEPT[rule] || "one file";
      toast({ text: `Ticked ${plural(state.ticked.size, "file", "files")}. Each group keeps ${kept}.` });
    } catch (e) {
      toast({ kind: "error", text: `Auto-select failed: ${errText(e)}` });
    } finally { autoBusy = false; }
  });
  // Select exact copies: only byte-identical copies, one file of each identical set kept.
  // It replaces the ticks, as Auto-select does.
  $("#select-exact-btn").addEventListener("click", async () => {
    if (autoBusy || !state.results) return;
    const rule = keepSel.value;
    const folder = rule === "prefer_folder" ? keepFolder : null;
    autoBusy = true;
    try {
      const ids = await invoke("select_exact", { rule, folder, threshold: state.settings.threshold });
      if (!ids.length) { toast({ text: "No exact copies" }); return; }
      state.ticked = new Set(ids);
      pruneTicks();
      touch("ticked");
      toast({ text: `Ticked ${plural(state.ticked.size, "exact copy", "exact copies")}. One file of each identical set is kept.` });
    } catch (e) {
      toast({ kind: "error", text: `Select exact copies failed: ${errText(e)}` });
    } finally { autoBusy = false; }
  });
  $("#select-all").addEventListener("click", () => {
    for (const g of state.view) for (const m of g.members) if (m.relation !== "reference") state.ticked.add(m.id);
    touch("ticked");
  });
  $("#clear-sel").addEventListener("click", () => { state.ticked.clear(); touch("ticked"); });
  delBtn.addEventListener("click", () => requestDelete());
  permBtn.addEventListener("click", () => requestDeletePermanent());
  undoBtn.addEventListener("click", () => undo());

  // ---- regroup (Min match, sort) ----
  let regroupSeq = 0;
  async function regroup(keepScroll = true) {
    if (!state.results || state.scanning) return;
    const seq = ++regroupSeq;
    try {
      const r = await invoke("get_results", resultArgs());
      if (seq !== regroupSeq) return;
      applyResults(r, keepScroll);
    } catch (e) { toast({ kind: "error", text: `Could not rebuild the groups: ${errText(e)}` }); }
  }

  function applyResults(r, keepScroll = true) {
    // keep the focus on the same file when it is still there
    const f = state.focus && state.view[state.focus.g]?.members[state.focus.m];
    const focusId = f ? f.id : null;
    const depth = r.undoDepth || 0;
    if (undoNames.length > depth) undoNames = depth ? undoNames.slice(undoNames.length - depth) : [];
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
  function setBusy(on, kind = "bin") {
    busy = on;
    busyKind = on ? kind : null;
    delBtn.classList.toggle("busy", on && kind === "bin");
    permBtn.classList.toggle("busy", on && kind === "perm");
    renderSelection();
  }

  /** The ticked ids of the result, after the "every file of a group is ticked" warning; null to stop. */
  async function deleteTargets(emptyText) {
    const ids = tickedIds();
    if (!ids.length) { toast({ text: emptyText }); return null; }
    const whole = state.results.groups.filter((g) => g.members.every((m) => state.ticked.has(m.id)));
    if (whole.length) {
      const ok = await ask({
        title: whole.length === 1 ? "Every file in 1 group is ticked" : `Every file in ${formatCount(whole.length)} groups is ticked`,
        warn: whole.length === 1 ? "Nothing would be kept from this group." : "Nothing would be kept from these groups.",
        items: whole.slice(0, 6).map((g) => ({ main: g.members[0].name, sub: `${plural(g.members.length, "file", "files")}, all ticked` })),
        more: whole.length > 6 ? `and ${formatCount(whole.length - 6)} more groups` : null,
        cancelText: "Go back", okText: "Continue anyway",
      });
      if (!ok) return null;
    }
    return ids;
  }
  const tickedMembersOf = () => {
    const out = [];
    for (const g of state.results.groups) for (const m of g.members) if (state.ticked.has(m.id)) out.push(m);
    return out;
  };

  // A Recycle Bin refusal names the bin ("… no Recycle Bin …", "too big for the Recycle Bin");
  // "changed since the scan" does not.
  const binRefusal = (reason) => /recycle bin/i.test(reason);
  const fileName = (path) => path.split("\\").pop();

  /**
   * Delete for good: no Recycle Bin, no undo. Always behind a danger confirm with the
   * focus on Cancel. Same target rule and report handling as Delete.
   */
  async function requestDeletePermanent(only) {
    if (busy || !state.results || state.scanning) return;
    let ids;
    if (only !== undefined) ids = [only]; // the context menu on a tile that is not ticked: that file only
    else {
      ids = await deleteTargets("Tick the files to delete first.");
      if (!ids) return;
    }
    const idx = memberIndex();
    const members = ids.map((id) => idx.get(id)?.m).filter(Boolean);
    const bytes = members.reduce((a, m) => a + m.size, 0);
    const ok = await ask({
      title: "Delete permanently?",
      text: `${plural(members.length, "file", "files")} (${formatSize(bytes)}) will be deleted from the disk. They do not go to the Recycle Bin and Undo cannot restore them.`,
      items: members.slice(0, 5).map((m) => ({ main: m.name, sub: m.folder })),
      more: members.length > 5 ? `and ${formatCount(members.length - 5)} more` : null,
      cancelText: "Cancel", okText: "Delete permanently", danger: true,
    });
    if (!ok) return;
    setBusy(true, "perm");
    stopPlayback();
    try {
      const res = await invoke("delete_permanently", { ids });
      // the deleted files are the ones that left the results
      const still = new Set();
      for (const g of res.results.groups) for (const m of g.members) still.add(m.id);
      for (const id of ids) if (!still.has(id)) state.ticked.delete(id);
      applyResults(res.results, true);
      const details = [
        ...res.refused.map((r) => `${fileName(r.path)}: ${r.reason}`),
        ...res.failed.map((f) => `${fileName(f.path)}: ${f.reason}`),
      ];
      const left = res.refused.length + res.failed.length;
      if (res.deleted) {
        toast({
          kind: left ? "error" : "success",
          text: `Deleted ${plural(res.deleted, "file", "files")} (${formatSize(res.freedBytes)}) permanently.` +
            (left ? ` ${plural(left, "file was", "files were")} left in place:` : ""),
          details,
        });
      } else {
        toast({ kind: "error", text: `No files were deleted. ${plural(left, "file was", "files were")} left in place:`, details });
      }
    } catch (e) {
      toast({ kind: "error", text: `Could not delete the files: ${errText(e)}` });
    } finally { setBusy(false); }
  }

  async function requestDelete() {
    if (busy || !state.results) return;
    const ids = await deleteTargets("Tick the files to move to the Recycle Bin first.");
    if (!ids) return;
    const sum = tickedSummary();
    const tickedMembers = tickedMembersOf();
    const ok = await ask({
      title: `Move ${plural(sum.n, "file", "files")} (${formatSize(sum.bytes)}) to the Recycle Bin?`,
      text: "You can undo this until the next scan. A file that cannot go to the Recycle Bin stays where it is.",
      items: tickedMembers.slice(0, 5).map((m) => ({ main: m.name, sub: m.folder })),
      more: tickedMembers.length > 5 ? `and ${formatCount(tickedMembers.length - 5)} more` : null,
      okText: "Move to Recycle Bin", danger: true,
    });
    if (!ok) return;
    setBusy(true);
    stopPlayback();
    try {
      const depthBefore = state.results.undoDepth || 0;
      const res = await invoke("recycle", { ids });
      if (res.recycled && (res.results.undoDepth || 0) > depthBefore) {
        // the recycled files are the ticked ones that left the results
        const still = new Set();
        for (const g of res.results.groups) for (const m of g.members) still.add(m.id);
        undoNames.push(tickedMembers.filter((m) => !still.has(m.id)).map((m) => m.name));
      }
      applyResults(res.results, true);
      const details = res.refused.map((r) => `${fileName(r.path)}: ${r.reason}`);
      // files that would not go to the Recycle Bin: point to the permanent delete
      const hint = res.refused.some((r) => binRefusal(r.reason)) ? " Use Delete permanently for these files." : "";
      if (res.recycled) {
        toast({
          kind: res.refused.length ? "error" : "success",
          text: `Moved ${plural(res.recycled, "file", "files")} (${formatSize(res.freedBytes)}) to the Recycle Bin.` +
            (res.refused.length ? `${hint} ${plural(res.refused.length, "file was", "files were")} left in place:` : ""),
          details, action: res.results.undoAvailable ? { label: "Undo", run: undo } : null,
        });
      } else {
        toast({ kind: "error", text: `No files were moved.${hint} ${plural(res.refused.length, "file was", "files were")} left in place:`, details });
      }
    } catch (e) {
      toast({ kind: "error", text: `Could not move the files: ${errText(e)}` });
    } finally { setBusy(false); }
  }

  async function undo() {
    if (busy) return;
    setBusy(true);
    try {
      const res = await invoke("undo_recycle");
      undoNames.pop();
      applyResults(res.results, true);
      const left = res.results.undoDepth || 0;
      toast({
        kind: res.failed.length ? "error" : "success",
        text: `Restored ${plural(res.restored, "file", "files")} from the Recycle Bin.` + (res.failed.length ? ` ${plural(res.failed.length, "file", "files")} could not be restored:` : "") +
          (left && !res.failed.length ? ` Undo again to restore the delete before it.` : ""),
        details: res.failed.map((f) => `${f.path.split("\\").pop()}: ${f.reason}`),
      });
    } catch (e) {
      toast({ kind: "error", text: `Undo failed: ${errText(e)}` });
    } finally { setBusy(false); }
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
    const online = state.lastSummary?.skippedOnline || 0;
    if (online) {
      parts.push(h("span", { class: "stat online", title: "Cloud files that are not on this PC (for example OneDrive “online-only” files). They were not downloaded or compared." },
        plural(online, "online-only file skipped", "online-only files skipped")));
    }
    $("#summary").replaceChildren(...parts);
  }

  function renderSelection() {
    const sum = tickedSummary();
    $("#sel-summary").replaceChildren(...(sum.n ? [h("strong", null, plural(sum.n, "file", "files")), ` ticked, ${formatSize(sum.bytes)}`] : ["Nothing ticked"]));
    delBtn.disabled = busy || !sum.n;
    $("#delete-label").textContent = sum.n ? `Delete ${formatCount(sum.n)}` : "Delete";
    delBtn.title = "Move the ticked files to the Recycle Bin (Delete)";
    permBtn.disabled = busy || !sum.n;
    permBtn.textContent = busy && busyKind === "perm" ? "Deleting…" : "Delete permanently…";
    const r = state.results;
    const depth = r ? r.undoDepth || 0 : 0;
    undoBtn.disabled = busy || !depth;
    undoBtn.title = depth ? undoTitle(r) : "Nothing to undo";
  }

  /** "Restore 3 files: a.mp4, b.mkv and 1 more (Ctrl+Z)", plus the batches after it. */
  function undoTitle(r) {
    const n = r.undoCount;
    const top = undoNames.length === r.undoDepth ? undoNames[undoNames.length - 1] : null;
    let text = `Restore ${plural(n, "file", "files")} of the last delete`;
    if (top && top.length === n && n) {
      const shown = top.slice(0, 3);
      const more = n - shown.length;
      text = `Restore ${plural(n, "file", "files")}: ${shown.join(", ")}${more ? ` and ${formatCount(more)} more` : ""}`;
    }
    text += " (Ctrl+Z)";
    if (r.undoDepth > 1) text += `\n${plural(r.undoDepth - 1, "earlier delete", "earlier deletes")} can be undone after it.`;
    return text;
  }

  function renderSettings() {
    const s = state.settings;
    if (!s) return;
    sortSel.value = s.sort;
    if (keepChoice === null || (keepChoice !== "prefer_folder" && keepChoice !== s.keepRule)) {
      keepChoice = KEEP_RULES.some(([v]) => v === s.keepRule) ? s.keepRule : KEEP_DEFAULT;
    }
    keepSel.value = keepChoice;
    const ts = normTileSize(s.tileSize);
    if (document.activeElement !== sizeIn) sizeIn.value = String(ts);
    paintSize(Number(sizeIn.value));
    list.setTileMax(ts);
  }

  subscribe((k) => {
    if (k.has("settings")) renderSettings();
    if (k.has("results") || k.has("view") || k.has("errorCount") || k.has("lastSummary")) renderSummary();
    if (k.has("ticked")) { list.refreshTicks(isTicked); renderSelection(); }
    if (k.has("results")) renderSelection();
    if (k.has("filter") && !k.has("results")) { state.focus = null; list.setGroups(state.view, false); }
  });
  renderSettings();

  return {
    regroup,
    applyResults,
    resultArgs,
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
