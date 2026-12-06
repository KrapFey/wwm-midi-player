# Changelog

All notable changes to this project are documented here.

## [4.2.0] - 2026-12-06

### Added

- **Audio | WWM selector** next to the play controls, replacing the small switch, and in WWM
  mode a live **"Game found" / "Game not running"** indicator, so you know before pressing play.
- **Next keys strip** (WWM mode): the next chords shown above the keyboard as the game keys
  that play them (⇧ = Shift, ^ = Ctrl), with the current one lit.
- **Playlist menu** (⋯ next to the playlist picker): new, rename, delete, import, export, remove
  all songs, and **sort** by title, artist, length or WWM fit.
- Song count and total length under the playlist picker ("3 of 12 songs" while searching).
- The playing song's WWM fit and transpose next to its title in the bottom bar.
- Click the time to show time left instead of elapsed.
- A drag grip on songs when you hover them.
- Octave labels (C1-C8) on the keyboard and faint octave lines over the falling notes.

### Changed

- **Settings** is a proper window with sections (Appearance, Where Winds Meet, Updates) and a
  full list of keyboard shortcuts, including F8-F11.
- WWM fit badges are colored only in WWM mode (grey in Audio mode, where they don't matter),
  show the transpose, and get an ↑ when Auto-fit would fit the song noticeably better.
- Shuffle, repeat, previous and next are easier to see: they no longer look disabled, and
  shuffle/repeat light up clearly when on.
- Import, export and clearing the playlist moved from the toolbar into the playlist menu.

### Fixed

- Songs that can't be read (moved, renamed or damaged files) are marked "can't read" in the
  playlist instead of showing nothing.

## [4.1.0] - 2026-12-06

### Added

- **Settings > Send keys by**: choose how WWM mode sends notes to the game - messages to the game
  window (as before), or real keyboard input to the focused window, for when notes (especially
  sharps and flats, played with Shift/Ctrl) don't come through.
- Only one copy of the player runs at a time: opening it again brings the open one forward
  (two would both send keys to the game).
- The player remembers its window size and position, and the mini player's.

### Changed

- Seeking, transposing and switching between Audio and WWM happen instantly, without restarting
  the song; pause, resume and stop respond immediately.
- Faster with big playlists and dense songs: song details arrive in batches, dense songs'
  falling notes load as compact binary data (Rush E: 1.8 MB instead of ~5 MB), and routine
  updates to the window are a few hundred bytes instead of the whole playlist.
- The volume slider controls the synthesizer's master volume directly.

### Fixed

- The "drop to add" overlay shows again while dragging files from Explorer over the window.

## [4.0.0] - 2026-12-06

### Changed

- **Rebuilt in Rust** (Tauri) with the same interface, features and files. Notes now play on
  time even while the app is busy: the old version could fire notes 17-30 ms late while it read
  song files, which the game heard as uneven rhythm. Song files load roughly 50 times faster, the
  app starts faster, and the program itself is about 10 MB.
- Installing over an earlier version keeps your playlists, settings and key bindings, and
  removes the old version's ~600 MB of Python files.
- Reordering songs by dragging works the same, now built on pointer events.

### Fixed

- Every note now shows in the falling-note visualizer: a pitch struck again while still held used
  to disappear from it (76,000+ notes across a 470-song test library), though it still played.

## [3.0.1] - 2026-12-06

### Changed

- **Faster launches**: song details (length, tracks, WWM range) are remembered between launches,
  so a big playlist shows them almost instantly instead of re-reading every file (a 470-song
  library: under half a second instead of about 9 seconds). Changed files are read again.
- **Faster seeking and transposing on big songs**: the falling notes are loaded once per song;
  seeking, transposing and switching mode no longer resend them.
- Smoother interface with big playlists and dense songs: the song list updates in place instead
  of being rebuilt, and the piano keyboard is no longer redrawn from scratch every frame.

## [3.0.0] - 2026-12-06

### Changed

- **New interface**: the app is now built with HTML/CSS/JS in a native WebView2 window
  (pywebview) instead of Qt/PySide6, on the same Python playback backend. Run it with
  `python src/web_app.py`; the installer builds this version. PySide6 is no longer a dependency.

### Added

- **Playlist library**: playlists are kept as `.m3u` files in a `playlists` folder next to the
  app. The open playlist saves itself on every change and reopens on launch; pick another one
  from the dropdown above the search box. **Import** (folder button) copies any `.m3u` in as a
  new playlist, never overwriting one; the save button now exports a copy. Your existing
  playlist becomes "My Playlist".
- **Update from the app**: the player checks GitHub for a newer release on launch and tells
  you if there is one. Settings > Updates downloads the installer, verifies it, runs it, and
  closes the player so it can update.
- Unplayable songs (corrupt files, files without notes) are skipped instead of stopping the
  playlist.
- Previous wraps around to the last song when repeat is on.
- Switching between Audio and WWM mode mid-song switches the playing song right away.
- Drag & drop MIDI files or whole folders onto the window; remove and drag-to-reorder songs;
  right-click a song to play it, show it in Explorer, or remove it.
- Keyboard shortcuts: Space, arrow keys (seek / volume), Enter, Delete, `/` (search), `M`
  (mini player), Ctrl+O / Ctrl+S.
- Seek preview: hover the progress bar for a time tooltip; dragging scrubs the visualizer live.
- Song details in the playlist: length, track count, and how much of the song fits WWM's
  playable range.
- WWM playable range in the visualizer (WWM mode): unplayable keys dimmed, octave-folded notes
  marked.
- Per-song transpose with one-click auto-fit to WWM's range, remembered per song.
- Always-on-top mini player to keep over the game.
- **Skins**: pick the app's look in Settings; it applies live and is remembered between
  launches. Every skin comes in dark and light. Ships with:
  - **Default** (dark or light).
  - **Cyberpunk** — Night City: acid yellow, cyan, and hot red neon on true black; crisp
    chamfered panels with 1px red frames, HUD corner brackets, and panel tags; condensed
    uppercase type; outline buttons that fill on hover; neon-tube notes that light up while
    sounding; slanted LED bars; CRT scanlines on the visualizer only; a hard-edged RGB-split
    glitch on the song title and on hover, and a neon flicker when the song changes (subtle,
    and off with Windows' reduce-motion). Light: corporate daylight — warm paper panels
    framed in black ink, red and deep cyan, black-on-yellow hazard tags, no neon haze.
  - **Neon Glass** — a dark glass, sci-fi HUD with rounded cards and a glowing neon accent
    per category (blue playback, green volume, purple mode, yellow solo, red alerts).
    Light: frosted white glass with soft shadows and deeper accents.

  Both neon skins add segmented LED progress/volume bars, a telemetry grid and live readouts
  (voices, notes/s, tracks, range, time) in the visualizer, playback/mode status chips, and
  monospaced instrument-style numbers.
- **Light theme**: a Dark/Light toggle in Settings, remembered between launches.
- An empty-state message in the playlist when no songs are loaded.

### Removed

- The Special (credits) and About dialogs, which didn't carry over to the new interface.

### Fixed

- Notes that never stopped ringing in Audio mode, in files that end notes the common
  "velocity 0" way.
- Double-clicking a song not playing it.
- Songs moving on before the progress bar reached the end (the length counted silent padding
  after the last note).
- Transposing changing the drum sounds in Audio mode.
- An empty MIDI file on repeat restarting thousands of times a second.
- Settings and the SoundFont not being found when the app was started from another folder,
  and settings being lost on close.
- A damaged settings file crashing the app on launch; each bad value now falls back alone.
- The wrong song being selected after a restart when an earlier song's file was gone.
- `.m3u` files saved by Notepad (BOM) or other players (ANSI encoding, relative paths) loading
  wrongly or not at all.
- Quick repeated arrow-key seeks not adding up.
- Seeking and transposing big songs pausing the sound for over a second.
- Pausing now freezes the progress bar exactly where you paused (it used to keep creeping to the
  next note, which could even still sound), and resuming continues from that exact spot.
- Seeking by clicking the progress bar no longer makes the bar jump back and forth, and responds
  instantly even during long rests; seeking while paused now stays paused.
- The elapsed time and progress bar slowly drifting out of sync with actual playback on longer
  songs.
- A corrupt or incomplete `keybindings.json` breaking WWM mode; missing or invalid entries now
  fall back to the default keybinds.
- The `wwm-player` console command failing to start the app.

## [2.0.0] - 2026-08-22

### Added

- **Falling-note piano visualizer**: an 88-key keyboard with notes falling toward it in sync
  with playback, colored per instrument track rather than MIDI channel.
- **Per-track mute & solo**: a Tracks panel lists every instrument in the loaded file with a
  color swatch, mute toggle, and solo button, live in both Audio and WWM mode.
- **Seek**: click or drag anywhere on the progress bar to jump to that point in the track.
- **Settings persistence**: volume, Audio/WWM mode, and your playlist/selection are restored
  the next time you launch the app.
- **Auto-forward, shuffle, and repeat** playback for the playlist.
- Toast-style error/status notifications (e.g. when WWM mode can't find the game window).
- A custom frameless window with its own title bar (minimize/maximize/close) and an animated,
  click/drag-seekable progress bar.
- `README.md` screenshots, plus rewritten `CONTRIBUTING.md`, `SECURITY.md`, and
  `CODE_OF_CONDUCT.md`.

### Changed

- Bundled SoundFont switched to `TOH.sf2` (Timbres of Heaven), tracked via Git LFS.
- Volume control now acts as a master multiplier over each track's own MIDI volume (CC7)
  instead of overriding it outright, so a track's own mix balance is preserved.
- Synth headroom/voice limits tuned (`gain`, `max_voices`) to avoid clipping and voice-stealing
  dropouts on dense or tempo-heavy files.
- Full UI restyle: shuffle/repeat buttons, key remapping dialog, and settings dialog all
  reworked to match the app's dark theme.
- Local development setup now uses [uv](https://docs.astral.sh/uv/) instead of plain
  `pip`/`venv`.

### Fixed

- App freezing during playback.
- Notes losing sync/dropping during playback of dense files.
- Notes being shifted to the wrong octave.
- Error toast notifications sometimes staying visible on screen after being dismissed.
- Installer's post-install "Launch app" step failing with *"CreateProcess failed; code 740"*
  on the app's elevation-required executable.

[4.2.0]: https://github.com/KrapFey/wwm-midi-player/compare/v4.1.0...v4.2.0
[4.1.0]: https://github.com/KrapFey/wwm-midi-player/compare/v4.0.0...v4.1.0
[4.0.0]: https://github.com/KrapFey/wwm-midi-player/compare/v3.0.1...v4.0.0
[3.0.1]: https://github.com/KrapFey/wwm-midi-player/compare/v3.0.0...v3.0.1
[3.0.0]: https://github.com/KrapFey/wwm-midi-player/compare/v2.0.0...v3.0.0
[2.0.0]: https://github.com/KrapFey/wwm-midi-player/compare/v1.5...v2.0.0
