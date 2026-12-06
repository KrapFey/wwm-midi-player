# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this project is

A Windows-only desktop MIDI player with two playback modes:

1. **Audio mode** — plays MIDI through a bundled SoundFont (`TOH.sf2`, ~420MB, Git LFS) with
   rustysynth, so you hear the music through your speakers like a normal player.
2. **WWM mode** — plays MIDI by posting keypresses to the game window "Where Winds Meet",
   mapping MIDI notes to the game's instrument (Konghou) key bindings, so the game character
   performs the song live. **This is the actual reason the project exists** — the audio player
   is really a secondary/preview feature.

The UI is HTML/CSS/JS in a native WebView2 window via **Tauri 2**, on a **Rust** backend. It can't
be a plain website: WWM mode needs Windows APIs (window lookup, `PostMessage`, global hotkeys,
running elevated), so Rust owns all logic and timing and the page only renders. Features on top
of playback: a falling-note piano visualizer (colored per MIDI track), per-track mute/solo, skins,
per-song transpose + WWM playable-range view, song details, drag & drop, an always-on-top mini
player, a playlist library, and self-update from GitHub releases.

Until 3.0.1 the backend was Python (pywebview); it was ported to Rust for timing (Python's
playback thread ran 17-30ms late whenever files were parsed - the GIL), speed (the whole library
parses in ~0.2s instead of ~10s) and a ~10MB exe. The page and the data formats (settings,
keybindings, .m3u playlists) were kept, and the installer migrates Python installs.

## Commands

All Rust commands run in `src-tauri/`:

```powershell
cargo run                                 # the app (debug; data in ../dev-data, WWM_HOME overrides)
cargo test                                # unit tests + Api scenarios (tests/api.rs) + skins (debug only:
                                          # release test binaries inherit the admin manifest and won't start)
cargo clippy --all-targets -- -D warnings # lint (pre-commit runs this)
cargo fmt
node ..\scripts\preview.mjs               # the UI in a normal browser with the mock backend
..\build-installer.ps1                    # release exe + Inno Setup installer -> Output\
```

The page files (`src/web/static`) are **embedded into the exe at build time**: rebuild after
editing them (the preview serves them live). The version is written only in
`src-tauri/Cargo.toml` (Tauri and the installer read it from there).

## Layout

```
src/web/static/            The UI: index.html + mini.html (always-on-top mini player), css/app.css
                           (skins as CSS variables + data-* attributes), js/ (app, mini, bridge,
                           skin, clock, visualizer canvas, slider, color, mock) - plain ES modules,
                           no build step. mock-state.json: demo data for the preview.
src-tauri/src/main.rs      Desktop shell (Shell impl): windows, file dialogs, Explorer reveal, mini
                           player window, drag & drop, F8-F11 global hotkeys, data paths, the
                           JS bridge command, SoundFont loading
src-tauri/src/api.rs       Api - everything the page calls (playlist, transport, seek, volume, mode,
                           mute/solo, transpose, skins, keybindings, playlist library, updates) and
                           the events it pushes
src-tauri/src/engine.rs    Real-time playback thread (Synth trait for audio; KeyOutput for WWM)
src-tauri/src/smf.rs       Lenient Standard MIDI File reader
src-tauri/src/midi.rs      Tempo map, visualizer notes, time-sorted playback stream, track summaries
src-tauri/src/analysis.rs  Song length, sounding tracks, WWM playable fraction, best transpose
src-tauri/src/playlist.rs  Navigation (shuffle/repeat), index bookkeeping, folders, .m3u, library
src-tauri/src/settings.rs  settings.json (per-field fallback, atomic save)
src-tauri/src/keys.rs      Konghou keybindings (keybindings.json) + posting keys to the game
src-tauri/src/audio.rs     rustysynth Synthesizer rendered into a cpal output stream
src-tauri/src/updater.rs   GitHub latest-release check, verified installer download
src-tauri/data/            skins.json (the skins), piano_layout.json (88-key geometry)
src-tauri/vendor/rustysynth  rustysynth 1.3.8 + one fix: zone-less instruments (TOH.sf2 has one)
                           are silent instead of failing the whole SoundFont
src-tauri/app.manifest     requireAdministrator (release builds only - see build.rs)
src-tauri/tests/           api.rs (Api end to end with a fake shell), skins.rs
installer.iss, build-installer.ps1   Installer (Inno Setup); migrates Python-era installs
scripts/preview.mjs        Static server for the UI preview (no dependencies)
docs/screenshots/          README screenshots
```

