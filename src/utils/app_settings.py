"""Persisted app settings: volume, Audio/WWM mode, playlist/selection, theme, and skin.

Mirrors utils.wwm_macro.KeyManager's keybindings.json persistence pattern:
a JSON file resolved via utils.resources.resource_path, loaded on startup with
a safe fallback to defaults, saved on close.
"""

import json
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import TypeVar

from utils.resources import resource_path

T = TypeVar("T")
DEFAULT_VOLUME: int = 100
SETTINGS_PATH: Path = resource_path("src/input/settings.json")


@dataclass
class AppSettings:
    """Everything persisted between launches.

    Attributes:
        volume: Master volume slider value (0-127).
        is_audio_mode: True for Audio mode, False for WWM mode.
        playlist: File paths of the last-loaded playlist.
        current_index: Index into playlist of the last-selected track, or
            -1 if none was selected.
        theme: Dark/Light preference, "dark" or "light".
        skin: Active skin, a key of utils.skins.SKINS.
        transpose: Per-song semitone shift, keyed by file path; songs at 0
            are omitted.
        active_playlist: Name of the playlist (in the app's playlist
            folder) that was open; playlist above is kept as a fallback copy.
    """

    volume: int = DEFAULT_VOLUME
    is_audio_mode: bool = False
    playlist: list[str] = field(default_factory=list)
    current_index: int = -1
    theme: str = "dark"
    skin: str = "default"
    transpose: dict[str, int] = field(default_factory=dict)
    active_playlist: str = ""


def load_settings(path: Path = SETTINGS_PATH) -> AppSettings:
    """Load settings from disk, falling back to defaults if missing or invalid.

    Args:
        path: Path to the settings JSON file.

    Returns:
        The loaded settings, or AppSettings() defaults if the file is
        missing, unreadable, or malformed.
    """
    try:
        with path.open(encoding="utf-8") as f:
            data: object = json.load(f)
    except (OSError, ValueError):  # missing, unreadable, or not JSON/UTF-8
        return AppSettings()
    if not isinstance(data, dict):
        return AppSettings()
    defaults: AppSettings = AppSettings()
    playlist: object = data.get("playlist")
    return AppSettings(
        volume=max(0, min(127, _typed(data, "volume", int, defaults.volume))),
        is_audio_mode=_typed(data, "is_audio_mode", bool, defaults.is_audio_mode),
        playlist=([p for p in playlist if isinstance(p, str)]
                  if isinstance(playlist, list) else []),
        current_index=_typed(data, "current_index", int, defaults.current_index),
        theme=_typed(data, "theme", str, defaults.theme),
        skin=_typed(data, "skin", str, defaults.skin),
        transpose=_valid_transpose(data.get("transpose")),
        active_playlist=_typed(data, "active_playlist", str, defaults.active_playlist),
    )


def _typed(data: dict, key: str, kind: type[T], default: T) -> T:
    """Return data[key] if it has the expected type, else default.

    bool is a subclass of int in Python, so it's rejected where an int is
    expected (and vice versa) - "volume": true is as malformed as "loud".

    Args:
        data: The loaded settings mapping.
        key: The setting's name.
        kind: Its expected type.
        default: The fallback for a missing or malformed value.

    Returns:
        The value, or default.
    """
    value: object = data.get(key, default)
    if isinstance(value, kind) and (kind is bool or not isinstance(value, bool)):
        return value
    return default


def _valid_transpose(value: object) -> dict[str, int]:
    """Keep only well-formed {path: int} entries from a loaded transpose map.

    Args:
        value: The raw "transpose" value from the settings file.

    Returns:
        The valid entries; {} if value isn't a mapping at all.
    """
    if not isinstance(value, dict):
        return {}
    return {path: shift for path, shift in value.items()
            if isinstance(path, str) and isinstance(shift, int) and not isinstance(shift, bool)}


def save_settings(settings: AppSettings, path: Path = SETTINGS_PATH) -> None:
    """Save settings to disk, overwriting any existing file.

    Args:
        settings: The settings to persist.
        path: Path to write the settings JSON file to.
    """
    # Write a temp file, then swap it in: a crash mid-write must not leave a
    # truncated file that loads as defaults (losing the playlist).
    path.parent.mkdir(parents=True, exist_ok=True)
    temp: Path = path.with_name(path.name + ".tmp")
    temp.write_text(json.dumps(asdict(settings), indent=4), encoding="utf-8")
    temp.replace(path)
