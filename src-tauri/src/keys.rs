//! WWM keys: the Konghou keybindings (same JSON file and rules as
//! utils/wwm_macro.py) and sending notes to the game window.

use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub const NOTE_MIN: i32 = 48;
pub const NOTE_MAX: i32 = 83;
pub const OCTAVES: [(&str, i32); 3] = [("low", 48), ("med", 60), ("high", 72)];
const DEGREES: [(&str, i32); 12] = [
    ("1", 0),
    ("#1", 1),
    ("2", 2),
    ("b3", 3),
    ("3", 4),
    ("4", 5),
    ("#4", 6),
    ("5", 7),
    ("#5", 8),
    ("6", 9),
    ("b7", 10),
    ("7", 11),
];
const GAME_WINDOW_TITLES: [&str; 2] = ["yysls", "Where Winds Meet"];

/// octave -> degree -> key ("Q", "Shift+Q", "Ctrl+E").
pub type Bindings = Map<String, Value>;

pub fn default_bindings() -> Bindings {
    let rows = [("high", "QWERTYU"), ("med", "ASDFGHJ"), ("low", "ZXCVBNM")];
    let mut all = Map::new();
    for (octave, letters) in rows {
        let l: Vec<char> = letters.chars().collect();
        let mut row = Map::new();
        for (degree, key) in [
            ("1", format!("{}", l[0])),
            ("#1", format!("Shift+{}", l[0])),
            ("2", l[1].to_string()),
            ("b3", format!("Ctrl+{}", l[2])),
            ("3", l[2].to_string()),
            ("4", l[3].to_string()),
            ("#4", format!("Shift+{}", l[3])),
            ("5", l[4].to_string()),
            ("#5", format!("Shift+{}", l[4])),
            ("6", l[5].to_string()),
            ("b7", format!("Ctrl+{}", l[6])),
            ("7", l[6].to_string()),
        ] {
            row.insert(degree.into(), Value::String(key));
        }
        all.insert(octave.into(), Value::Object(row));
    }
    all
}

/// Overlay a saved file on the defaults, keeping only well-formed entries.
pub fn merge(saved: Option<Value>) -> Bindings {
    let mut merged = default_bindings();
    let Some(Value::Object(saved)) = saved else {
        return merged;
    };
    for (octave, degrees) in merged.iter_mut() {
        let (Some(Value::Object(row)), Some(Value::Object(saved_row))) =
            (Some(degrees), saved.get(octave))
        else {
            continue;
        };
        for (degree, key) in row.iter_mut() {
            if let Some(Value::String(s)) = saved_row
                .get(degree)
                .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
            {
                *key = Value::String(s.clone());
            }
        }
    }
    merged
}

pub struct Keybindings {
    pub bindings: Bindings,
    path: PathBuf,
}

impl Keybindings {
    pub fn load(path: &Path) -> Self {
        let saved = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        Self {
            bindings: merge(saved),
            path: path.to_path_buf(),
        }
    }

    /// Rebind a natural degree; its sharp/flat follow as Shift/Ctrl + the new key.
    pub fn update(&mut self, octave: &str, degree: &str, key: &str) {
        let Some(Value::Object(row)) = self.bindings.get_mut(octave) else {
            return;
        };
        if !row.contains_key(degree) {
            return;
        }
        row.insert(degree.into(), Value::String(key.into()));
        for variant in [format!("#{degree}"), format!("b{degree}")] {
            if let Some(Value::String(old)) = row.get(&variant).cloned() {
                let modifier = old.split('+').next().unwrap_or("Shift").to_string();
                row.insert(variant, Value::String(format!("{modifier}+{key}")));
            }
        }
        self.save();
    }

    pub fn reset(&mut self) {
        self.bindings = default_bindings();
        self.save();
    }

    fn save(&self) {
        let text = serde_json::to_string_pretty(&self.bindings).unwrap_or_default();
        let _ = crate::settings::write_atomic(&self.path, &text);
    }

    /// MIDI note (48..=83) -> key string.
    pub fn note_map(&self) -> Vec<(i32, String)> {
        let mut map = Vec::new();
        for (octave, base) in OCTAVES {
            let Some(Value::Object(row)) = self.bindings.get(octave) else {
                continue;
            };
            for (degree, offset) in DEGREES {
                if let Some(Value::String(key)) = row.get(degree) {
                    map.push((base + offset, key.clone()));
                }
            }
        }
        map
    }
}

pub fn fold(mut note: i32) -> i32 {
    while note < NOTE_MIN {
        note += 12;
    }
    while note > NOTE_MAX {
        note -= 12;
    }
    note
}

/// Where WWM-mode notes go: the game (Windows) or a recorder (tests).
pub trait KeyOutput: Send {
    fn play_chord(&self, notes: &[i32]);
}

/// How keys reach the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyMethod {
    /// Key messages posted to the game window (works in the background).
    PostMessage,
    /// Real keyboard input (SendInput) to whatever window has focus - for
    /// games that read the keyboard state, where posted Shift/Ctrl don't count.
    SendInput,
}

impl KeyMethod {
    pub fn from_name(name: &str) -> Self {
        if name == "send" {
            Self::SendInput
        } else {
            Self::PostMessage
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::PostMessage => "post",
            Self::SendInput => "send",
        }
    }
}

