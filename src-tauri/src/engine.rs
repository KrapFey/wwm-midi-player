//! Real-time playback of one song on a dedicated thread, controlled live.
//!
//! One engine plays a song from start to end; seek, transpose, switching
//! output (Audio/WWM), pause and mute are commands to the running thread -
//! nothing restarts. Waiting: long rests sleep on a condition variable that
//! any command wakes at once (pause/resume/seek are instant); the last
//! FINE_WINDOW before an event uses a high-resolution sleep then a spin to the
//! exact instant (Windows condvar timeouts are only ~15ms accurate). Note-offs
//! always pass, so a note muted mid-way still ends; transpose leaves drums
//! alone in Audio mode (transpose_shifts).

use crate::keys::KeyOutput;
use crate::midi::{Kind, Song, DRUM_CHANNEL};
use std::collections::HashSet;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Below this, wait with a precise sleep + spin instead of the condvar.
const FINE_WINDOW: f64 = 0.02;
/// The final stretch is spun, not slept, for sub-millisecond accuracy.
const SPIN_WINDOW: Duration = Duration::from_micros(1500);

/// Audio output (rustysynth in the app, a recorder in tests).
pub trait Synth: Send + Sync {
    fn note_on(&self, channel: u8, note: u8, velocity: u8);
    fn note_off(&self, channel: u8, note: u8);
    fn control(&self, channel: u8, control: u8, value: u8);
    fn program(&self, channel: u8, program: u8);
    fn all_notes_off(&self);
    /// The master volume slider (0-127); a file's own channel volumes (CC7)
    /// pass through untouched, so its mix balance is kept.
    fn set_volume(&self, volume: u8);
}

pub enum Output {
    Audio(Arc<dyn Synth>),
    Wwm(Box<dyn KeyOutput>),
    /// Neither (tests).
    Silent,
}

pub enum EngineEvent {
    /// The song finished on its own.
    Ended,
}

/// The (melodic, drum) semitone shifts a transpose applies: drum notes pick
/// percussion sounds in Audio mode, so they stay; in WWM mode every note is a key.
pub fn transpose_shifts(transpose: i32, is_audio: bool) -> (i32, i32) {
    (transpose, if is_audio { 0 } else { transpose })
}

struct Control {
    base: f64,
    anchor: Instant,
    paused: bool,
    stopped: bool,
    /// Jumped to this position: find the next event from it again (and restore
    /// instrument state). The target itself, not the clock: the clock has
    /// moved on by a few microseconds and would skip a note exactly there.
    seek: Option<f64>,
    transpose: i32,
    /// The transpose changed: silence notes sounding at the old pitch.
    retune: bool,
    /// A replacement output (Audio <-> WWM) to switch to.
    output: Option<Output>,
    muted: Arc<HashSet<u16>>,
}

impl Control {
    fn position(&self) -> f64 {
        if self.paused {
            self.base
        } else {
            self.base + self.anchor.elapsed().as_secs_f64()
        }
    }
    fn interrupted(&self) -> bool {
        self.stopped || self.paused || self.seek.is_some() || self.retune || self.output.is_some()
    }
}

struct Shared {
    control: Mutex<Control>,
    wake: Condvar,
}

pub struct Options {
    pub offset: f64,
    pub transpose: i32,
    pub paused: bool,
    pub muted: HashSet<u16>,
}

