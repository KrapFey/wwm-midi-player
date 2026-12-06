// Connects the page to its backend.
//
// In the app (Tauri) every api.<name>(...args) call becomes one
// invoke("call", {name, args}), dispatched by the Rust Api to its method of
// the same name; events arrive as an "app" event carrying [name, payload].
// api.get_notes() is the exception: the notes come from the "notes" command as
// raw bytes (see Api::notes_binary) and are decoded here.
// In a plain browser (scripts/preview.mjs, for UI work) there is no Tauri, so
// the page uses the mock backend in mock.js instead.

/** Unpack Api::notes_binary: u32 count, i32 melodic, i32 drums, then f32 starts,
 * f32 ends, u16 tracks, u8 notes, u8 is_drum - all little-endian. */
function decodeNotes(buffer) {
  const view = new DataView(buffer);
  const count = view.getUint32(0, true);
  const starts = new Float32Array(buffer, 12, count);
  const ends = new Float32Array(buffer, 12 + count * 4, count);
  const tracks = new Uint16Array(buffer, 12 + count * 8, count);
  const notes = new Uint8Array(buffer, 12 + count * 10, count);
  const drums = new Uint8Array(buffer, 12 + count * 11, count);
  const list = new Array(count);
  for (let i = 0; i < count; i++) list[i] = [starts[i], ends[i], notes[i], tracks[i], drums[i] === 1];
  return { notes: list, melodic: view.getInt32(4, true), drums: view.getInt32(8, true) };
}

function tauriApi(onEvent) {
  const { invoke } = window.__TAURI__.core;
  window.__TAURI__.event.listen("app", ({ payload: [name, data] }) => onEvent(name, data));
  const getNotes = async () => decodeNotes(await invoke("notes"));
  // A Proxy so every method name works without listing them; "then" must stay
  // undefined or awaiting the api object would treat it as a Promise.
  return new Proxy({}, {
    get: (_, name) => {
      if (name === "then") return undefined;
      if (name === "get_notes") return getNotes;
      return (...args) => invoke("call", { name, args });
    },
  });
}

export async function connectBackend(onEvent) {
  window.app = { onEvent };
  if (window.__TAURI__) return tauriApi(onEvent);
  const { createMockApi } = await import("./mock.js");
  return createMockApi(onEvent);
}
