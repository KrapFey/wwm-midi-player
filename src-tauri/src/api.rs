//! The backend the web page talks to - a port of src/web/api.py with the same
//! method names, arguments, state shape and events, so the page runs
//! unchanged on either backend (see js/bridge.js).
//!
//! Threading: public methods take one lock. The playback thread never takes
//! it: it sends EngineEvents to an event thread that handles them under the
//! lock, tagged with an engine generation so stale ones are ignored. (Python
//! needed "callbacks must never take the lock" as a rule; here it can't happen.)

use crate::analysis::{Analysis, MAX_TRANSPOSE, NOTE_MAX, NOTE_MIN};
use crate::engine::{transpose_shifts, Engine, EngineEvent, Options, Output, Synth};
use crate::keys::{default_bindings, KeyOutput, Keybindings};
use crate::midi::{self, Song, TrackSummary};
use crate::playlist::*;
use crate::settings::{self, Settings};
use crate::updater::{self, Release, APP_VERSION};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock};

pub const DEFAULT_PLAYLIST: &str = "My Playlist";
const SKINS_JSON: &str = include_str!("../data/skins.json");
const PIANO_LAYOUT_JSON: &str = include_str!("../data/piano_layout.json");
const PARSED_SONGS_KEPT: usize = 2;

/// What the backend needs from the desktop around it (Tauri in the app, fakes in tests).
pub trait Shell: Send + Sync {
    fn pick_midi_files(&self) -> Vec<String>;
    fn pick_playlist_to_open(&self) -> Option<String>;
    fn pick_playlist_to_save(&self) -> Option<String>;
    fn reveal(&self, path: &str);
    fn toggle_mini_player(&self);
    fn mini_player_open(&self) -> bool;
    fn show_main_window(&self);
    fn open_url(&self, url: &str);
    fn run_installer_and_quit(&self, installer: &Path);
}

pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// Creates WWM key output (the game window in the app; a recorder in tests).
pub type KeyFactory = Arc<dyn Fn(&Keybindings) -> Result<Box<dyn KeyOutput>, String> + Send + Sync>;
/// Creates the Audio-mode synth (SoundFont-backed in the app).
pub type SynthFactory = Arc<dyn Fn() -> Result<Arc<dyn Synth>, String> + Send + Sync>;

pub struct Config {
    pub settings: PathBuf,
    pub keybindings: PathBuf,
    pub playlists: PathBuf,
    /// An installed build, which an update's installer can replace; a run
    /// from source opens the release page instead.
    pub can_self_install: bool,
}

struct Inner {
    files: Vec<String>,
    current: i64,
    now_playing: i64,
    engine: Option<Engine>,
    generation: u64,
    duration: f64,
    tracks: Vec<TrackSummary>,
    muted: HashSet<u16>,
    soloed: Option<u16>,
    shuffle: bool,
    repeat: bool,
    volume: i64,
    is_audio: bool,
    skin: String,
    theme: String,
    transpose: BTreeMap<String, i64>,
    analyses: HashMap<String, Option<Arc<Analysis>>>,
    in_range: HashMap<(String, i32), f64>,
    failed: HashSet<String>,
    playlist: String,
    shown_notes: Option<(String, Arc<Vec<Value>>)>,
    shown_shifts: (i32, i32),
    songs: Vec<(String, std::time::SystemTime, Arc<Song>)>,
    synth: Option<Arc<dyn Synth>>,
    keybindings: Keybindings,
    release: Option<Release>,
    update: Value,
    random: u64,
}

pub struct Api {
    inner: Arc<Mutex<Inner>>,
    emit: Emit,
    shell: Arc<dyn Shell>,
    config: Config,
    skins: Value,
    keys: KeyFactory,
    synth_factory: SynthFactory,
    analysis_queue: Sender<String>,
    engine_events: Sender<(u64, EngineEvent)>,
    me: OnceLock<std::sync::Weak<Api>>,
}

fn track_info(path: &str) -> (String, String) {
    let name = Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = name
        .rsplit_once('.')
        .map(|(s, _)| s.to_string())
        .unwrap_or(name);
    match stem.split_once(" - ") {
        Some((artist, title)) => (artist.trim().to_string(), title.trim().to_string()),
        None => ("Unknown".into(), stem.trim().to_string()),
    }
}

fn arg_i64(args: &[Value], i: usize) -> Result<i64, String> {
    args.get(i)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .ok_or(format!("argument {i} must be a number"))
}
fn arg_f64(args: &[Value], i: usize) -> Result<f64, String> {
    args.get(i)
        .and_then(Value::as_f64)
        .ok_or(format!("argument {i} must be a number"))
}
fn arg_bool(args: &[Value], i: usize) -> bool {
    args.get(i).is_some_and(|v| {
        v.as_bool()
            .unwrap_or_else(|| v.as_i64().is_some_and(|n| n != 0))
    })
}
fn arg_str(args: &[Value], i: usize) -> Result<String, String> {
    args.get(i)
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| v.to_string())
        })
        .ok_or(format!("argument {i} missing"))
}

