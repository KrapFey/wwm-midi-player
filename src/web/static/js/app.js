// WWM MIDI Player web UI: renders backend state and forwards user actions.
//
// All player logic lives in Rust (src-tauri/src/api.rs). This module only
// renders `state` (Api.get_state()), applies push events from the backend, and
// animates playback locally from a clock snapshot (see clock.js), so no
// per-frame IPC is needed.

import { connectBackend } from "./bridge.js";
import { Clock, formatTime } from "./clock.js";
import { noteColor } from "./color.js";
import { activeSkin, applySkin, setTitle } from "./skin.js";
import { Slider } from "./slider.js";
import { foldNote, Visualizer } from "./visualizer.js";

const CLOCK_RESYNC_MS = 1000;
const GAME_CHECK_MS = 2000;  // how often WWM mode looks for the game window
const TELEMETRY_INTERVAL_MS = 100;
const TOAST_MS = 5000;
const SEEK_STEP_SECONDS = 5;
const VOLUME_STEP = 8;
const DRAG_THRESHOLD_PX = 5;  // pointer travel before a press on a song becomes a drag
const FIT_GAIN = 0.05;  // Auto-fit is worth pointing out when it adds this much
const UPCOMING_CHORDS = 6;  // chords in the WWM "next keys" strip
const NOW_SECONDS = 0.15;  // a chord shows as "now" this long after it starts
const NATURAL_DEGREES = ["1", "2", "3", "4", "5", "6", "7"];
const OCTAVES = [["high", "High"], ["med", "Medium"], ["low", "Low"]];
// keys.rs: the MIDI note each binding plays.
const OCTAVE_BASES = { low: 48, med: 60, high: 72 };
const DEGREE_OFFSETS = { 1: 0, "#1": 1, 2: 2, b3: 3, 3: 4, 4: 5, "#4": 6, 5: 7, "#5": 8, 6: 9, b7: 10, 7: 11 };
// Keys that are shortcuts only together with Ctrl; every other shortcut is Ctrl-free.
const CTRL_SHORTCUTS = new Set(["o", "s"]);

const $ = (id) => document.getElementById(id);

let api;
let state;
let visualizer;
let progress;
let volume;
let selected = -1;
let menuIndex = -1;
let lastSecond = -1;
let lastTelemetry = -Infinity;  // so the first frame fills the HUD readouts
let toastTimer = 0;
let renderedSongsKey = null;  // the search + song paths the list's rows were built for
let suppressClick = false;  // set for the click that ends a song drag
let keyBindings = null;
let noteKeys = new Map();  // MIDI note (48-83) -> its game key, e.g. "Shift+Q"
let capturing = null;  // {octave, degree} while the key editor waits for a key
let keysFromSettings = false;  // the key editor returns to Settings when closed
let naming = null;  // "new" | "rename" while the playlist name box is open
let showRemaining = false;  // the time shows time left instead of elapsed
let gameRunning = null;  // WWM mode: is the game's window there (null: not checked)
let lastUpcoming = "";  // the chords the "next keys" strip shows
const clock = new Clock();

// ---- Helpers --------------------------------------------------------------

/** The song the Tracks pane / transpose controls act on: now playing, else selected. */
const focusIndex = () => (state.now_playing >= 0 ? state.now_playing : state.current);
const focusFile = () => state.files[focusIndex()];
const position = () => clock.position(state.duration);

/** Apply a full state (from a call) or a partial one (events leave out unchanged parts). */
function applyState(next) {
  const wasAudio = state?.is_audio;
  state = { ...state, ...next };
  if (selected < 0 || selected >= state.files.length || state.now_playing >= 0) selected = state.current;
  render();
  if (wasAudio && !state.is_audio) checkGame();  // just switched to WWM: say at once
}

function refreshSkin() {
  const { skin, palette } = applySkin(state);
  visualizer.setSkin(skin, palette);
  renderTracks();
  renderSettings();
}

// ---- Rendering ------------------------------------------------------------

function render() {
  // Fit badges are only colored in WWM mode, where they matter (css).
  document.documentElement.dataset.mode = state.is_audio ? "audio" : "wwm";
  renderPlaylists();
  renderUpdate();
  renderSongs();
  renderNowPlaying();
  renderGameStatus();
  renderTracks();
  renderSongTools();
  visualizer.setRange(state.is_audio ? null : state.wwm_range);
  $("key-method").value = state.key_method ?? "post";
}

function rangeClass(fraction) {
  return fraction >= 0.95 ? "good" : fraction >= 0.8 ? "fair" : "poor";
}

const percent = (fraction) => `${Math.round(fraction * 100)}%`;

