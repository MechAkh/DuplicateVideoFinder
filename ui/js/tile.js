// One member tile: poster frame, hover scrub, inline playback, caption.
import { h, icon } from "./dom.js";
import { formatSize, formatDate, formatDuration, formatBitRate, formatPercent, cutLabel, elideMiddle } from "./format.js";
import { L } from "./layout.js";

const FONT_STACK = '"Segoe UI Variable Text", "Segoe UI Variable", "Segoe UI", system-ui, sans-serif';
const NAME_FONT = `600 13px ${FONT_STACK}`;
const FOLDER_FONT = `400 12px ${FONT_STACK}`;

// ---------- sprite probe: url -> "ok" | "fail" | Promise ----------
const probes = new Map();
function probe(url) {
  const s = probes.get(url);
  if (s) return s;
  const p = new Promise((resolve) => {
    const img = new Image();
    img.onload = () => { probes.set(url, "ok"); resolve("ok"); };
    img.onerror = () => { probes.set(url, "fail"); resolve("fail"); };
    img.src = url;
  });
  probes.set(url, p);
  return p;
}

function setFrame(sprite, frames, i) {
  const pos = frames > 1 ? (i / (frames - 1)) * 100 : 0;
  sprite.style.backgroundPosition = `${pos}% 0`;
}

export function posterIndex(frames) { return Math.floor(frames / 2); }

function relationBadge(m) {
  switch (m.relation) {
    case "reference": return h("span", { class: "badge best", title: "The copy that the Keep rule keeps" }, "Best");
    case "exact": return h("span", { class: "badge exact" }, "Exact copy");
    case "similar": return h("span", { class: "badge similar" }, `Similar ${formatPercent(m.similarity)}`);
    case "cut": return h("span", { class: "badge cut" }, `Cut copy ${formatPercent(m.similarity)}`);
    default: return null;
  }
}

// ---------- the one playing video ----------
let playing = null; // { tile, el }

export function stopPlayback() {
  if (!playing) return;
  const { tile, el } = playing;
  playing = null;
  if (el.tagName === "VIDEO") { try { el.pause(); el.removeAttribute("src"); el.load(); } catch { /* ignore */ } }
  el.remove();
  tile.classList.remove("is-playing");
}

function overlay(tile, el) {
  stopPlayback();
  tile.querySelector(".thumb").append(el);
  tile.classList.add("is-playing");
  playing = { tile, el };
}

function showOpenInPlayer(tile, m, ctx, reason) {
  const btn = h("button", { class: "btn primary small", type: "button" }, icon("external", 14), "Open in player");
  btn.addEventListener("click", (e) => { e.stopPropagation(); ctx.open(m.id); });
  const close = h("button", { class: "icon-btn on-media", type: "button", "aria-label": "Close" }, icon("x", 14));
  close.addEventListener("click", (e) => { e.stopPropagation(); stopPlayback(); tile.focus(); });
  const panel = h("div", { class: "player-fallback" }, h("span", null, reason), btn, close);
  for (const ev of ["click", "dblclick", "pointermove"]) panel.addEventListener(ev, (e) => e.stopPropagation());
  overlay(tile, panel);
  btn.focus();
}

function play(tile, m, ctx) {
  if (!m.playable) { showOpenInPlayer(tile, m, ctx, "This format does not play inside the app."); return; }
  const video = h("video", { class: "player", controls: true, autoplay: true, preload: "none", playsinline: true });
  video.addEventListener("error", () => {
    if (playing && playing.el === wrap) showOpenInPlayer(tile, m, ctx, "This file could not be played here.");
  });
  const close = h("button", { class: "icon-btn on-media", type: "button", "aria-label": "Stop playback" }, icon("x", 14));
  close.addEventListener("click", (e) => { e.stopPropagation(); stopPlayback(); tile.focus(); });
  const wrap = h("div", { class: "player-wrap" }, video, close);
  for (const ev of ["click", "dblclick", "pointermove", "keydown"]) wrap.addEventListener(ev, (e) => e.stopPropagation());
  overlay(tile, wrap);
  video.src = m.mediaUrl;
  const p = video.play();
  if (p && p.catch) p.catch(() => { /* error event handles failures */ });
}

/**
 * Build a tile.
 * ctx: { mx, hasCut, refDuration, ticked(id), toggle(id), open(id), menu(id, x, y), focusTile(el) }
 */