impl Api {
    pub fn new(
        emit: Emit,
        shell: Arc<dyn Shell>,
        config: Config,
        keys: KeyFactory,
        synth_factory: SynthFactory,
    ) -> Arc<Self> {
        let saved = settings::load(&config.settings);
        let skins: Value = serde_json::from_str(SKINS_JSON).expect("bundled skins.json");
        let skin_ok = |name: &str| skins["skins"].get(name).is_some();
        // Playlist library: a first run seeds it with the playlist settings kept.
        let _ = std::fs::create_dir_all(&config.playlists);
        if list_playlists(&config.playlists).is_empty() {
            let _ = write_m3u(
                &config.playlists.join(format!("{DEFAULT_PLAYLIST}.m3u")),
                &saved.playlist,
            );
        }
        let names = list_playlists(&config.playlists);
        let playlist = if names.contains(&saved.active_playlist) {
            saved.active_playlist.clone()
        } else {
            names.first().cloned().unwrap_or(DEFAULT_PLAYLIST.into())
        };
        let stored =
            read_m3u(&config.playlists.join(format!("{playlist}.m3u"))).unwrap_or_default();
        let files: Vec<String> = stored
            .iter()
            .filter(|f| Path::new(f).exists())
            .cloned()
            .collect();
        // The saved index counts files that may be gone: count survivors before it.
        let before = stored
            .iter()
            .take(saved.current_index.max(0) as usize)
            .filter(|f| Path::new(f).exists())
            .count() as i64;
        let current = before.min(files.len() as i64 - 1);
        let (analysis_queue, analysis_rx) = channel::<String>();
        let (engine_events, events_rx) = channel::<(u64, EngineEvent)>();
        let inner = Inner {
            files,
            current,
            now_playing: -1,
            engine: None,
            generation: 0,
            duration: 0.0,
            tracks: Vec::new(),
            muted: HashSet::new(),
            soloed: None,
            shuffle: false,
            repeat: false,
            volume: saved.volume,
            is_audio: saved.is_audio_mode,
            skin: if skin_ok(&saved.skin) {
                saved.skin.clone()
            } else {
                skins["default"].as_str().unwrap_or("default").into()
            },
            theme: if saved.theme == "light" {
                "light".into()
            } else {
                "dark".into()
            },
            transpose: saved.transpose.clone(),
            analyses: HashMap::new(),
            in_range: HashMap::new(),
            failed: HashSet::new(),
            playlist,
            shown_notes: None,
            shown_shifts: (0, 0),
            songs: Vec::new(),
            synth: None,
            keybindings: Keybindings::load(&config.keybindings),
            release: None,
            update: json!({"current": APP_VERSION, "latest": null, "available": false,
                           "can_install": config.can_self_install, "busy": "", "progress": 0.0, "error": ""}),
            random: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(7)
                | 1,
        };
        let api = Arc::new(Api {
            inner: Arc::new(Mutex::new(inner)),
            emit,
            shell,
            config,
            skins,
            keys,
            synth_factory,
            analysis_queue,
            engine_events,
            me: OnceLock::new(),
        });
        let _ = api.me.set(Arc::downgrade(&api));
        // Background workers hold a Weak, so they end when the Api goes away.
        let weak = Arc::downgrade(&api);
        std::thread::Builder::new()
            .name("song-analysis".into())
            .spawn(move || {
                for path in analysis_rx {
                    let Some(api) = weak.upgrade() else { break };
                    api.analyze(&path);
                }
            })
            .unwrap();
        let weak = Arc::downgrade(&api);
        std::thread::Builder::new()
            .name("engine-events".into())
            .spawn(move || {
                for (generation, event) in events_rx {
                    let Some(api) = weak.upgrade() else { break };
                    api.on_engine_event(generation, event);
                }
            })
            .unwrap();
        let files = api.inner.lock().unwrap().files.clone();
        api.queue_analysis(&files);
        api
    }