/** [transpose tag,] WWM-fit badge - flagged when Auto-fit would do noticeably better. */
function fitBadge(file) {
  const parts = [];
  if (file.transpose) {
    const shift = document.createElement("span");
    shift.className = "fit-shift";
    shift.textContent = file.transpose > 0 ? `+${file.transpose}` : `−${-file.transpose}`;
    shift.title = `Transposed ${file.transpose > 0 ? "up" : "down"} ${Math.abs(file.transpose)} semitone(s)`;
    parts.push(shift);
  }
  const badge = document.createElement("span");
  badge.className = `range-badge ${rangeClass(file.in_range)}`;
  badge.textContent = percent(file.in_range);
  badge.title = `${percent(file.in_range)} of the notes are inside WWM's playable range`;
  if ((file.best_range ?? 0) - file.in_range >= FIT_GAIN) {
    badge.classList.add("can-fit");
    badge.textContent += " ↑";
    badge.title += `\nAuto-fit (Tracks tab) would reach ${percent(file.best_range)}`;
  }
  parts.push(badge);
  return parts;
}

// ---- WWM: game window, next keys -------------------------------------------

async function checkGame() {
  if (!state || state.is_audio) return;
  gameRunning = await api.game_running();
  renderGameStatus();
}

function renderGameStatus() {
  const status = $("game-status");
  status.classList.toggle("hidden", state.is_audio || gameRunning === null);
  status.classList.toggle("found", gameRunning === true);
  status.textContent = gameRunning ? "Game found" : "Game not running";
  status.title = gameRunning
    ? "Where Winds Meet is open: WWM mode plays in it."
    : "Start Where Winds Meet before playing in WWM mode.";
}

function setBindings(bindings) {
  keyBindings = bindings;
  noteKeys = new Map();
  for (const [octave, base] of Object.entries(OCTAVE_BASES)) {
    for (const [degree, offset] of Object.entries(DEGREE_OFFSETS)) {
      const key = bindings[octave]?.[degree];
      if (key) noteKeys.set(base + offset, key);
    }
  }
  lastUpcoming = "";  // redraw the strip with the new keys
}

/** A game key as a keycap: "Shift+Q" -> ⇧Q, "Ctrl+E" -> ^E. */
function keycap(binding = "?") {
  const cap = document.createElement("kbd");
  const key = binding.split("+").pop();
  const modifier = binding.startsWith("Shift+") ? "⇧" : binding.startsWith("Ctrl+") ? "^" : "";
  if (modifier) {
    const small = document.createElement("small");
    small.textContent = modifier;
    cap.append(small);
  }
  cap.append(key);
  return cap;
}

/** WWM mode: the next chords as the game keys that play them (folded like keys.rs). */
function renderUpcoming(seconds) {
  const strip = $("upcoming");
  const show = !state.is_audio && state.now_playing >= 0;
  strip.classList.toggle("hidden", !show);
  if (!show) return;
  const chords = visualizer.upcoming(seconds - NOW_SECONDS, UPCOMING_CHORDS);
  const signature = `${chords.map((c) => c.start).join()}|${chords[0]?.start <= seconds}`;
  if (signature === lastUpcoming) return;
  lastUpcoming = signature;
  const [low, high] = state.wwm_range;
  strip.replaceChildren(...chords.map((chord) => {
    const group = document.createElement("div");
    group.className = "chord";
    group.classList.toggle("now", chord.start <= seconds);
    const notes = [...new Set(chord.notes.map((n) => foldNote(n, low, high)))].sort((a, b) => a - b);
    group.append(...notes.map((note) => keycap(noteKeys.get(note))));
    return group;
  }));
}

function renderUpdate() {
  const update = state.update;
  const button = $("update-button");
  const busy = {
    checking: "Checking…",
    downloading: `Downloading ${Math.round(update.progress * 100)}%`,
    installing: "Starting installer…",
  }[update.busy];
  $("update-status").textContent = busy
    ?? (update.available ? `v${update.latest} available` : `v${update.current}`);
  $("update-status").title = update.error;
  button.disabled = Boolean(update.busy);
  button.textContent = !update.available ? "Check" : update.can_install ? "Install" : "Download";
}

async function onUpdateButton() {
  const update = state.update;
  if (!update.available) {
    state.update = await api.check_for_update(false);
  } else if (!update.can_install
      || confirm(`Install version ${update.latest}?\n\nThe installer will be downloaded and `
        + "started, and the player will close so it can be updated.")) {
    state.update = await api.install_update();
  }
  renderUpdate();
}

