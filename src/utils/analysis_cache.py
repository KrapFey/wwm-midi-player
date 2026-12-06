"""On-disk cache of per-song analyses, so launches don't re-read every MIDI file.

Analyzing a 470-song library takes ~11s of pure-Python parsing on every
launch; with this cache only new or changed files are read. Entries are keyed
by path and checked against the file's size and modification time, so an
edited file is analyzed again. Pitches are stored as counts per note number -
order doesn't matter to playable_fraction()/best_transpose(), and the counts
are a fraction of the size.
"""

import json
import threading
from collections import Counter
from pathlib import Path

from utils.song_analysis import SongAnalysis

# Bump when analysis results change meaning (e.g. how duration is measured),
# so caches written by older versions are discarded instead of trusted.
CACHE_VERSION: int = 2


class AnalysisCache:
    """Thread-safe {path: SongAnalysis} cache persisted as JSON."""

    def __init__(self, path: Path) -> None:
        """Load the cache file (a missing, corrupt, or outdated one starts empty).

        Args:
            path: Where the cache is stored.
        """
        self.__path: Path = path
        self.__lock: threading.Lock = threading.Lock()
        self.__entries: dict[str, dict] = {}
        self.__dirty: bool = False
        try:
            data: object = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return
        if isinstance(data, dict) and data.get("version") == CACHE_VERSION \
                and isinstance(data.get("songs"), dict):
            self.__entries = data["songs"]

    def get(self, song: str) -> SongAnalysis|None:
        """Return the cached analysis if the file is unchanged since it was cached.

        Args:
            song: The MIDI file's path.

        Returns:
            The analysis, or None on a miss (unknown, changed, or gone).
        """
        with self.__lock:
            entry: dict|None = self.__entries.get(song)
        if entry is None:
            return None
        try:
            stat = Path(song).stat()
            if (entry["mtime_ns"], entry["size"]) != (stat.st_mtime_ns, stat.st_size):
                return None
            pitches: tuple[int, ...] = tuple(
                int(note) for note, count in entry["counts"].items() for _ in range(count))
            return SongAnalysis(float(entry["duration"]), int(entry["tracks"]), pitches)
        except (OSError, KeyError, TypeError, ValueError, AttributeError):
            return None

    def put(self, song: str, analysis: SongAnalysis) -> None:
        """Remember a fresh analysis.

        Args:
            song: The MIDI file's path.
            analysis: Its analysis.
        """
        try:
            stat = Path(song).stat()
        except OSError:
            return
        entry: dict = {"mtime_ns": stat.st_mtime_ns, "size": stat.st_size,
                       "duration": analysis.duration, "tracks": analysis.track_count,
                       "counts": dict(Counter(analysis.pitches))}
        with self.__lock:
            self.__entries[song] = entry
            self.__dirty = True

    def save(self) -> None:
        """Write the cache if anything changed (atomically; failures are ignored - it's a cache)."""
        with self.__lock:
            if not self.__dirty:
                return
            text: str = json.dumps({"version": CACHE_VERSION, "songs": self.__entries})
            self.__dirty = False
        try:
            self.__path.parent.mkdir(parents=True, exist_ok=True)
            temp: Path = self.__path.with_name(self.__path.name + ".tmp")
            temp.write_text(text, encoding="utf-8")
            temp.replace(self.__path)
        except OSError:
            with self.__lock:
                self.__dirty = True