#[cfg(windows)]
pub use windows_impl::{game_running, GameKeys};

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MapVirtualKeyW, SendInput, VkKeyScanW, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC, VK_CONTROL, VK_SHIFT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, PostMessageW, WM_KEYDOWN, WM_KEYUP,
    };

    #[derive(Clone, Copy)]
    struct Key {
        modifier: Option<u16>,
        vk: u16,
    }

    /// Sends notes to the game as its Konghou keys.
    pub struct GameKeys {
        keys: [Option<Key>; 128],
        window: HWND,
        method: KeyMethod,
    }

    // The handle is only an id passed to PostMessage.
    unsafe impl Send for GameKeys {}

    fn scan_code(vk: u16) -> u32 {
        unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) }
    }

    fn game_window() -> Option<HWND> {
        GAME_WINDOW_TITLES
            .iter()
            .map(|title| {
                let wide: Vec<u16> = title.encode_utf16().chain([0]).collect();
                unsafe { FindWindowW(std::ptr::null(), wide.as_ptr()) }
            })
            .find(|h| !h.is_null())
    }

    /// Whether the game's window exists (the page shows it in WWM mode).
    pub fn game_running() -> bool {
        game_window().is_some()
    }

    impl GameKeys {
        pub fn new(bindings: &Keybindings, method: KeyMethod) -> Result<Self, String> {
            let window = game_window()
                .ok_or("Where Winds Meet is not running.\nPlease run the game then try again.")?;
            let mut keys = [None; 128];
            for (note, text) in bindings.note_map() {
                let parts: Vec<&str> = text.split('+').collect();
                let Some(ch) = parts.last().and_then(|k| k.chars().next()) else {
                    continue;
                };
                let modifier = if parts.contains(&"Shift") {
                    Some(VK_SHIFT)
                } else if parts.contains(&"Ctrl") {
                    Some(VK_CONTROL)
                } else {
                    None
                };
                let vk = (unsafe { VkKeyScanW(ch as u16) } & 0xFF) as u16;
                keys[note as usize] = Some(Key { modifier, vk });
            }
            Ok(Self {
                keys,
                window,
                method,
            })
        }

        fn post(&self, key: Key) {
            let lparam = |vk: u16, down: bool| -> isize {
                1 | ((scan_code(vk) as isize) << 16) | if down { 0 } else { (1 << 30) | (1 << 31) }
            };
            let send = |message, vk: u16, down| unsafe {
                PostMessageW(self.window, message, vk as usize, lparam(vk, down));
            };
            if let Some(m) = key.modifier {
                send(WM_KEYDOWN, m, true);
            }
            send(WM_KEYDOWN, key.vk, true);
            send(WM_KEYUP, key.vk, false);
            if let Some(m) = key.modifier {
                send(WM_KEYUP, m, false);
            }
        }

        /// One SendInput call per key (modifier down, key tap, modifier up), so
        /// the modifier is really held while the key goes down.
        fn send_input(&self, key: Key) {
            let event = |vk: u16, up: bool| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: 0,
                        wScan: scan_code(vk) as u16,
                        dwFlags: KEYEVENTF_SCANCODE | if up { KEYEVENTF_KEYUP } else { 0 },
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let mut inputs = Vec::with_capacity(4);
            if let Some(m) = key.modifier {
                inputs.push(event(m, false));
            }
            inputs.push(event(key.vk, false));
            inputs.push(event(key.vk, true));
            if let Some(m) = key.modifier {
                inputs.push(event(m, true));
            }
            unsafe {
                SendInput(
                    inputs.len() as u32,
                    inputs.as_ptr(),
                    std::mem::size_of::<INPUT>() as i32,
                );
            }
        }
    }

    impl KeyOutput for GameKeys {
        /// One tap per note, notes folding onto the same key sent once.
        fn play_chord(&self, notes: &[i32]) {
            let mut seen = [false; 128];
            for &note in notes {
                let folded = fold(note) as usize;
                if std::mem::replace(&mut seen[folded], true) {
                    continue;
                }
                if let Some(key) = self.keys[folded] {
                    match self.method {
                        KeyMethod::PostMessage => self.post(key),
                        KeyMethod::SendInput => self.send_input(key),
                    }
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_cover_the_whole_range_like_the_python_app() {
        let k = Keybindings {
            bindings: default_bindings(),
            path: PathBuf::new(),
        };
        let map = k.note_map();
        assert_eq!(map.len(), 36);
        assert!((NOTE_MIN..=NOTE_MAX).all(|n| map.iter().any(|(m, _)| *m == n)));
        assert!(
            map.contains(&(48, "Z".into()))
                && map.contains(&(75, "Ctrl+E".into()))
                && map.contains(&(61, "Shift+A".into()))
        );
    }

    #[test]
    fn update_moves_sharps_and_flats_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keybindings.json");
        let mut k = Keybindings::load(&path);
        k.update("high", "3", "P");
        assert_eq!(k.bindings["high"]["3"], "P");
        assert_eq!(k.bindings["high"]["b3"], "Ctrl+P");
        assert_eq!(Keybindings::load(&path).bindings["high"]["b3"], "Ctrl+P");
        std::fs::write(&path, r#"{"low": {"1": 7, "2": "K"}, "med": "junk"}"#).unwrap();
        let k = Keybindings::load(&path);
        assert_eq!(
            (
                k.bindings["low"]["1"].as_str(),
                k.bindings["low"]["2"].as_str(),
                k.bindings["med"]["1"].as_str()
            ),
            (Some("Z"), Some("K"), Some("A"))
        );
    }

    #[test]
    fn fold_keeps_pitch_class() {
        assert_eq!((fold(36), fold(97), fold(60)), (48, 73, 60));
    }
}
