// The virtualised group list. Only the visible groups plus an overscan are
// in the DOM. Heights come from layout arithmetic (layout.js), so the total
// height and every offset are exact before anything renders.
import { h } from "./dom.js";
import { formatSize, formatPercent, plural } from "./format.js";
import { L, metricsFor, groupHeight, groupHasCut, tileHeight } from "./layout.js";
import { createTile, setTileTicked, isPlayingIn, stopPlayback } from "./tile.js";

function groupTitle(g) {
  const kinds = new Set(g.members.slice(1).map((m) => m.relation));
  const parts = [];
  if (kinds.has("exact")) parts.push("Exact copies");
  if (kinds.has("similar")) parts.push(parts.length ? "similar" : "Similar");
  if (kinds.has("cut")) parts.push(parts.length ? "cut copies" : "Cut copies");
  if (parts.length <= 1) return parts[0] || "Group";
  return parts.slice(0, -1).join(", ") + " and " + parts[parts.length - 1];
}

export class GroupList {
  /**
   * scroller: the scrolling element. ctx: tile callbacks (see tile.js),
   * without mx / hasCut / refDuration, which the list adds.
   */
  constructor(scroller, ctx, tileMax) {
    this.scroller = scroller;
    this.ctx = ctx;
    this.spacer = h("div", { class: "glist-spacer" });
    scroller.append(this.spacer);
    this.groups = [];
    this.offsets = new Float64Array(1);
    this.heights = new Float64Array(0);
    this.rendered = new Map(); // index -> element
    this.tileMax = tileMax;
    this.mx = metricsFor(scroller.clientWidth || 800, tileMax);
    this.raf = 0;
    this.sizeRaf = 0;
    scroller.addEventListener("scroll", () => this.schedule(), { passive: true });
    this.ro = new ResizeObserver(() => this.onResize());
    this.ro.observe(scroller);
  }

  schedule() {
    if (this.raf) return;
    this.raf = requestAnimationFrame(() => { this.raf = 0; this.render(); });
  }

  /** Replace the groups. keepScroll: keep scrollTop (a regroup); else go to the top. */
  setGroups(groups, keepScroll = true) {
    this.groups = groups;
    this.clear();
    this.relayout();
    if (!keepScroll) this.scroller.scrollTop = 0;
    this.render();
  }

  clear() {
    for (const el of this.rendered.values()) { if (isPlayingIn(el)) stopPlayback(); el.remove(); }
    this.rendered.clear();
  }

  relayout() {
    const n = this.groups.length;
    this.heights = new Float64Array(n);
    this.offsets = new Float64Array(n + 1);
    let y = L.listPadTop;
    for (let i = 0; i < n; i++) {
      this.offsets[i] = y;
      const hgt = groupHeight(this.mx, this.groups[i]);
      this.heights[i] = hgt;
      y += hgt + L.groupGap;
    }
    this.offsets[n] = y;
    this.spacer.style.height = `${n ? y - L.groupGap + L.listPadBottom : 0}px`;
  }

  onResize() {
    const w = this.scroller.clientWidth;
    if (!w || w === this.mx.listWidth) { this.schedule(); return; }
    this.remeasure(w);
  }

  /** The largest tile width changed (the toolbar slider): recompute every height, at most once a frame. */
  setTileMax(v) {
    if (v === this.tileMax) return;
    this.tileMax = v;
    if (this.sizeRaf) return;
    this.sizeRaf = requestAnimationFrame(() => {
      this.sizeRaf = 0;
      const w = this.scroller.clientWidth || this.mx.listWidth;
      if (w === this.mx.listWidth && this.tileMax === this.mx.tileMax) return;
      this.remeasure(w);
    });
  }

  /** New metrics; keep the group at the top of the viewport, and how far into it we are. */
  remeasure(w) {
    const top = this.scroller.scrollTop;
    const i = this.indexAt(top);
    const frac = this.heights[i] ? (top - this.offsets[i]) / this.heights[i] : 0;
    const before = this.mx;
    this.mx = metricsFor(w, this.tileMax);
    if (before.cols === this.mx.cols && before.tileW === this.mx.tileW && this.rendered.size) {
      // the heights depend only on cols and tileW: nothing to rebuild
      this.schedule();
      return;
    }
    this.clear();
    this.relayout();
    if (this.groups.length) this.scroller.scrollTop = this.offsets[i] + frac * this.heights[i];
    this.render();
  }

