// The bridge to the Rust side: Tauri's invoke and events in the app, the mock layer
// (dev/mock.js sets window.__REVIVE_MOCK__) in a plain browser.

const T = window.__TAURI__;
const M = window.__REVIVE_MOCK__;

export const inApp = !!T;

/** Calls a Tauri command (src/commands/*.rs). Rejects with the command's error text. */
export function invoke(cmd, args = {}) {
  if (T) return T.core.invoke(cmd, args);
  if (M) return M.invoke(cmd, args);
  return Promise.reject(new Error('no backend'));
}

/** Listens to a backend event (`wake`, `toast`, `tauri://drag-drop`). */
export function listen(name, fn) {
  if (T) return T.event.listen(name, (e) => fn(e.payload));
  if (M) return M.listen(name, fn);
  return Promise.resolve(() => {});
}

/** The window's own controls (the title bar); no-ops in the browser. */
export const win = {
  current: () => (T ? T.window.getCurrentWindow() : null),
  minimize: () => win.current()?.minimize(),
  toggleMaximize: () => win.current()?.toggleMaximize(),
  close: () => win.current()?.close(),
  show: () => win.current()?.show(),
  isMaximized: async () => (T ? win.current().isMaximized() : false),
  onResized: (fn) => (T ? win.current().onResized(fn) : null),
};