    /// Dispatch a page call: api.<name>(...args) in JS.
    pub fn call(&self, name: &str, args: &[Value]) -> Result<Value, String> {
        Ok(match name {
            "get_state" => self.get_state(),
            "get_clock" => self.get_clock(),
            "get_notes" => self.get_notes(),
            "get_piano_layout" => serde_json::from_str(PIANO_LAYOUT_JSON).unwrap(),
            "add_files" => {
                let picked = self.shell.pick_midi_files();
                self.add_paths(&picked)
            }
            "add_paths" => {
                let paths: Vec<String> = args
                    .first()
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                self.add_paths(&paths)
            }
            "remove_file" => self.remove_file(arg_i64(args, 0)?),
            "move_file" => self.move_file(arg_i64(args, 0)?, arg_i64(args, 1)?),
            "reveal_file" => {
                self.reveal_file(arg_i64(args, 0)?);
                Value::Null
            }
            "clear_playlist" => self.clear_playlist(),
            "save_playlist" => json!(self.save_playlist()),
            "import_playlist" => self.import_playlist(),
            "switch_playlist" => self.switch_playlist(&arg_str(args, 0)?),
            "play_index" => {
                self.play_index(arg_i64(args, 0)?);
                Value::Null
            }
            "play_pause" => {
                self.play_pause();
                Value::Null
            }
            "next_track" => {
                self.next_track();
                Value::Null
            }
            "previous_track" => {
                self.previous_track();
                Value::Null
            }
            "seek" => {
                self.seek(arg_f64(args, 0)?);
                Value::Null
            }
            "set_transpose" => self.set_transpose(arg_i64(args, 0)?),
            "auto_transpose" => self.auto_transpose(),
            "set_volume" => {
                self.set_volume(arg_i64(args, 0)?);
                Value::Null
            }
            "set_audio_mode" => {
                self.set_audio_mode(arg_bool(args, 0));
                Value::Null
            }
            "set_shuffle" => {
                self.inner.lock().unwrap().shuffle = arg_bool(args, 0);
                Value::Null
            }
            "set_repeat" => {
                self.inner.lock().unwrap().repeat = arg_bool(args, 0);
                Value::Null
            }
            "set_skin" => {
                self.set_skin(&arg_str(args, 0)?);
                Value::Null
            }
            "set_theme" => {
                self.set_theme(&arg_str(args, 0)?);
                Value::Null
            }
            "toggle_mini_player" => {
                self.shell.toggle_mini_player();
                let s = self.get_state();
                (self.emit)("state", s.clone());
                s
            }
            "show_main_window" => {
                if self.shell.mini_player_open() {
                    self.shell.toggle_mini_player();
                }
                self.shell.show_main_window();
                (self.emit)("state", self.get_state());
                Value::Null
            }
            "get_keybindings" => self.get_keybindings(),
            "set_keybinding" => {
                self.set_keybinding(&arg_str(args, 0)?, &arg_str(args, 1)?, &arg_str(args, 2)?)
            }
            "reset_keybindings" => {
                self.inner.lock().unwrap().keybindings.reset();
                self.get_keybindings()
            }
            "set_track_enabled" => {
                self.set_track_enabled(arg_i64(args, 0)? as u16, arg_bool(args, 1))
            }
            "solo_track" => self.solo_track(arg_i64(args, 0)? as u16, arg_bool(args, 1)),
            "check_for_update" => self.check_for_update(arg_bool(args, 0)),
            "install_update" => self.install_update(),
            "close" => {
                self.close();
                Value::Null
            }
            other => return Err(format!("Unknown backend method: {other}")),
        })
    }

    // --- Queries -------------------------------------------------------------

    pub fn get_state(&self) -> Value {
        let mut inner = self.inner.lock().unwrap();
        let files: Vec<Value> = inner
            .files
            .clone()
            .iter()
            .map(|p| Self::file_entry(&mut inner, p))
            .collect();
        let playing = inner.engine.as_ref().is_some_and(|e| !e.is_finished());
        json!({
            "files": files,
            "playlists": list_playlists(&self.config.playlists),
            "playlist": inner.playlist,
            "current": inner.current,
            "now_playing": inner.now_playing,
            "playing": playing,
            "paused": playing && inner.engine.as_ref().is_some_and(Engine::paused),
            "duration": inner.duration,
            "volume": inner.volume,
            "is_audio": inner.is_audio,
            "shuffle": inner.shuffle,
            "repeat": inner.repeat,
            "skin": inner.skin,
            "theme": inner.theme,
            "skins": self.skins["skins"],
            "tracks": inner.tracks,
            "muted": sorted(&inner.muted),
            "soloed": inner.soloed,
            "wwm_range": [NOTE_MIN, NOTE_MAX],
            "max_transpose": MAX_TRANSPOSE,
            "mini_open": self.shell.mini_player_open(),
            "update": inner.update,
        })
    }

    pub fn get_clock(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        clock_of(&inner)
    }

    fn get_notes(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        let (melodic, drums) = inner.shown_shifts;
        let notes = inner
            .shown_notes
            .as_ref()
            .map(|(_, n)| Value::Array(n.as_ref().clone()))
            .unwrap_or(json!([]));
        json!({"notes": notes, "melodic": melodic, "drums": drums})
    }

    // --- Playlist ------------------------------------------------------------

    pub fn add_paths(&self, paths: &[String]) -> Value {
        let found = expand_midi_paths(paths);
        {
            let mut inner = self.inner.lock().unwrap();
            inner.files.extend(found.iter().cloned());
            if inner.current == -1 && !inner.files.is_empty() {
                inner.current = 0;
            }
            if !found.is_empty() {
                self.save_playlist_file(&inner);
            }
        }
        self.queue_analysis(&found);
        let state = self.get_state();
        if !found.is_empty() {
            (self.emit)("state", state.clone());
        }
        state
    }

    fn remove_file(&self, index: i64) -> Value {
        {
            let mut inner = self.inner.lock().unwrap();
            if !(0..inner.files.len() as i64).contains(&index) {
                drop(inner);
                return self.get_state();
            }
            if index == inner.now_playing {
                inner.engine = None;
                inner.now_playing = -1;
                reset_song_state(&mut inner);
                (self.emit)("clock", clock_of(&inner));
            } else {
                inner.now_playing = index_after_removal(inner.now_playing, index);
            }
            inner.files.remove(index as usize);
            inner.current = if index == inner.current {
                index.min(inner.files.len() as i64 - 1)
            } else {
                index_after_removal(inner.current, index)
            };
            self.save_playlist_file(&inner);
        }
        self.get_state()
    }