export function createTile(m, gi, mi, ctx) {
  const { mx } = ctx;
  const frames = Math.max(1, m.thumbFrames | 0);
  const poster = posterIndex(frames);
  const ticked = ctx.ticked(m.id);
  // readable: false = ffprobe cannot read it; it is here only as a byte-identical copy
  const readable = m.readable !== false;

  const sprite = h("div", { class: "sprite" });
  const scrubBar = h("b");
  const tickBox = h("span", { class: "tick", "aria-hidden": "true" }, icon("check", 14));
  const thumb = h("div", { class: `thumb${readable ? "" : " no-preview unreadable"}`, style: { height: `${mx.thumbH}px` } },
    sprite,
    relationBadge(m),
    tickBox,
    readable ? h("span", { class: "dur" }, formatDuration(m.duration)) : null,
    readable ? h("span", { class: "scrub", "aria-hidden": "true" }, scrubBar) : null);

  // thumbnails: probe first, placeholder on a failure (404). An unreadable file has no sprite.
  const st = probes.get(m.thumbUrl);
  const apply = (res) => {
    if (res === "ok") {
      sprite.style.backgroundImage = `url("${m.thumbUrl}")`;
      sprite.style.backgroundSize = `${frames * 100}% 100%`;
      setFrame(sprite, frames, poster);
      thumb.classList.remove("no-preview", "loading");
    } else {
      thumb.classList.remove("loading");
      thumb.classList.add("no-preview");
      sprite.replaceChildren(h("span", null, icon("film", 22), "No preview"));
    }
  };
  if (!readable) sprite.replaceChildren(h("span", null, icon("film", 22), "FFmpeg cannot read this file"));
  else if (st === "ok" || st === "fail") apply(st);
  else { thumb.classList.add("loading"); probe(m.thumbUrl).then((r) => { if (tile.isConnected) apply(r); }); }

  thumb.addEventListener("pointermove", (e) => {
    if (!readable || thumb.classList.contains("no-preview") || tile.classList.contains("is-playing")) return;
    const r = thumb.getBoundingClientRect();
    const x = Math.min(Math.max(0, e.clientX - r.left), r.width - 1);
    const i = Math.min(frames - 1, Math.floor((x / r.width) * frames));
    setFrame(sprite, frames, i);
    scrubBar.style.width = `${((i + 1) / frames) * 100}%`;
    thumb.classList.add("scrubbing");
  });
  thumb.addEventListener("pointerleave", () => {
    if (!thumb.classList.contains("no-preview")) setFrame(sprite, frames, poster);
    thumb.classList.remove("scrubbing");
  });

  const capW = ctx.mx.tileW - 2 * L.tileBorder - 24;
  const res = `${m.width}×${m.height}`;
  const br = formatBitRate(m.bitRate);
  const chips = !readable
    ? h("div", { class: "chips" },
      h("span", { class: "chip exact", title: "Byte-identical to the other files of this group. FFmpeg cannot read it, so it has no video details." }, "Exact copy"))
    : h("div", { class: "chips" },
    h("span", { class: `chip${m.bestResolution ? " best" : ""}`, title: m.bestResolution ? "Highest resolution in this group" : "Resolution" },
      m.bestResolution ? h("span", { class: "sr" }, "Highest resolution ") : null, res),
    br ? h("span", { class: `chip${m.bestBitRate ? " best" : ""}`, title: m.bestBitRate ? "Highest bit rate in this group" : "Bit rate" },
      m.bestBitRate ? h("span", { class: "sr" }, "Highest bit rate ") : null, br) : null,
    h("span", { class: "chip quiet" }, m.videoCodec));

  const cap = h("div", { class: "cap" },
    h("div", { class: "tname", title: m.name }, elideMiddle(m.name, capW, NAME_FONT)),
    h("div", { class: "tfolder", title: m.folder }, elideMiddle(m.folder, capW, FOLDER_FONT)),
    h("div", { class: "tmeta" }, h("span", null, formatSize(m.size)), h("span", null, formatDate(m.mtime))),
    chips,
    ctx.hasCut ? h("div", { class: "cutline" }, m.cut ? cutLabel(m.cut, Math.max(m.duration || 0, ctx.refDuration || 0)) : "") : null);

  const tile = h("div", {
    class: `tile${ticked ? " ticked" : ""}`,
    role: "checkbox",
    "aria-checked": ticked ? "true" : "false",
    "aria-label": `${m.name}, ${m.folder}, ${formatSize(m.size)}${readable ? "" : ", FFmpeg cannot read this file"}`,
    tabindex: "-1",
    style: { width: `${mx.tileW}px`, height: `${ctx.tileH}px` },
    dataset: { id: String(m.id), g: String(gi), m: String(mi) },
  }, thumb, cap);

  tickBox.addEventListener("click", (e) => { e.stopPropagation(); ctx.focusTile(tile); ctx.toggle(m.id); });

  let clickTimer = null;
  thumb.addEventListener("click", (e) => {
    if (e.target.closest(".tick")) return;
    ctx.focusTile(tile);
    if (!readable) return; // no playback: double-click still opens it in the default player
    clearTimeout(clickTimer);
    clickTimer = setTimeout(() => play(tile, m, ctx), 230);
  });
  cap.addEventListener("click", () => ctx.focusTile(tile));
  tile.addEventListener("dblclick", (e) => {
    clearTimeout(clickTimer);
    e.preventDefault();
    ctx.open(m.id);
  });
  tile.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    ctx.focusTile(tile);
    ctx.menu(m.id, e.clientX, e.clientY);
  });
  return tile;
}

export function setTileTicked(tile, on) {
  tile.classList.toggle("ticked", on);
  tile.setAttribute("aria-checked", on ? "true" : "false");
}

export function isPlayingIn(el) { return !!playing && el.contains(playing.tile); }