function renderPlaylists() {
  const select = $("playlist-select");
  select.replaceChildren(...state.playlists.map((name) => new Option(name, name)));
  select.value = state.playlist;
}

async function switchPlaylist(name) {
  openedPlaylist(await api.switch_playlist(name));
}

/**
 * Render the playlist. Rows are only rebuilt when the songs or the search
 * change; otherwise (play/pause, F-keys, analysis details...) each existing
 * row is patched, and its text only rewritten if it actually changed - a
 * full rebuild of a few hundred rows on every state event was the slow part.
 */
function renderSongs() {
  const list = $("song-list");
  const needle = $("search").value.trim().toLowerCase();
  const key = `${needle}\n${state.files.map((file) => file.path).join("\n")}`;
  if (key !== renderedSongsKey) {
    renderedSongsKey = key;
    list.replaceChildren(...state.files.flatMap((file, index) => {
      if (needle && !`${file.artist} ${file.title}`.toLowerCase().includes(needle)) return [];
      const item = document.createElement("li");
      item.className = "song";
      item.dataset.index = index;
      item.innerHTML = `<span class="glyph"><span class="play-glyph">&#9654;</span>
        <svg class="grip" viewBox="0 0 24 24"><circle cx="9" cy="6" r="1.6"/><circle cx="15" cy="6" r="1.6"/>
        <circle cx="9" cy="12" r="1.6"/><circle cx="15" cy="12" r="1.6"/><circle cx="9" cy="18" r="1.6"/>
        <circle cx="15" cy="18" r="1.6"/></svg></span><span class="title"></span>
        <span class="details"></span><span class="artist"></span>`;
      return [item];
    }));
  }
  for (const item of list.children) patchSong(item, state.files[Number(item.dataset.index)]);
  $("empty-songs").classList.toggle("hidden", state.files.length > 0);
  renderSummary(list.children.length);
}

/** "12 songs · 48:10" under the playlist picker ("3 of 12 songs" while searching). */
function renderSummary(shown) {
  const total = state.files.length;
  const seconds = state.files.reduce((sum, file) => sum + (file.duration ?? 0), 0);
  const count = shown < total ? `${shown} of ${total} songs` : `${total} song${total === 1 ? "" : "s"}`;
  $("playlist-summary").textContent = total ? `${count} · ${formatTime(seconds)}` : "";
}

function patchSong(item, file) {
  const index = Number(item.dataset.index);
  item.classList.toggle("selected", index === selected);
  item.classList.toggle("playing", index === state.now_playing);
  const signature = [file.title, file.artist, file.duration, file.tracks, file.in_range,
    file.best_range, file.transpose, file.unreadable].join("\n");
  if (item.dataset.signature === signature) return;
  item.dataset.signature = signature;
  item.classList.toggle("broken", Boolean(file.unreadable));
  item.title = file.unreadable
    ? `Couldn't read this file - it may have been moved, renamed or damaged.\n${file.path}`
    : `${file.path}\nDrag to reorder`;
  item.querySelector(".title").textContent = file.title;
  item.querySelector(".artist").textContent = file.artist;
  item.querySelector(".details").replaceChildren(...songDetails(file));
}

/**
 * Move the selection highlight without rebuilding the list. Rebuilding on a
 * click swaps the row out from under the second click of a double-click, and
 * the browser then never fires dblclick (so double-click-to-play broke).
 */
function selectSong(index) {
  selected = index;
  for (const item of $("song-list").children) {
    item.classList.toggle("selected", Number(item.dataset.index) === index);
  }
}

/** Duration · track count · WWM-fit badge, once the backend has analyzed the file. */
function songDetails(file) {
  if (file.unreadable) {
    const badge = document.createElement("span");
    badge.className = "range-badge broken-badge";
    badge.textContent = "can't read";
    return [badge];
  }
  if (file.duration === null) return [];
  const text = document.createElement("span");
  text.textContent = `${formatTime(file.duration)} · ${file.tracks} tr`;
  return [text, ...fitBadge(file)];
}

function renderNowPlaying() {
  const file = focusFile();
  setTitle($("np-title"), file ? file.title : "No files loaded");
  $("np-artist").textContent = file ? file.artist : "";
  $("np-fit").replaceChildren(...(file?.duration != null ? fitBadge(file) : []));
  const playing = state.playing && !state.paused;
  $("play").classList.toggle("playing", playing);
  const status = $("chip-status");
  status.textContent = playing ? "● PLAYING" : state.paused ? "● PAUSED" : "● STANDBY";
  status.classList.toggle("live", playing);
  $("chip-mode").textContent = state.is_audio ? "AUDIO" : "WWM";
  for (const button of $("mode-select").children) {
    const on = button.dataset.audio === String(state.is_audio);
    button.classList.toggle("active", on);
    button.setAttribute("aria-checked", on);
  }
  $("shuffle").classList.toggle("active", state.shuffle);
  $("repeat").classList.toggle("active", state.repeat);
  $("mini-player").classList.toggle("active", state.mini_open);
  progress.max = state.duration;
  volume.set(state.volume);
}

