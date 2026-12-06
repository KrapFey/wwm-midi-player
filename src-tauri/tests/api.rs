//! Api scenarios ported from tests/test_web_api.py: the real Api with a fake
//! shell, a recording synth and recording WWM keys.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wwm_player::api::{Api, Config, Shell};
use wwm_player::engine::Synth;
use wwm_player::keys::KeyOutput;
use wwm_player::settings::{self, Settings};

#[derive(Default)]
struct FakeShell {
    picked: Mutex<Vec<String>>,
    open: Mutex<Option<String>>,
    mini: Mutex<bool>,
}

impl Shell for FakeShell {
    fn pick_midi_files(&self) -> Vec<String> {
        self.picked.lock().unwrap().clone()
    }
    fn pick_playlist_to_open(&self) -> Option<String> {
        self.open.lock().unwrap().clone()
    }
    fn pick_playlist_to_save(&self) -> Option<String> {
        None
    }
    fn reveal(&self, _: &str) {}
    fn toggle_mini_player(&self) {
        let mut m = self.mini.lock().unwrap();
        *m = !*m;
    }
    fn mini_player_open(&self) -> bool {
        *self.mini.lock().unwrap()
    }
    fn show_main_window(&self) {}
    fn open_url(&self, _: &str) {}
    fn run_installer_and_quit(&self, _: &Path) {}
    fn game_running(&self) -> bool {
        true
    }
}

#[derive(Default)]
struct FakeSynth(Mutex<Vec<u8>>);
impl Synth for FakeSynth {
    fn note_on(&self, _: u8, note: u8, _: u8) {
        self.0.lock().unwrap().push(note);
    }
    fn note_off(&self, _: u8, _: u8) {}
    fn control(&self, _: u8, _: u8, _: u8) {}
    fn program(&self, _: u8, _: u8) {}
    fn all_notes_off(&self) {}
    fn set_volume(&self, _: u8) {}
}

struct FakeKeys(Arc<Mutex<Vec<Vec<i32>>>>);
impl KeyOutput for FakeKeys {
    fn play_chord(&self, notes: &[i32]) {
        self.0.lock().unwrap().push(notes.to_vec());
    }
}

struct Harness {
    api: Arc<Api>,
    events: Arc<Mutex<Vec<(String, Value)>>>,
    shell: Arc<FakeShell>,
    synth: Arc<FakeSynth>,
    keys: Arc<Mutex<Vec<Vec<i32>>>>,
    dir: tempfile::TempDir,
}

fn harness_with(dir: tempfile::TempDir, audio: bool) -> Harness {
    if audio && !dir.path().join("settings.json").exists() {
        settings::save(
            &Settings {
                is_audio_mode: true,
                ..Default::default()
            },
            &dir.path().join("settings.json"),
        )
        .unwrap();
    }
    let events = Arc::new(Mutex::new(Vec::new()));
    let (shell, synth, keys) = (
        Arc::new(FakeShell::default()),
        Arc::new(FakeSynth::default()),
        Arc::new(Mutex::new(Vec::new())),
    );
    let (e, s, k) = (events.clone(), synth.clone(), keys.clone());
    let api = Api::new(
        Arc::new(move |name: &str, payload: Value| {
            e.lock().unwrap().push((name.to_string(), payload))
        }),
        shell.clone(),
        Config {
            settings: dir.path().join("settings.json"),
            keybindings: dir.path().join("keys.json"),
            playlists: dir.path().join("lib"),
            can_self_install: false,
        },
        Arc::new(move |_, _| Ok(Box::new(FakeKeys(k.clone())) as Box<dyn KeyOutput>)),
        Arc::new(move || Ok(s.clone() as Arc<dyn Synth>)),
    );
    Harness {
        api,
        events,
        shell,
        synth,
        keys,
        dir,
    }
}

fn harness() -> Harness {
    harness_with(tempfile::tempdir().unwrap(), true)
}

