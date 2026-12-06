"""Shared helpers: bundled resource path resolution and a Singleton metaclass."""

import sys
from collections.abc import Callable
from pathlib import Path

# The folder resource paths are relative to: next to the .exe in a PyInstaller
# build, else the repository root (this file is src/utils/resources.py).
# Never the working directory - a shortcut or terminal can launch the app
# from anywhere, which made the SoundFont and settings unreachable.
APP_ROOT: Path = (Path(sys.executable).parent if getattr(sys, "frozen", False)
                  else Path(__file__).resolve().parents[2])


def resource_path(path: str, root: Path=APP_ROOT) -> Path:
    """Resolve a bundled resource path for both source and PyInstaller onedir builds.

    PyInstaller's onedir build collects data files under an ``_internal`` directory
    next to the executable. Callers pass a path as it exists in the source tree (e.g.
    ``"src/input/logo.ico"``); if that path doesn't exist under root and an
    ``_internal`` directory is present, the ``_internal``-prefixed location is
    returned instead.

    Args:
        path: Resource path as it exists in the source tree.
        root: The folder paths are relative to (the app's own folder).

    Returns:
        The resolved path, adjusted for a PyInstaller onedir build if needed.
    """
    resolved: Path = root / path
    if resolved.exists() or not (root / "_internal").is_dir():
        return resolved
    return root / "_internal" / path

class Singleton(type):
    """Singleton implementation."""

    _instances: dict[Callable, Callable] = {}

    def __call__(cls, *args, **kwargs) -> Callable:
        """Return the shared instance, constructing it on first call.

        Args:
            *args: Positional arguments forwarded to the class constructor
                on first call; ignored on subsequent calls.
            **kwargs: Keyword arguments forwarded to the class constructor
                on first call; ignored on subsequent calls.

        Returns:
            The singleton instance of cls.
        """
        if cls not in cls._instances:
            instance = super().__call__(*args, **kwargs)
            cls._instances[cls] = instance
        return cls._instances[cls]
