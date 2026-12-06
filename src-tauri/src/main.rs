//! WWM MIDI Player (Rust/Tauri): the desktop shell around wwm_player::api::Api.
//! The page is the shared web UI in ../src/web/static.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tauri::{
    AppHandle, DragDropEvent, Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder,
    WindowEvent,
};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use wwm_player::api::{Api, Config, Shell};
use wwm_player::audio::Audio;
use wwm_player::engine::Synth;
use wwm_player::keys::{GameKeys, KeyOutput};

const MINI_SIZE: (f64, f64) = (440.0, 136.0);

/// Where the SoundFont is, and (by default) the user's files: beside the .exe
/// when installed; the repository root (with data in dev-data/) when run with cargo.
fn app_root() -> PathBuf {
    if cfg!(debug_assertions) {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf()
    } else {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_default()
    }
}

struct TauriShell {
    app: AppHandle,
}

impl Shell for TauriShell {
    fn pick_midi_files(&self) -> Vec<String> {
        self.app
            .dialog()
            .file()
            .add_filter("MIDI Files", &["mid", "midi"])
            .blocking_pick_files()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|f| f.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    }
    fn pick_playlist_to_open(&self) -> Option<String> {
        self.app
            .dialog()
            .file()
            .add_filter("Playlists", &["m3u"])
            .blocking_pick_file()
            .and_then(|f| f.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned())
    }
    fn pick_playlist_to_save(&self) -> Option<String> {
        self.app
            .dialog()
            .file()
            .add_filter("Playlists", &["m3u"])
            .set_file_name("playlist.m3u")
            .blocking_save_file()
            .and_then(|f| f.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned())
    }
    fn reveal(&self, path: &str) {
        let _ = std::process::Command::new("explorer")
            .arg(format!("/select,{}", path.replace('/', "\\")))
            .spawn();
    }
    fn toggle_mini_player(&self) {
        if let Some(mini) = self.app.get_webview_window("mini") {
            let _ = mini.destroy();
            return;
        }
        let _ = WebviewWindowBuilder::new(&self.app, "mini", WebviewUrl::App("mini.html".into()))
            .title("WWM MIDI Player - Mini")
            .inner_size(MINI_SIZE.0, MINI_SIZE.1)
            .resizable(false)
            .always_on_top(true)
            .decorations(false)
            .background_color(tauri::window::Color(10, 12, 16, 255))
            .build();
    }
    fn mini_player_open(&self) -> bool {
        self.app.get_webview_window("mini").is_some()
    }
    fn show_main_window(&self) {
        if let Some(main) = self.app.get_webview_window("main") {
            let _ = main.unminimize();
            let _ = main.show();
            let _ = main.set_focus();
        }
    }
    fn open_url(&self, url: &str) {
        let _ = std::process::Command::new("explorer").arg(url).spawn();
    }
    fn run_installer_and_quit(&self, installer: &Path) {
        if std::process::Command::new(installer).spawn().is_ok() {
            self.app.exit(0);
        }
    }
    fn game_running(&self) -> bool {
        wwm_player::keys::game_running()
    }
}

/// The visualizer's notes for the playing song, as raw bytes (an ArrayBuffer
/// in JS; see Api::notes_binary) - no JSON for what can be megabytes.
#[tauri::command]
fn notes(api: State<'_, Arc<Api>>) -> tauri::ipc::Response {
    tauri::ipc::Response::new(api.notes_binary())
}

/// The JS bridge's single entry point: api.<name>(...args) on the page.
#[tauri::command]
async fn call(name: String, args: Vec<Value>, api: State<'_, Arc<Api>>) -> Result<Value, String> {
    // Blocking work (file dialogs, starting playback) off the UI thread.
    let api = api.inner().clone();
    tauri::async_runtime::spawn_blocking(move || api.call(&name, &args))
        .await
        .map_err(|e| e.to_string())?
}

