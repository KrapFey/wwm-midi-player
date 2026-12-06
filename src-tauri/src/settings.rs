//! Persisted settings - the same JSON file and fields as utils/app_settings.py,
//! so the Python and Rust apps can share it. Each malformed value falls back
//! to its default alone; saves are atomic (temp file, then rename).

use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub volume: i64,
    pub is_audio_mode: bool,
    /// How WWM keys reach the game: "post" (PostMessage) or "send" (SendInput).
    pub key_method: String,
    pub playlist: Vec<String>,
    pub current_index: i64,
    pub theme: String,
    pub skin: String,
    pub transpose: BTreeMap<String, i64>,
    pub active_playlist: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            volume: 100,
            is_audio_mode: false,
            key_method: "post".into(),
            playlist: Vec::new(),
            current_index: -1,
            theme: "dark".into(),
            skin: "default".into(),
            transpose: BTreeMap::new(),
            active_playlist: String::new(),
        }
    }
}

fn int(data: &Map<String, Value>, key: &str) -> Option<i64> {
    data.get(key)
        .filter(|v| !v.is_boolean())
        .and_then(Value::as_i64)
}

fn string(data: &Map<String, Value>, key: &str) -> Option<String> {
    data.get(key).and_then(Value::as_str).map(str::to_string)
}

pub fn load(path: &Path) -> Settings {
    let defaults = Settings::default();
    let Some(data) = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
    else {
        return defaults;
    };
    Settings {
        volume: int(&data, "volume")
            .unwrap_or(defaults.volume)
            .clamp(0, 127),
        is_audio_mode: data
            .get("is_audio_mode")
            .and_then(Value::as_bool)
            .unwrap_or(defaults.is_audio_mode),
        key_method: string(&data, "key_method").unwrap_or(defaults.key_method),
        playlist: data
            .get("playlist")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        current_index: int(&data, "current_index").unwrap_or(defaults.current_index),
        theme: string(&data, "theme").unwrap_or(defaults.theme),
        skin: string(&data, "skin").unwrap_or(defaults.skin),
        transpose: data
            .get("transpose")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| {
                        (!v.is_boolean())
                            .then(|| v.as_i64())
                            .flatten()
                            .map(|s| (k.clone(), s))
                    })
                    .collect()
            })
            .unwrap_or_default(),
        active_playlist: string(&data, "active_playlist").unwrap_or_default(),
    }
}

pub fn save(settings: &Settings, path: &Path) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(&json!({
        "volume": settings.volume, "is_audio_mode": settings.is_audio_mode, "key_method": settings.key_method,
        "playlist": settings.playlist, "current_index": settings.current_index,
        "theme": settings.theme, "skin": settings.skin, "transpose": settings.transpose,
        "active_playlist": settings.active_playlist,
    }))?;
    write_atomic(path, &text)
}

/// Write via a temp file and rename, so a crash mid-write never leaves a broken file.
pub fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_per_field_fallbacks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("settings.json");
        assert_eq!(load(&path), Settings::default());
        let mut settings = Settings {
            volume: 42,
            skin: "cyberpunk".into(),
            ..Default::default()
        };
        settings.transpose.insert("a.mid".into(), -5);
        save(&settings, &path).unwrap();
        assert_eq!(load(&path), settings);
        std::fs::write(&path, r#"{"volume": "loud", "current_index": "1", "is_audio_mode": 1,
            "playlist": ["a.mid", 7], "skin": null, "theme": "light", "transpose": {"x": true, "y": 3}}"#).unwrap();
        let s = load(&path);
        assert_eq!(
            (s.volume, s.current_index, s.is_audio_mode),
            (100, -1, false)
        );
        assert_eq!(
            (s.playlist, s.skin.as_str(), s.theme.as_str()),
            (vec!["a.mid".to_string()], "default", "light")
        );
        assert_eq!(
            s.transpose.into_iter().collect::<Vec<_>>(),
            vec![("y".to_string(), 3)]
        );
        std::fs::write(&path, "[1, 2]").unwrap();
        assert_eq!(load(&path), Settings::default());
        std::fs::write(&path, r#"{"volume": 900}"#).unwrap();
        assert_eq!(load(&path).volume, 127);
    }
}