impl Harness {
    fn call(&self, name: &str, args: Value) -> Value {
        self.api.call(name, args.as_array().unwrap()).unwrap()
    }
    fn state(&self) -> Value {
        self.call("get_state", json!([]))
    }
    fn names(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|(n, _)| n.clone())
            .collect()
    }
    fn count(&self, name: &str) -> usize {
        self.names().iter().filter(|n| *n == name).count()
    }
    fn heard(&self) -> Vec<u8> {
        self.synth.0.lock().unwrap().clone()
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn add(&self, files: &[String]) -> Value {
        *self.shell.picked.lock().unwrap() = files.to_vec();
        self.call("add_files", json!([]))
    }
}

/// A song: one track per list of notes, each note 48 ticks (50ms) long.
fn song(path: &Path, tracks: &[&[u8]]) -> String {
    let mut bytes = b"MThd\0\0\0\x06\0\x01".to_vec();
    bytes.extend((tracks.len() as u16).to_be_bytes());
    bytes.extend([0x01, 0xE0]);
    for (channel, notes) in tracks.iter().enumerate() {
        let mut track = Vec::new();
        for &n in *notes {
            track.extend([
                0x00,
                0x90 | channel as u8,
                n,
                90,
                0x30,
                0x80 | channel as u8,
                n,
                0,
            ]);
        }
        bytes.extend(b"MTrk");
        bytes.extend((track.len() as u32).to_be_bytes());
        bytes.extend(track);
    }
    std::fs::write(path, bytes).unwrap();
    path.to_string_lossy().into_owned()
}

fn wait(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn plays_to_the_end_auto_advances_then_goes_idle() {
    let h = harness();
    let (a, b) = (
        song(&h.path("a.mid"), &[&[60]]),
        song(&h.path("Artist - Title.mid"), &[&[72]]),
    );
    let state = h.add(&[a, b]);
    assert_eq!(
        (
            state["current"].as_i64(),
            state["files"][1]["title"].as_str(),
            state["files"][1]["artist"].as_str()
        ),
        (Some(0), Some("Title"), Some("Artist"))
    );
    h.call("play_index", json!([0]));
    wait(|| h.heard() == vec![60, 72] && h.state()["now_playing"] == -1);
    assert_eq!(h.state()["current"], 1);
    assert!(["duration", "notes", "tracks", "clock", "state"]
        .iter()
        .all(|e| h.names().contains(&e.to_string())));
}

#[test]
fn restore_keeps_the_same_song_selected_when_earlier_files_are_gone() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (
        song(&dir.path().join("a.mid"), &[&[60]]),
        song(&dir.path().join("b.mid"), &[&[60]]),
    );
    let gone = dir.path().join("gone.mid").to_string_lossy().into_owned();
    settings::save(
        &Settings {
            playlist: vec![gone, a, b.clone()],
            current_index: 2,
            volume: 42,
            skin: "cyberpunk".into(),
            ..Default::default()
        },
        &dir.path().join("settings.json"),
    )
    .unwrap();
    let h = harness_with(dir, false);
    let state = h.state();
    assert_eq!(
        state["files"][state["current"].as_u64().unwrap() as usize]["path"],
        b
    );
    assert_eq!(
        (state["volume"].as_i64(), state["skin"].as_str()),
        (Some(42), Some("cyberpunk"))
    );
}

#[test]
fn mute_solo_survive_seek_and_reset_on_another_song() {
    let h = harness();
    let notes = [60u8; 40];
    let (a, b) = (
        song(&h.path("a.mid"), &[&notes, &notes]),
        song(&h.path("b.mid"), &[&notes]),
    );
    h.add(&[a, b]);
    h.call("play_index", json!([0]));
    assert_eq!(
        h.call("solo_track", json!([1, true])),
        json!({"muted": [0], "soloed": 1})
    );
    assert_eq!(
        h.call("solo_track", json!([7, true])),
        json!({"muted": [0], "soloed": 1})
    );
    assert_eq!(
        h.call("set_track_enabled", json!([0, true])),
        json!({"muted": [], "soloed": null})
    );
    h.call("set_track_enabled", json!([1, false]));
    h.call("seek", json!([0.2]));
    assert_eq!(h.state()["muted"], json!([1]));
    h.call("play_index", json!([1]));
    assert_eq!(h.state()["muted"], json!([]));
}

