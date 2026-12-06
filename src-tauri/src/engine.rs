//! Real-time playback of one song on a dedicated thread.
//!
//! Timing: sleep until ~1.5ms before each event (Rust's sleep uses
//! high-resolution timers on Windows), then spin to the exact instant - no
//! GIL, so background work can't delay notes. Features match
//! utils/playback_engine.py: master volume scaling each channel's own CC7,
//! live per-track mute (note-offs always pass), transpose (drums stay put in
//! Audio mode), seek with instrument state kept, exact pause/resume.

use crate::keys::KeyOutput;
use crate::midi::{Kind, Song, DRUM_CHANNEL};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const SPIN_WINDOW: Duration = Duration::from_micros(1500);
/// Longest single sleep, so pause/stop/volume react within it during long rests.
const MAX_SLEEP: Duration = Duration::from_millis(20);
const DEFAULT_CHANNEL_VOLUME: u8 = 100; // GM default CC7

/// Audio output (rustysynth in the app, a recorder in tests).
pub trait Synth: Send + Sync {
    fn note_on(&self, channel: u8, note: u8, velocity: u8);
    fn note_off(&self, channel: u8, note: u8);
    fn control(&self, channel: u8, control: u8, value: u8);
    fn program(&self, channel: u8, program: u8);
    fn all_notes_off(&self);
}

pub enum Output {
    Audio(Arc<dyn Synth>),
    Wwm(Box<dyn KeyOutput>),
    /// Neither (tests, timing).
    Silent,
}

pub enum EngineEvent {
    /// The song clock now advances (or would, if not paused) from this position.
    ClockStarted(f64),
    /// The song finished on its own.
    Ended,
}

/// The (melodic, drum) semitone shifts a transpose applies: drum notes pick
/// percussion sounds in Audio mode, so they stay; in WWM mode every note is a key.
pub fn transpose_shifts(transpose: i32, is_audio: bool) -> (i32, i32) {
    (transpose, if is_audio { 0 } else { transpose })
}

struct Clock {
    anchor: Instant,
    base: f64,
    paused: bool,
}

impl Clock {
    fn position(&self) -> f64 {
        if self.paused {
            self.base
        } else {
            self.base + self.anchor.elapsed().as_secs_f64()
        }
    }
}

struct Shared {
    clock: Mutex<Clock>,
    stopped: AtomicBool,
    volume: AtomicU8,
    muted: Mutex<HashSet<u16>>,
}

pub struct Engine {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

pub struct Options {
    pub offset: f64,
    pub transpose: i32,
    pub paused: bool,
    pub volume: u8,
    pub muted: HashSet<u16>,
}

impl Engine {
    pub fn start(
        song: Arc<Song>,
        output: Output,
        options: Options,
        on_event: impl Fn(EngineEvent) + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            clock: Mutex::new(Clock {
                anchor: Instant::now(),
                base: options.offset,
                paused: options.paused,
            }),
            stopped: AtomicBool::new(false),
            volume: AtomicU8::new(options.volume.min(127)),
            muted: Mutex::new(options.muted),
        });
        let worker = shared.clone();
        let (offset, transpose) = (options.offset, options.transpose);
        let thread = std::thread::Builder::new()
            .name("playback".into())
            .spawn(move || {
                let ended = run(&song, &output, offset, transpose, &worker, &on_event);
                if let Output::Audio(synth) = &output {
                    synth.all_notes_off();
                }
                if ended {
                    on_event(EngineEvent::Ended);
                }
            })
            .expect("spawn playback thread");
        Self {
            shared,
            thread: Some(thread),
        }
    }

    pub fn position(&self) -> f64 {
        self.shared.clock.lock().unwrap().position()
    }

    pub fn paused(&self) -> bool {
        self.shared.clock.lock().unwrap().paused
    }

    /// Pausing freezes the position at this exact moment; resuming continues from it.
    pub fn toggle_pause(&self) {
        let mut clock = self.shared.clock.lock().unwrap();
        if clock.paused {
            clock.anchor = Instant::now();
        } else {
            clock.base = clock.position();
        }
        clock.paused = !clock.paused;
    }

    pub fn set_volume(&self, volume: u8) {
        self.shared.volume.store(volume.min(127), Ordering::Relaxed);
    }

    pub fn set_muted(&self, muted: HashSet<u16>) {
        *self.shared.muted.lock().unwrap() = muted;
    }

    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }
}

