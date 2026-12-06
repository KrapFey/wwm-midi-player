//! Playlist logic: navigation, index bookkeeping, folders, .m3u files, the
//! playlist library. Port of utils/playlist.py.

use std::path::{Path, PathBuf};

pub fn is_midi(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(str::to_lowercase)
            .as_deref(),
        Some("mid" | "midi")
    )
}

/// The next index to play, or None to stop. Shuffle never repeats the current song.
pub fn next_track_index(
    current: i64,
    count: usize,
    shuffle: bool,
    repeat: bool,
    random: u64,
) -> Option<usize> {
    if count == 0 {
        return None;
    }
    if shuffle {
        if count == 1 {
            return repeat.then_some(0);
        }
        let others: Vec<usize> = (0..count).filter(|&i| i as i64 != current).collect();
        return Some(others[(random % others.len() as u64) as usize]);
    }
    if current < count as i64 - 1 {
        Some((current + 1) as usize)
    } else if repeat {
        Some(0)
    } else {
        None
    }
}

/// Where a tracked index (or -1) ends up after moving source to target.
pub fn index_after_move(index: i64, source: i64, target: i64) -> i64 {
    if index < 0 {
        index
    } else if index == source {
        target
    } else if source < index && index <= target {
        index - 1
    } else if target <= index && index < source {
        index + 1
    } else {
        index
    }
}

/// Where a tracked index (not the removed one) ends up after a removal.
pub fn index_after_removal(index: i64, removed: i64) -> i64 {
    if index > removed {
        index - 1
    } else {
        index
    }
}

/// Every MIDI file among paths, expanding folders recursively (sorted).
pub fn expand_midi_paths(paths: &[String]) -> Vec<String> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out)
            } else if is_midi(&path) {
                out.push(path)
            }
        }
    }
    let mut found = Vec::new();
    for path in paths.iter().map(PathBuf::from) {
        if path.is_dir() {
            let mut inside = Vec::new();
            walk(&path, &mut inside);
            inside.sort();
            found.extend(inside.iter().map(|p| p.to_string_lossy().into_owned()));
        } else if is_midi(&path) {
            found.push(path.to_string_lossy().into_owned());
        }
    }
    found
}

pub fn write_m3u(path: &Path, files: &[String]) -> std::io::Result<()> {
    std::fs::write(
        path,
        files.iter().map(|f| format!("{f}\n")).collect::<String>(),
    )
}

/// Read an .m3u: UTF-8 with or without BOM, else the Windows ANSI code page;
/// #-comments and blanks skipped; relative entries resolved against its folder.
pub fn read_m3u(path: &Path) -> std::io::Result<Vec<String>> {
    let bytes = std::fs::read(path)?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => ansi_to_string(bytes),
    };
    let folder = path.parent().unwrap_or(Path::new(""));
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|line| {
            if Path::new(line).is_absolute() {
                line.to_string()
            } else {
                folder.join(line).to_string_lossy().into_owned()
            }
        })
        .collect())
}

#[cfg(windows)]
fn ansi_to_string(bytes: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};
    if bytes.is_empty() {
        return String::new();
    }
    unsafe {
        let len = MultiByteToWideChar(
            CP_ACP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        );
        let mut wide = vec![0u16; len.max(0) as usize];
        MultiByteToWideChar(
            CP_ACP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            wide.as_mut_ptr(),
            len,
        );
        String::from_utf16_lossy(&wide)
    }
}

#[cfg(not(windows))]
fn ansi_to_string(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The library's playlist names (.m3u stems), sorted case-insensitively.
pub fn list_playlists(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("m3u"))
        })
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names
}

/// A usable name based on wanted that no playlist has yet (Windows-forbidden
/// characters dropped; " 2", " 3"... appended, case-insensitively).
pub fn unique_playlist_name(folder: &Path, wanted: &str) -> String {
    let base = clean_playlist_name(wanted);
    let taken: Vec<String> = list_playlists(folder)
        .iter()
        .map(|n| n.to_lowercase())
        .collect();
    let mut name = base.clone();
    let mut number = 2;
    while taken.contains(&name.to_lowercase()) {
        name = format!("{base} {number}");
        number += 1;
    }
    name
}

/// wanted as a file name: Windows-forbidden characters dropped, "Playlist" if nothing is left.
pub fn clean_playlist_name(wanted: &str) -> String {
    let cleaned: String = wanted
        .chars()
        .filter(|c| !"<>:\"/\\|?*".contains(*c) && !c.is_control())
        .collect();
    let base = cleaned.trim_matches(|c| c == ' ' || c == '.');
    if base.is_empty() { "Playlist" } else { base }.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_and_index_bookkeeping_match_the_python_app() {
        assert_eq!(next_track_index(0, 3, false, false, 0), Some(1));
        assert_eq!(next_track_index(2, 3, false, false, 0), None);
        assert_eq!(next_track_index(2, 3, false, true, 0), Some(0));
        assert_eq!(next_track_index(0, 1, true, false, 0), None);
        assert!((0..20).all(|r| next_track_index(1, 3, true, false, r) != Some(1)));
        assert_eq!(index_after_move(0, 0, 2), 2);
        assert_eq!(index_after_move(1, 0, 2), 0);
        assert_eq!(index_after_move(1, 2, 0), 2);
        assert_eq!(index_after_move(-1, 0, 2), -1);
        assert_eq!(index_after_removal(3, 1), 2);
        assert_eq!(index_after_removal(0, 1), 0);
    }

    #[test]
    fn m3u_with_bom_comments_and_relative_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("list.m3u");
        std::fs::write(&path, "\u{FEFF}#EXTM3U\nC:/a.mid\n\n  songs/b.mid  \n").unwrap();
        assert_eq!(
            read_m3u(&path).unwrap(),
            vec![
                "C:/a.mid".to_string(),
                dir.path()
                    .join("songs/b.mid")
                    .to_string_lossy()
                    .into_owned()
            ]
        );
        write_m3u(&path, &["C:/x.mid".into()]).unwrap();
        assert_eq!(read_m3u(&path).unwrap(), vec!["C:/x.mid".to_string()]);
    }

    #[test]
    fn unique_names_never_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(unique_playlist_name(dir.path(), "a<b>:\"c\"?"), "abc");
        assert_eq!(unique_playlist_name(dir.path(), "..."), "Playlist");
        std::fs::write(dir.path().join("Mix.m3u"), "").unwrap();
        std::fs::write(dir.path().join("mix 2.m3u"), "").unwrap();
        assert_eq!(unique_playlist_name(dir.path(), "MIX"), "MIX 3");
        assert_eq!(list_playlists(dir.path()), vec!["Mix", "mix 2"]);
    }
}