#[test]
fn unplayable_songs_are_skipped_and_an_all_bad_playlist_stops() {
    let h = harness();
    std::fs::write(h.path("broken.mid"), b"not midi").unwrap();
    let good = song(&h.path("b.mid"), &[&[72]]);
    h.add(&[h.path("broken.mid").to_string_lossy().into(), good]);
    h.call("play_index", json!([0]));
    wait(|| h.heard() == vec![72]);
    assert!(h.names().contains(&"error".to_string()));

    let h = harness();
    song(&h.path("empty.mid"), &[]);
    std::fs::write(h.path("broken.mid"), b"x").unwrap();
    h.add(&[
        h.path("empty.mid").to_string_lossy().into(),
        h.path("broken.mid").to_string_lossy().into(),
    ]);
    h.call("set_repeat", json!([true]));
    h.call("play_index", json!([0]));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(h.count("error"), 2); // each tried once, then it stops
    assert_eq!(h.state()["playing"], false);
}

#[test]
fn previous_wraps_only_with_repeat_and_transpose_is_clamped_and_saved() {
    let h = harness();
    let notes = [60u8; 40];
    let files = [
        song(&h.path("a.mid"), &[&notes]),
        song(&h.path("b.mid"), &[&notes]),
    ];
    h.add(&files);
    h.call("previous_track", json!([]));
    assert_eq!(h.state()["playing"], false);
    h.call("set_repeat", json!([true]));
    h.call("previous_track", json!([]));
    assert_eq!(h.state()["now_playing"], 1);
    assert_eq!(
        h.call("set_transpose", json!([99]))["files"][1]["transpose"],
        24
    );
    h.call("set_transpose", json!([-12]));
    h.call("close", json!([]));
    assert_eq!(
        settings::load(&h.path("settings.json"))
            .transpose
            .get(&files[1]),
        Some(&-12)
    );
}

#[test]
fn auto_transpose_fits_the_song_into_wwm_range() {
    let h = harness();
    h.add(&[song(&h.path("a.mid"), &[&[96, 100]])]);
    let entry = &h.call("auto_transpose", json!([]))["files"][0];
    assert_eq!(
        (entry["transpose"].as_i64(), entry["in_range"].as_f64()),
        (Some(-17), Some(1.0))
    );
}

#[test]
fn keybinding_rules_match_the_python_app() {
    let h = harness();
    assert_eq!(
        h.call("set_keybinding", json!(["low", "1", "!"]))["ok"],
        false
    );
    assert_eq!(
        h.call("set_keybinding", json!(["low", "#1", "Q"]))["ok"],
        false
    );
    let taken = h.call("set_keybinding", json!(["low", "1", "a"]));
    assert!(taken["error"].as_str().unwrap().contains("Med 1"));
    let ok = h.call("set_keybinding", json!(["low", "1", "p"]));
    assert_eq!(
        (
            ok["bindings"]["low"]["1"].as_str(),
            ok["bindings"]["low"]["#1"].as_str()
        ),
        (Some("P"), Some("Shift+P"))
    );
    assert_eq!(
        h.call("reset_keybindings", json!([]))["bindings"]["low"]["1"],
        "Z"
    );
}

