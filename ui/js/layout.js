// Layout arithmetic shared by the virtualiser and the CSS (app.css uses the
// same numbers). Every group height is computed, never measured, so
// scrolling can never jump.

export const L = {
  listPadX: 20, listPadTop: 16, listPadBottom: 32,
  groupGap: 12,
  cardBorder: 1, cardPadX: 16, cardPadTop: 12, cardPadBottom: 16,
  headH: 40, headGap: 10,
  tileGap: 12, tileBorder: 1,
  capH: 98,       // name, folder, meta, chips
  cutLineH: 20,   // the extra "covers … of …" line in a group with cut copies
};

// The largest tile width in CSS px (Settings.tileSize): integer 200..480, step 10.
export const TILE = { min: 200, max: 480, step: 10, def: 340 };

/** Clamp and step a tile size the way the backend normalises it. */
export function normTileSize(v) {
  const n = Number(v);
  if (v === null || v === undefined || v === "" || !Number.isFinite(n)) return TILE.def;
  return Math.min(TILE.max, Math.max(TILE.min, Math.round(n / TILE.step) * TILE.step));
}

/** Metrics that depend only on the list width and the largest tile width. */
export function metricsFor(listWidth, tileMax = TILE.def) {
  const inner = Math.max(200, listWidth - 2 * L.listPadX - 2 * L.cardBorder - 2 * L.cardPadX);
  const cols = Math.max(1, Math.ceil((inner + L.tileGap) / (tileMax + L.tileGap)));
  const tileW = Math.floor((inner - (cols - 1) * L.tileGap) / cols);
  const thumbH = Math.round((tileW - 2 * L.tileBorder) * 9 / 16);
  return { listWidth, tileMax, inner, cols, tileW, thumbH };
}

export function groupHasCut(group) {
  return group.members.some((m) => m.relation === "cut");
}

export function tileHeight(mx, hasCut) {
  return 2 * L.tileBorder + mx.thumbH + L.capH + (hasCut ? L.cutLineH : 0);
}

export function groupHeight(mx, group) {
  const n = group.members.length;
  const rows = Math.ceil(n / mx.cols);
  const th = tileHeight(mx, groupHasCut(group));
  return 2 * L.cardBorder + L.cardPadTop + L.headH + L.headGap + rows * th + (rows - 1) * L.tileGap + L.cardPadBottom;
}
