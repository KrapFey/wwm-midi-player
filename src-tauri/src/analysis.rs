//! Per-song analysis for the playlist: length, sounding tracks, WWM playability.
//! Port of utils/song_analysis.py, working from a pitch histogram.

use crate::midi::{Kind, Song};

/// WWM's Konghou covers MIDI notes NOTE_MIN..=NOTE_MAX (three octaves).
pub const NOTE_MIN: i32 = 48;
pub const NOTE_MAX: i32 = 83;
pub const MAX_TRANSPOSE: i32 = 24;

#[derive(Clone, Debug)]
pub struct Analysis {
    pub duration: f64,
    /// Tracks that sound at least one note.
    pub track_count: usize,
    /// How many note-ons each MIDI note number has.
    pub histogram: [u32; 128],
}

impl Analysis {
    pub fn of(song: &Song) -> Self {
        let mut histogram = [0u32; 128];
        let mut sounding = std::collections::HashSet::new();
        for message in &song.messages {
            if let Kind::NoteOn { note, .. } = message.kind {
                histogram[note as usize] += 1;
                sounding.insert(message.track);
            }
        }
        Self {
            duration: song.duration,
            track_count: sounding.len(),
            histogram,
        }
    }

    /// Fraction of notes inside WWM's range after transposing (1.0 for no notes).
    pub fn playable_fraction(&self, transpose: i32) -> f64 {
        let total: u32 = self.histogram.iter().sum();
        if total == 0 {
            return 1.0;
        }
        inside(&self.histogram, transpose) as f64 / total as f64
    }

    /// The shift in -24..=24 keeping the most notes in range; ties prefer the
    /// smallest shift, then shifting up (as utils/song_analysis.best_transpose).
    pub fn best_transpose(&self) -> i32 {
        (-MAX_TRANSPOSE..=MAX_TRANSPOSE)
            .max_by_key(|&shift| (inside(&self.histogram, shift), -shift.abs(), shift))
            .unwrap_or(0)
    }
}

pub fn transposed(note: i32, shift: i32) -> i32 {
    (note + shift).clamp(0, 127)
}

fn inside(histogram: &[u32; 128], shift: i32) -> u32 {
    histogram
        .iter()
        .enumerate()
        .filter(|&(note, _)| (NOTE_MIN..=NOTE_MAX).contains(&transposed(note as i32, shift)))
        .map(|(_, &count)| count)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analysis(notes: &[i32]) -> Analysis {
        let mut histogram = [0u32; 128];
        for &n in notes {
            histogram[n as usize] += 1;
        }
        Analysis {
            duration: 0.0,
            track_count: 1,
            histogram,
        }
    }

    #[test]
    fn playable_fraction_matches_the_python_app() {
        assert_eq!(analysis(&[48, 83, 47, 84]).playable_fraction(0), 0.5);
        assert_eq!(analysis(&[]).playable_fraction(0), 1.0);
        assert_eq!(analysis(&[60, 100]).playable_fraction(0), 0.5);
    }

    #[test]
    fn best_transpose_matches_the_python_app() {
        assert_eq!(analysis(&[60, 64, 67]).best_transpose(), 0);
        assert_eq!(analysis(&[90, 95, 100]).best_transpose(), -17);
        assert_eq!(analysis(&[47]).best_transpose(), 1);
        assert_eq!(analysis(&[96, 100]).best_transpose(), -17);
    }

    #[test]
    fn transposed_clamps_to_midi_range() {
        assert_eq!(transposed(60, 5), 65);
        assert_eq!(transposed(125, 10), 127);
        assert_eq!(transposed(3, -10), 0);
    }
}
