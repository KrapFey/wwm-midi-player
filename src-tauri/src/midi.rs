//! MIDI file -> precomputed song: visualizer notes + a time-sorted playback stream.
//!
//! Same model as the Python app (utils/midi_timing.py, note_events.py,
//! playback_stream.py): one tempo map gathered from every track, each track
//! walked on its own with an incremental tick->seconds clock, messages tagged
//! with their track so playback can mute per track. Improvements over it:
//! timecode (SMPTE) files are supported, and a pitch struck again while still
//! held shows as two notes (the Python visualizer drops the first).

use crate::smf::{self, Event, Timing};

pub const DRUM_CHANNEL: u8 = 9;
const DEFAULT_TEMPO_US: u32 = 500_000; // 120 BPM

#[derive(Clone, Debug, serde::Serialize)]
pub struct Note {
    pub start: f64,
    pub end: f64,
    pub note: u8,
    pub track: u16,
    pub is_drum: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    NoteOn { channel: u8, note: u8, velocity: u8 },
    NoteOff { channel: u8, note: u8 },
    Control { channel: u8, control: u8, value: u8 },
    Program { channel: u8, program: u8 },
}

#[derive(Clone, Copy, Debug)]
pub struct Message {
    pub time: f64,
    pub track: u16,
    pub kind: Kind,
}

/// A track that plays notes, for the mute/solo panel.
#[derive(Clone, Debug, serde::Serialize)]
pub struct TrackSummary {
    pub index: u16,
    pub name: String,
    /// Plays at least one drum-channel note (swatch color).
    pub is_drum: bool,
}

#[derive(Debug)]
pub struct Song {
    /// Seconds until the last note event (not the padded end of a track).
    pub duration: f64,
    pub notes: Vec<Note>,
    pub messages: Vec<Message>,
    pub track_names: Vec<String>,
    pub tempo_changes: usize,
}

impl Song {
    /// One entry per track that has notes, in track order (meta-only tracks skipped).
    pub fn track_summaries(&self) -> Vec<TrackSummary> {
        let mut used = std::collections::BTreeMap::<u16, bool>::new();
        for note in &self.notes {
            *used.entry(note.track).or_default() |= note.is_drum;
        }
        used.into_iter()
            .map(|(index, is_drum)| TrackSummary {
                index,
                name: self.track_names[index as usize].clone(),
                is_drum,
            })
            .collect()
    }
}

/// Converts one track's non-decreasing absolute ticks to seconds.
struct TickClock<'a> {
    tempo_map: &'a [(u64, u32)],
    ticks_per_beat: f64,
    index: usize,
    elapsed: f64,
    prev_tick: u64,
    prev_tempo: u32,
}

impl<'a> TickClock<'a> {
    fn new(tempo_map: &'a [(u64, u32)], ticks_per_beat: f64) -> Self {
        Self {
            tempo_map,
            ticks_per_beat,
            index: 0,
            elapsed: 0.0,
            prev_tick: 0,
            prev_tempo: tempo_map[0].1,
        }
    }

    fn seconds(&self, ticks: u64, tempo: u32) -> f64 {
        ticks as f64 * tempo as f64 / 1_000_000.0 / self.ticks_per_beat
    }

    fn at(&mut self, abs: u64) -> f64 {
        while self.index + 1 < self.tempo_map.len() && self.tempo_map[self.index + 1].0 <= abs {
            let (tick, tempo) = self.tempo_map[self.index + 1];
            self.elapsed += self.seconds(tick - self.prev_tick, self.prev_tempo);
            self.prev_tick = tick;
            self.prev_tempo = tempo;
            self.index += 1;
        }
        self.elapsed + self.seconds(abs - self.prev_tick, self.prev_tempo)
    }
}