#[test]
fn playlist_library_autosaves_imports_and_switches() {
    let h = harness();
    let first = h.state()["playlist"].as_str().unwrap().to_string();
    let (a, b) = (
        song(&h.path("a.mid"), &[&[60]]),
        song(&h.path("b.mid"), &[&[60]]),
    );
    h.add(&[a.clone(), b.clone()]);
    let saved =
        |name: &str| std::fs::read_to_string(h.path("lib").join(format!("{name}.m3u"))).unwrap();
    assert_eq!(saved(&first), format!("{a}\n{b}\n"));
    h.call("remove_file", json!([1]));
    assert_eq!(saved(&first), format!("{a}\n"));
    std::fs::write(h.path("Party Mix.m3u"), format!("{b}\n")).unwrap();
    *h.shell.open.lock().unwrap() = Some(h.path("Party Mix.m3u").to_string_lossy().into());
    assert_eq!(
        h.call("import_playlist", json!([]))["playlist"],
        "Party Mix"
    );
    assert_eq!(
        h.call("import_playlist", json!([]))["playlist"],
        "Party Mix 2"
    );
    let state = h.call("switch_playlist", json!([first]));
    assert_eq!(
        (
            state["playlist"].as_str(),
            state["files"][0]["path"].as_str()
        ),
        (Some(first.as_str()), Some(a.as_str()))
    );
}

#[test]
fn playlists_are_created_renamed_deleted_and_sorted() {
    let h = harness();
    let lib = |name: &str| h.path("lib").join(format!("{name}.m3u"));
    assert_eq!(h.call("new_playlist", json!(["Gigs"]))["playlist"], "Gigs");
    assert_eq!(
        h.call("new_playlist", json!(["gigs"]))["playlist"],
        "gigs 2"
    );
    // Sorting keeps the selected and playing songs on the same files.
    let files = [
        song(&h.path("Zed - Alpha.mid"), &[&[60, 60, 60]]), // longest, fits
        song(&h.path("Abe - Beta.mid"), &[&[100]]),         // out of range
        song(&h.path("Kim - Gamma.mid"), &[&[60, 100]]),    // half fits
    ];
    h.add(&files);
    wait(|| h.state()["files"][2]["duration"].is_number());
    h.call("play_index", json!([2]));
    let order = |state: &Value| -> Vec<String> {
        state["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["title"].as_str().unwrap().to_string())
            .collect()
    };
    let state = h.call("sort_playlist", json!(["artist"]));
    assert_eq!(order(&state), ["Beta", "Gamma", "Alpha"]);
    assert_eq!(state["now_playing"], 1);
    assert_eq!(
        order(&h.call("sort_playlist", json!(["fit"]))),
        ["Alpha", "Gamma", "Beta"]
    );
    assert_eq!(
        order(&h.call("sort_playlist", json!(["length"]))),
        ["Beta", "Gamma", "Alpha"]
    );
    let state = h.call("sort_playlist", json!(["title"]));
    assert_eq!(order(&state), ["Alpha", "Beta", "Gamma"]);
    assert_eq!(state["now_playing"], 2);
    let beta = &state["files"][1];
    assert_eq!(
        (beta["in_range"].as_f64(), beta["best_range"].as_f64()),
        (Some(0.0), Some(1.0))
    );
    assert!(std::fs::read_to_string(lib("gigs 2"))
        .unwrap()
        .starts_with(&files[0]));
    // Rename keeps the songs; a change of case alone isn't a clash.
    assert_eq!(
        h.call("rename_playlist", json!(["Живое"]))["playlist"],
        "Живое"
    );
    assert_eq!(
        h.call("rename_playlist", json!(["ЖИВОЕ"]))["playlist"],
        "ЖИВОЕ"
    );
    assert_eq!(
        h.call("rename_playlist", json!(["Gigs"]))["playlist"],
        "Gigs 2"
    );
    assert!(lib("Gigs 2").exists() && h.state()["files"].as_array().unwrap().len() == 3);
    // Delete opens another; deleting the last leaves an empty default.
    let state = h.call("delete_playlist", json!([]));
    assert!(!lib("Gigs 2").exists() && state["playlist"] != "Gigs 2");
    while h.state()["playlists"].as_array().unwrap().len() > 1 {
        h.call("delete_playlist", json!([]));
    }
    let state = h.call("delete_playlist", json!([]));
    assert_eq!(
        (
            state["playlist"].as_str(),
            state["playlists"].as_array().unwrap().len()
        ),
        (Some("My Playlist"), 1)
    );
}

#[test]
fn unreadable_songs_are_marked_in_the_list() {
    let h = harness();
    std::fs::write(h.path("broken.mid"), b"not midi").unwrap();
    let good = song(&h.path("good.mid"), &[&[60]]);
    h.add(&[h.path("broken.mid").to_string_lossy().into(), good]);
    wait(|| h.state()["files"][1]["duration"].is_number());
    let state = h.state();
    assert_eq!(
        (
            state["files"][0]["unreadable"].as_bool(),
            state["files"][1]["unreadable"].as_bool()
        ),
        (Some(true), Some(false))
    );
    assert_eq!(h.call("game_running", json!([])), true);
}

#[test]
fn notes_are_sent_once_per_song_and_restarts_send_only_shifts() {
    let h = harness();
    h.add(&[song(&h.path("a.mid"), &[&[60u8; 40]])]);
    h.call("play_index", json!([0]));
    h.call("seek", json!([0.5]));
    h.call("set_transpose", json!([3]));
    assert_eq!(h.count("notes"), 1);
    let shifts: Vec<Value> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|(n, _)| n == "notes_shift")
        .map(|(_, p)| p.clone())
        .collect();
    assert_eq!(shifts, vec![json!({"melodic": 3, "drums": 0})]);
    // Binary notes: u32 count, i32 melodic, i32 drums, f32 starts, f32 ends, u16 tracks, u8 notes...
    let bytes = h.api.notes_binary();
    let count = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize;
    assert_eq!(
        (count, i32::from_le_bytes(bytes[4..8].try_into().unwrap())),
        (40, 3)
    );
    assert_eq!(bytes[12 + count * 10], 60); // first note, as written
}