Installed, the app keeps `settings.json`, `keybindings.json`, `playlists\` and `TOH.sf2` beside
its exe (Program Files; it runs elevated, so that's writable).

## Architecture: Rust backend, page renders

- **All logic and state live in Rust.** `api::Api` holds the state behind one `Mutex`; the page
  renders `get_state()` and forwards input by calling Api methods.
- **The bridge.** `js/bridge.js` turns every `api.<name>(...args)` into one Tauri command,
  `invoke("call", {name, args})`; `Api::call` dispatches by name (positional JSON args; methods
  that only act are in `Api::command`). Backend → page: `emit(name, payload)` becomes a Tauri
  `"app"` event carrying `[name, payload]`, sent to every window (main + mini). Events: `state`,
  `details`, `duration`, `clock`, `notes`, `notes_shift`, `tracks`, `error`, `status`, `update`,
  `drag`. Without Tauri (a plain browser) the bridge uses `js/mock.js`.
- **Keep payloads small.** `get_state()` is complete (with every skin); `state` *events* are
  partial - never the skins (they don't change while running), the song list only when it changed
  (`Api::emit_state(with_files)`) - and the page merges them (`applyState`). Song details arrive
  as batches (`details`: an array; the analysis thread drains its queue, analyzes in parallel).
  The visualizer's notes are binary: a `notes` event only says a new song started; the page then
  calls the `notes` command, which returns `Api::notes_binary` raw bytes (an ArrayBuffer,
  ~10 bytes a note) that `bridge.js#decodeNotes` unpacks. A transpose/mode change sends only
  `notes_shift`.
- **Timing never moves to JS.** The page animates from a clock snapshot (`{position, playing}`
  pushed on changes and resynced every second by `get_clock`; `js/clock.js`).
- **Threading.** `call` runs on a blocking worker (`spawn_blocking`): file dialogs block. The
  playback thread never takes the Api lock - it sends `EngineEvent::Ended`, tagged with the
  engine's generation, to an `engine-events` thread that handles it under the lock and ignores
  stale generations. Dropping an engine joins its thread while the lock is held, which is safe
  exactly because of that rule.
- **Shell** (`api::Shell`) is everything needing real windows - dialogs, Explorer, the mini
  player, opening URLs, running an update's installer, whether the game's window exists
  (`game_running`, polled by the page every 2s in WWM mode) - so `Api` is testable with a fake.
- **Drag & drop.** Tauri's native file drop (window `DragDrop` events) gives real paths →
  `Api::add_paths`, and Enter/Leave become `drag` events that show the page's drop overlay. On
  Windows native file drop disables HTML5 drag-and-drop in the page, so reordering songs uses
  pointer events (`bindSongList` in `js/app.js`).
