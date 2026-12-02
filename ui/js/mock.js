// Mock backend: same command names and shapes as docs/api.md, with fake data.
// Scenarios (?mock=): empty, three (default), many, scanning, noffmpeg.
// Add &pick=cancel to make pick_folder return null (the user cancelled the dialog).
// The file that refuses the Recycle Bin also fails the permanent delete ("Access is denied").

const FRAMES = 16;
const SPRITE_VARIANTS = 24;
// A sprite that fails to decode stands in for a 404 (a real 404 also logs a network error).
const MISSING_THUMB = "data:image/jpeg;base64,AA==";

// ---------- deterministic PRNG ----------
function rng(seed) {
  let s = seed >>> 0;
  return () => {
    s = (s + 0x6d2b79f5) >>> 0;
    let t = s;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

// ---------- placeholder sprites: canvas, FRAMES distinct frames in one row ----------
async function makeSprites() {
  const W = 160, H = 90;
  const urls = [];
  for (let v = 0; v < SPRITE_VARIANTS; v++) {
    const c = document.createElement("canvas");
    c.width = W * FRAMES; c.height = H;
    const g = c.getContext("2d");
    const hue = (v * 47) % 360;
    for (let f = 0; f < FRAMES; f++) {
      const x0 = f * W;
      const h2 = (hue + f * 9) % 360;
      const grad = g.createLinearGradient(x0, 0, x0 + W, H);
      grad.addColorStop(0, `hsl(${h2} 45% 32%)`);
      grad.addColorStop(0.6, `hsl(${(h2 + 200) % 360} 30% 14%)`);
      grad.addColorStop(1, `hsl(${(h2 + 40) % 360} 55% 42%)`);
      g.fillStyle = grad;
      g.fillRect(x0, 0, W, H);
      // a "subject" that moves across the frames, so scrubbing is visible
      const cx = x0 + 20 + (f / (FRAMES - 1)) * (W - 40);
      g.fillStyle = `hsl(${(hue + 120) % 360} 70% 70% / .85)`;
      g.beginPath();
      g.arc(cx, H * 0.55 + Math.sin(f / 2) * 12, 14, 0, Math.PI * 2);
      g.fill();
      g.fillStyle = "rgba(255,255,255,.18)";
      g.fillRect(x0, H - 18, W, 18);
      g.fillStyle = "rgba(255,255,255,.85)";
      g.font = "600 11px Segoe UI, system-ui, sans-serif";
      g.fillText(`frame ${f + 1}/${FRAMES}`, x0 + 6, H - 5);
    }
    // toDataURL is synchronous (toBlob can stall in a background tab); keep short blob: URLs.
    const b64 = c.toDataURL("image/jpeg", 0.8).split(",")[1];
    const bin = atob(b64);
    const bytes = new Uint8Array(bin.length);
    for (let k = 0; k < bin.length; k++) bytes[k] = bin.charCodeAt(k);
    const blob = new Blob([bytes], { type: "image/jpeg" });
    urls.push(URL.createObjectURL(blob));
  }
  return urls;
}

// ---------- data builders ----------
let nextId = 1;
function member(sprites, o) {
  const id = nextId++;
  const name = o.path.split("\\").pop();
  const folder = o.path.slice(0, o.path.length - name.length - 1);
  const container = name.split(".").pop().toLowerCase();
  if (o.unreadable) {
    // api.md: ffprobe cannot read it; it is in a group only as a byte-identical copy
    return {
      id, path: o.path, name, folder, size: o.size, mtime: o.mtime,
      width: 0, height: 0, duration: 0, videoCodec: "", audioCodec: "", fps: 0, bitRate: 0,
      container, relation: o.relation, similarity: 100, cut: null,
      bestResolution: false, bestBitRate: false,
      thumbUrl: MISSING_THUMB, thumbFrames: FRAMES, mediaUrl: "data:video/mp4;base64,AAAA",
      playable: false, readable: false, _removed: false,
    };
  }
  return {
    id, path: o.path, name, folder,
    size: o.size, mtime: o.mtime,
    width: o.width, height: o.height,
    duration: o.duration,
    videoCodec: o.videoCodec || "h264", audioCodec: o.audioCodec === undefined ? "aac" : o.audioCodec,
    fps: o.fps || 29.97, bitRate: o.bitRate || Math.round((o.size * 8) / o.duration),
    container,
    relation: o.relation, similarity: o.similarity ?? 100, cut: o.cut || null,
    bestResolution: false, bestBitRate: false,
    thumbUrl: o.noThumb ? MISSING_THUMB : sprites[o.sprite % sprites.length],
    thumbFrames: FRAMES,
    // No real media in the mock: a stream that fails to decode shows the "Open in player" fallback.
    mediaUrl: "data:video/mp4;base64,AAAA",
    playable: o.playable ?? ["mp4", "webm", "mov", "m4v"].includes(container),
    readable: true,
    _removed: false,
  };
}

function markBest(members) {
  const px = Math.max(...members.map((m) => m.width * m.height));
  const br = Math.max(...members.map((m) => m.bitRate));
  for (const m of members) {
    m.bestResolution = px > 0 && m.width * m.height === px;
    m.bestBitRate = br > 0 && m.bitRate === br;
  }
}

const GB = 1024 ** 3, MB = 1024 ** 2;
const T0 = 1718390000;

function buildThree(sprites) {
  const groups = [];
  const refuse = new Map();
  // Exact copies
  const g1 = [
    member(sprites, { path: "D:\\Videos\\Family\\2024\\Lisbon trip 2024.mp4", size: 2.21 * GB, mtime: T0, width: 3840, height: 2160, duration: 2537, relation: "reference", sprite: 3 }),
    member(sprites, { path: "E:\\Backup\\Phone 2023\\DCIM\\Lisbon trip 2024.mp4", size: 2.21 * GB, mtime: T0, width: 3840, height: 2160, duration: 2537, relation: "exact", sprite: 3 }),
    member(sprites, { path: "\\\\nas\\media\\Shared\\Family uploads\\from Ana\\July\\Lisbon trip 2024 (1).mp4", size: 2.21 * GB, mtime: T0 + 1600000, width: 3840, height: 2160, duration: 2537, relation: "exact", sprite: 3 }),
  ];
  refuse.set(g1[2].id, "The file is open in another program.");
  // Similar
  const g2 = [
    member(sprites, { path: "\\\\nas\\media\\Movies\\The Long Night (2019).mkv", size: 8.41 * GB, mtime: T0 - 48000000, width: 1920, height: 1080, duration: 6724, relation: "reference", sprite: 9, videoCodec: "hevc", audioCodec: "eac3" }),
    member(sprites, { path: "E:\\Backup\\Phone 2023\\Downloads\\the.long.night.720p.mp4", size: 1.85 * GB, mtime: T0 - 30000000, width: 1280, height: 720, duration: 6723, relation: "similar", similarity: 93.4, sprite: 9 }),
    member(sprites, { path: "D:\\Videos\\Old rips\\long_night_480.avi", size: 0.98 * GB, mtime: T0 - 90000000, width: 854, height: 480, duration: 6723, relation: "similar", similarity: 91.2, sprite: 9, videoCodec: "mpeg4", audioCodec: "mp3", noThumb: true }),
  ];
  // Cut copies
  const g3 = [
    member(sprites, { path: "D:\\Videos\\Family\\School\\Recital \u2014 full.mov", size: 1.02 * GB, mtime: T0 - 33000000, width: 1920, height: 1080, duration: 602.4, relation: "reference", sprite: 15 }),
    member(sprites, { path: "E:\\Backup\\Phone 2023\\Edits\\recital_trimmed.mp4", size: 0.87 * GB, mtime: T0 - 32900000, width: 1920, height: 1080, duration: 581.2, relation: "cut", similarity: 97.1, cut: { offsetSecs: 18.3, overlapSecs: 581.2, coverage: 0.98 }, sprite: 15 }),
    member(sprites, { path: "E:\\Backup\\Phone 2023\\Edits\\recital_unfinished_download.webm", size: 0.64 * GB, mtime: T0 - 32800000, width: 1280, height: 720, duration: 450.0, relation: "cut", similarity: 95.6, cut: { offsetSecs: 0, overlapSecs: 450.0, coverage: 0.96 }, sprite: 15, videoCodec: "vp9", audioCodec: "opus" }),
  ];
  // Exact copies that ffprobe cannot read (readable: false): byte-identical, no fingerprint
  const g4 = [
    member(sprites, { path: "D:\\Videos\\Family\\Camcorder\\tape_03_capture.dv", size: 1.31 * GB, mtime: T0 - 120000000, relation: "reference", unreadable: true }),
    member(sprites, { path: "E:\\Backup\\Phone 2023\\Old tapes\\tape_03_capture.dv", size: 1.31 * GB, mtime: T0 - 119000000, relation: "exact", unreadable: true }),
  ];
  for (const g of [g1, g2, g3, g4]) { markBest(g); groups.push({ members: g }); }
  return { groups, refuse };
}

// The unreadable files of buildThree, as they appear in get_errors.
const THREE_ERRORS = [
  { path: "D:\\Videos\\Family\\Camcorder\\tape_03_capture.dv", kind: "unreadable", message: "ffprobe could not read the file: Invalid data found when processing input." },
  { path: "E:\\Backup\\Phone 2023\\Old tapes\\tape_03_capture.dv", kind: "unreadable", message: "ffprobe could not read the file: Invalid data found when processing input." },
];

const WORDS = ["Holiday", "Birthday", "Concert", "Drone", "Garden", "Match", "Lecture", "Wedding", "Hike", "Studio", "Beach", "Snow", "City", "Night", "Clip", "Rehearsal", "Interview", "Timelapse"];
const ROOTS = ["D:\\Videos", "E:\\Backup\\Phone 2023", "\\\\nas\\media", "F:\\Camera roll", "C:\\Users\\Public\\Videos"];
const SUBS = ["2019", "2020", "2021", "2022", "2023", "2024", "Edits", "Raw", "Exports", "Downloads", "Shared\\Family"];
const EXTS = ["mp4", "mp4", "mkv", "mov", "avi", "webm", "m4v"];

function buildMany(sprites, count) {
  const r = rng(1234);
  const pick = (a) => a[Math.floor(r() * a.length)];
  const groups = [];
  for (let gi = 0; gi < count; gi++) {
    const n = r() < 0.7 ? 2 + Math.floor(r() * 3) : 2 + Math.floor(r() * 19); // 2..20
    const base = `${pick(WORDS)} ${pick(WORDS).toLowerCase()} ${1000 + gi}`;
    const dur = 20 + r() * 5400;
    const sprite = gi % SPRITE_VARIANTS;
    const kind = r();
    const members = [];
    for (let k = 0; k < n; k++) {
      const ext = pick(EXTS);
      const path = `${pick(ROOTS)}\\${pick(SUBS)}\\${base}${k ? ` (${k})` : ""}.${ext}`;
      const res = pick([[3840, 2160], [1920, 1080], [1280, 720], [854, 480]]);
      const size = Math.round((0.05 + r() * 4) * GB);
      let relation = k === 0 ? "reference" : kind < 0.3 ? "exact" : kind < 0.85 ? "similar" : "cut";
      let similarity = relation === "reference" || relation === "exact" ? 100 : Math.round((50 + r() * 50) * 10) / 10;
      let cut = null, d = dur;
      if (relation === "cut") {
        d = dur * (0.6 + r() * 0.38);
        cut = { offsetSecs: Math.round(r() * (dur - d) * 10) / 10, overlapSecs: d, coverage: 0.9 + r() * 0.1 };
      }
      members.push(member(sprites, {
        path, size, mtime: T0 - Math.floor(r() * 1.5e8), width: res[0], height: res[1], duration: d,
        relation, similarity, cut, sprite, noThumb: r() < 0.03,
      }));
    }
    markBest(members);
    groups.push({ members });
  }
  return { groups, refuse: new Map() };
}

// ---------- the backend ----------
export async function createMockBackend(scenario) {
  const sprites = await makeSprites();
  const listeners = new Map();
  const emit = (name, payload) => (listeners.get(name) || new Set()).forEach((cb) => { try { cb(payload); } catch (e) { console.error(e); } });

  let settings = { threshold: 90, recursive: true, useCache: true, findCutCopies: false, keepRule: "largest_file", tileSize: 340, theme: "dark", ffmpegDir: "", sort: "space" };
  const KEEP = ["largest_file", "smallest_file", "highest_resolution", "lowest_resolution", "longest", "shortest",
    "newest", "oldest", "highest_bitrate", "lowest_bitrate", "prefer_folder"];
  const cancelPick = new URLSearchParams(location.search).get("pick") === "cancel";
  const ffmpegOk = { found: true, ffmpegPath: "C:\\Tools\\ffmpeg\\bin\\ffmpeg.exe", ffprobePath: "C:\\Tools\\ffmpeg\\bin\\ffprobe.exe", version: "8.0.1-essentials_build-www.gyan.dev", error: null };
  let ffmpeg = scenario === "noffmpeg"
    ? { found: false, ffmpegPath: null, ffprobePath: null, version: null, error: "ffprobe.exe was not found in the app folder or on PATH." }
    : ffmpegOk;
  let cache = scenario === "empty" ? { rows: 0, bytes: 0 } : { rows: 2481, bytes: 14.2 * MB };

  let data = { groups: [], refuse: new Map() };
  if (scenario === "three") data = buildThree(sprites);
  if (scenario === "many") data = buildMany(sprites, 5000);
  let hasResults = scenario === "three" || scenario === "many";
  const undoStack = []; // recycle batches, most recent last
  let scanTimer = null;
  let scanning = false;
  let errors = scenario === "three" ? THREE_ERRORS.slice() : [];
  let pickCount = 0;

  const folders = {
    empty: [],
    three: ["D:\\Videos\\Family", "E:\\Backup\\Phone 2023", "\\\\nas\\media\\Movies"],
    many: ["D:\\Videos", "E:\\Backup\\Phone 2023", "\\\\nas\\media", "F:\\Camera roll"],
    scanning: ["D:\\Videos\\Family", "E:\\Backup\\Phone 2023", "\\\\nas\\media\\Movies"],
    noffmpeg: ["D:\\Videos\\Family", "E:\\Backup\\Phone 2023"],
  }[scenario] || [];

  // The Keep rule and folder of the last get_results (recycle, undo and the permanent delete use them).
  let view = { rule: settings.keepRule, folder: null };

  /** The index the rule keeps; the highest key wins, ties go to the lowest index (api.md KeepRule). */
  function keeperIndex(members, rule, folder) {
    if (rule === "prefer_folder") {
      if (!folder) return 0;
      // case-insensitive prefix on a path-separator boundary
      const f = folder.replace(/[\\/]+$/, "").toLowerCase() + "\\";
      const i = members.findIndex((m) => m.path.toLowerCase().startsWith(f));
      return i < 0 ? 0 : i;
    }
    const key = {
      largest_file: (m) => m.size, smallest_file: (m) => -m.size,
      highest_resolution: (m) => m.width * m.height, lowest_resolution: (m) => -(m.width * m.height),
      longest: (m) => m.duration, shortest: (m) => -m.duration,
      newest: (m) => m.mtime, oldest: (m) => -m.mtime,
      highest_bitrate: (m) => m.bitRate, lowest_bitrate: (m) => -m.bitRate,
    }[rule];
    if (!key) return 0;
    let best = 0;
    members.forEach((m, i) => { if (key(m) > key(members[best])) best = i; });
    return best;
  }

  // The relation of a star member to the star centre (member 0 of the star).
  const starRel = (m, i) => (i === 0 ? "reference" : m.relation);
  const isExactInStar = (m, i) => starRel(m, i) === "reference" || starRel(m, i) === "exact";

  /**
   * The star group under the rule: Best (the keeper) first, the others measured again against
   * Best. The mock has no pair edges, so it estimates: two byte-identical copies stay exact; the
   * old centre gets the relation Best had to it (a cut flips its offset); any other member gets
   * the lower of the two similarities to the centre.
   */
  function underRule(ms, rule, folder) {
    const k = keeperIndex(ms, rule, folder);
    const strip = ({ _removed, ...m }) => m;
    if (k === 0) return ms.map((m, i) => (i === 0 ? { ...strip(m), relation: "reference", similarity: 100, cut: null } : strip(m)));
    const best = ms[k];
    const others = [];
    ms.forEach((m, i) => {
      if (i === k) return;
      const o = strip(m);
      if (isExactInStar(m, i) && isExactInStar(best, k)) others.push({ ...o, relation: "exact", similarity: 100, cut: null });
      else if (i === 0) {
        others.push(best.relation === "cut"
          ? { ...o, relation: "cut", similarity: best.similarity, cut: { ...best.cut, offsetSecs: -best.cut.offsetSecs } }
          : { ...o, relation: "similar", similarity: best.similarity, cut: null });
      } else others.push({ ...o, relation: "similar", similarity: Math.min(m.similarity, best.similarity), cut: null });
    });
    others.sort((a, b) => b.similarity - a.similarity || a.path.localeCompare(b.path));
    return [{ ...strip(best), relation: "reference", similarity: 100, cut: null }, ...others];
  }

  // raw: the groups with their star (_star), for autoselect and select_exact
  function results(threshold, sort, rule = view.rule, folder = view.folder, raw = false) {
    const groups = [];
    let gid = 1;
    for (const g of data.groups) {
      const alive = g.members.filter((m) => !m._removed);
      if (!alive.length) continue;
      const ref = alive[0];
      const ms = [ref, ...alive.slice(1).filter((m) => m.similarity >= threshold)];
      if (ms.length < 2) continue;
      const members = underRule(ms, rule, folder);
      const total = members.reduce((a, m) => a + m.size, 0);
      groups.push({
        id: gid++, referenceId: members[0].id, reclaimableBytes: total - members[0].size,
        members, _star: ms,
      });
    }
    const minSim = (g) => Math.min(...g.members.map((m) => m.similarity));
    const cmp = {
      space: (a, b) => b.reclaimableBytes - a.reclaimableBytes,
      files: (a, b) => b.members.length - a.members.length || b.reclaimableBytes - a.reclaimableBytes,
      match: (a, b) => minSim(a) - minSim(b),
      path: (a, b) => a.members[0].path.localeCompare(b.members[0].path),
    }[sort] || ((a, b) => b.reclaimableBytes - a.reclaimableBytes);
    groups.sort(cmp);
    if (raw) return groups;
    return {
      threshold, groups: groups.map(({ _star, ...g }) => g),
      totalReclaimableBytes: groups.reduce((a, g) => a + g.reclaimableBytes, 0),
      undoAvailable: undoStack.length > 0, undoDepth: undoStack.length,
      undoCount: undoStack.length ? undoStack[undoStack.length - 1].length : 0,
      errorCount: errors.length,
    };
  }

  const allMembers = () => data.groups.flatMap((g) => g.members);
  const current = () => results(settings.threshold, settings.sort);
  const notify = (cmd, detail) => window.dispatchEvent(new CustomEvent("mock-action", { detail: { cmd, ...detail } }));
  const delay = (ms) => new Promise((r) => setTimeout(r, ms));

  function runScan(args) {
    scanning = true;
    const phases = ["discovering", "hashing", "fingerprinting", ...(args.findCutCopies ? ["audio"] : []), "comparing"];
    const files = 2481;
    let pi = 0, done = 0, bytes = 0, tick = 0;
    const started = Date.now();
    scanTimer = setInterval(() => {
      const phase = phases[pi];
      const total = phase === "comparing" ? 9120 : files;
      const step = Math.ceil(total / 22);
      done = Math.min(total, done + step);
      if (phase === "hashing" || phase === "fingerprinting") bytes += step * 31 * MB;
      tick++;
      emit("scan://progress", {
        phase, done, total: phase === "discovering" ? 0 : total, bytesDone: bytes,
        current: phase === "comparing" ? null : `${folders[tick % Math.max(1, folders.length)] || "D:\\Videos"}\\${WORDS[tick % WORDS.length]} ${tick}.mp4`,
        filesPerSec: 18 + (tick % 7), mbPerSec: 380 + (tick % 11) * 9,
        etaSecs: tick < 4 ? null : Math.max(0, Math.round((phases.length - pi) * 2.2 - (done / total) * 2.2)),
        errors: tick > 12 ? 2 : tick > 6 ? 1 : 0,
        skipped: Math.min(37, 3 + tick * 2),
      });
      if (done >= total) {
        pi++; done = 0;
        if (pi >= phases.length) {
          clearInterval(scanTimer); scanTimer = null; scanning = false;
          errors = [
            { path: "E:\\Backup\\Phone 2023\\broken_upload.mp4", kind: "no_duration", message: "ffprobe reported no duration." },
            { path: "\\\\nas\\media\\Movies\\sample.mkv", kind: "timeout", message: "Decoding took longer than 60 s." },
            ...(scenario === "empty" ? [] : THREE_ERRORS),
          ];
          nextId = 1;
          data = scenario === "empty" ? { groups: [], refuse: new Map() } : buildThree(sprites);
          undoStack.length = 0; hasResults = true;
          const r = current();
          emit("scan://finished", {
            status: "done", message: null,
            summary: {
              videos: files, groups: r.groups.length,
              duplicates: r.groups.reduce((a, g) => a + g.members.length - 1, 0),
              reclaimableBytes: r.totalReclaimableBytes, errors: errors.length,
              skippedSameFile: 1, skippedOnline: 37, cacheHits: args.useCache ? 1712 : 0, elapsedSecs: (Date.now() - started) / 1000,
            },
          });
        }
      }
    }, 100);
  }

  const commands = {
    async get_app_state() {
      return { appVersion: "2.1.0", ffmpeg, settings: { ...settings }, cache: { ...cache }, scanning, hasResults };
    },
    async save_settings({ settings: s }) {
      const t = Math.round(Number(s.threshold));
      const ts = Number(s.tileSize);
      // "prefer_folder" is never stored, nor an unknown rule: keep the previous one
      const keepRule = KEEP.includes(s.keepRule) && s.keepRule !== "prefer_folder" ? s.keepRule : settings.keepRule;
      settings = {
        ...settings, ...s, keepRule,
        threshold: Math.min(100, Math.max(60, isFinite(t) ? t : 90)),
        tileSize: isFinite(ts) && s.tileSize !== null && s.tileSize !== "" ? Math.min(480, Math.max(200, Math.round(ts / 10) * 10)) : 340,
      };
      return { ...settings };
    },
    async pick_folders() {
      await delay(150);
      pickCount++;
      return [`D:\\Videos\\Picked ${pickCount}`, `E:\\Archive\\Picked ${pickCount}`];
    },
    async pick_folder() {
      await delay(150);
      return cancelPick ? null : "E:\\Backup\\Phone 2023";
    },
    async normalize_dropped({ paths }) {
      const out = [];
      for (const p of paths) {
        const last = p.split("\\").pop();
        const dir = /\.[a-z0-9]{2,4}$/i.test(last) ? p.slice(0, p.length - last.length - 1) : p;
        if (!out.includes(dir)) out.push(dir);
      }
      return out;
    },
    async start_scan(args) {
      if (scanning) throw "A scan is already running.";
      if (!ffmpeg.found) throw "FFmpeg is missing. Put ffmpeg.exe and ffprobe.exe next to the app or on PATH.";
      if (!args.folders || !args.folders.length) throw "Add at least one folder.";
      runScan(args);
      return null;
    },
    async cancel_scan() {
      if (scanTimer) { clearInterval(scanTimer); scanTimer = null; }
      if (scanning) { scanning = false; setTimeout(() => emit("scan://finished", { status: "cancelled", message: null, summary: null }), 50); }
      return null;
    },
    async get_results({ threshold, sort, rule, folder }) {
      await delay(20);
      if (rule !== undefined && !KEEP.includes(rule)) throw `Unknown keep rule: ${rule}`;
      settings.threshold = threshold; settings.sort = sort;
      view = { rule: rule ?? view.rule, folder: rule === "prefer_folder" ? folder : null };
      return results(threshold, sort);
    },
    // every member but member 0 (Best) of each group under the rule
    async autoselect({ rule, folder, threshold }) {
      if (!KEEP.includes(rule)) throw `Unknown keep rule: ${rule}`;
      if (rule === "prefer_folder" && !folder) throw "Choose a folder for “Prefer a folder”.";
      return results(threshold, settings.sort, rule, folder).groups.flatMap((g) => g.members.slice(1).map((m) => m.id));
    },
    // the byte-identical copies: one file of each identical set is kept (Best when it is in the set)
    async select_exact({ rule, folder, threshold }) {
      if (!KEEP.includes(rule)) throw `Unknown keep rule: ${rule}`;
      const ids = [];
      for (const g of results(threshold, settings.sort, rule, folder, true)) {
        const set = g._star.filter((m, i) => isExactInStar(m, i));
        if (set.length < 2) continue;
        const keep = set.some((m) => m.id === g.members[0].id) ? g.members[0].id : set[keeperIndex(set, rule, folder)].id;
        for (const m of g.members) if (m.id !== keep && set.some((s) => s.id === m.id)) ids.push(m.id);
      }
      return ids;
    },
    // no Recycle Bin, no undo; the file that data.refuse marks fails like a locked file
    async delete_permanently({ ids }) {
      await delay(250);
      if (scanning) throw "A scan is running.";
      const byId = new Map(allMembers().map((m) => [m.id, m]));
      const failed = [];
      let deleted = 0, freed = 0;
      for (const id of ids) {
        const m = byId.get(id);
        if (!m || m._removed) continue;
        if (data.refuse.has(id)) { failed.push({ path: m.path, reason: "Access is denied. (os error 5)" }); continue; }
        m._removed = true; deleted++; freed += m.size;
      }
      return { deleted, freedBytes: freed, refused: [], failed, results: current() };
    },
    async recycle({ ids }) {
      await delay(250);
      const byId = new Map(allMembers().map((m) => [m.id, m]));
      const refused = [], batch = [];
      let freed = 0;
      for (const id of ids) {
        const m = byId.get(id);
        if (!m || m._removed) continue;
        if (data.refuse.has(id)) { refused.push({ path: m.path, reason: data.refuse.get(id) }); continue; }
        m._removed = true; batch.push(m); freed += m.size;
      }
      if (batch.length) undoStack.push(batch); // a recycle that moved nothing pushes no batch
      return { recycled: batch.length, freedBytes: freed, refused, results: current() };
    },
    async undo_recycle() {
      await delay(200);
      if (!undoStack.length) throw "Nothing to undo.";
      const batch = undoStack.pop(); // the most recent batch first
      for (const m of batch) m._removed = false;
      return { restored: batch.length, failed: [], results: current() };
    },
    async open_file({ id }) { notify("open_file", { id }); return null; },
    async reveal_file({ id }) { notify("reveal_file", { id }); return null; },
    async copy_text({ text }) {
      try { await navigator.clipboard.writeText(text); } catch { /* clipboard may be blocked in a preview */ }
      return null;
    },
    async clear_cache() { cache = { rows: 0, bytes: 0 }; return { ...cache }; },
    async get_errors() {
      return errors.length ? errors : [
        { path: "E:\\Backup\\Phone 2023\\broken_upload.mp4", kind: "no_duration", message: "ffprobe reported no duration." },
        { path: "\\\\nas\\media\\Movies\\sample.mkv", kind: "timeout", message: "Decoding took longer than 60 s." },
        { path: "D:\\Videos\\Family\\clip_0007.3gp", kind: "too_few_frames", message: "Only 3 frames could be decoded." },
      ];
    },
  };

  if (scenario === "scanning") {
    scanning = true;
    settings.findCutCopies = true;
    setTimeout(() => { scanning = false; runScan({ folders, findCutCopies: true, useCache: true }); }, 400);
  }

  // Browser drag and drop stands in for the Tauri drag-drop event.
  function onDragDrop(cb) {
    const pos = (e) => ({ x: e.clientX, y: e.clientY });
    let depth = 0;
    const enter = (e) => { e.preventDefault(); if (depth++ === 0) cb({ type: "enter", paths: [], position: pos(e) }); };
    const over = (e) => { e.preventDefault(); cb({ type: "over", position: pos(e) }); };
    const leave = (e) => { if (--depth <= 0) { depth = 0; cb({ type: "leave" }); } };
    const drop = (e) => {
      e.preventDefault(); depth = 0;
      const files = [...(e.dataTransfer?.files || [])];
      const paths = files.length ? files.map((f) => `C:\\Dropped\\${f.name}`) : ["C:\\Dropped\\Folder"];
      cb({ type: "drop", paths, position: pos(e) });
    };
    window.addEventListener("dragenter", enter);
    window.addEventListener("dragover", over);
    window.addEventListener("dragleave", leave);
    window.addEventListener("drop", drop);
    return Promise.resolve(() => {
      window.removeEventListener("dragenter", enter); window.removeEventListener("dragover", over);
      window.removeEventListener("dragleave", leave); window.removeEventListener("drop", drop);
    });
  }

  return {
    invoke: async (name, args = {}) => {
      const fn = commands[name];
      if (!fn) throw `Unknown command: ${name}`;
      return fn(args);
    },
    listen: (name, cb) => {
      if (!listeners.has(name)) listeners.set(name, new Set());
      listeners.get(name).add(cb);
      return Promise.resolve(() => listeners.get(name).delete(cb));
    },
    onDragDrop,
    extras: { scenario, initialFolders: folders.slice(), memberById: (id) => allMembers().find((m) => m.id === id) },
  };
}