  /** The index of the group that covers y (binary search). */
  indexAt(y) {
    const n = this.groups.length;
    if (!n) return 0;
    let lo = 0, hi = n - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (this.offsets[mid] <= y) lo = mid; else hi = mid - 1;
    }
    return lo;
  }

  render() {
    const n = this.groups.length;
    if (!n) { this.clear(); return; }
    const vh = this.scroller.clientHeight;
    const top = this.scroller.scrollTop;
    const over = Math.max(400, vh * 0.75);
    const first = this.indexAt(Math.max(0, top - over));
    const last = this.indexAt(top + vh + over);
    for (const [i, el] of this.rendered) {
      if (i < first || i > last) {
        if (isPlayingIn(el)) stopPlayback();
        el.remove();
        this.rendered.delete(i);
      }
    }
    for (let i = first; i <= last; i++) {
      if (!this.rendered.has(i)) {
        const el = this.buildGroup(i);
        this.spacer.append(el);
        this.rendered.set(i, el);
      }
    }
  }

  buildGroup(i) {
    const g = this.groups[i];
    const mx = this.mx;
    const hasCut = groupHasCut(g);
    const tileH = tileHeight(mx, hasCut);
    const minSim = Math.min(...g.members.map((m) => m.similarity));
    const keepBest = h("button", { class: "btn quiet small gkeep", type: "button", title: "Tick every file except the Best copy" }, "Keep best only");
    keepBest.addEventListener("click", () => this.ctx.keepBest(g));
    const clearBtn = h("button", { class: "btn quiet small gclear", type: "button", title: "Untick every file in this group" }, "Clear");
    clearBtn.addEventListener("click", () => this.ctx.clearGroup(g));
    const head = h("header", { class: "ghead" },
      h("h3", { class: "gtitle", title: groupTitle(g) }, groupTitle(g)),
      h("span", { class: "gsub" }, plural(g.members.length, "file", "files")),
      minSim < 100 ? h("span", { class: "gsub gmatch" }, `lowest match ${formatPercent(minSim)}`) : null,
      h("span", { class: "greclaim" }, h("strong", null, formatSize(g.reclaimableBytes)), h("span", { class: "greclaim-l" }, " reclaimable")),
      h("span", { class: "gactions" }, keepBest, clearBtn));
    this.syncHead(head, g, this.ctx.ticked);
    const ctx = { ...this.ctx, mx, hasCut, tileH, refDuration: g.members[0].duration };
    const tiles = h("div", { class: "tiles", role: "group", "aria-label": groupTitle(g),
      style: { gridTemplateColumns: `repeat(${Math.min(mx.cols, g.members.length)}, ${mx.tileW}px)` } },
      g.members.map((m, mi) => createTile(m, i, mi, ctx)));
    return h("section", {
      class: "group",
      style: { top: `${this.offsets[i]}px`, height: `${this.heights[i]}px` },
      dataset: { g: String(i) },
      "aria-label": `${groupTitle(g)}, ${plural(g.members.length, "file", "files")}`,
    }, head, tiles);
  }

  /** Update the tick state of the rendered tiles. */
  refreshTicks(isTicked) {
    for (const [i, el] of this.rendered) {
      for (const t of el.querySelectorAll(".tile")) setTileTicked(t, isTicked(Number(t.dataset.id)));
      this.syncHead(el.querySelector(".ghead"), this.groups[i], isTicked);
    }
  }

  /** Enable the header buttons only when they would change something. */
  syncHead(head, g, isTicked) {
    if (!head || !g) return;
    const ms = g.members;
    const anyTicked = ms.some((m) => isTicked(m.id));
    const bestOnly = !isTicked(ms[0].id) && ms.slice(1).every((m) => isTicked(m.id));
    head.querySelector(".gkeep").disabled = bestOnly;
    head.querySelector(".gclear").disabled = !anyTicked;
  }

  tileEl(gi, mi) {
    const el = this.rendered.get(gi);
    return el ? el.querySelector(`.tile[data-m="${mi}"]`) : null;
  }

  /** Scroll so that tile (gi, mi) is fully visible, render, and return it. */
  reveal(gi, mi) {
    const g = this.groups[gi];
    if (!g) return null;
    const row = Math.floor(mi / this.mx.cols);
    const th = tileHeight(this.mx, groupHasCut(g));
    const tTop = this.offsets[gi] + L.cardBorder + L.cardPadTop + L.headH + L.headGap + row * (th + L.tileGap);
    const st = this.scroller.scrollTop, vh = this.scroller.clientHeight;
    const wantTop = row === 0 ? this.offsets[gi] - 8 : tTop - 8;
    if (wantTop < st) this.scroller.scrollTop = wantTop;
    else if (tTop + th + 8 > st + vh) this.scroller.scrollTop = Math.min(wantTop, tTop + th + 8 - vh);
    this.render();
    return this.tileEl(gi, mi);
  }

  /** The first group whose top is in the viewport (for focusing). */
  firstVisible() {
    return this.indexAt(this.scroller.scrollTop + 1);
  }
}