pub struct Engine {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn start(
        song: Arc<Song>,
        output: Output,
        options: Options,
        on_event: impl Fn(EngineEvent) + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            control: Mutex::new(Control {
                base: options.offset,
                anchor: Instant::now(),
                paused: options.paused,
                stopped: false,
                seek: Some(options.offset), // starting = seeking to the offset
                transpose: options.transpose,
                retune: false,
                output: None,
                muted: Arc::new(options.muted),
            }),
            wake: Condvar::new(),
        });
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("playback".into())
            .spawn(move || {
                let mut output = output;
                let ended = run(&song, &mut output, &worker);
                silence(&output);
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

    fn command(&self, change: impl FnOnce(&mut Control)) {
        change(&mut self.shared.control.lock().unwrap());
        self.shared.wake.notify_all();
    }

    pub fn position(&self) -> f64 {
        self.shared.control.lock().unwrap().position()
    }

    pub fn paused(&self) -> bool {
        self.shared.control.lock().unwrap().paused
    }

    /// Pausing freezes the position at this exact moment; resuming continues from it.
    pub fn toggle_pause(&self) {
        self.command(|c| {
            if c.paused {
                c.anchor = Instant::now();
            } else {
                c.base = c.position();
            }
            c.paused = !c.paused;
        });
    }

    /// Jump to `position` seconds (keeps a pause).
    pub fn seek(&self, position: f64) {
        self.command(|c| {
            c.base = position.max(0.0);
            c.anchor = Instant::now();
            c.seek = Some(c.base);
        });
    }

    pub fn set_transpose(&self, transpose: i32) {
        self.command(|c| {
            if c.transpose != transpose {
                c.transpose = transpose;
                c.retune = true;
            }
        });
    }

    /// Switch Audio <-> WWM at the current position.
    pub fn set_output(&self, output: Output) {
        self.command(|c| c.output = Some(output));
    }

    pub fn set_muted(&self, muted: HashSet<u16>) {
        self.command(|c| c.muted = Arc::new(muted));
    }

    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }
}