- **Plugins:** single-instance (a second launch focuses the first - two players would both send
  keys), window-state (window sizes/positions, the mini player's too), dialog, global-shortcut.

## How playback works (src-tauri/src/engine.rs)

- `Api::start` parses the song and starts one `Engine` for it, which plays `song.messages` -
  every note_on/note_off/control_change/program_change, track-tagged and time-sorted (stable, so
  same-instant messages keep their file order) - on a dedicated thread. A new song gets a new
  engine; everything else is a **live command** to the running one: `seek`, `set_transpose`,
  `set_output` (Audio ↔ WWM, or a new key method), `toggle_pause`, `set_muted`.
- Wait: long rests sleep on a `Condvar` that every command notifies, so pause/resume/seek/stop
  take effect at once. The last 20ms before an event use a high-resolution sleep then a spin to
  the exact instant (Windows condvar timeouts are only ~15ms accurate). Same-instant notes are one
  chord (WWM: one `play_chord`).
- Notes: `note_on` is skipped for muted tracks; note_offs always pass, so a note muted mid-way
  still ends. A `note_on` at velocity 0 is a note-off (the parser makes it one). Audio → `Synth`;
  WWM → `KeyOutput::play_chord` (`keys::GameKeys`: notes folded into 48-83 by octaves,
  duplicates after folding sent once; `KeyMethod::PostMessage` to the game window, or
  `SendInput` - real keyboard input to the focused window - chosen in Settings).
- Transpose: `transpose_shifts(transpose, is_audio)` → (melodic, drum) shifts; drums stay put in
  Audio mode (there a note number picks a percussion sound). Changing it silences sounding notes
  (their note-offs would come at the new pitch). The visualizer gets notes **as written** plus
  the shifts and applies them itself (`Visualizer.setShift`).
- Seek: the engine finds the first event at the target (the stored target, not the clock - that
  has moved on by microseconds and would skip a note exactly there) and replays CC/program
  changes before it, so instruments are right. A new output gets the same replay. Pause is exact
  and survives seeks/transposes/mode switches.
- Volume: `Synth::set_volume` sets rustysynth's master volume (squared curve, 0.5 at full); a
  file's own channel volumes (CC7) pass through, so its mix balance survives.
- Unplayable songs (unreadable, or no notes) report an `error` and are skipped; a run where every
  song fails (e.g. one empty file on repeat) stops instead of looping (`Api::skip_unplayable`).
- Duration = time of the last note event (tracks are often padded with silence after it).
## MIDI reading (src-tauri/src/smf.rs, midi.rs)

`smf.rs` is a small **lenient** reader on purpose: real files often keep using running status
after meta/sysex events (the spec says those cancel it; strict readers like `midly` then drop the
rest of the track - 8 songs of a 470-song test library lost up to 90% of their notes). A truncated
or malformed track ends at the bad byte instead of failing the file; RIFF-wrapped (.rmi) and SMPTE
(timecode) files work. `midi.rs`: one tempo map from every track (last tempo at a tick wins), each
track walked with its own incremental tick→seconds clock; a pitch struck again while still held is
two notes (closed oldest-first).

## Visualizer (src/web/static/js/visualizer.js)

Canvas with key geometry from `get_piano_layout` (`data/piano_layout.json`, normalized to width
1.0). Notes are colored per **originating MIDI track** (`noteColor` in `js/color.js`), not per
channel — many files route every instrument through one channel and tell instruments apart by
track. `js/color.js`'s `lighter`/`darker` implement Qt's `QColor.lighter/darker` HSV semantics
(kept from the original Qt UI) and are memoized. Only *sounding* notes glow on neon-glow skins.
The idle keyboard is drawn once to an offscreen canvas; frames repaint only sounding keys (and the
black keys beside a sounding white key). In WWM mode (`setRange`), keys outside 48–83 are dimmed,
out-of-range notes drawn faded/dashed, and the key each sounding out-of-range note folds onto is
outlined (`foldNote` mirrors `keys::fold`). Every C gets a faint line and a "C4"-style label
(time grid lines only on hud skins). In WWM mode `Visualizer.upcoming` feeds the "next keys" strip
above the keyboard (`app.js#renderUpcoming`): the next chords folded and mapped through the
keybindings the same way `keys.rs` does, so it shows the exact keys the game receives.

## Skins & themes (src-tauri/data/skins.json, js/skin.js, css/app.css)

A skin bundles everything visual that varies: a palette per variant (`"dark"`/`"light"`, the same
keys in every skin - `tests/skins.rs`), 16 note colors, piano key colors, corner radii
(`radius_sm/md`), body/heading/mono font families, three CSS effect flags, and two canvas
options: `note_style` (`"gradient"` shaded bars, or `"neon"` tubes — dim fill + bright outline,
solid while sounding) and `scanlines` (a faint CRT pattern over the visualizer's notes only).
`variant_styles` lets a variant override `note_colors`/`piano`/`neon_glow`/`scanlines` (null =
keep the skin's own) — neons that glow on black wash out on white, so the light Cyberpunk/Neon
Glass variants swap in deeper note colors and a light piano, and light Cyberpunk drops glow and
scanlines. `get_state()` sends every skin; `js/skin.js#activeSkin` merges the rendered variant's
overrides over the skin, and `applySkin` turns it into CSS variables (`ACCENT_1` → `--accent-1`,
fonts as fallback stacks, radii) and sets attributes on `<html>` that `css/app.css` targets:
`data-skin="<key>"` for one skin's own block (e.g. the whole Night City look is
`[data-skin="cyberpunk"]` rules at the end of `app.css`), `data-variant="dark|light"` for variant
tweaks, plus shared effect flags any skin can opt into:

- `neon_glow` — soft outer glows (`box-shadow`/`text-shadow`/`drop-shadow`; canvas `shadowBlur`).
- `glass` — lit backdrop, translucent `backdrop-filter` cards, rounded visualizer card.
- `hud` — segmented LED progress/volume bars (one CSS mask over track and fill; the glow sits on
  the unmasked parent, since a mask clips an element's own shadow), telemetry grid + live readout
  chips in the visualizer, PLAYING/STANDBY + AUDIO/WWM status chips, uppercase mono captions.

Night City notes: panels are chamfered with `clip-path`, which would cut off a normal border
along the diagonals, so a panel's frame color is its own background and its face is a 1px-inset
`::before` clipped to the same shape (`--chamfer` / `--chamfer-inner`); clip-path also clips an
element's own shadows, so glows go on an unclipped parent (`filter: drop-shadow`). The title
glitch layers read the title from `data-text` (kept in sync by `skin.js#setTitle`). Animations
are disabled under `prefers-reduced-motion`. Keep it crisp: no full-window grain/scanline
overlays (they blur all text), true black surfaces, full-strength 1px lines, tight glows
(`--neon-text`), outlines via inset `box-shadow` (it survives `clip-path`).

Category colors are palette roles, not raw accents: `ACCENT_1` playback, `VOLUME` volume and
track on/off switches, `MODE` the Audio/WWM toggle, `SOLO`, `RED`, with `HIGHLIGHT` as the shared
gradient tail. Unknown skin/theme names fall back to defaults. To add a skin, add it to
`data/skins.json` with both palettes defining the same keys as the others; check text/accent
contrast on panels by eye in both variants (there is no automated contrast test any more).

## Key mapping model (src-tauri/src/keys.rs)

Notes are scale degrees (`1`..`7`, plus sharps `#1/#4/#5` and flats `b3/b7`) across three octave
registers (`low`/`med`/`high` = MIDI 48/60/72), matching the in-game instrument's 21-key layout
(QWERTY/ASDF/ZXCV rows). Defaults mirror WWM's Konghou keybinds. Users remap the natural degrees
in Settings → WWM keys (`set_keybinding`: A–Z/0–9 only, no duplicates among naturals; sharps/flats
follow as Shift/Ctrl + that key), saved to `keybindings.json`. Loading overlays the saved file on
the defaults (`keys::merge`), so a missing/corrupt/partial file falls back per entry.

## Settings, playlists, updates

- `settings.json` (`settings.rs`): volume, mode, playlist copy, selection index, theme, skin,
  per-song transpose, active playlist. Each malformed value falls back alone; saves are atomic.
  Saved on main-window close and on exit. Restoring the selection counts only files that still
  exist before the saved index, so the same song stays selected; it isn't marked "now playing".
- Playlist library: `playlists\<name>.m3u`; the open one is rewritten on every change; Import
  copies an outside .m3u in under a unique name. The playlist menu (⋯) also creates, renames
  (the file; a change of case alone isn't a clash), deletes (the last one leaves an empty
  "My Playlist") and sorts (`sort_playlist`: title/artist/length/fit, unanalyzed songs last, the
  selected and playing songs kept). Song entries carry `best_range` (what Auto-fit would reach)
  and `unreadable` (analysis failed, or the song failed to play) for the list's badges. `.m3u` reading handles a UTF-8 BOM, the Windows
  ANSI code page, and paths relative to the playlist.
- Updates (`updater.rs`): a quiet check at launch + Settings → Updates; downloads
  `wwm-player-setup.exe` only from this repo's releases, verifies size + SHA-256 (GitHub's asset
  digest), runs it and exits. Debug builds open the release page instead (`can_self_install`).
  Releases must keep that asset name.

## Testing

`cargo test` covers the backend: MIDI reading/timing (including running status across meta
events, re-struck notes, tempo changes), analysis, the engine (real-time runs of tiny files
through a recording `Synth`: transpose/drums, mute, seek, volume, pause), keybindings, settings,
playlists, the updater (offline: verification against a payload), and `tests/api.rs` - the real
`Api` end to end with a fake shell, recording synth and recording keys.

There are no automated tests for the HTML/CSS/JS. Check UI changes with `node --check` on the JS,
then the preview (`node scripts/preview.mjs`) + headless Edge screenshots:
`msedge --headless=new --window-size=1400,850 --virtual-time-budget=5000 --user-data-dir=<fresh
dir> --screenshot=<file> "http://127.0.0.1:8765/index.html?notransition&skin=cyberpunk"`. Use a
fresh `--user-data-dir` per run and `?notransition`. `js/mock.js` documents URL parameters that
set up views (`?tab=`, `?wwm`, `?solo=`, `?click=<id>`, `?contextmenu=<n>`, `?keys`,
`?error=<text>`, `?animtime=<ms>`; `mini.html` for the mini player). The real app can be driven
end to end: start it with `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=<port>`
(and `WWM_HOME=<temp dir>` so real data isn't touched, plus `WEBVIEW2_USER_DATA_FOLDER=<temp dir>` -
a second WebView2 can't share the app's data folder with different options, e.g. while you use the app), then evaluate JS over the DevTools
protocol, e.g. `window.__TAURI__.core.invoke("call", {name: "get_state", args: []})`.

## Known rough edges

- `git log` messages in this repo are frequently uninformative — read the diffs if you need
  history context.
- The release exe requires admin (`app.manifest`; needed to post keys to the elevated game), so
  launching it shows a UAC prompt; debug builds don't.
- `TOH.sf2` (~420MB, Git LFS) lives in the repo root; the installer bundles it. Be mindful of it
  in repo-wide operations.
- WWM key delivery (`PostMessage` to the game window, Shift/Ctrl as separate key messages) can
  only be verified in the game itself.