function renderSongTools() {
  const file = focusFile();
  for (const id of ["transpose-down", "transpose-up", "transpose-auto"]) $(id).disabled = !file;
  const shift = file ? file.transpose : 0;
  $("transpose-value").textContent = shift > 0 ? `+${shift}` : String(shift);
  const fraction = file?.in_range;
  $("range-fill").style.width = fraction == null ? "0" : `${fraction * 100}%`;
  $("range-fill").className = fraction == null ? "" : rangeClass(fraction);
  $("range-value").textContent = fraction == null ? "–" : `${Math.round(fraction * 100)}%`;
}

function renderTracks() {
  const skin = activeSkin(state);
  const list = $("track-list");
  const muted = new Set(state.muted);
  list.replaceChildren(...state.tracks.map((track) => {
    const row = document.createElement("li");
    row.className = "track";
    row.innerHTML = `<span class="swatch"></span><span class="name"></span>
      <button class="solo" title="Solo: mute every other track">S</button>
      <label class="switch"><input type="checkbox"><span></span></label>`;
    row.querySelector(".swatch").style.background = noteColor(skin.note_colors, track.index, track.is_drum);
    row.querySelector(".name").textContent = track.name;
    const solo = row.querySelector(".solo");
    solo.classList.toggle("active", state.soloed === track.index);
    solo.addEventListener("click", async () => {
      applyMute(await api.solo_track(track.index, state.soloed !== track.index));
    });
    const toggle = row.querySelector("input");
    toggle.checked = !muted.has(track.index);
    toggle.addEventListener("change", async () => {
      applyMute(await api.set_track_enabled(track.index, toggle.checked));
    });
    return row;
  }));
  $("empty-tracks").classList.toggle("hidden", state.tracks.length > 0);
  visualizer.setMuted(state.muted);
}

function applyMute({ muted, soloed }) {
  state.muted = muted;
  state.soloed = soloed;
  renderTracks();
}

function renderSettings() {
  const select = $("skin-select");
  select.replaceChildren(...Object.entries(state.skins).map(([key, skin]) => new Option(skin.display_name, key)));
  select.value = state.skin;
  const themeable = Object.keys(activeSkin(state).palettes).length > 1;
  $("theme").checked = state.theme === "light";
  $("theme").disabled = !themeable;
  $("theme-row").classList.toggle("disabled", !themeable);
}

function buildTelemetry() {
  const readouts = [["voices", "VOICES", "--green"], ["density", "NOTES/S", "--solo"],
    ["tracks", "TRACKS", "--mode"], ["range", "RANGE", "--highlight"], ["time", "T+", "--accent-1"]];
  $("telemetry").replaceChildren(...readouts.map(([key, label, color]) => {
    const chip = document.createElement("div");
    chip.className = "readout";
    chip.dataset.readoutChip = key;
    chip.style.setProperty("--readout-color", `var(${color})`);
    chip.innerHTML = `<i></i>${label} <b data-readout="${key}"></b>`;
    return chip;
  }));
}

function renderTelemetry(stats, seconds) {
  const minutes = Math.floor(seconds / 60);
  const inRange = focusFile()?.in_range;
  const values = {
    voices: String(stats.voices).padStart(2, "0"),
    density: stats.density.toFixed(1).padStart(4, "0"),
    tracks: String(stats.tracks).padStart(2, "0"),
    range: inRange == null ? "--" : `${Math.round(inRange * 100)}%`,
    time: `${String(minutes).padStart(2, "0")}:${(seconds - minutes * 60).toFixed(1).padStart(4, "0")}`,
  };
  for (const element of document.querySelectorAll("[data-readout]")) {
    element.textContent = values[element.dataset.readout];
  }
  // The range readout only means something in WWM mode.
  document.querySelector('[data-readout-chip="range"]').classList.toggle("hidden", state.is_audio);
}

function showToast(message, kind = "error") {
  $("toast-message").textContent = message;
  $("toast").classList.toggle("info", kind === "info");
  $("toast").classList.remove("hidden");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => $("toast").classList.add("hidden"), TOAST_MS);
}

// ---- Backend events -------------------------------------------------------

