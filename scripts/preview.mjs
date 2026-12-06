// Serve the web UI to a normal browser with the mock backend, for UI work.
//
// Usage: node scripts/preview.mjs [port]  ->  http://127.0.0.1:8765/index.html
// No pywebview/Tauri here, so js/bridge.js falls back to js/mock.js, which loads
// mock-state.json (a saved snapshot: real skins, piano layout, keybindings, plus
// a demo playlist, tracks and notes). URL parameters such as
// ?skin=cyberpunk&theme=light&tab=tracks set up views (see js/mock.js); open
// /mini.html for the mini player. Nothing is cached, so edits show on reload.
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../src/web/static/", import.meta.url));
const port = Number(process.argv[2] ?? 8765);
const types = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".json": "application/json",
  ".svg": "image/svg+xml", ".png": "image/png", ".ico": "image/x-icon", ".woff2": "font/woff2" };

createServer(async (request, response) => {
  const path = normalize(decodeURIComponent(new URL(request.url, "http://x").pathname)).replace(/^([\\/]\.\.)+/, "");
  try {
    const body = await readFile(join(root, path === "/" || path === "\\" ? "index.html" : path));
    response.writeHead(200, { "Content-Type": types[extname(path)] ?? "application/octet-stream", "Cache-Control": "no-store" });
    response.end(body);
  } catch {
    response.writeHead(404).end("not found");
  }
}).listen(port, "127.0.0.1", () => console.log(`Web UI preview: http://127.0.0.1:${port}/index.html`));