    fn move_file(&self, source: i64, target: i64) -> Value {
        {
            let mut inner = self.inner.lock().unwrap();
            let count = inner.files.len() as i64;
            if (0..count).contains(&source) && (0..count).contains(&target) && source != target {
                let file = inner.files.remove(source as usize);
                inner.files.insert(target as usize, file);
                inner.current = index_after_move(inner.current, source, target);
                inner.now_playing = index_after_move(inner.now_playing, source, target);
                self.save_playlist_file(&inner);
            }
        }
        self.get_state()
    }

    fn reveal_file(&self, index: i64) {
        let path = self
            .inner
            .lock()
            .unwrap()
            .files
            .get(index.max(0) as usize)
            .cloned();
        if let (Some(path), true) = (path, index >= 0) {
            self.shell.reveal(&path);
        }
    }

    fn clear_playlist(&self) -> Value {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.engine = None;
            inner.files.clear();
            inner.current = -1;
            inner.now_playing = -1;
            reset_song_state(&mut inner);
            (self.emit)("clock", clock_of(&inner));
            self.save_playlist_file(&inner);
        }
        self.get_state()
    }

    fn save_playlist(&self) -> bool {
        let Some(path) = self.shell.pick_playlist_to_save() else {
            return false;
        };
        let files = self.inner.lock().unwrap().files.clone();
        write_m3u(Path::new(&path), &files).is_ok()
    }

    fn import_playlist(&self) -> Value {
        let Some(path) = self.shell.pick_playlist_to_open() else {
            return self.get_state();
        };
        let entries = match read_m3u(Path::new(&path)) {
            Ok(entries) => entries,
            Err(e) => {
                // "status", not "error": the page treats "error" as playback stopping.
                (self.emit)(
                    "status",
                    json!({"message": format!("Couldn't open the playlist.\n{e}")}),
                );
                return self.get_state();
            }
        };
        let files: Vec<String> = entries
            .iter()
            .filter(|e| Path::new(e).exists())
            .cloned()
            .collect();
        let stem = Path::new(&path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = unique_playlist_name(&self.config.playlists, &stem);
        let _ = write_m3u(&self.config.playlists.join(format!("{name}.m3u")), &files);
        self.open_playlist(&name);
        let mut message = format!("Imported \"{name}\".");
        if files.len() < entries.len() {
            message += &format!(" Skipped {} missing file(s).", entries.len() - files.len());
        }
        (self.emit)("status", json!({"message": message}));
        self.get_state()
    }

    fn switch_playlist(&self, name: &str) -> Value {
        let switch = self.inner.lock().unwrap().playlist != name
            && list_playlists(&self.config.playlists)
                .iter()
                .any(|n| n == name);
        if switch {
            self.open_playlist(name);
        }
        self.get_state()
    }

    fn open_playlist(&self, name: &str) {
        let files: Vec<String> = read_m3u(&self.config.playlists.join(format!("{name}.m3u")))
            .unwrap_or_default()
            .into_iter()
            .filter(|f| Path::new(f).exists())
            .collect();
        {
            let mut inner = self.inner.lock().unwrap();
            inner.engine = None;
            inner.playlist = name.to_string();
            inner.current = if files.is_empty() { -1 } else { 0 };
            inner.files = files.clone();
            inner.now_playing = -1;
            reset_song_state(&mut inner);
            (self.emit)("clock", clock_of(&inner));
        }
        self.queue_analysis(&files);
    }

    fn save_playlist_file(&self, inner: &Inner) {
        if let Err(e) = write_m3u(
            &self
                .config
                .playlists
                .join(format!("{}.m3u", inner.playlist)),
            &inner.files,
        ) {
            (self.emit)(
                "status",
                json!({"message": format!("Couldn't save the playlist.\n{e}")}),
            );
        }
    }

    // --- Transport -----------------------------------------------------------

    fn play_index(&self, index: i64) {
        let mut inner = self.inner.lock().unwrap();
        if (0..inner.files.len() as i64).contains(&index) {
            change_song(&mut inner, index);
            self.start(&mut inner, 0.0, false, false);
        }
    }

    fn play_pause(&self) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(engine) = inner.engine.as_ref().filter(|e| !e.is_finished()) {
            engine.toggle_pause();
            (self.emit)("clock", clock_of(&inner));
            drop(inner);
            (self.emit)("state", self.get_state());
        } else if !inner.files.is_empty() {
            self.start(&mut inner, 0.0, false, false);
        }
    }

    fn next_track(&self) {
        let mut inner = self.inner.lock().unwrap();
        let random = next_random(&mut inner);
        if let Some(index) = next_track_index(
            inner.current,
            inner.files.len(),
            inner.shuffle,
            inner.repeat,
            random,
        ) {
            change_song(&mut inner, index as i64);
            self.start(&mut inner, 0.0, false, false);
        }
    }

    fn previous_track(&self) {
        let mut inner = self.inner.lock().unwrap();
        if inner.files.is_empty() {
            return;
        }
        let index = if inner.current > 0 {
            inner.current - 1
        } else if inner.repeat {
            inner.files.len() as i64 - 1
        } else {
            return;
        };
        change_song(&mut inner, index);
        self.start(&mut inner, 0.0, false, false);
    }

    fn seek(&self, seconds: f64) {
        let mut inner = self.inner.lock().unwrap();
        if !inner.files.is_empty() && inner.current != -1 {
            self.restart_at(&mut inner, seconds.max(0.0));
        }
    }

    fn restart_at(&self, inner: &mut Inner, position: f64) {
        let paused = inner
            .engine
            .as_ref()
            .is_some_and(|e| !e.is_finished() && e.paused());
        self.start(inner, position, paused, false);
    }

    // --- Transpose -----------------------------------------------------------

    fn set_transpose(&self, semitones: i64) -> Value {
        let entry = {
            let mut inner = self.inner.lock().unwrap();
            let index = if inner.now_playing >= 0 {
                inner.now_playing
            } else {
                inner.current
            };
            let Some(path) = inner
                .files
                .get(index.max(0) as usize)
                .cloned()
                .filter(|_| index >= 0)
            else {
                drop(inner);
                return self.get_state();
            };
            let shift = semitones.clamp(-(MAX_TRANSPOSE as i64), MAX_TRANSPOSE as i64);
            if shift != 0 {
                inner.transpose.insert(path.clone(), shift);
            } else {
                inner.transpose.remove(&path);
            }
            if index == inner.now_playing && inner.engine.as_ref().is_some_and(|e| !e.is_finished())
            {
                let position = inner.engine.as_ref().unwrap().position();
                self.restart_at(&mut inner, position);
            }
            Self::file_entry(&mut inner, &path)
        };
        (self.emit)("details", entry);
        self.get_state()
    }

    fn auto_transpose(&self) -> Value {
        let path = {
            let inner = self.inner.lock().unwrap();
            let index = if inner.now_playing >= 0 {
                inner.now_playing
            } else {
                inner.current
            };
            if index < 0 {
                None
            } else {
                inner.files.get(index as usize).cloned()
            }
        };
        let Some(path) = path else {
            return self.get_state();
        };
        match self.analysis(&path) {
            Some(analysis) => self.set_transpose(analysis.best_transpose() as i64),
            None => self.get_state(),
        }
    }

    // --- Settings ------------------------------------------------------------

    fn set_volume(&self, volume: i64) {
        let mut inner = self.inner.lock().unwrap();
        inner.volume = volume.clamp(0, 127);
        if let Some(engine) = &inner.engine {
            engine.set_volume(inner.volume as u8);
        }
    }

    fn set_audio_mode(&self, is_audio: bool) {
        {
            let mut inner = self.inner.lock().unwrap();
            let changed = inner.is_audio != is_audio;
            inner.is_audio = is_audio;
            // The playing song switches over at the same spot (keeping a pause).
            if changed
                && inner.engine.as_ref().is_some_and(|e| !e.is_finished())
                && inner.now_playing == inner.current
            {
                let position = inner.engine.as_ref().unwrap().position();
                self.restart_at(&mut inner, position);
            }
        }
        (self.emit)("state", self.get_state());
    }

    fn set_skin(&self, name: &str) {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.skin = if self.skins["skins"].get(name).is_some() {
                name.into()
            } else {
                self.skins["default"].as_str().unwrap_or("default").into()
            };
        }
        (self.emit)("state", self.get_state());
    }

    fn set_theme(&self, name: &str) {
        self.inner.lock().unwrap().theme = if name == "light" {
            "light".into()
        } else {
            "dark".into()
        };
        (self.emit)("state", self.get_state());
    }

    // --- Keybindings ---------------------------------------------------------

    fn get_keybindings(&self) -> Value {
        json!({"bindings": self.inner.lock().unwrap().keybindings.bindings, "defaults": default_bindings()})
    }

    fn set_keybinding(&self, octave: &str, degree: &str, key: &str) -> Value {
        let mut inner = self.inner.lock().unwrap();
        let key = key.to_uppercase();
        let bindings = inner.keybindings.bindings.clone();
        let valid_key = key.len() == 1
            && key
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
        let error = if !valid_key {
            "Allowed keys are A-Z and 0-9.".to_string()
        } else if bindings.get(octave).and_then(|r| r.get(degree)).is_none()
            || !degree.chars().all(|c| c.is_ascii_digit())
        {
            "Only natural notes (1-7) can be rebound.".to_string()
        } else {
            bindings
                .iter()
                .flat_map(|(name, row)| {
                    row.as_object()
                        .into_iter()
                        .flatten()
                        .map(move |(note, bound)| (name, note, bound))
                })
                .find(|(name, note, bound)| {
                    note.chars().all(|c| c.is_ascii_digit())
                        && (name.as_str(), note.as_str()) != (octave, degree)
                        && bound.as_str() == Some(key.as_str())
                })
                .map(|(name, note, _)| {
                    format!(
                        "{key} is already used by {}{} {note}.",
                        name[..1].to_uppercase(),
                        &name[1..]
                    )
                })
                .unwrap_or_default()
        };
        if error.is_empty() {
            inner.keybindings.update(octave, degree, &key);
        }
        json!({"ok": error.is_empty(), "error": error, "bindings": inner.keybindings.bindings})
    }

    // --- Mute / solo ---------------------------------------------------------

    fn set_track_enabled(&self, track: u16, enabled: bool) -> Value {
        let mut inner = self.inner.lock().unwrap();
        inner.soloed = None;
        if enabled {
            inner.muted.remove(&track);
        } else {
            inner.muted.insert(track);
        }
        apply_mute(&inner)
    }

    fn solo_track(&self, track: u16, soloed: bool) -> Value {
        let mut inner = self.inner.lock().unwrap();
        let loaded: HashSet<u16> = inner.tracks.iter().map(|t| t.index).collect();
        if soloed && !loaded.contains(&track) {
            return apply_mute(&inner);
        } // e.g. the previous song's panel
        inner.soloed = soloed.then_some(track);
        inner.muted = if soloed {
            loaded.into_iter().filter(|&t| t != track).collect()
        } else {
            HashSet::new()
        };
        apply_mute(&inner)
    }

    // --- Updates -------------------------------------------------------------

    fn check_for_update(&self, quiet: bool) -> Value {
        if !self.inner.lock().unwrap().update["busy"]
            .as_str()
            .unwrap_or("")
            .is_empty()
        {
            return self.inner.lock().unwrap().update.clone();
        }
        self.set_update(json!({"busy": "checking", "error": ""}));
        match updater::fetch_latest_release() {
            Err(e) => self.set_update(json!({"busy": "", "error": if quiet { String::new() } else { format!("Couldn't check for updates: {e}") }})),
            Ok(release) => {
                let available = updater::is_newer(&release.version, APP_VERSION);
                self.set_update(json!({"busy": "", "latest": release.version, "available": available}));
                if available {
                    (self.emit)("status", json!({"message": format!("Version {} is available - Settings > Updates to install it.", release.version)}));
                } else if !quiet {
                    (self.emit)("status", json!({"message": format!("You have the latest version ({APP_VERSION}).")}));
                }
                self.inner.lock().unwrap().release = Some(release);
            }
        }
        self.inner.lock().unwrap().update.clone()
    }

    fn install_update(&self) -> Value {
        let (release, update) = {
            let i = self.inner.lock().unwrap();
            (i.release.clone(), i.update.clone())
        };
        let Some(release) = release.filter(|_| update["available"] == true && update["busy"] == "")
        else {
            return update;
        };
        if update["can_install"] != true || release.installer_url.is_empty() {
            self.shell.open_url(&release.page);
            return update;
        }
        self.set_update(json!({"busy": "downloading", "progress": 0.0, "error": ""}));
        let me = self.me.get().and_then(std::sync::Weak::upgrade);
        std::thread::spawn(move || {
            let Some(api) = me else { return };
            let folder = std::env::temp_dir().join(format!("wwm-update-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&folder);
            let last = Mutex::new(-1i64);
            let progress = |f: f64| {
                let percent = (f * 100.0) as i64;
                if std::mem::replace(&mut *last.lock().unwrap(), percent) != percent {
                    api.set_update(json!({"progress": f}));
                }
            };
            match updater::download_installer(&release, &folder, &progress) {
                Ok(installer) => {
                    api.set_update(json!({"busy": "installing", "progress": 1.0}));
                    api.shell.run_installer_and_quit(&installer);
                }
                Err(e) => {
                    api.set_update(json!({"busy": "", "error": format!("Update failed: {e}")}));
                    (api.emit)("status", json!({"message": format!("Update failed.\n{e}")}));
                }
            }
        });
        self.inner.lock().unwrap().update.clone()
    }

    fn set_update(&self, changes: Value) {
        let update = {
            let mut inner = self.inner.lock().unwrap();
            if let (Some(update), Some(changes)) =
                (inner.update.as_object_mut(), changes.as_object())
            {
                for (k, v) in changes {
                    update.insert(k.clone(), v.clone());
                }
            }
            inner.update.clone()
        };
        (self.emit)("update", update);
    }

    // --- Lifecycle -----------------------------------------------------------

    pub fn close(&self) {
        let mut inner = self.inner.lock().unwrap();
        let saved = Settings {
            volume: inner.volume,
            is_audio_mode: inner.is_audio,
            playlist: inner.files.clone(),
            current_index: inner.current,
            theme: inner.theme.clone(),
            skin: inner.skin.clone(),
            transpose: inner.transpose.clone(),
            active_playlist: inner.playlist.clone(),
        };
        let _ = settings::save(&saved, &self.config.settings);
        inner.engine = None;
    }

    // --- Internals -----------------------------------------------------------

    fn file_entry(inner: &mut Inner, path: &str) -> Value {
        let (artist, title) = track_info(path);
        let shift = *inner.transpose.get(path).unwrap_or(&0) as i32;
        let analysis = inner.analyses.get(path).cloned().flatten();
        let in_range = analysis.as_ref().map(|a| {
            *inner
                .in_range
                .entry((path.to_string(), shift))
                .or_insert_with(|| a.playable_fraction(shift))
        });
        json!({"path": path, "title": title, "artist": artist, "transpose": shift,
               "duration": analysis.as_ref().map(|a| a.duration), "tracks": analysis.as_ref().map(|a| a.track_count),
               "in_range": in_range})
    }

    fn queue_analysis(&self, paths: &[String]) {
        for path in paths {
            let _ = self.analysis_queue.send(path.clone());
        }
    }

    /// Analyze one song (outside the lock) and push its details to the page.
    fn analyze(&self, path: &str) {
        if self.inner.lock().unwrap().analyses.contains_key(path) {
            return;
        }
        self.analysis(path);
        let entry = Self::file_entry(&mut self.inner.lock().unwrap(), path);
        (self.emit)("details", entry);
    }

    fn analysis(&self, path: &str) -> Option<Arc<Analysis>> {
        if let Some(known) = self.inner.lock().unwrap().analyses.get(path) {
            return known.clone();
        }
        let analysis = std::fs::read(path)
            .ok()
            .and_then(|b| midi::parse(&b).ok())
            .map(|s| Arc::new(Analysis::of(&s)));
        self.inner
            .lock()
            .unwrap()
            .analyses
            .insert(path.to_string(), analysis.clone());
        analysis
    }

    /// Parse a song, keeping the last few for instant seek/transpose restarts.
    fn song(inner: &mut Inner, path: &str) -> Result<Arc<Song>, String> {
        let modified = std::fs::metadata(path)
            .and_then(|m| m.modified())
            .map_err(|e| format!("Failed to load MIDI file.\n{e}"))?;
        if let Some((_, _, song)) = inner
            .songs
            .iter()
            .find(|(p, m, _)| p == path && *m == modified)
        {
            return Ok(song.clone());
        }
        let bytes = std::fs::read(path).map_err(|e| format!("Failed to load MIDI file.\n{e}"))?;
        let song =
            Arc::new(midi::parse(&bytes).map_err(|e| format!("Failed to load MIDI file.\n{e}"))?);
        inner.songs.retain(|(p, _, _)| p != path);
        inner
            .songs
            .insert(0, (path.to_string(), modified, song.clone()));
        inner.songs.truncate(PARSED_SONGS_KEPT);
        Ok(song)
    }

    /// (Re)start the selected song at offset.
    fn start(&self, inner: &mut Inner, offset: f64, paused: bool, skipping: bool) {
        if !skipping {
            inner.failed.clear();
        }
        inner.engine = None;
        let Some(path) = inner.files.get(inner.current.max(0) as usize).cloned() else {
            return;
        };
        let song = match Self::song(inner, &path) {
            Ok(song) if !song.notes.is_empty() => song,
            Ok(_) => {
                return self.skip_unplayable(
                    inner,
                    &path,
                    "This MIDI file has no notes to play.".into(),
                )
            }
            Err(e) => return self.skip_unplayable(inner, &path, e),
        };
        let transpose = *inner.transpose.get(&path).unwrap_or(&0) as i32;
        let output = match self.output(inner) {
            Ok(output) => output,
            Err(message) => {
                inner.now_playing = -1;
                inner.shown_notes = None; // the page clears its visualizer on errors
                (self.emit)("error", json!({"message": message}));
                (self.emit)("clock", json!({"position": 0.0, "playing": false}));
                return;
            }
        };
        inner.generation += 1;
        let (generation, events) = (inner.generation, self.engine_events.clone());
        let engine = Engine::start(
            song.clone(),
            output,
            Options {
                offset,
                transpose,
                paused,
                volume: inner.volume as u8,
                muted: inner.muted.clone(),
            },
            move |event| {
                let _ = events.send((generation, event));
            },
        );
        inner.engine = Some(engine);
        inner.now_playing = inner.current;
        inner.duration = song.duration;
        inner.tracks = song.track_summaries();
        (self.emit)("duration", json!({"seconds": song.duration}));
        (self.emit)("clock", json!({"position": offset, "playing": false}));
        self.show_notes(
            inner,
            &path,
            &song,
            transpose_shifts(transpose, inner.is_audio),
        );
        (self.emit)(
            "tracks",
            json!({"tracks": inner.tracks, "muted": sorted(&inner.muted), "soloed": inner.soloed}),
        );
        let files: Vec<String> = inner.files.clone();
        let entries: Vec<Value> = files.iter().map(|p| Self::file_entry(inner, p)).collect();
        (self.emit)("state", self.state_from(inner, entries));
    }

    /// Send the visualizer a song's notes once; restarts of it send only changed shifts.
    fn show_notes(&self, inner: &mut Inner, path: &str, song: &Song, shifts: (i32, i32)) {
        let (melodic, drums) = shifts;
        if inner.shown_notes.as_ref().is_some_and(|(p, _)| p == path) {
            if inner.shown_shifts != shifts {
                inner.shown_shifts = shifts;
                (self.emit)("notes_shift", json!({"melodic": melodic, "drums": drums}));
            }
            return;
        }
        let notes: Vec<Value> = song
            .notes
            .iter()
            .map(|n| json!([n.start, n.end, n.note, n.track, n.is_drum]))
            .collect();
        (self.emit)(
            "notes",
            json!({"notes": notes, "melodic": melodic, "drums": drums}),
        );
        inner.shown_notes = Some((path.to_string(), Arc::new(notes)));
        inner.shown_shifts = shifts;
    }

    fn output(&self, inner: &mut Inner) -> Result<Output, String> {
        if !inner.is_audio {
            return (self.keys)(&inner.keybindings).map(Output::Wwm);
        }
        if inner.synth.is_none() {
            (self.emit)("status", json!({"message": "Loading SoundFont..."}));
            inner.synth = Some((self.synth_factory)()?);
        }
        Ok(Output::Audio(inner.synth.clone().unwrap()))
    }

    /// Report an unplayable song and move on, stopping once every song in the run failed.
    fn skip_unplayable(&self, inner: &mut Inner, path: &str, message: String) {
        inner.now_playing = -1;
        inner.shown_notes = None;
        (self.emit)("error", json!({"message": message}));
        (self.emit)("clock", json!({"position": 0.0, "playing": false}));
        inner.failed.insert(path.to_string());
        let random = next_random(inner);
        match next_track_index(
            inner.current,
            inner.files.len(),
            inner.shuffle,
            inner.repeat,
            random,
        ) {
            Some(index) if !inner.failed.contains(&inner.files[index]) => {
                change_song(inner, index as i64);
                self.start(inner, 0.0, false, true);
            }
            _ => {
                let files: Vec<String> = inner.files.clone();
                let entries: Vec<Value> =
                    files.iter().map(|p| Self::file_entry(inner, p)).collect();
                (self.emit)("state", self.state_from(inner, entries));
            }
        }
    }

    fn on_engine_event(&self, generation: u64, event: EngineEvent) {
        let mut inner = self.inner.lock().unwrap();
        if generation != inner.generation {
            return;
        } // a replaced engine
        match event {
            EngineEvent::ClockStarted(position) => {
                let playing = inner.engine.as_ref().is_some_and(|e| !e.paused());
                (self.emit)("clock", json!({"position": position, "playing": playing}));
            }
            EngineEvent::Ended => {
                let random = next_random(&mut inner);
                match next_track_index(
                    inner.current,
                    inner.files.len(),
                    inner.shuffle,
                    inner.repeat,
                    random,
                ) {
                    Some(index) => {
                        change_song(&mut inner, index as i64);
                        self.start(&mut inner, 0.0, false, false);
                    }
                    None => {
                        inner.engine = None;
                        inner.now_playing = -1;
                        (self.emit)("clock", clock_of(&inner));
                        drop(inner);
                        (self.emit)("state", self.get_state());
                    }
                }
            }
        }
    }

    /// get_state() for callers already holding the lock.
    fn state_from(&self, inner: &Inner, files: Vec<Value>) -> Value {
        let playing = inner.engine.as_ref().is_some_and(|e| !e.is_finished());
        json!({
            "files": files, "playlists": list_playlists(&self.config.playlists), "playlist": inner.playlist,
            "current": inner.current, "now_playing": inner.now_playing, "playing": playing,
            "paused": playing && inner.engine.as_ref().is_some_and(Engine::paused), "duration": inner.duration,
            "volume": inner.volume, "is_audio": inner.is_audio, "shuffle": inner.shuffle, "repeat": inner.repeat,
            "skin": inner.skin, "theme": inner.theme, "skins": self.skins["skins"], "tracks": inner.tracks,
            "muted": sorted(&inner.muted), "soloed": inner.soloed, "wwm_range": [NOTE_MIN, NOTE_MAX],
            "max_transpose": MAX_TRANSPOSE, "mini_open": self.shell.mini_player_open(), "update": inner.update,
        })
    }
}

fn clock_of(inner: &Inner) -> Value {
    match inner.engine.as_ref().filter(|e| !e.is_finished()) {
        Some(engine) => json!({"position": engine.position(), "playing": !engine.paused()}),
        None => json!({"position": 0.0, "playing": false}),
    }
}

fn sorted(set: &HashSet<u16>) -> Vec<u16> {
    let mut v: Vec<u16> = set.iter().copied().collect();
    v.sort_unstable();
    v
}

fn apply_mute(inner: &Inner) -> Value {
    if let Some(engine) = &inner.engine {
        engine.set_muted(inner.muted.clone());
    }
    json!({"muted": sorted(&inner.muted), "soloed": inner.soloed})
}

/// Select a song; mute/solo reset only when it's a different song.
fn change_song(inner: &mut Inner, index: i64) {
    if index != inner.current {
        inner.muted.clear();
        inner.soloed = None;
    }
    inner.current = index;
}

fn reset_song_state(inner: &mut Inner) {
    inner.duration = 0.0;
    inner.tracks.clear();
    inner.muted.clear();
    inner.soloed = None;
    inner.shown_notes = None; // the page clears its visualizer here too
}

fn next_random(inner: &mut Inner) -> u64 {
    // xorshift64: shuffle only needs "not predictable to a listener".
    let mut x = inner.random;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    inner.random = x;
    x
}
