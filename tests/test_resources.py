"""Tests for bundled resource-path resolution (source tree vs. PyInstaller onedir)."""

from pathlib import Path

import pytest

from utils.resources import APP_ROOT, resource_path


def test_returns_original_path_when_it_exists(tmp_path: Path) -> None:
    (tmp_path / "logo.ico").touch()
    assert resource_path("logo.ico", tmp_path) == tmp_path / "logo.ico"


def test_returns_original_path_when_missing_and_no_internal_dir(tmp_path: Path) -> None:
    assert resource_path("missing.ico", tmp_path) == tmp_path / "missing.ico"


def test_uses_internal_dir_when_missing_and_internal_dir_exists(tmp_path: Path) -> None:
    (tmp_path / "_internal").mkdir()
    assert resource_path("missing.ico", tmp_path) == tmp_path / "_internal/missing.ico"


def test_prefers_direct_path_over_internal_when_both_could_apply(tmp_path: Path) -> None:
    (tmp_path / "_internal").mkdir()
    (tmp_path / "present.ico").touch()
    assert resource_path("present.ico", tmp_path) == tmp_path / "present.ico"


def test_does_not_depend_on_the_working_directory(tmp_path: Path,
                                                  monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.chdir(tmp_path)
    assert resource_path("src/input/logo.ico") == APP_ROOT / "src/input/logo.ico"
    assert resource_path("src/input/logo.ico").exists()