fn main() {
    let root = app_root();
    let soundfont_path = root.join("TOH.sf2");
    // Settings, keybindings and playlists: beside the exe when installed (where
    // the installer migrates the Python app's), dev-data/ in a cargo run;
    // WWM_HOME overrides both (testing).
    let home = std::env::var_os("WWM_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if cfg!(debug_assertions) {
                root.join("dev-data")
            } else {
                root.clone()
            }
        });
    let config = Config {
        settings: home.join("settings.json"),
        keybindings: home.join("keybindings.json"),
        playlists: home.join("playlists"),
        can_self_install: !cfg!(debug_assertions),
    };
    // The 420MB SoundFont loads once, in the background when starting in Audio mode.
    static SOUNDFONT: OnceLock<Result<Arc<rustysynth::SoundFont>, String>> = OnceLock::new();
    let load_soundfont = move || {
        SOUNDFONT
            .get_or_init(|| {
                let file = std::fs::File::open(&soundfont_path)
                    .map_err(|e| format!("SoundFont not found: {e}"))?;
                rustysynth::SoundFont::new(&mut std::io::BufReader::new(file))
                    .map(Arc::new)
                    .map_err(|e| e.to_string())
            })
            .clone()
    };
    if wwm_player::settings::load(&config.settings).is_audio_mode {
        let prefetch = load_soundfont.clone();
        std::thread::spawn(move || {
            let _ = prefetch();
        });
    }

    tauri::Builder::default()
        // One player at a time: a second launch focuses the first (two would
        // both send keys to the game).
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(main) = app.get_webview_window("main") {
                let _ = main.unminimize();
                let _ = main.show();
                let _ = main.set_focus();
            }
        }))
        // Remembers each window's size and position (the mini player's too).
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .invoke_handler(tauri::generate_handler![call, notes])
        .setup(move |app| {
            let handle = app.handle().clone();
            let emitter = handle.clone();
            let api = Api::new(
                Arc::new(move |name: &str, payload: Value| {
                    let _ = emitter.emit("app", (name, payload));
                }),
                Arc::new(TauriShell {
                    app: handle.clone(),
                }),
                config,
                Arc::new(|bindings, method| {
                    GameKeys::new(bindings, method).map(|k| Box::new(k) as Box<dyn KeyOutput>)
                }),
                Arc::new(move || {
                    let soundfont = load_soundfont()?;
                    Audio::new(&soundfont).map(|a| Arc::new(a) as Arc<dyn Synth>)
                }),
            );
            app.manage(api.clone());
            // Global hotkeys, so the player works while the game has focus.
            let hotkeys = api.clone();
            app.global_shortcut().on_shortcuts(
                ["F8", "F9", "F10", "F11"],
                move |_app, shortcut, event| {
                    if event.state != ShortcutState::Pressed {
                        return;
                    }
                    let api = hotkeys.clone();
                    let key = shortcut.into_string();
                    std::thread::spawn(move || {
                        let _ = match key.as_str() {
                            "F8" => {
                                let audio = api.get_state()["is_audio"] == true;
                                api.call("set_audio_mode", &[Value::Bool(!audio)])
                            }
                            "F9" => api.call("previous_track", &[]),
                            "F10" => api.call("play_pause", &[]),
                            _ => api.call("next_track", &[]),
                        }; // each of these pushes the new state to the page itself
                    });
                },
            )?;
            // Update check once per launch, quietly.
            let checker = api.clone();
            std::thread::spawn(move || {
                let _ = checker.call("check_for_update", &[Value::Bool(true)]);
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            let api = window.state::<Arc<Api>>().inner().clone();
            match (window.label(), event) {
                // Files dragged from Explorer: the page shows its "drop to add"
                // overlay from these (native file drop hides drags from the DOM).
                ("main", WindowEvent::DragDrop(DragDropEvent::Enter { .. })) => {
                    let _ = window.emit("app", ("drag", serde_json::json!({"active": true})));
                }
                ("main", WindowEvent::DragDrop(DragDropEvent::Leave)) => {
                    let _ = window.emit("app", ("drag", serde_json::json!({"active": false})));
                }
                ("main", WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. })) => {
                    let _ = window.emit("app", ("drag", serde_json::json!({"active": false})));
                    let paths: Vec<String> = paths
                        .iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                    std::thread::spawn(move || {
                        api.add_paths(&paths);
                    });
                }
                ("main", WindowEvent::CloseRequested { .. }) => {
                    api.close();
                    if let Some(mini) = window.app_handle().get_webview_window("mini") {
                        let _ = mini.destroy();
                    }
                }
                ("mini", WindowEvent::Destroyed) => {
                    let app = window.app_handle().clone();
                    std::thread::spawn(move || {
                        let _ = app.emit("app", ("state", api.get_state()));
                    });
                }
                _ => {}
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building the app")
        .run(|app, event| {
            if let RunEvent::ExitRequested { .. } = event {
                app.state::<Arc<Api>>().close(); // also covers exit for an update
            }
        });
}
