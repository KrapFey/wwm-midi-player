//! A small, lenient Standard MIDI File reader.
//!
//! Why not midly: real-world files often rely on running status continuing
//! after meta/sysex events. The SMF spec says those cancel it, so strict
//! readers (midly) stop the track there and silently lose the rest - 8 of a
//! 470-song test library lost up to 90% of their notes. Players (and mido)
//! keep running status across them; so does this reader. A truncated or
//! malformed track ends at the bad byte instead of failing the whole file.

pub enum Timing {
    /// Ticks per quarter note.
    Metrical(u16),
    /// Frames per second x ticks per frame.
    Timecode(f64),
}

#[derive(Clone, Copy, Debug)]
pub enum Event {
    NoteOn { channel: u8, note: u8, velocity: u8 },
    NoteOff { channel: u8, note: u8 },
    Control { channel: u8, control: u8, value: u8 },
    Program { channel: u8, program: u8 },
    Tempo(u32),
    Other,
}

pub struct TrackEvent<'a> {
    pub delta: u32,
    pub event: Event,
    /// Track name text, for the first-name lookup.
    pub name: Option<&'a [u8]>,
}

pub struct File<'a> {
    pub timing: Timing,
    pub tracks: Vec<Vec<TrackEvent<'a>>>,
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn byte(&mut self) -> Option<u8> {
        let b = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let slice = self.data.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(slice)
    }
    fn vlq(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..4 {
            let b = self.byte()?;
            value = (value << 7) | (b & 0x7F) as u32;
            if b & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }
    fn u32_be(&mut self) -> Option<u32> {
        self.take(4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
}

pub fn parse(data: &[u8]) -> Result<File<'_>, String> {
    let mut c = Cursor { data, pos: 0 };
    // RIFF-wrapped MIDI (.rmi): skip to the embedded MThd.
    if data.starts_with(b"RIFF") {
        c.pos = data
            .windows(4)
            .position(|w| w == b"MThd")
            .ok_or("No MIDI data in RIFF file.")?;
    }
    if c.take(4) != Some(b"MThd") {
        return Err("Not a MIDI file (no MThd header).".into());
    }
    let header_len = c.u32_be().ok_or("Truncated header.")? as usize;
    let header = c
        .take(header_len)
        .filter(|h| h.len() >= 6)
        .ok_or("Truncated header.")?;
    let track_count = u16::from_be_bytes([header[2], header[3]]) as usize;
    let division = u16::from_be_bytes([header[4], header[5]]);
    let timing = if division & 0x8000 == 0 {
        Timing::Metrical(division.max(1))
    } else {
        let fps = match -((division >> 8) as u8 as i8) {
            29 => 29.97,
            f => f as f64,
        };
        Timing::Timecode(fps * (division & 0xFF).max(1) as f64)
    };
    let mut tracks = Vec::with_capacity(track_count);
    while tracks.len() < track_count {
        let Some(tag) = c.take(4) else { break };
        let Some(len) = c.u32_be() else { break };
        // Clamp a chunk claiming more bytes than the file has (common truncation).
        let len = (len as usize).min(data.len() - c.pos);
        let body = c.take(len).unwrap();
        if tag == b"MTrk" {
            tracks.push(read_track(body));
        }
    }
    Ok(File { timing, tracks })
}

fn read_track(body: &[u8]) -> Vec<TrackEvent<'_>> {
    let mut c = Cursor { data: body, pos: 0 };
    let mut events = Vec::with_capacity(body.len() / 3);
    let mut running: Option<u8> = None;
    while let Some(delta) = c.vlq() {
        let Some(first) = c.byte() else { break };
        let event = match first {
            0xFF => {
                let Some(kind) = c.byte() else { break };
                let Some(len) = c.vlq() else { break };
                let Some(payload) = c.take(len as usize) else {
                    break;
                };
                match kind {
                    0x2F => break, // end of track
                    0x51 if payload.len() == 3 => TrackEvent {
                        delta,
                        name: None,
                        event: Event::Tempo(
                            u32::from_be_bytes([0, payload[0], payload[1], payload[2]]).max(1),
                        ),
                    },
                    0x03 => TrackEvent {
                        delta,
                        event: Event::Other,
                        name: Some(payload),
                    },
                    _ => TrackEvent {
                        delta,
                        event: Event::Other,
                        name: None,
                    },
                }
            }
            0xF0 | 0xF7 => {
                let Some(len) = c.vlq() else { break };
                if c.take(len as usize).is_none() {
                    break;
                }
                TrackEvent {
                    delta,
                    event: Event::Other,
                    name: None,
                }
            }
            // Realtime/system-common bytes have no place in a file: treat as corruption.
            0xF1..=0xFE => break,
            _ => {
                // A data byte here means running status: reuse the last status.
                let (status, data1) = if first & 0x80 != 0 {
                    running = Some(first);
                    let Some(d) = c.byte() else { break };
                    (first, d)
                } else {
                    let Some(status) = running else { break };
                    (status, first)
                };
                let channel = status & 0x0F;
                let two_bytes = matches!(status & 0xF0, 0x80 | 0x90 | 0xA0 | 0xB0 | 0xE0);
                let data2 = if two_bytes {
                    let Some(d) = c.byte() else { break };
                    d
                } else {
                    0
                };
                let (d1, d2) = (data1 & 0x7F, data2 & 0x7F);
                let event = match status & 0xF0 {
                    0x90 if d2 > 0 => Event::NoteOn {
                        channel,
                        note: d1,
                        velocity: d2,
                    },
                    0x80 | 0x90 => Event::NoteOff { channel, note: d1 },
                    0xB0 => Event::Control {
                        channel,
                        control: d1,
                        value: d2,
                    },
                    0xC0 => Event::Program {
                        channel,
                        program: d1,
                    },
                    _ => Event::Other,
                };
                TrackEvent {
                    delta,
                    event,
                    name: None,
                }
            }
        };
        events.push(event);
    }
    events
}
