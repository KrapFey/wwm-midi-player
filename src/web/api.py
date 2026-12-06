"""JS-callable backend for the web front end.

pywebview exposes every public method of Api to JavaScript as
`window.pywebview.api.<name>(...)` (returning a Promise). Api owns all player
state - playlist, selection, mode, volume, mute/solo, per-song transpose, song
details - but no UI: it drives the PlaybackEngine and pushes changes to the
page(s) through an injected `emit(event, payload)` callable. Everything
that needs the real window (dialogs, Explorer, the mini player) goes through
an injected Shell, so Api is testable without pywebview.

Threading: pywebview calls API methods on worker threads, global hotkeys call
them on the keyboard hook thread, and engine callbacks arrive on the playback
thread. Public methods serialize on one re-entrant lock. Engine callbacks and
the song-analysis worker never take it (the lock holder may be joining the
playback thread in __stop_engine, which would deadlock), so they only swap in
fresh objects and emit.
"""

import queue
import re
import threading
import urllib.request
from collections.abc import Callable
from dataclasses import asdict
from pathlib import Path
from typing import Protocol

import tinysoundfont

from utils.analysis_cache import AnalysisCache
from utils.app_settings import SETTINGS_PATH, AppSettings, load_settings, save_settings
from utils.note_events import NoteEvent, TrackSummary
from utils.piano_layout import MIDI_NOTE_MAX, MIDI_NOTE_MIN, is_white_key, key_width, key_x_position
from utils.playback_engine import (
    PlaybackCallbacks,
    PlaybackEngine,
    create_synth,
    transpose_shifts,
)
from utils.playlist import (
    expand_midi_paths,
    index_after_move,
    index_after_removal,
    list_playlists,
    next_track_index,
    read_m3u,
    unique_playlist_name,
    write_m3u,
)
from utils.resources import APP_ROOT, resource_path
from utils.skins import DEFAULT_SKIN, SKINS, VARIANTS
from utils.song_analysis import (
    MAX_TRANSPOSE,
    SongAnalysis,
    analyze_song,
    best_transpose,
    playable_fraction,
)
from utils.track_info import TrackInfo, parse_track_info
from utils.updater import (
    APP_VERSION,
    Opener,
    Release,
    can_self_install,
    download_installer,
    fetch_latest_release,
    is_newer,
)
from utils.wwm_macro import NOTE_MAX, NOTE_MIN, KeyManager

Emit = Callable[[str, object], None]
SynthFactory = Callable[[Path], tinysoundfont.Synth]
# A key the game's keybinding UI accepts for a note: a single letter or digit.
BINDABLE_KEY: re.Pattern[str] = re.compile(r"^[A-Z0-9]$")
# The playlist library lives next to the app (beside the .exe when installed).
PLAYLISTS_DIR: Path = APP_ROOT / "playlists"
DEFAULT_PLAYLIST: str = "My Playlist"
ANALYSIS_CACHE_NAME: str = "analysis_cache.json"  # stored beside the settings file


class Shell(Protocol):
    """What Api needs from the desktop around it (pywebview in the app, fakes in tests)."""

    def pick_midi_files(self) -> list[str]:
        """Show a multi-select "open MIDI files" dialog; empty if cancelled."""

    def pick_playlist_to_open(self) -> str|None:
        """Show an "open .m3u playlist" dialog; None if cancelled."""

    def pick_playlist_to_save(self) -> str|None:
        """Show a "save .m3u playlist" dialog; None if cancelled."""

    def reveal(self, path: str) -> None:
        """Show path selected in Explorer."""

    def toggle_mini_player(self) -> None:
        """Open the mini player if closed, else close it."""

    def mini_player_open(self) -> bool:
        """Return whether the mini player window is open."""

    def show_main_window(self) -> None:
        """Restore and raise the main window."""

    def open_url(self, url: str) -> None:
        """Open a web page in the user's browser."""

    def run_installer_and_quit(self, installer: Path) -> None:
        """Start a downloaded installer, then close the app so it can replace the files."""