impl Drop for Engine {
    /// Stop and wait for the thread (it wakes at once).
    fn drop(&mut self) {
        self.command(|c| c.stopped = true);
        if let Some(thread) = self.thread.take() {
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

fn silence(output: &Output) {
    if let Output::Audio(synth) = output {
        synth.all_notes_off();
    }
}

/// Instrument/controller state up to the current point, for a fresh output or after a seek.
fn restore_state(output: &Output, song: &Song, until: usize) {
    if let Output::Audio(synth) = output {
        for message in &song.messages[..until] {
            match message.kind {
                Kind::Control {
                    channel,
                    control,
                    value,
                } => synth.control(channel, control, value),
                Kind::Program { channel, program } => synth.program(channel, program),
                _ => {}
            }
        }
    }
}

/// Returns true if the song played to its end.
fn run(song: &Song, output: &mut Output, shared: &Shared) -> bool {
    let messages = &song.messages;
    let mut next = 0;
    let mut silenced = false;
    let mut chord: Vec<i32> = Vec::with_capacity(16);
    loop {
        let mut c: MutexGuard<Control> = shared.control.lock().unwrap();
        if c.stopped {
            return false;
        }
        if let Some(replacement) = c.output.take() {
            silence(output);
            *output = replacement;
            restore_state(output, song, next); // the new output needs the instrument state
        }
        if c.retune {
            c.retune = false;
            silence(output); // notes at the old pitch would never get their note-off
        }
        if let Some(target) = c.seek.take() {
            silence(output);
            next = messages.partition_point(|m| m.time < target);
            restore_state(output, song, next);
        }
        if c.paused {
            if !silenced {
                silence(output);
                silenced = true;
            }
            drop(shared.wake.wait(c).unwrap());
            continue;
        }
        silenced = false;
        let Some(event) = messages.get(next) else {
            return true;
        };
        let remaining = event.time - c.position();
        if remaining > FINE_WINDOW {
            // Long rest: sleep until shortly before, waking at once for any command.
            let wait = Duration::from_secs_f64(remaining - FINE_WINDOW);
            drop(shared.wake.wait_timeout(c, wait).unwrap());
            continue;
        }
        // Final stretch: precise sleep, then spin (outside the lock).
        let deadline = c.anchor + Duration::from_secs_f64((event.time - c.base).max(0.0));
        drop(c);
        if let Some(sleep) = deadline
            .checked_duration_since(Instant::now())
            .and_then(|d| d.checked_sub(SPIN_WINDOW))
        {
            std::thread::sleep(sleep);
        }
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
        let c = shared.control.lock().unwrap();
        if c.interrupted() {
            continue; // a command arrived meanwhile: handle it first
        }
        let (melodic, drums) = transpose_shifts(c.transpose, matches!(output, Output::Audio(_)));
        let muted = c.muted.clone();
        drop(c);
        let shift = |channel: u8, note: u8| {
            (note as i32
                + if channel == DRUM_CHANNEL {
                    drums
                } else {
                    melodic
                })
            .clamp(0, 127) as u8
        };
        chord.clear();
        let time = event.time;
        while let Some(message) = messages.get(next).filter(|m| m.time == time) {
            match (message.kind, &*output) {
                (
                    Kind::NoteOn {
                        channel,
                        note,
                        velocity,
                    },
                    Output::Audio(synth),
                ) => {
                    if !muted.contains(&message.track) {
                        synth.note_on(channel, shift(channel, note), velocity);
                    }
                }
                (Kind::NoteOn { channel, note, .. }, _) => {
                    if !muted.contains(&message.track) {
                        chord.push(shift(channel, note) as i32);
                    }
                }
                (Kind::NoteOff { channel, note }, Output::Audio(synth)) => {
                    synth.note_off(channel, shift(channel, note))
                }
                (
                    Kind::Control {
                        channel,
                        control,
                        value,
                    },
                    Output::Audio(synth),
                ) => synth.control(channel, control, value),
                (Kind::Program { channel, program }, Output::Audio(synth)) => {
                    synth.program(channel, program)
                }
                _ => {}
            }
            next += 1;
        }
        if let (Output::Wwm(keys), false) = (&*output, chord.is_empty()) {
            keys.play_chord(&chord);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi::parse;
    use std::sync::atomic::{AtomicBool, Ordering};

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
        fn set_volume(&self, _: u8) {}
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
            let EngineEvent::Ended = e;
            flag.store(true, Ordering::Relaxed)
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
    fn muted_tracks_are_silent_and_a_start_offset_skips_earlier_notes() {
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
        // Notes at 0, 50 and 100ms: starting at 40ms skips only the first.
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
    fn the_files_channel_volume_passes_through() {
        let synth = Arc::new(Recorder::default());
        play(song(&[(0, 60)], Some(100)), synth.clone(), options());
        assert!(synth.0.lock().unwrap().contains(&("cc", 0, 7, 100)));
    }

    #[test]
    fn live_seek_transpose_and_output_switch_without_restarting() {
        let synth = Arc::new(Recorder::default());
        let notes: Vec<(u8, u8)> = (0..60).map(|i| (0u8, 40 + i as u8)).collect();
        let engine = Engine::start(
            song(&notes, None),
            Output::Audio(synth.clone()),
            options(),
            |_| {},
        );
        std::thread::sleep(Duration::from_millis(120));
        engine.seek(2.0); // note 40 + 40 = 80 starts at 2.0s
        std::thread::sleep(Duration::from_millis(30));
        assert!((engine.position() - 2.03).abs() < 0.02);
        assert_eq!(*ons(&synth).last().unwrap(), 80);
        engine.set_transpose(-12);
        std::thread::sleep(Duration::from_millis(60));
        assert!(*ons(&synth).last().unwrap() < 80); // now an octave down
        engine.set_output(Output::Silent);
        std::thread::sleep(Duration::from_millis(20));
        let heard = ons(&synth).len();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(ons(&synth).len(), heard); // the synth went quiet
        assert!(!engine.is_finished());
    }

    #[test]
    fn pause_is_exact_and_resume_and_stop_are_instant() {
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
        let stopping = Instant::now();
        drop(engine);
        assert!(stopping.elapsed() < Duration::from_millis(10)); // woken, not polled
    }
}
