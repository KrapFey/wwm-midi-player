//! Audio mode: rustysynth (pure-Rust SoundFont synth) rendered into a cpal
//! output stream. The playback thread sends note/CC events into the shared
//! synth; the audio callback renders whatever is sounding.

use crate::engine::Synth;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rustysynth::{SoundFont, Synthesizer, SynthesizerSettings};
use std::sync::{Arc, Mutex};

/// Voices before the oldest are cut: dense songs/layered SoundFonts need many.
const MAX_POLYPHONY: usize = 256;
/// rustysynth's default master volume: headroom so dense chords don't clip.
const MASTER_VOLUME: f32 = 0.5;

pub struct Audio {
    synth: Arc<Mutex<Synthesizer>>,
    _stream: cpal::Stream,
}

// cpal's Stream isn't Send/Sync on every platform; here it is only kept alive
// (never called after play()), and the synth it shares is behind a Mutex.
unsafe impl Send for Audio {}
unsafe impl Sync for Audio {}

impl Audio {
    /// Open the default output device and start rendering the SoundFont.
    pub fn new(soundfont: &Arc<SoundFont>) -> Result<Self, String> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or("No audio output device.")?;
        let config = device.default_output_config().map_err(|e| e.to_string())?;
        let channels = config.channels() as usize;
        let mut settings = SynthesizerSettings::new(config.sample_rate().0 as i32);
        settings.maximum_polyphony = MAX_POLYPHONY;
        let synth = Arc::new(Mutex::new(
            Synthesizer::new(soundfont, &settings).map_err(|e| e.to_string())?,
        ));
        let render = synth.clone();
        let (mut left, mut right) = (Vec::new(), Vec::new());
        let stream = device
            .build_output_stream(
                &config.into(),
                move |out: &mut [f32], _| {
                    let frames = out.len() / channels;
                    left.resize(frames, 0.0);
                    right.resize(frames, 0.0);
                    render.lock().unwrap().render(&mut left, &mut right);
                    for (i, frame) in out.chunks_mut(channels).enumerate() {
                        frame[0] = left[i];
                        if channels > 1 {
                            frame[1] = right[i];
                        }
                    }
                },
                |err| eprintln!("audio stream error: {err}"),
                None,
            )
            .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Self {
            synth,
            _stream: stream,
        })
    }
}

impl Synth for Audio {
    fn note_on(&self, channel: u8, note: u8, velocity: u8) {
        self.synth
            .lock()
            .unwrap()
            .note_on(channel as i32, note as i32, velocity as i32);
    }
    fn note_off(&self, channel: u8, note: u8) {
        self.synth
            .lock()
            .unwrap()
            .note_off(channel as i32, note as i32);
    }
    fn control(&self, channel: u8, control: u8, value: u8) {
        self.synth.lock().unwrap().process_midi_message(
            channel as i32,
            0xB0,
            control as i32,
            value as i32,
        );
    }
    fn program(&self, channel: u8, program: u8) {
        self.synth
            .lock()
            .unwrap()
            .process_midi_message(channel as i32, 0xC0, program as i32, 0);
    }
    fn all_notes_off(&self) {
        self.synth.lock().unwrap().note_off_all(false);
    }
    /// The synth's own master volume: squared, like the CC7 curve the slider
    /// used to drive (0.5 at full is rustysynth's default headroom).
    fn set_volume(&self, volume: u8) {
        let fraction = volume.min(127) as f32 / 127.0;
        self.synth
            .lock()
            .unwrap()
            .set_master_volume(MASTER_VOLUME * fraction * fraction);
    }
}
