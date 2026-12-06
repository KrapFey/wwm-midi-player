"""Update from GitHub releases: find a newer release, download its installer, verify it.

The installer (built by build-installer.ps1 and attached to each GitHub
release as INSTALLER_ASSET) replaces the installed app in place; playlists and
settings live beside it and survive. Network access goes through an injectable
`opener` (urllib's urlopen by default), so this module is testable offline.
"""

import hashlib
import json
import re
import sys
import tempfile
import urllib.request
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import BinaryIO

APP_VERSION: str = "2.0.0"  # keep in sync with pyproject.toml (a test checks)
REPO: str = "KrapFey/wwm-midi-player"
LATEST_RELEASE_API: str = f"https://api.github.com/repos/{REPO}/releases/latest"
RELEASES_PAGE: str = f"https://github.com/{REPO}/releases/latest"
INSTALLER_ASSET: str = "wwm-player-setup.exe"
# Only installers served from this repo's own releases are ever run.
TRUSTED_DOWNLOAD_PREFIX: str = f"https://github.com/{REPO}/releases/download/"
USER_AGENT: str = "wwm-midi-player-updater"
TIMEOUT_SECONDS: float = 15.0
CHUNK_BYTES: int = 1 << 20

Opener = Callable[..., BinaryIO]


@dataclass(frozen=True, slots=True)
class Release:
    """The latest GitHub release.

    Attributes:
        version: Its version, e.g. "2.1.0" (tag without the leading "v").
        notes: The release notes (markdown).
        page: Its GitHub page.
        installer_url: Download URL of the installer, or "" if it has none.
        installer_size: The installer's size in bytes (0 if none).
        sha256: The installer's SHA-256 as GitHub reports it, or "" if not given.
    """

    version: str
    notes: str
    page: str
    installer_url: str
    installer_size: int
    sha256: str


def parse_version(text: str) -> tuple[int, ...]:
    """Turn a tag like "v2.0.0", "V1.3" or "2.1" into a comparable tuple.

    Args:
        text: A version or release tag.

    Returns:
        Its numeric parts, trailing zeros dropped (so 1.3 == 1.3.0); () if none.
    """
    parts: list[int] = [int(n) for n in re.findall(r"\d+", text.split("-")[0])]
    while parts and parts[-1] == 0:
        parts.pop()
    return tuple(parts)


def is_newer(candidate: str, current: str=APP_VERSION) -> bool:
    """Return whether candidate is a later version than current.

    Args:
        candidate: The release's version.
        current: The running app's version.

    Returns:
        True if candidate is newer.
    """
    return parse_version(candidate) > parse_version(current)


def can_self_install() -> bool:
    """Return whether this is an installed build that its installer can replace.

    Returns:
        True in the packaged app; False when running from source.
    """
    return bool(getattr(sys, "frozen", False))


def _request(url: str) -> urllib.request.Request:
    return urllib.request.Request(url, headers={"User-Agent": USER_AGENT,
                                                "Accept": "application/vnd.github+json"})


def fetch_latest_release(opener: Opener=urllib.request.urlopen) -> Release:
    """Ask GitHub for the latest release.

    Args:
        opener: urlopen-compatible callable (injectable for tests).

    Returns:
        The latest release.

    Raises:
        OSError: On network failures (urllib's URLError is an OSError).
        ValueError: If GitHub's answer isn't the expected JSON.
    """
    with opener(_request(LATEST_RELEASE_API), timeout=TIMEOUT_SECONDS) as response:
        data: object = json.loads(response.read().decode("utf-8"))
    if not isinstance(data, dict) or not isinstance(data.get("tag_name"), str):
        raise ValueError("Unexpected answer from GitHub.")
    asset: dict = next((a for a in data.get("assets") or []
                        if isinstance(a, dict) and a.get("name") == INSTALLER_ASSET), {})
    digest: str = str(asset.get("digest") or "")
    return Release(
        version=data["tag_name"].lstrip("vV"),
        notes=str(data.get("body") or ""),
        page=str(data.get("html_url") or RELEASES_PAGE),
        installer_url=str(asset.get("browser_download_url") or ""),
        installer_size=int(asset.get("size") or 0),
        sha256=digest.removeprefix("sha256:") if digest.startswith("sha256:") else "",
    )


def download_installer(release: Release, progress: Callable[[float], None],
                       opener: Opener=urllib.request.urlopen,
                       folder: Path|None=None) -> Path:
    """Download and verify the release's installer.

    Args:
        release: The release to download.
        progress: Called with the fraction done (0.0-1.0) as it downloads.
        opener: urlopen-compatible callable (injectable for tests).
        folder: Where to save it; a fresh temp folder by default.

    Returns:
        The verified installer's path.

    Raises:
        ValueError: If the release has no installer from this repo, or the
            download doesn't match its published size/SHA-256 (the partial
            file is deleted).
        OSError: On network or disk failures.
    """
    if not release.installer_url.startswith(TRUSTED_DOWNLOAD_PREFIX):
        raise ValueError("This release has no installer to download.")
    target: Path = (folder or Path(tempfile.mkdtemp(prefix="wwm-update-"))) / INSTALLER_ASSET
    digest = hashlib.sha256()
    done: int = 0
    try:
        with opener(_request(release.installer_url), timeout=TIMEOUT_SECONDS) as response, \
                target.open("wb") as out:
            while chunk := response.read(CHUNK_BYTES):
                out.write(chunk)
                digest.update(chunk)
                done += len(chunk)
                if release.installer_size:
                    progress(min(1.0, done / release.installer_size))
        if release.installer_size and done != release.installer_size:
            raise ValueError("The download was incomplete.")
        if release.sha256 and digest.hexdigest() != release.sha256.lower():
            raise ValueError("The download is corrupted (checksum mismatch).")
    except BaseException:
        target.unlink(missing_ok=True)
        raise
    return target
