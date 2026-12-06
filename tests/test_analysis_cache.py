"""Tests for the on-disk song-analysis cache."""

import json
import os
from pathlib import Path

from utils.analysis_cache import AnalysisCache
from utils.song_analysis import SongAnalysis, best_transpose, playable_fraction


def _song(tmp_path: Path, name: str="a.mid", data: bytes=b"midi") -> str:
    path = tmp_path / name
    path.write_bytes(data)
    return str(path)


def test_round_trips_through_disk_with_the_same_results(tmp_path: Path) -> None:
    song = _song(tmp_path)
    analysis = SongAnalysis(12.5, 3, (60, 60, 90, 47))
    cache = AnalysisCache(tmp_path / "cache.json")
    cache.put(song, analysis)
    cache.save()
    loaded = AnalysisCache(tmp_path / "cache.json").get(song)
    assert (loaded.duration, loaded.track_count) == (12.5, 3)
    assert sorted(loaded.pitches) == sorted(analysis.pitches)
    assert playable_fraction(loaded.pitches, 2) == playable_fraction(analysis.pitches, 2)
    assert best_transpose(loaded.pitches) == best_transpose(analysis.pitches)


def test_a_changed_or_missing_file_is_a_miss(tmp_path: Path) -> None:
    song = _song(tmp_path)
    cache = AnalysisCache(tmp_path / "cache.json")
    cache.put(song, SongAnalysis(1.0, 1, (60,)))
    assert cache.get(song) is not None
    Path(song).write_bytes(b"edited midi")
    os.utime(song, ns=(1, 1))
    assert cache.get(song) is None
    assert cache.get(str(tmp_path / "gone.mid")) is None


def test_corrupt_or_outdated_cache_files_start_empty(tmp_path: Path) -> None:
    song = _song(tmp_path)
    path = tmp_path / "cache.json"
    for content in ["not json", "[1]", '{"version": 1, "songs": {}}',
                    json.dumps({"version": 2, "songs": {song: {"size": "x"}}})]:
        path.write_text(content, encoding="utf-8")
        assert AnalysisCache(path).get(song) is None


def test_save_only_writes_after_changes(tmp_path: Path) -> None:
    path = tmp_path / "sub" / "cache.json"
    cache = AnalysisCache(path)
    cache.save()
    assert not path.exists()
    cache.put(_song(tmp_path), SongAnalysis(1.0, 1, (60,)))
    cache.save()
    assert path.exists()
