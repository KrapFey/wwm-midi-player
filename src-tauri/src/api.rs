//! The backend the web page talks to: every `api.<name>(...args)` call on the
//! page (js/bridge.js) is dispatched by `Api::call`, and `emit` pushes events.
//!
//! Threading: public methods take one lock. The playback thread never takes
//! it: it sends EngineEvents to an event thread that handles them under the
//! lock, tagged with an engine generation so a replaced engine's are ignored.
//! Seek/transpose/mode/pause/mute are live commands to the running engine.

use crate::analysis::{Analysis, MAX_TRANSPOSE, NOTE_MAX, NOTE_MIN};
use crate::engine::{transpose_shifts, Engine, EngineEvent, Options, Output, Synth};
use crate::keys::{default_bindings, KeyMethod, KeyOutput, Keybindings};
use crate::midi::{self, Song, TrackSummary};
use crate::playlist::*;
use crate::settings::{self, Settings};
use crate::updater::{self, Release, APP_VERSION};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};

pub const DEFAULT_PLAYLIST: &str = "My Playlist";
const SKINS_JSON: &str = include_str!("../data/skins.json");
const PIANO_LAYOUT_JSON: &str = include_str!("../data/piano_layout.json");
/// Songs analyzed per "details" event: big enough to batch a library, small
/// enough that the playlist fills in progressively.
const ANALYSIS_BATCH: usize = 64;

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
    /// Whether Where Winds Meet's window exists.
    fn game_running(&self) -> bool;
}

pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// Creates WWM key output (the game in the app; a recorder in tests).
pub type KeyFactory =
    Arc<dyn Fn(&Keybindings, KeyMethod) -> Result<Box<dyn KeyOutput>, String> + Send + Sync>;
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
    /// The song the engine plays (notes for the visualizer, tracks).
    song: Option<Arc<Song>>,
    generation: u64,
    tracks: Vec<TrackSummary>,
    muted: HashSet<u16>,
    soloed: Option<u16>,
    shuffle: bool,
    repeat: bool,
    volume: i64,
    is_audio: bool,
    key_method: KeyMethod,
    skin: String,
    theme: String,
    transpose: BTreeMap<String, i64>,
    analyses: HashMap<String, Option<Arc<Analysis>>>,
    failed: HashSet<String>,
    playlist: String,
    synth: Option<Arc<dyn Synth>>,
    keybindings: Keybindings,
    release: Option<Release>,
    update: Value,
    random: u64,
}

