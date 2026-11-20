// Backend adapter. Uses Tauri 2 globals when present, else the mock backend.

let backend = null;

export const isMock = !window.__TAURI__;

export async function initApi() {
  if (!isMock) {
    const T = window.__TAURI__;
    backend = {
      invoke: (name, args) => T.core.invoke(name, args),
      listen: (name, cb) => T.event.listen(name, (e) => cb(e.payload)),
      onDragDrop: (cb) => T.webviewWindow.getCurrentWebviewWindow().onDragDropEvent((e) => cb(e.payload)),
      extras: null,
    };
    return;
  }
  const mock = await import("./mock.js");
  backend = await mock.createMockBackend(new URLSearchParams(location.search).get("mock") || "three");
}

export function invoke(name, args) {
  return backend.invoke(name, args);
}

export function listen(name, cb) {
  return backend.listen(name, cb);
}

/** cb receives { type: "enter"|"over"|"drop"|"leave", paths, position }. */
export function onDragDrop(cb) {
  if (backend.onDragDrop) return backend.onDragDrop(cb);
  return Promise.resolve(() => {});
}

/** Mock-only helpers (initial folders for the demo scenarios). null in Tauri. */
export function mockExtras() {
  return backend.extras || null;
}

/** A rejected command gives a string; normalise anything else to one. */
export function errText(e) {
  if (typeof e === "string") return e;
  if (e && e.message) return e.message;
  try { return JSON.stringify(e); } catch { return String(e); }
}