function onEvent(name, payload) {
  if (!state) return;
  switch (name) {
    case "state": {
      const skinChanged = payload.skin !== state.skin || payload.theme !== state.theme;
      applyState(payload);
      if (skinChanged) refreshSkin();
      break;
    }
    case "details": {
      // A batch of analyzed songs (or one changed transpose).
      const byPath = new Map(payload.map((file) => [file.path, file]));
      state.files = state.files.map((file) => byPath.get(file.path) ?? file);
      renderSongs();
      renderSongTools();
      renderNowPlaying();
      break;
    }
    case "duration":
      state.duration = payload.seconds;
      progress.max = payload.seconds;
      break;
    case "clock":
      clock.set(payload);
      break;
    case "notes":
      loadNotes();  // a new song: fetch its notes (binary, they can be megabytes)
      break;
    case "notes_shift":
      visualizer.setShift(payload);
      break;
    case "tracks":
      state.tracks = payload.tracks;
      applyMute(payload);
      break;
    case "error":
      // Nothing is playing any more: reset progress, like a fresh start.
      state.now_playing = -1;
      state.playing = false;
      state.duration = 0;
      progress.max = 0;
      lastSecond = -1;
      clock.set({ position: 0, playing: false });
      visualizer.clear();
      render();
      showToast(payload.message);
      checkGame();  // e.g. "the game is not running"
      break;
    case "status":
      showToast(payload.message, "info");
      break;
    case "update":
      state.update = payload;
      renderUpdate();
      break;
    case "drag":  // files from Explorer over the window (the backend sees those drags, not the page)
      $("drop-overlay").classList.toggle("hidden", !payload.active);
      break;
  }
}

async function loadNotes() {
  const shown = await api.get_notes();
  visualizer.load(shown.notes, shown);
  lastTelemetry = -Infinity;  // refresh the HUD readouts on the next frame
}

// ---- Frame loop -----------------------------------------------------------

function frame(now) {
  // While scrubbing, the visualizer follows the drag before the seek commits.
  const seconds = progress.dragging ? progress.value : position();
  const stats = visualizer.render(seconds);
  progress.set(seconds);
  const second = Math.floor(seconds);
  if (second !== lastSecond) {
    lastSecond = second;
    const shown = showRemaining
      ? `-${formatTime(Math.max(0, state.duration - seconds))}`
      : formatTime(seconds);
    $("time").textContent = `${shown} / ${formatTime(state.duration)}`;
  }
  renderUpcoming(seconds);
  if (now - lastTelemetry > TELEMETRY_INTERVAL_MS) {
    lastTelemetry = now;
    renderTelemetry(stats, seconds);
  }
  requestAnimationFrame(frame);
}

// ---- Playlist actions -----------------------------------------------------

async function addFiles() {
  applyState(await api.add_files());
}

async function removeSong(index) {
  const wasPlaying = index === state.now_playing;
  applyState(await api.remove_file(index));
  if (wasPlaying) visualizer.clear();
}

async function playlistAction(action, index) {
  if (action === "play") await api.play_index(index);
  else if (action === "reveal") await api.reveal_file(index);
  else if (action === "remove") await removeSong(index);
}

function showMenu(menu, x, y) {
  menu.classList.remove("hidden");
  menu.style.left = `${Math.min(x, window.innerWidth - menu.offsetWidth - 4)}px`;
  menu.style.top = `${Math.min(y, window.innerHeight - menu.offsetHeight - 4)}px`;
}

function openContextMenu(event, index) {
  event.preventDefault();
  menuIndex = index;
  selectSong(index);
  showMenu($("context-menu"), event.clientX, event.clientY);
}

/** A playlist that replaced the open one (new, imported, after a delete): nothing plays. */
function openedPlaylist(next) {
  applyState(next);
  selected = state.current;
  visualizer.clear();
  renderSongs();
}

async function playlistMenuAction(item) {
  if (item.dataset.sort) {
    applyState(await api.sort_playlist(item.dataset.sort));
    return;
  }
  switch (item.dataset.action) {
    case "new":
    case "rename":
      startNaming(item.dataset.action);
      break;
    case "import": {
      const before = state.playlist;
      const next = await api.import_playlist();
      if (next.playlist !== before) openedPlaylist(next);
      break;
    }
    case "export":
      await SHORTCUTS.s();
      break;
    case "clear":
      if (state.files.length && confirm(`Remove all ${state.files.length} songs from "${state.playlist}"?`
          + "\n\nThe MIDI files themselves stay where they are.")) {
        openedPlaylist(await api.clear_playlist());
      }
      break;
    case "delete":
      if (confirm(`Delete the playlist "${state.playlist}"?\n\nIts songs' MIDI files stay where they are.`)) {
        openedPlaylist(await api.delete_playlist());
      }
      break;
  }
}