impl Drop for Engine {
    /// Stop and wait for the thread (it notices within MAX_SLEEP).
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

struct Mixer {
    base: [u8; 16],
    sent_volume: Option<u8>,
}

impl Mixer {
    /// Re-send every channel's combined volume when the master slider moved.
    fn apply(&mut self, synth: &dyn Synth, volume: u8) {
        if self.sent_volume == Some(volume) {
            return;
        }
        for channel in 0..16 {
            self.send(synth, channel, volume);
        }
        self.sent_volume = Some(volume);
    }
    fn send(&self, synth: &dyn Synth, channel: u8, volume: u8) {
        synth.control(
            channel,
            7,
            (self.base[channel as usize] as u32 * volume as u32 / 127) as u8,
        );
    }
}

/// Wait until the song clock reaches target; false if stopped meanwhile.
fn wait_until(shared: &Shared, target: f64, output: &Output, mixer: &mut Mixer) -> bool {
    let mut silenced = false;
    loop {
        if shared.stopped.load(Ordering::Relaxed) {
            return false;
        }
        if let Output::Audio(synth) = output {
            mixer.apply(synth.as_ref(), shared.volume.load(Ordering::Relaxed));
        }
        let (position, paused) = {
            let c = shared.clock.lock().unwrap();
            (c.position(), c.paused)
        };
        if paused {
            if let (Output::Audio(synth), false) = (output, silenced) {
                synth.all_notes_off();
            }
            silenced = true;
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        silenced = false;
        let remaining = target - position;
        if remaining <= 0.0 {
            return true;
        }
        let remaining = Duration::from_secs_f64(remaining);
        if remaining > SPIN_WINDOW {
            std::thread::sleep((remaining - SPIN_WINDOW).min(MAX_SLEEP));
        } else {
            std::hint::spin_loop();
        }
    }
}

/// Returns true if the song played to its end.
fn run(
    song: &Song,
    output: &Output,
    offset: f64,
    transpose: i32,
    shared: &Shared,
    on_event: &dyn Fn(EngineEvent),
) -> bool {
    let (melodic, drums) = transpose_shifts(transpose, matches!(output, Output::Audio(_)));
    let shift = |channel: u8, note: u8| {
        (note as i32
            + if channel == DRUM_CHANNEL {
                drums
            } else {
                melodic
            })
        .clamp(0, 127) as u8
    };
    let mut mixer = Mixer {
        base: [DEFAULT_CHANNEL_VOLUME; 16],
        sent_volume: None,
    };
    let messages = &song.messages;
    let mut i = 0;
    // Seek: fast-forward silently, keeping instrument/controller state.
    while i < messages.len() && messages[i].time < offset {
        if let Output::Audio(synth) = output {
            apply_state(synth.as_ref(), messages[i].kind, &mut mixer, shared);
        }
        i += 1;
    }
    {
        let mut clock = shared.clock.lock().unwrap();
        clock.anchor = Instant::now();
        clock.base = offset;
    }
    on_event(EngineEvent::ClockStarted(offset));
    let mut chord: Vec<i32> = Vec::with_capacity(16);
    while i < messages.len() {
        let time = messages[i].time;
        if !wait_until(shared, time, output, &mut mixer) {
            return false;
        }
        chord.clear();
        let muted = shared.muted.lock().unwrap().clone();
        while i < messages.len() && messages[i].time == time {
            let message = messages[i];
            match (message.kind, output) {
                (
                    Kind::NoteOn {
                        channel,
                        note,
                        velocity,
                    },
                    _,
                ) if !muted.contains(&message.track) => {
                    let note = shift(channel, note);
                    match output {
                        Output::Audio(synth) => synth.note_on(channel, note, velocity),
                        _ => chord.push(note as i32),
                    }
                }
                // Note-offs always pass, so a note muted mid-way still ends.
                (Kind::NoteOff { channel, note }, Output::Audio(synth)) => {
                    synth.note_off(channel, shift(channel, note))
                }
                (kind, Output::Audio(synth)) => {
                    apply_state(synth.as_ref(), kind, &mut mixer, shared)
                }
                _ => {}
            }
            i += 1;
        }
        if let (Output::Wwm(keys), false) = (output, chord.is_empty()) {
            keys.play_chord(&chord);
        }
    }
    true
}

fn apply_state(synth: &dyn Synth, kind: Kind, mixer: &mut Mixer, shared: &Shared) {
    match kind {
        // The file's own channel volume is its mix balance: scale it by the
        // master slider instead of letting it override the slider.
        Kind::Control {
            channel,
            control: 7,
            value,
        } => {
            mixer.base[channel as usize] = value;
            mixer.send(synth, channel, shared.volume.load(Ordering::Relaxed));
        }
        Kind::Control {
            channel,
            control,
            value,
        } => synth.control(channel, control, value),
        Kind::Program { channel, program } => synth.program(channel, program),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi::parse;

    #[derive(Default)]
    pub struct Recorder(pub Mutex<Vec<(&'static str, u8, u8, u8)>>);

    impl Synth for Recorder {
        fn note_on(&self, c: u8, n: u8, v: u8) {
            self.0.lock().unwrap().push(("on", c, n, v));
        }
        fn note_off(&self, c: u8, n: u8) {
            self.0.lock().unwrap().push(("off", c, n, 0));
        }
        fn control(&self, c: u8, k: u8, v: u8) {
            self.0.lock().unwrap().push(("cc", c, k, v));
        }
        fn program(&self, c: u8, p: u8) {
            self.0.lock().unwrap().push(("program", c, p, 0));
        }
        fn all_notes_off(&self) {}
    }

    /// One track, 480 ticks/beat; notes 48 ticks (50ms) apart.
    fn song(notes: &[(u8, u8)], cc7: Option<u8>) -> Arc<Song> {
        let mut track = Vec::new();
        if let Some(v) = cc7 {
            track.extend([0x00, 0xB0, 7, v]);
        }
        for &(channel, note) in notes {
            track.extend([
                0x00,
                0x90 | channel,
                note,
                90,
                0x30,
                0x80 | channel,
                note,
                0,
            ]);
        }
        let mut bytes = b"MThd\0\0\0\x06\0\x01\0\x01\x01\xE0MTrk".to_vec();
        bytes.extend((track.len() as u32).to_be_bytes());
        bytes.extend(track);
        Arc::new(parse(&bytes).unwrap())
    }

    fn play(song: Arc<Song>, synth: Arc<Recorder>, options: Options) -> bool {
        let ended = Arc::new(AtomicBool::new(false));
        let flag = ended.clone();
        let engine = Engine::start(song, Output::Audio(synth), options, move |e| {
            if let EngineEvent::Ended = e {
                flag.store(true, Ordering::Relaxed)
            }
        });
        while !engine.is_finished() {
            std::thread::sleep(Duration::from_millis(5));
        }
        ended.load(Ordering::Relaxed)
    }

    fn options() -> Options {
        Options {
            offset: 0.0,
            transpose: 0,
            paused: false,
            volume: 127,
            muted: HashSet::new(),
        }
    }

    fn ons(r: &Recorder) -> Vec<u8> {
        r.0.lock()
            .unwrap()
            .iter()
            .filter(|e| e.0 == "on")
            .map(|e| e.2)
            .collect()
    }

    #[test]
    fn plays_every_note_releases_them_and_ends() {
        let synth = Arc::new(Recorder::default());
        assert!(play(
            song(&[(0, 60), (0, 62)], None),
            synth.clone(),
            options()
        ));
        assert_eq!(ons(&synth), vec![60, 62]);
        assert!(synth.0.lock().unwrap().contains(&("off", 0, 62, 0)));
    }

    #[test]
    fn transpose_moves_notes_but_not_drums_in_audio_mode() {
        let synth = Arc::new(Recorder::default());
        play(
            song(&[(9, 38), (0, 60)], None),
            synth.clone(),
            Options {
                transpose: 5,
                ..options()
            },
        );
        assert_eq!(ons(&synth), vec![38, 65]);
    }

    #[test]
    fn muted_tracks_are_silent_and_seek_skips_earlier_notes() {
        let synth = Arc::new(Recorder::default());
        play(
            song(&[(0, 60)], None),
            synth.clone(),
            Options {
                muted: [0].into(),
                ..options()
            },
        );
        assert!(ons(&synth).is_empty());
        let synth = Arc::new(Recorder::default());
        // Notes at 0, 50 and 100ms: seeking to 40ms skips only the first.
        play(
            song(&[(0, 60), (0, 62), (0, 64)], None),
            synth.clone(),
            Options {
                offset: 0.04,
                ..options()
            },
        );
        assert_eq!(ons(&synth), vec![62, 64]);
    }

    #[test]
    fn master_volume_scales_the_files_channel_volume() {
        let synth = Arc::new(Recorder::default());
        play(
            song(&[(0, 60)], Some(100)),
            synth.clone(),
            Options {
                volume: 63,
                ..options()
            },
        );
        assert!(synth
            .0
            .lock()
            .unwrap()
            .contains(&("cc", 0, 7, (100u32 * 63 / 127) as u8)));
    }

    #[test]
    fn pause_freezes_and_stop_prevents_the_end() {
        let synth = Arc::new(Recorder::default());
        let notes: Vec<(u8, u8)> = (0..40).map(|_| (0u8, 60u8)).collect();
        let engine = Engine::start(
            song(&notes, None),
            Output::Audio(synth.clone()),
            options(),
            |_| {},
        );
        std::thread::sleep(Duration::from_millis(150));
        engine.toggle_pause();
        let at = engine.position();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(engine.position(), at);
        let heard = ons(&synth).len();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(ons(&synth).len(), heard);
        drop(engine); // stops and joins promptly
    }
}
