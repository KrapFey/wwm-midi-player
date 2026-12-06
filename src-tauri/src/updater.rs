//! Update from GitHub releases (port of utils/updater.py): find a newer
//! release, download its installer from this repo only, verify size + SHA-256.

use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const REPO: &str = "KrapFey/wwm-midi-player";
pub const INSTALLER_ASSET: &str = "wwm-player-setup.exe";
const USER_AGENT: &str = "wwm-midi-player-updater";

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub page: String,
    pub installer_url: String,
    pub installer_size: u64,
    pub sha256: String,
}

fn trusted_prefix() -> String {
    format!("https://github.com/{REPO}/releases/download/")
}

/// "v2.0.0", "V1.3", "2.1" -> comparable numbers, trailing zeros dropped (1.3 == 1.3.0).
pub fn parse_version(text: &str) -> Vec<u64> {
    let mut parts: Vec<u64> = text
        .split('-')
        .next()
        .unwrap_or("")
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .filter_map(|p| p.parse().ok())
        .collect();
    while parts.last() == Some(&0) {
        parts.pop();
    }
    parts
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    parse_version(candidate) > parse_version(current)
}

pub fn release_from_json(data: &serde_json::Value) -> Result<Release, String> {
    let tag = data["tag_name"]
        .as_str()
        .ok_or("Unexpected answer from GitHub.")?;
    let asset = data["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["name"].as_str() == Some(INSTALLER_ASSET));
    let digest = asset.and_then(|a| a["digest"].as_str()).unwrap_or("");
    Ok(Release {
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        page: data["html_url"].as_str().unwrap_or("").to_string(),
        installer_url: asset
            .and_then(|a| a["browser_download_url"].as_str())
            .unwrap_or("")
            .to_string(),
        installer_size: asset.and_then(|a| a["size"].as_u64()).unwrap_or(0),
        sha256: digest.strip_prefix("sha256:").unwrap_or("").to_string(),
    })
}

pub fn fetch_latest_release() -> Result<Release, String> {
    let data: serde_json::Value = ureq::get(&format!(
        "https://api.github.com/repos/{REPO}/releases/latest"
    ))
    .set("User-Agent", USER_AGENT)
    .set("Accept", "application/vnd.github+json")
    .timeout(std::time::Duration::from_secs(15))
    .call()
    .map_err(|e| e.to_string())?
    .into_json()
    .map_err(|e| e.to_string())?;
    release_from_json(&data)
}

/// Download and verify; the partial file is deleted on any failure.
pub fn download_installer(
    release: &Release,
    folder: &Path,
    progress: &dyn Fn(f64),
) -> Result<PathBuf, String> {
    if !release.installer_url.starts_with(&trusted_prefix()) {
        return Err("This release has no installer to download.".into());
    }
    let target = folder.join(INSTALLER_ASSET);
    let result = (|| {
        let response = ureq::get(&release.installer_url)
            .set("User-Agent", USER_AGENT)
            .timeout(std::time::Duration::from_secs(600))
            .call()
            .map_err(|e| e.to_string())?;
        verify_stream(response.into_reader(), &target, release, progress)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&target);
    }
    result.map(|_| target)
}

/// Copy reader to target, checking size and SHA-256 against the release.
pub fn verify_stream(
    mut reader: impl Read,
    target: &Path,
    release: &Release,
    progress: &dyn Fn(f64),
) -> Result<(), String> {
    let mut out = std::fs::File::create(target).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    let mut done = 0u64;
    loop {
        let n = reader.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        out.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
        hash.update(&buffer[..n]);
        done += n as u64;
        if release.installer_size > 0 {
            progress((done as f64 / release.installer_size as f64).min(1.0));
        }
    }
    if release.installer_size > 0 && done != release.installer_size {
        return Err("The download was incomplete.".into());
    }
    let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if !release.sha256.is_empty() && digest != release.sha256.to_lowercase() {
        return Err("The download is corrupted (checksum mismatch).".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically_across_tag_styles() {
        assert_eq!(parse_version("V1.3"), parse_version("1.3.0"));
        assert!(is_newer("v2.0.1", "2.0.0") && is_newer("2.10", "2.9.9"));
        assert!(!is_newer("v2.0", "2.0.0") && !is_newer("v1.5", "2.0.0"));
    }

    #[test]
    fn download_is_verified_and_bad_ones_rejected() {
        let payload = b"installer bytes".repeat(1000);
        let sha: String = Sha256::digest(&payload)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let release = Release {
            version: "9".into(),
            page: String::new(),
            installer_size: payload.len() as u64,
            installer_url: format!("{}v9/{INSTALLER_ASSET}", trusted_prefix()),
            sha256: sha,
        };
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("setup.exe");
        verify_stream(&payload[..], &target, &release, &|_| {}).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), payload);
        let wrong = Release {
            sha256: "0".repeat(64),
            ..release.clone()
        };
        assert!(verify_stream(&payload[..], &target, &wrong, &|_| {})
            .unwrap_err()
            .contains("checksum"));
        let elsewhere = Release {
            installer_url: "https://example.com/setup.exe".into(),
            ..release
        };
        assert!(download_installer(&elsewhere, dir.path(), &|_| {}).is_err());
    }

    #[test]
    fn release_json_picks_the_installer_asset() {
        let r = release_from_json(&serde_json::json!({"tag_name": "v9.0.0", "html_url": "p", "assets": [
            {"name": "other.zip", "browser_download_url": "x", "size": 1},
            {"name": INSTALLER_ASSET, "browser_download_url": "u", "size": 5, "digest": "sha256:ab"}]})).unwrap();
        assert_eq!(
            (
                r.version.as_str(),
                r.installer_url.as_str(),
                r.installer_size,
                r.sha256.as_str()
            ),
            ("9.0.0", "u", 5, "ab")
        );
    }
}