/** Swap the playlist picker for a name box (new playlist / rename). */
function startNaming(mode) {
  naming = mode;
  const input = $("playlist-name");
  input.value = mode === "rename" ? state.playlist : "";
  input.placeholder = "Playlist name";
  $("playlist-select").classList.add("hidden");
  input.classList.remove("hidden");
  input.focus();
  input.select();
}

async function finishNaming(save) {
  if (!naming) return;
  const mode = naming;
  naming = null;
  const name = $("playlist-name").value.trim();
  $("playlist-name").classList.add("hidden");
  $("playlist-select").classList.remove("hidden");
  if (!save || !name || (mode === "rename" && name === state.playlist)) return;
  if (mode === "new") openedPlaylist(await api.new_playlist(name));
  else applyState(await api.rename_playlist(name));
}

function bindSongList() {
  const list = $("song-list");
  const songAt = (event) => event.target.closest(".song");
  list.addEventListener("click", (event) => {
    const song = songAt(event);
    if (song && !suppressClick) selectSong(Number(song.dataset.index));
  });
  list.addEventListener("dblclick", (event) => {
    const song = songAt(event);
    if (song) api.play_index(Number(song.dataset.index));
  });
  list.addEventListener("contextmenu", (event) => {
    const song = songAt(event);
    if (song) openContextMenu(event, Number(song.dataset.index));
  });
  // Drag to reorder - with pointer events, not HTML5 drag-and-drop: the
  // Rust/Tauri build handles drag-and-drop natively to get real file paths
  // from Explorer, and on Windows that disables HTML5 dragging in the page.
  const clearMarkers = () => {
    for (const song of list.querySelectorAll(".drop-before, .drop-after")) {
      song.classList.remove("drop-before", "drop-after");
    }
  };
  let drag = null;  // {source, startY, item, active} while the button is down on a song
  list.addEventListener("pointerdown", (event) => {
    const song = songAt(event);
    if (song && event.button === 0) {
      drag = { source: Number(song.dataset.index), startY: event.clientY, item: song, active: false };
    }
  });
  window.addEventListener("pointermove", (event) => {
    if (!drag) return;
    if (!drag.active) {
      if (Math.abs(event.clientY - drag.startY) < DRAG_THRESHOLD_PX) return;  // still a click
      drag.active = true;
      drag.item.classList.add("dragging");
    }
    clearMarkers();
    const song = document.elementFromPoint(event.clientX, event.clientY)?.closest("#song-list .song");
    if (!song) return;
    const rect = song.getBoundingClientRect();
    song.classList.add(event.clientY > rect.top + rect.height / 2 ? "drop-after" : "drop-before");
  });
  const endDrag = async () => {
    if (!drag) return;
    const { source, active, item } = drag;
    drag = null;
    item.classList.remove("dragging");
    const song = list.querySelector(".drop-before, .drop-after");
    const after = song?.classList.contains("drop-after");
    clearMarkers();
    if (!active || !song) return;
    suppressClick = true;  // the click that ends a drag isn't a selection
    setTimeout(() => (suppressClick = false));
    // The index the moved song ends up at, once it's taken out of the list.
    let target = Number(song.dataset.index) + (after ? 1 : 0);
    if (source < target) target -= 1;
    if (target !== source) applyState(await api.move_file(source, target));
  };
  window.addEventListener("pointerup", endDrag);
  window.addEventListener("pointercancel", () => { drag?.item.classList.remove("dragging"); drag = null; clearMarkers(); });
}

// ---- Keybinding editor ----------------------------------------------------

async function openKeyEditor() {
  keysFromSettings = !$("settings").classList.contains("hidden");
  $("settings").classList.add("hidden");
  setBindings((await api.get_keybindings()).bindings);
  $("keys-error").textContent = "";
  capturing = null;
  renderKeyEditor();
  $("keys-modal").classList.remove("hidden");
}

function closeKeyEditor() {
  capturing = null;
  $("keys-modal").classList.add("hidden");
  if (keysFromSettings) $("settings").classList.remove("hidden");
}

function renderKeyEditor() {
  $("keys-grid").replaceChildren(...OCTAVES.flatMap(([octave, label]) => {
    const heading = document.createElement("div");
    heading.className = "caption keys-octave";
    heading.textContent = label;
    const keys = NATURAL_DEGREES.map((degree) => {
      const button = document.createElement("button");
      button.className = "keycap";
      const waiting = capturing?.octave === octave && capturing?.degree === degree;
      button.classList.toggle("capturing", waiting);
      button.innerHTML = "<small></small><b></b>";
      button.querySelector("small").textContent = degree;
      button.querySelector("b").textContent = waiting ? "…" : keyBindings[octave]?.[degree] ?? "?";
      button.addEventListener("click", () => {
        capturing = { octave, degree };
        $("keys-error").textContent = "";
        renderKeyEditor();
      });
      return button;
    });
    return [heading, ...keys];
  }));
}

