"""Tests for updating from GitHub releases, against a fake GitHub (no network)."""

import hashlib
import io
import json
import tomllib
from pathlib import Path

import pytest

from utils.updater import (
    APP_VERSION,
    INSTALLER_ASSET,
    LATEST_RELEASE_API,
    TRUSTED_DOWNLOAD_PREFIX,
    Release,
    download_installer,
    fetch_latest_release,
    is_newer,
    parse_version,
)

PAYLOAD = b"installer bytes" * 1000
URL = f"{TRUSTED_DOWNLOAD_PREFIX}v9.0.0/{INSTALLER_ASSET}"


def fake_github(tag: str="v9.0.0", digest: str|None=None, payload: bytes=PAYLOAD):
    """An urlopen stand-in serving a latest-release answer and the installer."""
    release = {"tag_name": tag, "body": "notes", "html_url": "https://github.com/x",
               "assets": [{"name": "other.zip", "browser_download_url": "x", "size": 1},
                          {"name": INSTALLER_ASSET, "browser_download_url": URL,
                           "size": len(payload),
                           "digest": digest or "sha256:" + hashlib.sha256(payload).hexdigest()}]}

    def opener(request, timeout: float):
        assert timeout > 0
        assert request.get_header("User-agent") == "wwm-midi-player-updater"
        if request.full_url == LATEST_RELEASE_API:
            return io.BytesIO(json.dumps(release).encode())
        assert request.full_url == URL
        return io.BytesIO(payload)
    return opener


def test_versions_compare_numerically_across_tag_styles() -> None:
    assert parse_version("V1.3") == (1, 3) == parse_version("1.3.0")
    assert is_newer("v2.0.1", "2.0.0")
    assert is_newer("2.10", "2.9.9")
    assert not is_newer("v2.0", "2.0.0")
    assert not is_newer("v1.5", "2.0.0")


def test_app_version_matches_pyproject() -> None:
    pyproject = Path(__file__).parents[1] / "pyproject.toml"
    assert tomllib.loads(pyproject.read_text(encoding="utf-8"))["project"]["version"] == APP_VERSION


def test_fetch_latest_release_picks_the_installer_asset() -> None:
    release = fetch_latest_release(fake_github())
    assert (release.version, release.installer_url, release.installer_size) == \
        ("9.0.0", URL, len(PAYLOAD))
    assert release.sha256 == hashlib.sha256(PAYLOAD).hexdigest()


def test_download_verifies_and_reports_progress(tmp_path: Path) -> None:
    progress: list[float] = []
    path = download_installer(fetch_latest_release(fake_github()), progress.append,
                              fake_github(), tmp_path)
    assert path.read_bytes() == PAYLOAD
    assert progress[-1] == 1.0


def test_download_with_wrong_checksum_is_deleted(tmp_path: Path) -> None:
    opener = fake_github(digest="sha256:" + "0" * 64)
    with pytest.raises(ValueError, match="checksum"):
        download_installer(fetch_latest_release(opener), lambda _f: None, opener, tmp_path)
    assert not (tmp_path / INSTALLER_ASSET).exists()


def test_download_refuses_installers_from_anywhere_else(tmp_path: Path) -> None:
    evil = Release("9.0.0", "", "", "https://example.com/setup.exe", 10, "")
    with pytest.raises(ValueError):
        download_installer(evil, lambda _f: None, fake_github(), tmp_path)
