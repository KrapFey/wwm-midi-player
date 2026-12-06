# WWM MIDI Player

A Windows desktop MIDI player with a web-based interface (HTML/CSS/JS in a
native WebView2 window via [Tauri](https://tauri.app/), on a Rust backend).
It plays MIDI files through a bundled SoundFont like a
normal player, but its real purpose is **WWM mode**: it simulates keypresses
into the game window for *Where Winds Meet*, mapped to the in-game Konghou
instrument's key bindings, so your character performs the song live as it
plays.

![Playlist and falling-note visualizer (Cyberpunk skin)](docs/screenshots/playlist_and_visualizer.png)

## Features

### Playlist

Drop MIDI files or whole folders onto the window (or press **+**), search by
title or artist, shuffle and repeat. Drag songs to reorder them; right-click a
song to play it, show it in Explorer, or remove it. Each song shows its length,
instrument-track count, and how much of it fits WWM's playable range. Titles
and artists are parsed from filenames in `Artist - Title.mid` form.

Playlists live as `.m3u` files in a `playlists` folder next to the app. The
open playlist saves itself on every change and reopens on launch; switch
playlists from the dropdown above the search box. The **⋯** menu next to it
creates, renames and deletes playlists, sorts the songs (by title, artist,
length or WWM fit), **Import**s any `.m3u` as a new playlist and **Export**s
a copy anywhere. Drag songs by their grip to reorder them.

![Right-click menu and per-song details](docs/screenshots/playlist_context_menu.png)

### Two playback modes

- **Audio mode** plays through a bundled SoundFont, like a normal MIDI
  player — useful for previewing a track before performing it in-game.
- **WWM mode** posts synthetic keypresses into the *Where Winds Meet*
  window (matched by title), mapped to the game's Konghou key bindings, so
  your character performs the song live. This requires the game to already
  be running — if it isn't, the app tells you instead of failing silently:

  ![WWM mode without the game running shows a clear error](docs/screenshots/wwm_mode_error.png)

Switch between the two anytime with the **Audio | WWM** selector next to the
play controls or the F8 hotkey. In WWM mode it shows whether the game is
running, so you know before you press play.

### Made for WWM

The game's instrument covers only MIDI notes 48–83 (three octaves); notes
outside that range get shifted by whole octaves to fit.

- **Playable range view** — in WWM mode the visualizer dims the keys the
  game can't play, fades out-of-range notes, and outlines the key each one
  actually lands on.
- **Next keys** — in WWM mode a strip above the keyboard shows the next
  chords as the game keys that play them (⇧ = Shift, ^ = Ctrl).
- **Fit badges** — each song's share of notes in range: green, amber or red
  in WWM mode, with an ↑ when Auto-fit would do noticeably better.
- **Per-song transpose** — shift a song up or down by semitones, or press
  **Auto-fit** to pick the shift that keeps the most notes in range. It's
  remembered per song and applies in both modes, so Audio mode previews
  exactly what WWM mode will play.
- **Mini player** — a compact always-on-top controller (**M**, or the button
  next to Volume) to keep over the game instead of the full window.

![WWM playable range and transpose](docs/screenshots/wwm_range_transpose.png)
![Mini player](docs/screenshots/mini_player.png)

### Falling-note piano visualizer

An 88-key keyboard with notes falling toward it in sync with playback,
colored per instrument **track** rather than MIDI channel — many files
route every instrument through the same channel, so coloring by channel
alone would make everything look identical.

### Per-track mute & solo

Switch to the **Tracks** tab next to the playlist to see every instrument
in the loaded file, each with a color swatch matching the visualizer, a
mute toggle, and a solo button. Changes apply live during playback, in
both Audio and WWM mode — mute the drums, solo the melody to learn it, etc.

![Track mute/solo panel](docs/screenshots/track_mute_solo.png)

### Skins

Pick a look in Settings; every skin has a dark and a light theme:

- **Default** — clean dark or light theme.
- **Cyberpunk** — Night City: acid yellow, cyan, and red neon on true black;
  crisp chamfered panels with HUD brackets and tags, neon-tube notes that
  light up as they play, slanted LED meters, a CRT-scanlined visualizer, and
  a glitching title. Motion is subtle and turns off when Windows' "reduce
  animations" setting is on. Its light theme is corporate daylight: paper
  panels framed in black, red and deep cyan, yellow hazard tags.
- **Neon Glass** — a glowing neon HUD on dark glass, with rounded cards and
  live readouts. Its light theme is frosted white glass.

![Neon Glass skin](docs/screenshots/neon_glass.png)
![Default skin](docs/screenshots/default_skin.png)
![Default skin, light theme](docs/screenshots/light_theme.png)
![Cyberpunk skin, light theme](docs/screenshots/cyberpunk_light.png)
![Neon Glass skin, light theme](docs/screenshots/neon_glass_light.png)

### Remappable WWM key bindings

Settings → **Instrument keys → Configure…** opens a per-note grid so you can
rebind any scale degree/register to a different key, matching your own
in-game control scheme instead of the default Konghou layout.

![Settings](docs/screenshots/settings_dialog.png)
![Key bindings: remap any note's key](docs/screenshots/key_configurator.png)

### Seek

Click or drag anywhere on the progress bar to jump to that point in the
track; hovering shows the time under the cursor, and the visualizer follows
while you drag.

### Keyboard shortcuts

F8–F11 are global — they work even while the game window has focus, so you
don't need to alt-tab back to the player mid-song. The rest work in the
player window.

| Shortcut | Action |
|----------|--------|
| F8 | Switch Audio/WWM mode |
| F9 / F11 | Previous / next track |
| F10 or Space | Play/Pause |
| ← / → | Seek 5 seconds |
| ↑ / ↓ | Volume |
| Enter / Delete | Play / remove the selected song |
| / | Search |
| M | Mini player |
| Ctrl+O / Ctrl+S | Add files / export playlist |

### Updates

On launch the player checks GitHub for a newer release and tells you if
there is one. **Settings → Updates** downloads the installer, verifies it,
runs it, and closes the player so it can update (running from source, it
opens the release page instead). Your playlists and settings are kept.

### Settings persistence

Volume, Audio/WWM mode, skin and theme, your playlist/selection, and
per-song transposes are restored the next time you launch the app.

## Requirements

- Windows 10 or 11 with the Microsoft Edge WebView2 runtime (included with
  Windows 11 and current Windows 10)
- To build from source: [Rust](https://rustup.rs) (MSVC toolchain) and
  [Git LFS](https://git-lfs.com) for the bundled SoundFont

## Installation

**Prebuilt installer:** grab the latest installer from the
[Releases](https://github.com/KrapFey/wwm-midi-player/releases) page
and run it. It installs over earlier versions and keeps your playlists,
settings and key bindings. The app asks for administrator rights when it
starts: Where Winds Meet usually runs elevated, and Windows only lets an
elevated program send it keys.

**From source:**

```powershell
git clone https://github.com/KrapFey/wwm-midi-player.git
cd wwm-midi-player
git lfs pull                 # the 420MB SoundFont, TOH.sf2
cd src-tauri
cargo run --release          # or plain `cargo run` for a quick debug build
```

`.\build-installer.ps1` builds the installer (needs
[Inno Setup](https://jrsoftware.org/isdl.php)).

## Usage

1. Drop MIDI files or folders onto the window (or press **+**, or import an
   `.m3u` playlist).
2. Double-click a song to play it.
3. Pick **Audio** or **WWM** next to the play controls to choose whether
   playback plays through your speakers or presses the keys in-game (WWM
   mode requires *Where Winds Meet* to already be running).
4. In the **Tracks** tab, mute or solo instruments and transpose the song
   into WWM's range.
5. **Settings → Instrument keys** to remap which keys each note sends in WWM
   mode.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for development setup, coding
standards, and the pull request process. Please also read our
[Code of Conduct](CODE_OF_CONDUCT.md).

## Security

See [SECURITY.md](SECURITY.md) for how to report a vulnerability.

## License

[GPL-3.0-or-later](LICENSE)