pub fn parse(bytes: &[u8]) -> Result<Song, String> {
    let file = smf::parse(bytes)?;
    // Timecode files tick at a fixed rate: model it as a constant tempo of
    // 1 beat per second with ticks_per_beat = ticks per second.
    let (ticks_per_beat, timecode) = match file.timing {
        Timing::Metrical(tpb) => (tpb as f64, false),
        Timing::Timecode(ticks_per_second) => (ticks_per_second, true),
    };

    let mut tempo_map: Vec<(u64, u32)> = vec![(
        0,
        if timecode {
            1_000_000
        } else {
            DEFAULT_TEMPO_US
        },
    )];
    if !timecode {
        for track in &file.tracks {
            let mut abs = 0u64;
            for event in track {
                abs += event.delta as u64;
                if let Event::Tempo(tempo) = event.event {
                    tempo_map.push((abs, tempo));
                }
            }
        }
    }
    // Stable sort, then keep the last tempo at each tick (as mido/the Python app do).
    tempo_map.sort_by_key(|&(tick, _)| tick);
    tempo_map.dedup_by(|later, earlier| {
        if later.0 == earlier.0 {
            *earlier = *later;
            true
        } else {
            false
        }
    });

    let mut notes = Vec::new();
    let mut messages = Vec::new();
    let mut track_names = Vec::with_capacity(file.tracks.len());
    let mut last_note_time = 0.0f64;
    for (index, track) in file.tracks.iter().enumerate() {
        let track_index = index as u16;
        let mut clock = TickClock::new(&tempo_map, ticks_per_beat);
        let mut abs = 0u64;
        let mut name = String::new();
        // Open notes per (channel, note): start times, so a re-struck pitch
        // still held closes oldest-first instead of being dropped.
        let mut open: std::collections::HashMap<(u8, u8), std::collections::VecDeque<f64>> =
            Default::default();
        for event in track {
            abs += event.delta as u64;
            if let (Some(raw), true) = (event.name, name.is_empty()) {
                name = String::from_utf8_lossy(raw).trim().to_string();
            }
            let kind = match event.event {
                Event::NoteOn {
                    channel,
                    note,
                    velocity,
                } => Kind::NoteOn {
                    channel,
                    note,
                    velocity,
                },
                Event::NoteOff { channel, note } => Kind::NoteOff { channel, note },
                Event::Control {
                    channel,
                    control,
                    value,
                } => Kind::Control {
                    channel,
                    control,
                    value,
                },
                Event::Program { channel, program } => Kind::Program { channel, program },
                Event::Tempo(_) | Event::Other => continue,
            };
            let time = clock.at(abs);
            match kind {
                Kind::NoteOn { channel, note, .. } => {
                    open.entry((channel, note)).or_default().push_back(time);
                    last_note_time = last_note_time.max(time);
                }
                Kind::NoteOff { channel, note } => {
                    if let Some(start) = open.get_mut(&(channel, note)).and_then(|s| s.pop_front())
                    {
                        notes.push(Note {
                            start,
                            end: time,
                            note,
                            track: track_index,
                            is_drum: channel == DRUM_CHANNEL,
                        });
                    }
                    last_note_time = last_note_time.max(time);
                }
                _ => {}
            }
            messages.push(Message {
                time,
                track: track_index,
                kind,
            });
        }
        for ((channel, note), starts) in open {
            for start in starts {
                notes.push(Note {
                    start,
                    end: start,
                    note,
                    track: track_index,
                    is_drum: channel == DRUM_CHANNEL,
                });
            }
        }
        track_names.push(if name.is_empty() {
            format!("Track {}", index + 1)
        } else {
            name
        });
    }
    // Stable: same-instant messages keep track order, then in-track order.
    messages.sort_by(|a, b| a.time.total_cmp(&b.time));
    notes.sort_by(|a, b| a.start.total_cmp(&b.start));
    Ok(Song {
        duration: last_note_time,
        notes,
        messages,
        track_names,
        tempo_changes: tempo_map.len() - 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-track file from raw track bytes (480 ticks per beat).
    fn file(track: &[u8]) -> Vec<u8> {
        let mut bytes = b"MThd\0\0\0\x06\0\x01\0\x01\x01\xE0MTrk".to_vec();
        bytes.extend((track.len() as u32).to_be_bytes());
        bytes.extend(track);
        bytes
    }

    #[test]
    fn running_status_continues_after_a_meta_event() {
        // note on 60, lyric meta, then running-status note on 62 and offs.
        let song = parse(&file(&[
            0x00, 0x90, 60, 90, 0x00, 0xFF, 0x05, 0x01, b'x', 0x00, 62,
            90, // running status after the meta
            0x83, 0x60, 60, 0, // 480 ticks later: vel-0 offs
            0x00, 62, 0, 0x00, 0xFF, 0x2F, 0x00,
        ]))
        .unwrap();
        assert_eq!(song.notes.len(), 2);
        assert!((song.duration - 0.5).abs() < 1e-9);
    }

    #[test]
    fn a_pitch_struck_again_while_held_is_two_notes() {
        let song = parse(&file(&[
            0x00, 0x90, 60, 90, 0x60, 0x90, 60, 90, // again, 96 ticks later, before any off
            0x60, 0x80, 60, 0, 0x60, 0x80, 60, 0,
        ]))
        .unwrap();
        assert_eq!(song.notes.len(), 2);
        assert_eq!(song.notes[0].start, 0.0);
    }

    #[test]
    fn tempo_changes_apply_from_their_tick() {
        let song = parse(&file(&[
            0x00, 0xFF, 0x51, 0x03, 0x07, 0xA1, 0x20, // 500000 us/beat
            0x83, 0x60, 0xFF, 0x51, 0x03, 0x03, 0xD0, 0x90, // at 480: 250000
            0x00, 0x90, 60, 90, 0x83, 0x60, 0x80, 60, 0, // 480 ticks at 240 BPM
        ]))
        .unwrap();
        assert!((song.notes[0].start - 0.5).abs() < 1e-9);
        assert!((song.notes[0].end - 0.75).abs() < 1e-9);
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        assert!(parse(b"not midi").is_err());
        assert!(parse(&file(&[0x00, 0x90])).is_ok()); // truncated track: just ends
    }
}