async function captureKey(event) {
  event.preventDefault();
  if (event.key === "Escape") {
    capturing = null;
    renderKeyEditor();
    return;
  }
  if (event.key.length !== 1) return;  // ignore Shift/Ctrl/arrows etc.
  const result = await api.set_keybinding(capturing.octave, capturing.degree, event.key);
  $("keys-error").textContent = result.error;
  setBindings(result.bindings);
  if (result.ok) capturing = null;
  renderKeyEditor();
}

// ---- Keyboard shortcuts ---------------------------------------------------

function setVolume(value) {
  state.volume = Math.max(0, Math.min(127, value));
  volume.set(state.volume);
  api.set_volume(state.volume);
}

/**
 * Seek by a step from the shown position. The clock moves right away (like a
 * progress-bar drag), so quick repeated presses add up instead of each one
 * starting from where the backend hasn't caught up yet.
 */
function seekBy(seconds) {
  if (!state.playing) return;
  const target = Math.max(0, Math.min(state.duration, position() + seconds));
  clock.set({ position: target, playing: clock.playing });
  api.seek(target);
}

const SHORTCUTS = {
  " ": () => api.play_pause(),
  ArrowLeft: () => seekBy(-SEEK_STEP_SECONDS),
  ArrowRight: () => seekBy(SEEK_STEP_SECONDS),
  ArrowUp: () => setVolume(state.volume + VOLUME_STEP),
  ArrowDown: () => setVolume(state.volume - VOLUME_STEP),
  Enter: () => selected >= 0 && api.play_index(selected),
  Delete: () => selected >= 0 && removeSong(selected),
  "/": () => $("search").focus(),
  m: () => api.toggle_mini_player(),
  o: () => addFiles(),
  s: async () => {
    if (await api.save_playlist()) showToast("Playlist saved.", "info");
  },
};

function onKeyDown(event) {
  if (capturing) {
    captureKey(event);
    return;
  }
  if (event.key === "Escape") {
    for (const id of ["context-menu", "playlist-menu"]) $(id).classList.add("hidden");
    if (!$("keys-modal").classList.contains("hidden")) closeKeyEditor();
    else $("settings").classList.add("hidden");
    if (document.activeElement === $("search")) $("search").blur();
    return;
  }
  const typing = event.target.matches("input[type=search], input[type=text], select");
  const modal = !$("keys-modal").classList.contains("hidden") || !$("settings").classList.contains("hidden");
  if (typing || modal) return;
  const key = event.key.length === 1 ? event.key.toLowerCase() : event.key;
  const ctrl = event.ctrlKey || event.metaKey;
  if (!SHORTCUTS[key] || ctrl !== CTRL_SHORTCUTS.has(key)) return;
  event.preventDefault();
  SHORTCUTS[key]();
}

// ---- User input -----------------------------------------------------------