class Api:
    """Player backend exposed to the web UI."""

    def __init__(self, emit: Emit, shell: Shell,
                       settings_path: Path=SETTINGS_PATH,
                       soundfont: Path|None=None,
                       synth_factory: SynthFactory=create_synth,
                       key_manager: Callable[[], KeyManager]=KeyManager,
                       playlists_dir: Path=PLAYLISTS_DIR,
                       release_opener: Opener=urllib.request.urlopen) -> None:
        """Initialize the backend and restore saved settings.

        Args:
            emit: Pushes an (event name, JSON-serializable payload) to the page(s).
            shell: Dialogs, Explorer, and the mini player window.
            settings_path: Where settings are loaded from and saved to.
            playlists_dir: The app's playlist library (one .m3u per playlist).
            release_opener: urlopen-compatible callable for GitHub update checks.
            soundfont: The SoundFont for Audio mode; defaults to the bundled one.
            synth_factory: Creates the shared synth on first Audio-mode play.
            key_manager: Returns the (singleton) WWM keybinding manager.
        """
        self.__emit: Emit = emit
        self.__shell: Shell = shell
        self.__settings_path: Path = settings_path
        self.__soundfont: Path = soundfont or resource_path("TOH.sf2")
        self.__synth_factory: SynthFactory = synth_factory
        self.__key_manager: Callable[[], KeyManager] = key_manager
        self.__synth: tinysoundfont.Synth|None = None
        self.__lock: threading.RLock = threading.RLock()
        self.__engine: PlaybackEngine|None = None
        self.__thread: threading.Thread|None = None
        self.__now_playing: int = -1
        self.__duration: float = 0.0
        self.__tracks: list[TrackSummary] = []
        self.__muted: set[int] = set()
        self.__soloed: int|None = None
        self.__shuffle: bool = False
        self.__repeat: bool = False
        # Song analyses by path (None = unreadable), filled by a background worker.
        self.__analyses: dict[str, SongAnalysis|None] = {}
        self.__analysis_queue: queue.Queue[str] = queue.Queue()
        self.__analysis_thread: threading.Thread|None = None
        # WWM-range fractions by (path, transpose): get_state() needs one per
        # song, and recounting every note of a big playlist each time is slow.
        self.__in_range: dict[tuple[str, int], float] = {}
        # The notes the page's visualizer holds (path, as-written notes) and
        # their (melodic, drum) shifts: restarts of the same song send only
        # changed shifts instead of every note again.
        self.__shown_notes: tuple[str, list[list]]|None = None
        self.__shown_shifts: tuple[int, int] = (0, 0)
        # Analyses from earlier launches, so only new/changed files are read.
        self.__analysis_cache: AnalysisCache = AnalysisCache(
            settings_path.with_name(ANALYSIS_CACHE_NAME))
        # Unplayable songs skipped in a row; reaching one again means every
        # remaining song failed, so playback stops instead of looping.
        self.__failed: set[str] = set()
        self.__release_opener: Opener = release_opener
        self.__release: Release|None = None
        self.__update: dict = {"current": APP_VERSION, "latest": None, "available": False,
                               "can_install": can_self_install(), "busy": "", "progress": 0.0,
                               "error": ""}
        settings: AppSettings = load_settings(settings_path)
        self.__volume: int = settings.volume
        self.__is_audio: bool = settings.is_audio_mode
        self.__skin: str = settings.skin if settings.skin in SKINS else DEFAULT_SKIN
        self.__theme: str = settings.theme if settings.theme in VARIANTS else "dark"
        self.__transpose: dict[str, int] = dict(settings.transpose)
        # The playlist library: one .m3u per playlist, the open one saved on
        # every change. A first run seeds it with the playlist settings kept.
        self.__playlists_dir: Path = playlists_dir
        playlists_dir.mkdir(parents=True, exist_ok=True)
        if not list_playlists(playlists_dir):
            write_m3u(playlists_dir / f"{DEFAULT_PLAYLIST}.m3u", settings.playlist)
        names: list[str] = list_playlists(playlists_dir)
        self.__playlist: str = (settings.active_playlist if settings.active_playlist in names
                                else names[0])
        saved: list[str] = self.__read_playlist(self.__playlist)
        self.__files: list[str] = [f for f in saved if Path(f).exists()]
        # The saved index counts files that may be gone now; count only the
        # survivors before it, so the same song (or, if it's gone, the next
        # one) stays selected.
        survivors_before: int = sum(1 for f in saved[:max(0, settings.current_index)]
                                    if Path(f).exists())
        self.__current: int = min(survivors_before, len(self.__files) - 1)
        self.__queue_analysis(self.__files)

    # --- Queries -----------------------------------------------------------

    def get_state(self) -> dict:
        """Return everything the UI renders from, as one JSON-serializable snapshot.

        Returns:
            The full player state, including every skin's definition.
        """
        with self.__lock:
            return {
                "files": [self.__file_entry(path) for path in self.__files],
                "playlists": list_playlists(self.__playlists_dir),
                "playlist": self.__playlist,
                "current": self.__current,
                "now_playing": self.__now_playing,
                "playing": self.__is_playing(),
                "paused": bool(self.__engine and self.__engine.paused),
                "duration": self.__duration,
                "volume": self.__volume,
                "is_audio": self.__is_audio,
                "shuffle": self.__shuffle,
                "repeat": self.__repeat,
                "skin": self.__skin,
                "theme": self.__theme,
                "skins": {name: asdict(skin) for name, skin in SKINS.items()},
                "tracks": [asdict(track) for track in self.__tracks],
                "muted": sorted(self.__muted),
                "soloed": self.__soloed,
                "wwm_range": [NOTE_MIN, NOTE_MAX],
                "max_transpose": MAX_TRANSPOSE,
                "mini_open": self.__shell.mini_player_open(),
                "update": dict(self.__update),
            }

    def get_clock(self) -> dict:
        """Return the playback position for the UI to animate from.

        Once the playback thread has exited (error, or stopped at the end
        of the playlist) the position is 0 - an errored engine's clock would
        otherwise keep counting up from where it failed.

        Returns:
            {"position": seconds, "playing": whether the position is advancing}.
        """
        engine: PlaybackEngine|None = self.__engine
        if engine is None or not self.__is_playing():
            return {"position": 0.0, "playing": False}
        return {"position": engine.elapsed_seconds(), "playing": engine.advancing}

    def get_notes(self) -> dict:
        """Return the visualizer's notes for the loaded song (for a page that just loaded).

        Returns:
            {"notes": [[start, end, note, track, is_drum], ...] as written,
            "melodic": shift, "drums": shift}; no notes when nothing is loaded.
        """
        shown: tuple[str, list[list]]|None = self.__shown_notes
        melodic, drums = self.__shown_shifts
        return {"notes": shown[1] if shown else [], "melodic": melodic, "drums": drums}

    @staticmethod
    def get_piano_layout() -> list[list]:
        """Return the 88-key geometry, normalized to a keyboard 1.0 wide.

        Computed by the (tested) utils.piano_layout math, so the canvas
        visualizer doesn't reimplement it.

        Returns:
            One [note, x, width, is_white] entry per key.
        """
        return [[note, key_x_position(note, 1.0), key_width(note, 1.0), is_white_key(note)]
                for note in range(MIDI_NOTE_MIN, MIDI_NOTE_MAX + 1)]

    # --- Playlist ----------------------------------------------------------

    def add_files(self) -> dict:
        """Ask the user for MIDI files and append them to the playlist.

        Returns:
            The updated state.
        """
        return self.add_paths(self.__shell.pick_midi_files() or [])

    def add_paths(self, paths: list[str]) -> dict:
        """Append MIDI files - expanding folders - to the playlist (e.g. from a drop).

        Args:
            paths: Files and/or folders; non-MIDI files are ignored.

        Returns:
            The updated state (also emitted, since drops don't come from JS).
        """
        found: list[str] = expand_midi_paths(list(paths))
        with self.__lock:
            self.__files.extend(found)
            if self.__current == -1 and self.__files:
                self.__current = 0
            self.__queue_analysis(found)
            if found:
                self.__save_playlist()
            state: dict = self.get_state()
        if found:
            self.__emit("state", state)
        return state

    def remove_file(self, index: int) -> dict:
        """Remove one song; stops playback if it's the one playing.

        Args:
            index: The playlist index to remove.

        Returns:
            The updated state.
        """
        with self.__lock:
            if not 0 <= index < len(self.__files):
                return self.get_state()
            if index == self.__now_playing:
                self.__stop_engine()
                self.__now_playing = -1
                self.__reset_song_state()
                self.__emit_clock()
            else:
                self.__now_playing = index_after_removal(self.__now_playing, index)
            del self.__files[index]
            if index == self.__current:
                self.__current = min(index, len(self.__files) - 1)
            else:
                self.__current = index_after_removal(self.__current, index)
            self.__save_playlist()
            return self.get_state()

    def move_file(self, source: int, target: int) -> dict:
        """Reorder the playlist; selection and now-playing follow their songs.

        Args:
            source: The index of the song being moved.
            target: The index it should end up at.

        Returns:
            The updated state.
        """
        with self.__lock:
            count: int = len(self.__files)
            if not (0 <= source < count and 0 <= target < count) or source == target:
                return self.get_state()
            self.__files.insert(target, self.__files.pop(source))
            self.__current = index_after_move(self.__current, source, target)
            self.__now_playing = index_after_move(self.__now_playing, source, target)
            self.__save_playlist()
            return self.get_state()

    def reveal_file(self, index: int) -> None:
        """Show a song's file in Explorer.

        Args:
            index: The playlist index to reveal.
        """
        with self.__lock:
            if 0 <= index < len(self.__files):
                self.__shell.reveal(self.__files[index])

    def clear_playlist(self) -> dict:
        """Stop playback and empty the playlist.

        Returns:
            The updated state.
        """
        with self.__lock:
            self.__stop_engine()
            self.__files.clear()
            self.__current = -1
            self.__now_playing = -1
            self.__reset_song_state()
            self.__emit_clock()
            self.__save_playlist()
            return self.get_state()

    def save_playlist(self) -> bool:
        """Ask where to save, then write the playlist as .m3u.

        Returns:
            True if saved, False if cancelled.
        """
        path: str|None = self.__shell.pick_playlist_to_save()
        if not path:
            return False
        with self.__lock:
            write_m3u(Path(path), self.__files)
        return True

    def import_playlist(self) -> dict:
        """Ask for an .m3u file, copy it into the playlist library as a new playlist, and open it.

        The new playlist is named after the file (made unique, so nothing is
        overwritten). Entries whose files no longer exist are skipped, with a
        status message saying how many.

        Returns:
            The updated state.
        """
        path: str|None = self.__shell.pick_playlist_to_open()
        if not path:
            return self.get_state()
        try:
            entries: list[str] = read_m3u(Path(path))
        except OSError as exc:
            # "status", not "error": the page treats "error" as playback stopping.
            self.__emit("status", {"message": f"Couldn't open the playlist.\n{exc}"})
            return self.get_state()
        files: list[str] = [entry for entry in entries if Path(entry).exists()]
        with self.__lock:
            name: str = unique_playlist_name(self.__playlists_dir, Path(path).stem)
            write_m3u(self.__playlists_dir / f"{name}.m3u", files)
            self.__open_playlist(name)
            message: str = f'Imported "{name}".'
            if len(files) < len(entries):
                message += f" Skipped {len(entries) - len(files)} missing file(s)."
            self.__emit("status", {"message": message})
            return self.get_state()

    def switch_playlist(self, name: str) -> dict:
        """Open another playlist from the library (stops playback).

        Args:
            name: A playlist name from the state's "playlists".

        Returns:
            The updated state.
        """
        with self.__lock:
            if name != self.__playlist and name in list_playlists(self.__playlists_dir):
                self.__open_playlist(name)
            return self.get_state()

    # --- Transport ---------------------------------------------------------

    def play_index(self, index: int) -> None:
        """Start playing the playlist entry at index from the beginning.

        Args:
            index: The playlist index to play.
        """
        with self.__lock:
            if not 0 <= index < len(self.__files):
                return
            self.__change_song(index)
            self.__start()

    def play_pause(self) -> None:
        """Pause/resume the running song, or start the selected one."""
        with self.__lock:
            if self.__is_playing():
                self.__engine.toggle_pause()
                self.__emit_clock()
                self.__emit("state", self.get_state())
            elif self.__files:
                self.__start()

    def next_track(self) -> None:
        """Advance to the next song, honoring shuffle/repeat."""
        with self.__lock:
            index: int|None = next_track_index(self.__current, len(self.__files),
                                               shuffle=self.__shuffle, repeat=self.__repeat)
            if index is not None:
                self.__change_song(index)
                self.__start()

    def previous_track(self) -> None:
        """Go back to the previous song; from the first, wrap to the last if repeat is on."""
        with self.__lock:
            if not self.__files:
                return
            if self.__current > 0:
                index: int = self.__current - 1
            elif self.__repeat:
                index = len(self.__files) - 1
            else:
                return
            self.__change_song(index)
            self.__start()

    def seek(self, seconds: float) -> None:
        """Restart the selected song at the given position, keeping mute/solo and pause.

        Seeking while paused moves the position but stays paused, so you can
        pick a spot and then press play.

        Args:
            seconds: The position to seek to.
        """
        with self.__lock:
            if self.__files and self.__current != -1:
                self.__restart_at(max(0.0, float(seconds)))

    # --- Transpose ---------------------------------------------------------

    def set_transpose(self, semitones: int) -> dict:
        """Set the now-playing (else selected) song's transpose, remembered per song.

        If that song is playing, it restarts at the same position (keeping a
        pause) so the change is heard immediately.

        Args:
            semitones: The shift, clamped to +/-MAX_TRANSPOSE.

        Returns:
            The updated state.
        """
        with self.__lock:
            index: int = self.__now_playing if self.__now_playing >= 0 else self.__current
            if not 0 <= index < len(self.__files):
                return self.get_state()
            path: str = self.__files[index]
            shift: int = max(-MAX_TRANSPOSE, min(MAX_TRANSPOSE, int(semitones)))
            if shift:
                self.__transpose[path] = shift
            else:
                self.__transpose.pop(path, None)
            if index == self.__now_playing and self.__is_playing():
                self.__restart_at(self.__engine.elapsed_seconds())
            self.__emit("details", self.__file_entry(path))
            return self.get_state()

    def auto_transpose(self) -> dict:
        """Transpose the now-playing (else selected) song to fit WWM's range best.

        Returns:
            The updated state.
        """
        with self.__lock:
            index: int = self.__now_playing if self.__now_playing >= 0 else self.__current
            if not 0 <= index < len(self.__files):
                return self.get_state()
            analysis: SongAnalysis|None = self.__analysis(self.__files[index])
            if analysis is None:
                return self.get_state()
            return self.set_transpose(best_transpose(analysis.pitches))

    # --- Settings ----------------------------------------------------------

    def set_volume(self, volume: int) -> None:
        """Set the master volume, live.

        Args:
            volume: The new master volume, in the MIDI CC7 range (0-127).
        """
        with self.__lock:
            self.__volume = max(0, min(127, int(volume)))
            if self.__engine:
                self.__engine.set_volume(self.__volume)

    def set_audio_mode(self, is_audio: bool) -> None:
        """Choose Audio (True) or WWM (False) mode, switching the playing song over too.

        A playing song restarts in the new mode at the same position (keeping
        a pause), so the mode shown is always the mode in use.

        Args:
            is_audio: True for Audio mode, False for WWM mode.
        """
        with self.__lock:
            changed: bool = self.__is_audio != bool(is_audio)
            self.__is_audio = bool(is_audio)
            if changed and self.__is_playing() and self.__now_playing == self.__current:
                self.__restart_at(self.__engine.elapsed_seconds())
            self.__emit("state", self.get_state())

    def set_shuffle(self, enabled: bool) -> None:
        """Toggle shuffle.

        Args:
            enabled: Whether shuffle is on.
        """
        with self.__lock:
            self.__shuffle = bool(enabled)

    def set_repeat(self, enabled: bool) -> None:
        """Toggle repeat-playlist.

        Args:
            enabled: Whether repeat is on.
        """
        with self.__lock:
            self.__repeat = bool(enabled)

    def set_skin(self, name: str) -> None:
        """Switch skin; unknown names fall back to the default.

        Args:
            name: A key of utils.skins.SKINS.
        """
        with self.__lock:
            self.__skin = name if name in SKINS else DEFAULT_SKIN
            self.__emit("state", self.get_state())

    def set_theme(self, name: str) -> None:
        """Set the Dark/Light preference; unknown names fall back to dark.

        Args:
            name: "dark" or "light".
        """
        with self.__lock:
            self.__theme = name if name in VARIANTS else "dark"
            self.__emit("state", self.get_state())

    def toggle_mini_player(self) -> dict:
        """Open or close the always-on-top mini player window.

        Returns:
            The updated state.
        """
        self.__shell.toggle_mini_player()
        state: dict = self.get_state()
        self.__emit("state", state)
        return state

    def show_main_window(self) -> None:
        """Close the mini player (if open) and bring the main window back."""
        if self.__shell.mini_player_open():
            self.__shell.toggle_mini_player()
        self.__shell.show_main_window()
        self.__emit("state", self.get_state())

    # --- Updates -----------------------------------------------------------

    def check_for_update(self, quiet: bool=False) -> dict:
        """Ask GitHub whether a newer release exists.

        Runs on the caller's thread (a pywebview worker, or the startup check's
        own thread) - it never takes the player lock, so playback isn't held up.

        Args:
            quiet: The automatic startup check: say nothing unless an update
                is found (no toast for "up to date" or for being offline).

        Returns:
            The update status (also pushed as an "update" event).
        """
        if self.__update["busy"]:
            return dict(self.__update)
        self.__set_update(busy="checking", error="")
        try:
            release: Release = fetch_latest_release(self.__release_opener)
        except (OSError, ValueError) as exc:
            self.__set_update(busy="", error="" if quiet else f"Couldn't check for updates: {exc}")
            return dict(self.__update)
        self.__release = release
        available: bool = is_newer(release.version)
        self.__set_update(busy="", latest=release.version, available=available)
        if available:
            self.__emit("status", {"message": f"Version {release.version} is available - "
                                              "Settings > Updates to install it."})
        elif not quiet:
            self.__emit("status", {"message": f"You have the latest version ({APP_VERSION})."})
        return dict(self.__update)

    def install_update(self) -> dict:
        """Download the newer release's installer, verify it, run it, and close the app.

        Runs from source can't replace themselves, so there it opens the
        release page instead. The download happens in the background with
        "update" progress events; the installer starts only once the whole
        file has been verified.

        Returns:
            The update status.
        """
        release: Release|None = self.__release
        if release is None or not self.__update["available"] or self.__update["busy"]:
            return dict(self.__update)
        if not self.__update["can_install"] or not release.installer_url:
            self.__shell.open_url(release.page)
            return dict(self.__update)
        self.__set_update(busy="downloading", progress=0.0, error="")
        threading.Thread(target=self.__download_and_install, args=(release,),
                         name="update-download", daemon=True).start()
        return dict(self.__update)

    def __download_and_install(self, release: Release) -> None:
        """Download, verify, and launch the installer (on its own thread).

        Args:
            release: The release to install.
        """
        last: list[int] = [-1]

        def progress(fraction: float) -> None:
            percent: int = int(fraction * 100)
            if percent != last[0]:  # one event per percent, not per chunk
                last[0] = percent
                self.__set_update(progress=fraction)

        try:
            installer: Path = download_installer(release, progress, self.__release_opener)
        except (OSError, ValueError) as exc:
            self.__set_update(busy="", error=f"Update failed: {exc}")
            self.__emit("status", {"message": f"Update failed.\n{exc}"})
            return
        self.__set_update(busy="installing", progress=1.0)
        self.__shell.run_installer_and_quit(installer)

    def __set_update(self, **changes: object) -> None:
        """Change the update status and push it to the page(s).

        Args:
            **changes: The status fields to change.
        """
        self.__update = {**self.__update, **changes}
        self.__emit("update", dict(self.__update))

    # --- Keybindings -------------------------------------------------------

    def get_keybindings(self) -> dict:
        """Return the WWM key bindings for the editor.

        Returns:
            {"bindings": {octave: {degree: key}}, "defaults": same shape}.
        """
        manager: KeyManager = self.__key_manager()
        return {"bindings": manager.bindings, "defaults": manager.default_bindings}

    def set_keybinding(self, octave: str, degree: str, key: str) -> dict:
        """Rebind one natural scale degree (letters/digits only, no duplicates).

        Sharps/flats aren't edited directly: KeyManager keeps them as
        modifier+key of their natural degree's key.

        Args:
            octave: "low", "med", or "high".
            degree: A natural scale degree, "1".."7".
            key: A single letter or digit.

        Returns:
            {"ok": bool, "error": message or "", "bindings": current bindings}.
        """
        manager: KeyManager = self.__key_manager()
        key = str(key).upper()
        error: str = ""
        if not BINDABLE_KEY.match(key):
            error = "Allowed keys are A-Z and 0-9."
        elif degree not in manager.bindings.get(octave, {}) or not degree.isdigit():
            error = "Only natural notes (1-7) can be rebound."
        else:
            taken: dict[str, str] = {
                bound: f"{name.title()} {note}"
                for name, notes in manager.bindings.items()
                for note, bound in notes.items()
                if note.isdigit() and (name, note) != (octave, degree)}
            if key in taken:
                error = f"{key} is already used by {taken[key]}."
        if not error:
            manager.update_keybinding(octave, degree, key)
        return {"ok": not error, "error": error, "bindings": manager.bindings}

    def reset_keybindings(self) -> dict:
        """Restore the default WWM key bindings.

        Returns:
            The (default) bindings.
        """
        manager: KeyManager = self.__key_manager()
        manager.reset_keybindings()
        return {"bindings": manager.bindings, "defaults": manager.default_bindings}

    # --- Mute / solo -------------------------------------------------------

    def set_track_enabled(self, track: int, enabled: bool) -> dict:
        """Mute or unmute one track, live; a manual change drops any solo.

        Args:
            track: The MIDI track index.
            enabled: True for audible, False for muted.

        Returns:
            {"muted": [...], "soloed": index or None}.
        """
        with self.__lock:
            self.__soloed = None
            if enabled:
                self.__muted.discard(track)
            else:
                self.__muted.add(track)
            return self.__apply_mute()

    def solo_track(self, track: int, soloed: bool) -> dict:
        """Solo one track (mute every other loaded track), or un-solo to make all audible.

        Args:
            track: The MIDI track index.
            soloed: True to solo track, False to restore every track.

        Returns:
            {"muted": [...], "soloed": index or None}.
        """
        with self.__lock:
            loaded: set[int] = {summary.index for summary in self.__tracks}
            if soloed and track not in loaded:
                # e.g. a click on the previous song's track list while the
                # next song loads: soloing it would mute every real track.
                return {"muted": sorted(self.__muted), "soloed": self.__soloed}
            self.__soloed = track if soloed else None
            self.__muted = (loaded - {track}) if soloed else set()
            return self.__apply_mute()

    # --- Lifecycle ---------------------------------------------------------

    def close(self) -> None:
        """Persist settings and stop playback and audio; call on window close."""
        with self.__lock:
            try:
                save_settings(AppSettings(
                    volume=self.__volume,
                    is_audio_mode=self.__is_audio,
                    playlist=list(self.__files),
                    current_index=self.__current,
                    theme=self.__theme,
                    skin=self.__skin,
                    transpose=dict(self.__transpose),
                    active_playlist=self.__playlist,
                ), self.__settings_path)
            finally:  # even if saving fails (e.g. no write access), stop the music
                self.__analysis_cache.save()
                self.__stop_engine()
                if self.__synth is not None:
                    self.__synth.stop()
                    self.__synth = None

    # --- Internals ---------------------------------------------------------

    def __file_entry(self, path: str) -> dict:
        """Return a playlist entry's display data, including any finished analysis.

        Args:
            path: The MIDI file path.

        Returns:
            {"path", "title", "artist", "transpose", "duration", "tracks",
            "in_range"}; the last three are None until analyzed (or if the
            file couldn't be read).
        """
        info: TrackInfo = parse_track_info(Path(path).name)
        shift: int = self.__transpose.get(path, 0)
        analysis: SongAnalysis|None = self.__analyses.get(path)
        in_range: float|None = None
        if analysis:
            in_range = self.__in_range.get((path, shift))
            if in_range is None:
                in_range = self.__in_range[path, shift] = playable_fraction(analysis.pitches, shift)
        return {
            "path": path, "title": info.title, "artist": info.artist, "transpose": shift,
            "duration": analysis.duration if analysis else None,
            "tracks": analysis.track_count if analysis else None,
            "in_range": in_range,
        }

    def __read_playlist(self, name: str) -> list[str]:
        """Return a library playlist's entries ([] if it can't be read).

        Args:
            name: The playlist's name.

        Returns:
            Its file paths, in order.
        """
        try:
            return read_m3u(self.__playlists_dir / f"{name}.m3u")
        except OSError:
            return []

    def __save_playlist(self) -> None:
        """Auto-save the open playlist to its .m3u in the library."""
        try:
            write_m3u(self.__playlists_dir / f"{self.__playlist}.m3u", self.__files)
        except OSError as exc:
            self.__emit("status", {"message": f"Couldn't save the playlist.\n{exc}"})

    def __open_playlist(self, name: str) -> None:
        """Stop playback and make the named library playlist the open one.

        Args:
            name: The playlist's name.
        """
        self.__stop_engine()
        self.__playlist = name
        self.__files = [f for f in self.__read_playlist(name) if Path(f).exists()]
        self.__current = 0 if self.__files else -1
        self.__now_playing = -1
        self.__reset_song_state()
        self.__emit_clock()
        self.__queue_analysis(self.__files)

    def __queue_analysis(self, paths: list[str]) -> None:
        """Queue songs for background analysis, starting the worker on first use.

        Args:
            paths: The MIDI files to analyze (already-analyzed ones are skipped).
        """
        for path in paths:
            if path not in self.__analyses:
                self.__analysis_queue.put(path)
        if self.__analysis_thread is None:
            self.__analysis_thread = threading.Thread(
                target=self.__analyze_forever, name="song-analysis", daemon=True)
            self.__analysis_thread.start()

    def __analyze_forever(self) -> None:
        """Analyze queued songs one by one, pushing each result to the page."""
        while True:
            path: str = self.__analysis_queue.get()
            if path not in self.__analyses:
                self.__analysis(path)
                self.__emit("details", self.__file_entry(path))
            if self.__analysis_queue.empty():
                self.__analysis_cache.save()  # caught up: persist what was learned

    def __analysis(self, path: str) -> SongAnalysis|None:
        """Return a song's cached analysis, computing it now if needed.

        Args:
            path: The MIDI file.

        Returns:
            The analysis, or None if the file couldn't be read.
        """
        if path not in self.__analyses:
            analysis: SongAnalysis|None = self.__analysis_cache.get(path)
            if analysis is None:
                try:
                    analysis = analyze_song(path)
                    self.__analysis_cache.put(path, analysis)
                except Exception:  # noqa: BLE001 - any unreadable file just has no details
                    analysis = None
            self.__analyses[path] = analysis
        return self.__analyses[path]

    def __is_playing(self) -> bool:
        """Return whether a playback thread is alive (playing or paused).

        Returns:
            True while a song is loaded in the engine.
        """
        return self.__thread is not None and self.__thread.is_alive()

    def __change_song(self, index: int) -> None:
        """Select index; clears mute/solo only when it's actually a different song.

        Args:
            index: The playlist index being switched to.
        """
        if index != self.__current:
            self.__muted.clear()
            self.__soloed = None
        self.__current = index

    def __reset_song_state(self) -> None:
        """Forget the loaded song's duration, tracks, notes, and mute/solo state."""
        self.__duration = 0.0
        self.__tracks = []
        self.__shown_notes = None  # the page clears its visualizer here too
        self.__muted.clear()
        self.__soloed = None

    def __stop_engine(self) -> None:
        """Stop the running engine (if any) and wait for its thread to finish."""
        if self.__engine is not None:
            self.__engine.stop()
        if self.__thread is not None and self.__thread is not threading.current_thread():
            self.__thread.join()
        self.__engine = None
        self.__thread = None

    def __restart_at(self, position: float) -> None:
        """Restart the selected song at position, staying paused if it was paused.

        Args:
            position: Seconds into the song to restart from.
        """
        paused: bool = self.__is_playing() and self.__engine.paused
        self.__start(start_offset=position, paused=paused)

    def __start(self, start_offset: float=0.0, paused: bool=False, skipping: bool=False) -> None:
        """(Re)start playback of the selected song at start_offset.

        Args:
            start_offset: Seconds into the song to start from.
            paused: Create the engine already paused (it still loads the song
                and reports duration/notes/tracks, but sounds nothing until
                resumed).
            skipping: This start skips past an unplayable song, so keep
                counting the run of failures (any other start resets it).
        """
        if not skipping:
            self.__failed.clear()
        self.__stop_engine()
        synth: tinysoundfont.Synth|None = None
        if self.__is_audio:
            if self.__synth is None:
                self.__emit("status", {"message": "Loading SoundFont..."})
                self.__synth = self.__synth_factory(self.__soundfont)
            synth = self.__synth
        path: str = self.__files[self.__current]
        # Filled right after construction: the callbacks need the engine to
        # tell whether they're still the current one (see __callbacks_for).
        holder: list[PlaybackEngine] = []
        engine: PlaybackEngine = PlaybackEngine(
            path, synth, self.__is_audio, start_offset, frozenset(self.__muted),
            self.__callbacks_for(holder, path, transpose_shifts(self.__transpose.get(path, 0),
                                                                is_audio=self.__is_audio)),
            transpose=self.__transpose.get(path, 0))
        holder.append(engine)
        engine.set_volume(self.__volume)
        if paused:
            engine.toggle_pause()
        self.__engine = engine
        self.__now_playing = self.__current
        self.__thread = threading.Thread(target=engine.run, name="playback", daemon=True)
        self.__thread.start()
        self.__emit("state", self.get_state())

    def __callbacks_for(self, holder: list[PlaybackEngine], path: str,
                        shifts: tuple[int, int]) -> PlaybackCallbacks:
        """Build the engine callbacks that forward progress to the page.

        Every callback first checks that its engine is still the current one:
        an engine being replaced (e.g. by rapid seeks) can still report while
        __stop_engine waits for it, and its stale position or notes must not
        overwrite the new engine's on the page.

        Args:
            holder: Receives the engine right after it's constructed.
            path: The song the engine plays.
            shifts: Its (melodic, drum) transpose, for the visualizer.

        Returns:
            The callbacks for a new engine.
        """
        def current() -> bool:
            return bool(holder) and holder[0] is self.__engine

        def on_duration(seconds: float) -> None:
            if not current():
                return
            self.__duration = seconds
            self.__emit("duration", {"seconds": seconds})
            # Still loading: show the start position, but don't animate yet.
            self.__emit("clock", {"position": holder[0].elapsed_seconds(), "playing": False})

        def on_clock_started(position: float) -> None:
            if current():
                self.__emit("clock", {"position": position, "playing": not holder[0].paused})

        def on_notes(events: list[NoteEvent]) -> None:
            if not current():
                return
            melodic, drums = shifts
            shown: tuple[str, list[list]]|None = self.__shown_notes
            if shown is not None and shown[0] == path:
                # A seek/transpose/mode restart of the same song: the page
                # already has its notes (a dense song's are megabytes), so
                # only a changed transpose needs sending.
                if self.__shown_shifts != shifts:
                    self.__shown_shifts = shifts
                    self.__emit("notes_shift", {"melodic": melodic, "drums": drums})
                return
            notes: list[list] = [[e.start, e.end, e.note, e.track, e.is_drum] for e in events]
            self.__shown_notes = (path, notes)
            self.__shown_shifts = shifts
            self.__emit("notes", {"notes": notes, "melodic": melodic, "drums": drums})

        def on_tracks(tracks: list[TrackSummary]) -> None:
            if not current():
                return
            self.__tracks = tracks
            self.__emit("tracks", {"tracks": [asdict(track) for track in tracks],
                                   "muted": sorted(self.__muted), "soloed": self.__soloed})

        def on_error(message: str) -> None:
            if not current():
                return
            self.__now_playing = -1
            self.__shown_notes = None  # the page clears its visualizer on errors
            self.__emit("error", {"message": message})
            self.__emit("clock", {"position": 0.0, "playing": False})

        def on_unplayable(message: str) -> None:
            if not current():
                return
            on_error(message)
            threading.Thread(target=self.__skip_unplayable, args=(holder[0],),
                             daemon=True).start()

        def on_ended() -> None:
            # Auto-advance on a fresh thread: next_track() stops/joins the
            # current playback thread, which is the one running this callback.
            threading.Thread(target=self.__advance_after_end, daemon=True).start()

        return PlaybackCallbacks(on_duration=on_duration, on_notes=on_notes,
                                 on_tracks=on_tracks, on_error=on_error, on_ended=on_ended,
                                 on_clock_started=on_clock_started, on_unplayable=on_unplayable)

    def __skip_unplayable(self, engine: PlaybackEngine) -> None:
        """Move on past a song that can't be played, like any player does.

        Stops instead when the next song already failed in this run (every
        remaining song is unplayable - e.g. one empty file on repeat), so a
        bad playlist can't spin through restarts forever.

        Args:
            engine: The engine that failed; nothing happens if the user has
                started something else since.
        """
        with self.__lock:
            if engine is not self.__engine:
                return
            self.__failed.add(self.__files[self.__current])
            index: int|None = next_track_index(self.__current, len(self.__files),
                                               shuffle=self.__shuffle, repeat=self.__repeat)
            if index is None or self.__files[index] in self.__failed:
                self.__stop_engine()
                self.__emit("state", self.get_state())
                return
            self.__change_song(index)
            self.__start(skipping=True)

    def __advance_after_end(self) -> None:
        """Advance after a song ends on its own, or go idle at the playlist's end."""
        with self.__lock:
            index: int|None = next_track_index(self.__current, len(self.__files),
                                               shuffle=self.__shuffle, repeat=self.__repeat)
            if index is None:
                self.__stop_engine()
                self.__now_playing = -1
                self.__emit_clock()
                self.__emit("state", self.get_state())
                return
            self.__change_song(index)
            self.__start()

    def __apply_mute(self) -> dict:
        """Push the mute set to the running engine and return it for the UI.

        Returns:
            {"muted": [...], "soloed": index or None}.
        """
        if self.__engine is not None:
            self.__engine.set_muted_tracks(frozenset(self.__muted))
        return {"muted": sorted(self.__muted), "soloed": self.__soloed}

    def __emit_clock(self) -> None:
        """Push the current clock to the page."""
        self.__emit("clock", self.get_clock())
