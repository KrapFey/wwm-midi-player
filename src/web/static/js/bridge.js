// Connects the page to its backend.
//
// The same page runs on two backends while the app moves from Python to Rust:
// - Python (pywebview): pywebview injects window.pywebview.api (the Python
//   web.api.Api object; every method returns a Promise) and fires
//   "pywebviewready". Python pushes events by evaluating window.app.onEvent().
// - Rust (Tauri, src-tauri/): every api.<name>(...args) call becomes one
//   invoke("call", {name, args}) dispatched to the Rust Api's method of the
//   same name; events arrive as an "app" event carrying [name, payload].
// In a plain browser (web_preview.py, for UI development) neither exists, so
// after a short wait the page falls back to the mock backend in mock.js.

const PYWEBVIEW_WAIT_MS = 1500;

function tauriApi(onEvent) {
  const { invoke } = window.__TAURI__.core;
  window.__TAURI__.event.listen("app", ({ payload: [name, data] }) => onEvent(name, data));
  // A Proxy so every method name works without listing them; "then" must stay
  // undefined or awaiting the api object would treat it as a Promise.
  return new Proxy({}, {
    get: (_, name) => (name === "then" ? undefined : (...args) => invoke("call", { name, args })),
  });
}

export function connectBackend(onEvent) {
  window.app = { onEvent };
  return new Promise((resolve) => {
    if (window.__TAURI__) {
      resolve(tauriApi(onEvent));
      return;
    }
    if (window.pywebview?.api) {
      resolve(window.pywebview.api);
      return;
    }
    window.addEventListener("pywebviewready", () => resolve(window.pywebview.api), { once: true });
    setTimeout(async () => {
      if (window.pywebview) return;
      const { createMockApi } = await import("./mock.js");
      resolve(await createMockApi(onEvent));
    }, PYWEBVIEW_WAIT_MS);
  });
}