impl Inner {
    fn playing(&self) -> bool {
        self.engine.as_ref().is_some_and(|e| !e.is_finished())
    }
    fn transpose_of(&self, path: &str) -> i32 {
        *self.transpose.get(path).unwrap_or(&0) as i32
    }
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
        let (analysis_queue, analysis_rx) = channel::<String>();
        let (engine_events, events_rx) = channel::<(u64, EngineEvent)>();
        let inner = Inner {
            current: before.min(files.len() as i64 - 1),
            files,
            now_playing: -1,
            engine: None,
            song: None,
            generation: 0,
            tracks: Vec::new(),
            muted: HashSet::new(),
            soloed: None,
            shuffle: false,
            repeat: false,
            volume: saved.volume,
            is_audio: saved.is_audio_mode,
            key_method: KeyMethod::from_name(&saved.key_method),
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
            failed: HashSet::new(),
            playlist,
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
            .spawn(move || analysis_worker(analysis_rx, weak))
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
            "clear_playlist" => self.clear_playlist(),
            "save_playlist" => json!(self.save_playlist()),
            "import_playlist" => self.import_playlist(),
            "switch_playlist" => self.switch_playlist(&arg_str(args, 0)?),
            "new_playlist" => self.new_playlist(&arg_str(args, 0)?),
            "rename_playlist" => self.rename_playlist(&arg_str(args, 0)?),
            "delete_playlist" => self.delete_playlist(),
            "sort_playlist" => self.sort_playlist(&arg_str(args, 0)?),
            "game_running" => json!(self.shell.game_running()),
            "set_transpose" => self.set_transpose(arg_i64(args, 0)?),
            "auto_transpose" => self.auto_transpose(),
            "toggle_mini_player" => {
                self.shell.toggle_mini_player();
                self.emit_state(false);
                self.get_state()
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
            _ => {
                self.command(name, args)?;
                Value::Null
            }
        })
    }

    /// The page calls that only act (no answer).
    fn command(&self, name: &str, args: &[Value]) -> Result<(), String> {
        match name {
            "reveal_file" => self.reveal_file(arg_i64(args, 0)?),
            "play_index" => self.play_index(arg_i64(args, 0)?),
            "play_pause" => self.play_pause(),
            "next_track" => self.next_track(),
            "previous_track" => self.previous_track(),
            "seek" => self.seek(arg_f64(args, 0)?),
            "set_volume" => self.set_volume(arg_i64(args, 0)?),
            "set_audio_mode" => self.set_audio_mode(arg_bool(args, 0)),
            "set_key_method" => self.set_key_method(&arg_str(args, 0)?),
            "set_shuffle" => self.inner.lock().unwrap().shuffle = arg_bool(args, 0),
            "set_repeat" => self.inner.lock().unwrap().repeat = arg_bool(args, 0),
            "set_skin" => self.set_skin(&arg_str(args, 0)?),
            "set_theme" => self.set_theme(&arg_str(args, 0)?),
            "show_main_window" => {
                if self.shell.mini_player_open() {
                    self.shell.toggle_mini_player();
                }
                self.shell.show_main_window();
                self.emit_state(false);
            }
            "close" => self.close(),
            other => return Err(format!("Unknown backend method: {other}")),
        }
        Ok(())
    }
    // --- Queries -------------------------------------------------------------

    /// Everything the page renders from, including every skin's definition.
    pub fn get_state(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        let mut state = self.state_of(&inner, true);
        state["skins"] = self.skins["skins"].clone();
        state
    }

    pub fn get_clock(&self) -> Value {
        clock_of(&self.inner.lock().unwrap())
    }

    /// The playing song's visualizer notes as written, packed little-endian:
    /// u32 count, i32 melodic shift, i32 drum shift, then per note f32 start[],
    /// f32 end[], u16 track[], u8 note[], u8 is_drum[] (js/bridge.js decodes it).
    /// ~10 bytes a note instead of ~36 as JSON - megabytes for dense songs.
    pub fn notes_binary(&self) -> Vec<u8> {
        let inner = self.inner.lock().unwrap();
        let (melodic, drums) = shifts_of(&inner);
        let notes = inner
            .song
            .as_ref()
            .map(|s| s.notes.as_slice())
            .unwrap_or(&[]);
        let mut out = Vec::with_capacity(12 + notes.len() * 10);
        out.extend((notes.len() as u32).to_le_bytes());
        out.extend(melodic.to_le_bytes());
        out.extend(drums.to_le_bytes());
        out.extend(notes.iter().flat_map(|n| (n.start as f32).to_le_bytes()));
        out.extend(notes.iter().flat_map(|n| (n.end as f32).to_le_bytes()));
        out.extend(notes.iter().flat_map(|n| n.track.to_le_bytes()));
        out.extend(notes.iter().map(|n| n.note));
        out.extend(notes.iter().map(|n| n.is_drum as u8));
        out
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
        if !found.is_empty() {
            self.emit_state(true);
        }
        self.get_state()
    }

    fn remove_file(&self, index: i64) -> Value {
        {
            let mut inner = self.inner.lock().unwrap();
            if (0..inner.files.len() as i64).contains(&index) {
                if index == inner.now_playing {
                    self.stop(&mut inner);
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
            self.stop(&mut inner);
            inner.files.clear();
            inner.current = -1;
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

    /// Start an empty playlist and open it.
    fn new_playlist(&self, wanted: &str) -> Value {
        let name = unique_playlist_name(&self.config.playlists, wanted);
        if let Err(e) = write_m3u(&self.playlist_path(&name), &[]) {
            self.status(format!("Couldn't create the playlist.\n{e}"));
            return self.get_state();
        }
        self.open_playlist(&name);
        self.emit_state(true);
        self.get_state()
    }

    /// Rename the open playlist (its file); playback carries on.
    fn rename_playlist(&self, wanted: &str) -> Value {
        let mut inner = self.inner.lock().unwrap();
        let old = inner.playlist.clone();
        let cleaned = clean_playlist_name(wanted);
        // A change of case only is the same file on Windows: no " 2" for that.
        let name = if cleaned.to_lowercase() == old.to_lowercase() {
            cleaned
        } else {
            unique_playlist_name(&self.config.playlists, wanted)
        };
        if name != old {
            match std::fs::rename(self.playlist_path(&old), self.playlist_path(&name)) {
                Ok(()) => inner.playlist = name,
                Err(e) => self.status(format!("Couldn't rename the playlist.\n{e}")),
            }
        }
        drop(inner);
        self.emit_state(false);
        self.get_state()
    }

    /// Delete the open playlist's file and open another (a new empty one if it was the last).
    fn delete_playlist(&self) -> Value {
        let old = self.inner.lock().unwrap().playlist.clone();
        if let Err(e) = std::fs::remove_file(self.playlist_path(&old)) {
            self.status(format!("Couldn't delete the playlist.\n{e}"));
            return self.get_state();
        }
        let next = match list_playlists(&self.config.playlists).first() {
            Some(name) => name.clone(),
            None => {
                let _ = write_m3u(&self.playlist_path(DEFAULT_PLAYLIST), &[]);
                DEFAULT_PLAYLIST.to_string()
            }
        };
        self.open_playlist(&next);
        self.emit_state(true);
        self.get_state()
    }

    /// Reorder the playlist by "title", "artist", "length" (shortest first) or
    /// "fit" (best WWM fit first); unanalyzed songs go last. Saved like a drag.
    fn sort_playlist(&self, by: &str) -> Value {
        {
            let mut inner = self.inner.lock().unwrap();
            let current = inner.files.get(inner.current.max(0) as usize).cloned();
            let playing = inner.files.get(inner.now_playing.max(0) as usize).cloned();
            let key = |inner: &Inner, path: &str| -> (bool, f64, String) {
                let (artist, title) = track_info(path);
                let analysis = inner.analyses.get(path).cloned().flatten();
                let number = match by {
                    "length" => analysis.as_ref().map(|a| a.duration),
                    "fit" => analysis
                        .as_ref()
                        .map(|a| -a.playable_fraction(inner.transpose_of(path))),
                    _ => Some(0.0),
                };
                let text = match by {
                    "artist" => format!("{artist}\n{title}"),
                    _ => format!("{title}\n{artist}"),
                };
                (number.is_none(), number.unwrap_or(0.0), text.to_lowercase())
            };
            let mut keyed: Vec<_> = inner
                .files
                .iter()
                .map(|p| (key(&inner, p), p.clone()))
                .collect();
            keyed.sort_by(|(a, _), (b, _)| {
                a.0.cmp(&b.0)
                    .then(a.1.total_cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
            inner.files = keyed.into_iter().map(|(_, p)| p).collect();
            let find = |inner: &Inner, path: &Option<String>, fallback: i64| {
                path.as_ref()
                    .filter(|_| fallback >= 0)
                    .and_then(|p| inner.files.iter().position(|f| f == p))
                    .map_or(fallback, |i| i as i64)
            };
            inner.current = find(&inner, &current, inner.current);
            inner.now_playing = find(&inner, &playing, inner.now_playing);
            self.save_playlist_file(&inner);
        }
        self.emit_state(true);
        self.get_state()
    }

    fn playlist_path(&self, name: &str) -> PathBuf {
        self.config.playlists.join(format!("{name}.m3u"))
    }

    fn status(&self, message: String) {
        (self.emit)("status", json!({ "message": message }));
    }

    fn open_playlist(&self, name: &str) {
        let files: Vec<String> = read_m3u(&self.config.playlists.join(format!("{name}.m3u")))
            .unwrap_or_default()
            .into_iter()
            .filter(|f| Path::new(f).exists())
            .collect();
        {
            let mut inner = self.inner.lock().unwrap();
            self.stop(&mut inner);
            inner.playlist = name.to_string();
            inner.current = if files.is_empty() { -1 } else { 0 };
            inner.files = files.clone();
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
            self.start(&mut inner, 0.0, false);
        }
    }

    fn play_pause(&self) {
        let mut inner = self.inner.lock().unwrap();
        if inner.playing() {
            inner.engine.as_ref().unwrap().toggle_pause();
            (self.emit)("clock", clock_of(&inner));
            (self.emit)("state", self.state_of(&inner, false));
        } else if !inner.files.is_empty() {
            self.start(&mut inner, 0.0, false);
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
            self.start(&mut inner, 0.0, false);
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
        self.start(&mut inner, 0.0, false);
    }

    /// Jump within the playing song (a live engine command), or start the selected one there.
    fn seek(&self, seconds: f64) {
        let mut inner = self.inner.lock().unwrap();
        if inner.playing() && inner.now_playing == inner.current {
            inner.engine.as_ref().unwrap().seek(seconds.max(0.0));
            (self.emit)("clock", clock_of(&inner));
        } else if !inner.files.is_empty() && inner.current != -1 {
            self.start(&mut inner, seconds.max(0.0), false);
        }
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
            if index == inner.now_playing && inner.playing() {
                inner.engine.as_ref().unwrap().set_transpose(shift as i32);
                self.emit_shifts(&inner);
            }
            file_entry(&inner, &path)
        };
        (self.emit)("details", json!([entry]));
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
        if let Some(synth) = &inner.synth {
            synth.set_volume(inner.volume as u8);
        }
    }

    /// Switch Audio/WWM - the playing song switches over live, at the same spot.
    fn set_audio_mode(&self, is_audio: bool) {
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.is_audio != is_audio {
                inner.is_audio = is_audio;
                self.switch_output(&mut inner);
            }
        }
        self.emit_state(false);
    }

    /// How WWM keys reach the game: "post" (PostMessage to its window) or
    /// "send" (SendInput: real keyboard input to whatever has focus).
    fn set_key_method(&self, name: &str) {
        {
            let mut inner = self.inner.lock().unwrap();
            let method = KeyMethod::from_name(name);
            if inner.key_method != method {
                inner.key_method = method;
                if !inner.is_audio {
                    self.switch_output(&mut inner);
                }
            }
        }
        self.emit_state(false);
    }

    /// Give the playing engine the output for the current mode.
    fn switch_output(&self, inner: &mut Inner) {
        if !inner.playing() || inner.now_playing != inner.current {
            return;
        }
        match self.output(inner) {
            Ok(output) => {
                inner.engine.as_ref().unwrap().set_output(output);
                self.emit_shifts(inner); // drum shifts differ between modes
            }
            Err(message) => {
                self.stop(inner);
                (self.emit)("error", json!({"message": message}));
            }
        }
    }

    fn set_skin(&self, name: &str) {
        self.inner.lock().unwrap().skin = if self.skins["skins"].get(name).is_some() {
            name.into()
        } else {
            self.skins["default"].as_str().unwrap_or("default").into()
        };
        self.emit_state(false);
    }

    fn set_theme(&self, name: &str) {
        self.inner.lock().unwrap().theme = if name == "light" {
            "light".into()
        } else {
            "dark".into()
        };
        self.emit_state(false);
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
            return apply_mute(&inner); // e.g. the previous song's panel
        }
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
            key_method: inner.key_method.name().into(),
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

    /// The state the page renders, without the skins (they never change while
    /// running: get_state sends them once). `with_files` adds the song list,
    /// which events only carry when it changed - not on every play/pause.
    fn state_of(&self, inner: &Inner, with_files: bool) -> Value {
        let playing = inner.playing();
        let mut state = json!({
            "playlists": list_playlists(&self.config.playlists), "playlist": inner.playlist,
            "current": inner.current, "now_playing": inner.now_playing, "playing": playing,
            "paused": playing && inner.engine.as_ref().is_some_and(Engine::paused),
            "duration": inner.song.as_ref().map_or(0.0, |s| s.duration),
            "volume": inner.volume, "is_audio": inner.is_audio, "key_method": inner.key_method.name(),
            "shuffle": inner.shuffle, "repeat": inner.repeat, "skin": inner.skin, "theme": inner.theme,
            "tracks": inner.tracks, "muted": sorted(&inner.muted), "soloed": inner.soloed,
            "wwm_range": [NOTE_MIN, NOTE_MAX], "max_transpose": MAX_TRANSPOSE,
            "mini_open": self.shell.mini_player_open(), "update": inner.update,
        });
        if with_files {
            state["files"] = inner.files.iter().map(|p| file_entry(inner, p)).collect();
        }
        state
    }

    fn emit_state(&self, with_files: bool) {
        let state = self.state_of(&self.inner.lock().unwrap(), with_files);
        (self.emit)("state", state);
    }

    fn emit_shifts(&self, inner: &Inner) {
        let (melodic, drums) = shifts_of(inner);
        (self.emit)("notes_shift", json!({"melodic": melodic, "drums": drums}));
    }

    fn queue_analysis(&self, paths: &[String]) {
        for path in paths {
            let _ = self.analysis_queue.send(path.clone());
        }
    }

    /// Analyze songs not known yet - in parallel - and push their details in one event.
    fn analyze_batch(&self, paths: Vec<String>) {
        let todo: Vec<String> = {
            let inner = self.inner.lock().unwrap();
            let mut seen = HashSet::new();
            paths
                .into_iter()
                .filter(|p| !inner.analyses.contains_key(p) && seen.insert(p.clone()))
                .collect()
        };
        if todo.is_empty() {
            return;
        }
        let threads = std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .min(todo.len());
        let results: Vec<(String, Option<Arc<Analysis>>)> = std::thread::scope(|scope| {
            todo.chunks(todo.len().div_ceil(threads))
                .map(|chunk| {
                    scope.spawn(move || {
                        chunk
                            .iter()
                            .map(|p| (p.clone(), analyze_file(p)))
                            .collect::<Vec<_>>()
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .flat_map(|handle| handle.join().unwrap_or_default())
                .collect()
        });
        let entries: Vec<Value> = {
            let mut inner = self.inner.lock().unwrap();
            for (path, analysis) in results {
                inner.analyses.insert(path, analysis);
            }
            todo.iter().map(|p| file_entry(&inner, p)).collect()
        };
        (self.emit)("details", Value::Array(entries));
    }

    fn analysis(&self, path: &str) -> Option<Arc<Analysis>> {
        if let Some(known) = self.inner.lock().unwrap().analyses.get(path) {
            return known.clone();
        }
        let analysis = analyze_file(path);
        self.inner
            .lock()
            .unwrap()
            .analyses
            .insert(path.to_string(), analysis.clone());
        analysis
    }

    /// Start the selected song at offset (a new engine: songs never share one).
    fn start(&self, inner: &mut Inner, offset: f64, skipping: bool) {
        if !skipping {
            inner.failed.clear();
        }
        inner.engine = None;
        let Some(path) = inner.files.get(inner.current.max(0) as usize).cloned() else {
            return;
        };
        let song = match std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|b| midi::parse(&b))
        {
            Ok(song) if !song.notes.is_empty() => Arc::new(song),
            Ok(_) => {
                return self.skip_unplayable(
                    inner,
                    &path,
                    "This MIDI file has no notes to play.".into(),
                )
            }
            Err(e) => {
                return self.skip_unplayable(
                    inner,
                    &path,
                    format!("Failed to load MIDI file.\n{e}"),
                )
            }
        };
        let output = match self.output(inner) {
            Ok(output) => output,
            Err(message) => {
                self.stop(inner);
                (self.emit)("error", json!({"message": message}));
                return;
            }
        };
        inner.generation += 1;
        let (generation, events) = (inner.generation, self.engine_events.clone());
        inner.engine = Some(Engine::start(
            song.clone(),
            output,
            Options {
                offset,
                transpose: inner.transpose_of(&path),
                paused: false,
                muted: inner.muted.clone(),
            },
            move |event| {
                let _ = events.send((generation, event));
            },
        ));
        inner.now_playing = inner.current;
        inner.tracks = song.track_summaries();
        inner.song = Some(song.clone());
        (self.emit)("duration", json!({"seconds": song.duration}));
        (self.emit)("clock", clock_of(inner));
        let (melodic, drums) = shifts_of(inner);
        // The page fetches the notes themselves (binary) when it gets this.
        (self.emit)("notes", json!({"melodic": melodic, "drums": drums}));
        (self.emit)(
            "tracks",
            json!({"tracks": inner.tracks, "muted": sorted(&inner.muted), "soloed": inner.soloed}),
        );
        (self.emit)("state", self.state_of(inner, false));
    }

    /// Stop playback and forget the song (the page clears its visualizer).
    fn stop(&self, inner: &mut Inner) {
        inner.engine = None;
        inner.now_playing = -1;
        inner.song = None;
        inner.tracks.clear();
        inner.muted.clear();
        inner.soloed = None;
        (self.emit)("clock", clock_of(inner));
    }

    fn output(&self, inner: &mut Inner) -> Result<Output, String> {
        if !inner.is_audio {
            return (self.keys)(&inner.keybindings, inner.key_method).map(Output::Wwm);
        }
        if inner.synth.is_none() {
            (self.emit)("status", json!({"message": "Loading SoundFont..."}));
            let synth = (self.synth_factory)()?;
            synth.set_volume(inner.volume as u8);
            inner.synth = Some(synth);
        }
        Ok(Output::Audio(inner.synth.clone().unwrap()))
    }

    /// Report an unplayable song and move on, stopping once every song in the run failed.
    fn skip_unplayable(&self, inner: &mut Inner, path: &str, message: String) {
        self.stop(inner);
        (self.emit)("error", json!({"message": message}));
        inner.failed.insert(path.to_string());
        inner.analyses.insert(path.to_string(), None); // the list marks it
        (self.emit)("details", json!([file_entry(inner, path)]));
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
                self.start(inner, 0.0, true);
            }
            _ => (self.emit)("state", self.state_of(inner, false)),
        }
    }

    fn on_engine_event(&self, generation: u64, event: EngineEvent) {
        let mut inner = self.inner.lock().unwrap();
        if generation != inner.generation {
            return; // a replaced engine
        }
        let EngineEvent::Ended = event;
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
                self.start(&mut inner, 0.0, false);
            }
            None => {
                inner.engine = None;
                inner.now_playing = -1;
                (self.emit)("clock", clock_of(&inner));
                (self.emit)("state", self.state_of(&inner, false));
            }
        }
    }
}

fn analysis_worker(queue: Receiver<String>, api: std::sync::Weak<Api>) {
    while let Ok(first) = queue.recv() {
        let mut batch = vec![first];
        while batch.len() < ANALYSIS_BATCH {
            match queue.try_recv() {
                Ok(path) => batch.push(path),
                Err(_) => break,
            }
        }
        let Some(api) = api.upgrade() else { break };
        api.analyze_batch(batch);
    }
}

fn analyze_file(path: &str) -> Option<Arc<Analysis>> {
    std::fs::read(path)
        .ok()
        .and_then(|b| midi::parse(&b).ok())
        .map(|s| Arc::new(Analysis::of(&s)))
}

fn file_entry(inner: &Inner, path: &str) -> Value {
    let (artist, title) = track_info(path);
    let shift = inner.transpose_of(path);
    let known = inner.analyses.get(path);
    let analysis = known.cloned().flatten();
    json!({"path": path, "title": title, "artist": artist, "transpose": shift,
           "duration": analysis.as_ref().map(|a| a.duration),
           "tracks": analysis.as_ref().map(|a| a.track_count),
           "in_range": analysis.as_ref().map(|a| a.playable_fraction(shift)),
           // What Auto-fit would reach, so the list can say when it helps.
           "best_range": analysis.as_ref().map(|a| a.playable_fraction(a.best_transpose())),
           // Analyzed and couldn't be read (gone, damaged), or failed to play.
           "unreadable": matches!(known, Some(None))})
}

fn shifts_of(inner: &Inner) -> (i32, i32) {
    let path = inner
        .files
        .get(inner.now_playing.max(0) as usize)
        .filter(|_| inner.now_playing >= 0);
    transpose_shifts(path.map_or(0, |p| inner.transpose_of(p)), inner.is_audio)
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

fn next_random(inner: &mut Inner) -> u64 {
    // xorshift64: shuffle only needs "not predictable to a listener".
    let mut x = inner.random;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    inner.random = x;
    x
}