#[test]
fn details_come_in_batches_state_events_stay_small_and_key_method_persists() {
    let h = harness();
    let files: Vec<String> = (0..3)
        .map(|i| song(&h.path(&format!("{i}.mid")), &[&[60]]))
        .collect();
    h.add(&files);
    wait(|| h.count("details") >= 1);
    let details = h
        .events
        .lock()
        .unwrap()
        .iter()
        .find(|(n, _)| n == "details")
        .unwrap()
        .1
        .clone();
    assert_eq!(details.as_array().map(Vec::len), Some(3)); // one event for the whole folder
    h.call("set_skin", json!(["cyberpunk"]));
    let state = h
        .events
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|(n, _)| n == "state")
        .unwrap()
        .1
        .clone();
    assert!(state.get("skins").is_none() && state.get("files").is_none()); // nothing unchanged resent
    assert_eq!(state["skin"], "cyberpunk");
    h.call("set_key_method", json!(["send"]));
    assert_eq!(h.state()["key_method"], "send");
    h.call("close", json!([]));
    assert_eq!(settings::load(&h.path("settings.json")).key_method, "send");
}

#[test]
fn switching_mode_mid_song_switches_the_playing_song() {
    let h = harness();
    let notes: Vec<u8> = (40..80).collect();
    h.add(&[song(&h.path("a.mid"), &[&notes])]);
    h.call("play_index", json!([0]));
    wait(|| h.heard().len() >= 2);
    h.call("set_audio_mode", json!([false]));
    wait(|| h.keys.lock().unwrap().len() >= 2);
    let heard = h.heard().len();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(h.heard().len(), heard); // the synth went quiet: WWM now
    assert_eq!(h.state()["playing"], true);
}

#[test]
fn seek_while_paused_stays_paused_at_the_new_position() {
    let h = harness();
    h.add(&[song(&h.path("a.mid"), &[&[60u8; 60]])]);
    h.call("play_index", json!([0]));
    h.call("play_pause", json!([]));
    let heard = h.heard().len();
    h.call("seek", json!([1.0]));
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(
        h.call("get_clock", json!([])),
        json!({"position": 1.0, "playing": false})
    );
    assert_eq!(h.state()["paused"], true);
    assert_eq!(h.heard().len(), heard);
}