function bindUi() {
  for (const tab of document.querySelectorAll(".tab")) {
    tab.addEventListener("click", () => {
      for (const other of document.querySelectorAll(".tab")) other.classList.toggle("active", other === tab);
      $("songs-pane").classList.toggle("hidden", tab.dataset.tab !== "songs");
      $("tracks-pane").classList.toggle("hidden", tab.dataset.tab !== "tracks");
    });
  }
  $("search").addEventListener("input", renderSongs);
  bindSongList();
  $("add-files").addEventListener("click", addFiles);
  $("playlist-select").addEventListener("change", (event) => switchPlaylist(event.target.value));
  $("playlist-menu-button").addEventListener("click", (event) => {
    event.stopPropagation();
    const menu = $("playlist-menu");
    if (!menu.classList.contains("hidden")) {
      menu.classList.add("hidden");
      return;
    }
    const button = event.currentTarget.getBoundingClientRect();
    menu.classList.remove("hidden");  // laid out, so it has a width to right-align by
    showMenu(menu, button.right - menu.offsetWidth, button.bottom + 4);
  });
  $("playlist-menu").addEventListener("click", (event) => {
    const item = event.target.closest("[data-action], [data-sort]");
    if (!item) return;  // a caption or separator
    $("playlist-menu").classList.add("hidden");
    playlistMenuAction(item);
  });
  $("playlist-name").addEventListener("keydown", (event) => {
    if (event.key === "Enter") finishNaming(true);
    if (event.key === "Escape") {
      event.stopPropagation();
      finishNaming(false);
    }
  });
  $("playlist-name").addEventListener("blur", () => finishNaming(true));
  $("context-menu").addEventListener("click", (event) => {
    const action = event.target.closest("[data-action]")?.dataset.action;
    $("context-menu").classList.add("hidden");
    if (action) playlistAction(action, menuIndex);
  });
  $("play").addEventListener("click", () => api.play_pause());
  $("previous").addEventListener("click", () => api.previous_track());
  $("next").addEventListener("click", () => api.next_track());
  $("shuffle").addEventListener("click", () => {
    state.shuffle = !state.shuffle;
    api.set_shuffle(state.shuffle);
    renderNowPlaying();
  });
  $("repeat").addEventListener("click", () => {
    state.repeat = !state.repeat;
    api.set_repeat(state.repeat);
    renderNowPlaying();
  });
  $("mini-player").addEventListener("click", () => api.toggle_mini_player());
  $("mode-select").addEventListener("click", (event) => {
    const audio = event.target.closest("[data-audio]")?.dataset.audio;
    if (audio && audio !== String(state.is_audio)) api.set_audio_mode(audio === "true");
  });
  $("time").addEventListener("click", () => {
    showRemaining = !showRemaining;
    lastSecond = -1;  // redraw now
  });
  $("transpose-down").addEventListener("click", async () => {
    applyState(await api.set_transpose((focusFile()?.transpose ?? 0) - 1));
  });
  $("transpose-up").addEventListener("click", async () => {
    applyState(await api.set_transpose((focusFile()?.transpose ?? 0) + 1));
  });
  $("transpose-auto").addEventListener("click", async () => applyState(await api.auto_transpose()));
  $("open-settings").addEventListener("click", () => $("settings").classList.remove("hidden"));
  $("close-settings").addEventListener("click", () => $("settings").classList.add("hidden"));
  $("settings").addEventListener("click", (event) => {
    if (event.target === $("settings")) $("settings").classList.add("hidden");  // the backdrop
  });
  document.addEventListener("click", (event) => {
    for (const id of ["context-menu", "playlist-menu"]) {
      if (!$(id).contains(event.target)) $(id).classList.add("hidden");
    }
  });
  $("skin-select").addEventListener("change", (event) => {
    state.skin = event.target.value;
    api.set_skin(state.skin);
    refreshSkin();
  });
  $("theme").addEventListener("change", (event) => {
    state.theme = event.target.checked ? "light" : "dark";
    api.set_theme(state.theme);
    refreshSkin();
  });
  $("open-keys").addEventListener("click", openKeyEditor);
  $("key-method").addEventListener("change", (event) => api.set_key_method(event.target.value));
  $("update-button").addEventListener("click", onUpdateButton);
  $("close-keys").addEventListener("click", closeKeyEditor);
  $("keys-modal").addEventListener("click", (event) => {
    if (event.target === $("keys-modal")) closeKeyEditor();
  });
  $("reset-keys").addEventListener("click", async () => {
    setBindings((await api.reset_keybindings()).bindings);
    capturing = null;
    $("keys-error").textContent = "";
    renderKeyEditor();
  });
  $("toast").addEventListener("click", () => $("toast").classList.add("hidden"));
  document.addEventListener("keydown", onKeyDown);
  progress = new Slider($("progress"), {
    onCommit: (seconds) => {
      if (state.files.length) {
        clock.set({ position: seconds, playing: clock.playing });
        api.seek(seconds);
      }
    },
    onHover: (seconds, x) => {
      const tip = $("seek-tip");
      tip.classList.toggle("hidden", seconds === null || !state.duration);
      if (seconds === null) return;
      tip.textContent = formatTime(seconds);
      tip.style.left = `${x}px`;
    },
  });
  volume = new Slider($("volume"), { max: 127, onInput: (value) => setVolume(Math.round(value)) });
}

async function init() {
  api = await connectBackend(onEvent);
  visualizer = new Visualizer($("visualizer"), await api.get_piano_layout());
  state = await api.get_state();
  setBindings((await api.get_keybindings()).bindings);
  await loadNotes();  // a reloaded page gets the playing song's notes back
  selected = state.current;
  buildTelemetry();
  bindUi();
  refreshSkin();
  render();
  await clock.resync(() => api.get_clock());
  setInterval(() => clock.resync(() => api.get_clock()), CLOCK_RESYNC_MS);
  checkGame();
  setInterval(checkGame, GAME_CHECK_MS);
  requestAnimationFrame(frame);
}

init();
