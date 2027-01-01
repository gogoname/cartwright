//! Songs: eight voices, each a list of notes and commands. Notes take all their
//! settings when they begin, so this writes down what each one began with.

use std::collections::HashMap;
use std::ops::Range;

use cartwright_core::{LoopRange, Param, Point, RawEvent, TempoPoint};

use super::{FIRST_PITCH, SONG, VOICES};
use crate::snes::upload::Memory;

pub(super) const TICKS_PER_QUARTER: u16 = 32;
/// Songs set the chip's 8 kHz timer to this, which makes 80 updates a second.
const TIMER: f64 = 100.0;
pub(super) const FRAME_RATE: f64 = 8000.0 / TIMER;
/// The highest note there is a pitch for. The lowest is 1.
pub(super) const HIGHEST: u8 = 61;

/// Commands come before notes, which have the highest bit set.
const FIRST_NOTE: u8 = 0x80;
const REST: u8 = 0x80;
const COMMANDS: usize = 0x31;
/// How many bytes follow each command.
const ARGUMENTS: [u8; COMMANDS] = [
    0, 1, 2, 2, 3, 0, 1, 0, 5, 5, 0, 1, 1, 3, 0, 4, 2, 2, 1, 1, 1, 3, 0, 0, 8, 1, 0, 0, 4, 4, 4, 4, 4, 0, 0,
    0, 0, 0, 4, 4, 3, 1, 1, 0, 0, 0, 1, 4, 0,
];
const MAX_REPEATS: usize = 8;
const MAX_TICKS: u32 = 200_000;
const MAX_COMMANDS: usize = 200_000;

/// A change of pitch in steps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Slide {
    pub delay: u8,
    pub pause: u8,
    pub steps: u8,
    pub step: i8,
    /// How many of the steps go the other way, at the start.
    pub back: u8,
}

impl Slide {
    /// A slide that goes nowhere is the same as none.
    fn new(step: i8, [delay, pause, steps, back]: [u8; 4]) -> Option<Self> {
        (step != 0).then_some(Self { delay, pause, steps, step, back })
    }
}

/// Vibrato or tremolo, which goes back and forth in steps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Wave {
    /// Steps from one end to the other.
    pub length: u8,
    pub pause: u8,
    pub step: u8,
    pub delay: u8,
}

impl Wave {
    fn new([length, pause, step, delay]: [u8; 4]) -> Option<Self> {
        (step != 0).then_some(Self { length, pause, step: (step as i8).unsigned_abs(), delay })
    }
}

/// Everything a note takes on when it begins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Settings {
    pub sample: u8,
    pub tune: i8,
    pub volume: [i8; 2],
    pub adsr: [u8; 2],
    pub slide: Option<Slide>,
    pub vibrato: Option<Wave>,
    pub tremolo: Option<Wave>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Note {
    pub start: u32,
    pub length: u32,
    /// Semitones above the driver's lowest pitch, counted from 1.
    pub pitch: u8,
    /// How much of that is the song's transposing.
    pub transpose: u8,
    pub settings: Settings,
}

#[derive(Debug, Default)]
pub(super) struct Voice {
    pub notes: Vec<Note>,
    /// Settings that work at once rather than with the next note.
    pub points: Vec<(Param, Point)>,
    pub tempo: Vec<TempoPoint>,
    pub raw: Vec<RawEvent>,
    pub loop_range: Option<LoopRange>,
    pub end: u32,
}

pub(super) struct Song {
    pub voices: Vec<Voice>,
    pub warnings: Vec<String>,
}

/// Where each repeated part was called from, and how many times are left.
type Repeats = Vec<(u16, u8)>;
type Place = (u16, Repeats);

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct State {
    at: u16,
    repeats: Repeats,
    settings: Settings,
    transpose: u8,
    /// Whether lengths take two bytes, and the length of every note if it's fixed.
    long: bool,
    fixed: [u8; 2],
    echo: bool,
    tempo: u8,
}

/// A moment in the song: its tick, and how much has been written down.
#[derive(Clone, Copy)]
struct Mark {
    tick: u32,
    notes: usize,
    points: usize,
    tempo: usize,
    raw: usize,
}

struct Reader<'a> {
    memory: &'a Memory,
    filters: &'a mut Vec<[i8; 8]>,
    state: State,
    tick: u32,
    voice: Voice,
}

fn bpm(tempo: u8) -> f64 {
    f64::from(tempo.max(1)) / 256.0 * FRAME_RATE * 60.0 / f64::from(TICKS_PER_QUARTER)
}

/// Reads the song in memory. Adds the echo filters it uses to the list.
pub(super) fn parse(memory: &Memory, filters: &mut Vec<[i8; 8]>) -> Song {
    let tempo = memory.u8(SONG + VOICES as u16 * 2);
    let mut warnings = Vec::new();
    let mut read = |index: u16| {
        let state = State { at: memory.u16(SONG + index * 2), tempo, ..State::default() };
        let mut reader = Reader { memory, filters, state, tick: 0, voice: Voice::default() };
        if !reader.run() {
            warnings.push(format!("has no end in track {}", index + 1));
        }
        reader.voice
    };
    let mut voices: Vec<Voice> = (0..VOICES as u16).map(&mut read).collect();
    voices[0].tempo.insert(0, TempoPoint { tick: 0, bpm: bpm(tempo) });
    Song { voices, warnings }
}

impl Reader<'_> {
    /// Whether the voice ends or loops as it should.
    fn run(&mut self) -> bool {
        // When each place was first read, and when with the same settings.
        let mut places: HashMap<Place, (Mark, bool)> = HashMap::new();
        let mut seen: HashMap<State, Mark> = HashMap::new();
        let mut jumped = false;
        for _ in 0..MAX_COMMANDS {
            let place = (self.state.at, self.state.repeats.clone());
            let now = self.mark();
            let (first, echo) = *places.entry(place).or_insert((now, self.state.echo));
            if let Some(before) = seen.get(&self.state).copied().filter(|_| jumped) {
                if before.tick < self.tick {
                    // It may have sounded the same since the first time round, even if
                    // some settings were different then.
                    let same = echo == self.state.echo && self.alike(first, before);
                    self.close_loop(if same { first } else { before }, before);
                } else {
                    // It would go round forever without playing anything.
                    self.voice.end = self.tick;
                }
                return true;
            }
            seen.entry(self.state.clone()).or_insert(now);
            let code = self.take();
            jumped = code == 0x03;
            if code >= FIRST_NOTE {
                self.note(code);
            } else if !self.command(code) {
                self.voice.end = self.tick;
                return true;
            }
            if self.tick >= MAX_TICKS {
                break;
            }
        }
        self.voice.end = self.tick;
        false
    }

    fn take(&mut self) -> u8 {
        let byte = self.memory.u8(self.state.at);
        self.state.at = self.state.at.wrapping_add(1);
        byte
    }

    fn mark(&self) -> Mark {
        let Voice { notes, points, tempo, raw, .. } = &self.voice;
        let [notes, points, tempo, raw] = [notes.len(), points.len(), tempo.len(), raw.len()];
        Mark { tick: self.tick, notes, points, tempo, raw }
    }

    /// Everything from `before` until now would play again. Loops for as long, but
    /// from `start`.
    fn close_loop(&mut self, start: Mark, before: Mark) {
        let now = self.mark();
        let voice = &mut self.voice;
        voice.notes.truncate(now.notes - before.notes + start.notes);
        voice.points.truncate(now.points - before.points + start.points);
        voice.tempo.truncate(now.tempo - before.tempo + start.tempo);
        voice.raw.truncate(now.raw - before.raw + start.raw);
        voice.end = now.tick - before.tick + start.tick;
        voice.loop_range = Some(LoopRange { start: start.tick, end: voice.end });
    }

    /// Whether the time since `second` plays the same as the time since `first` does.
    fn alike(&self, first: Mark, second: Mark) -> bool {
        fn same<T: Clone + PartialEq>(
            all: &[T],
            [first, second]: [usize; 2],
            range: Range<u32>,
            tick: impl Fn(&mut T) -> &mut u32,
        ) -> bool {
            let shift = range.end - range.start;
            (all[first..second].iter().cloned().map(|mut item| {
                *tick(&mut item) += shift;
                item
            }))
            .eq(all[second..].iter().cloned())
        }
        let voice = &self.voice;
        let range = first.tick..second.tick;
        self.tick - second.tick == second.tick - first.tick
            && same(&voice.notes, [first.notes, second.notes], range.clone(), |n| &mut n.start)
            && same(&voice.points, [first.points, second.points], range.clone(), |p| &mut p.1.tick)
            && same(&voice.tempo, [first.tempo, second.tempo], range, |t| &mut t.tick)
    }

    fn note(&mut self, code: u8) {
        let [high, low] = match self.state.fixed {
            [_, 0] if self.state.long => [self.take(), self.take()],
            [_, 0] => [0, self.take()],
            fixed => fixed,
        };
        let ticks = u32::from(u16::from_be_bytes([high, low])).max(1);
        if code != REST
            && let Some(pitch) = self.pitch(code)
        {
            self.voice.notes.push(Note {
                start: self.tick,
                // The driver lets go of each note one tick early.
                length: (ticks - 1).max(1),
                pitch,
                transpose: self.state.transpose,
                settings: self.state.settings,
            });
        }
        self.tick += ticks;
    }

    /// The pitch to play, or `None` for one that can't be heard.
    fn pitch(&self, code: u8) -> Option<u8> {
        let number = code.wrapping_add(self.state.transpose) & 0x7F;
        let pitch = |number: u8| self.memory.u16(FIRST_PITCH + u16::from(number) * 2) & 0x3FFF;
        if (1..=HIGHEST).contains(&number) {
            return Some(number);
        }
        // Songs can go past the driver's list of pitches, and get whatever is there.
        let wanted = f64::from(pitch(number));
        let apart = |number: &u8| (f64::from(pitch(*number).max(1)) / wanted).log2().abs();
        (1..=HIGHEST).min_by(|a, b| apart(a).total_cmp(&apart(b))).filter(|_| wanted > 0.0)
    }

    fn put(&mut self, param: Param, value: i32) {
        self.voice.points.push((param, Point { tick: self.tick, value }));
    }

    fn set_tempo(&mut self, tempo: u8) {
        self.state.tempo = tempo;
        self.voice.tempo.push(TempoPoint { tick: self.tick, bpm: bpm(tempo) });
    }

    /// Whether the voice goes on.
    fn command(&mut self, code: u8) -> bool {
        let Some(&count) = ARGUMENTS.get(usize::from(code)) else { return false };
        let start = self.state.at.wrapping_sub(1);
        let count = if code == 0x06 && self.state.long { 2 } else { count };
        let mut bytes = [0; 8];
        for byte in &mut bytes[..count.into()] {
            *byte = self.take();
        }
        let [a, b, c, d, e, ..] = bytes;
        let settings = &mut self.state.settings;
        match code {
            0x00 => return false,
            0x01 | 0x28 => {
                (settings.sample, settings.tune) = (a, 0);
                if code == 0x28 {
                    settings.volume = [b as i8, c as i8];
                }
            }
            0x02 => settings.volume = [a as i8, b as i8],
            0x03 => self.state.at = u16::from_le_bytes([a, b]),
            0x04 => {
                if self.state.repeats.len() == MAX_REPEATS {
                    return false;
                }
                self.state.repeats.push((start, a));
                self.state.at = u16::from_le_bytes([b, c]);
            }
            0x05 => {
                let Some((from, left)) = self.state.repeats.pop() else { return false };
                let left = left.wrapping_sub(1);
                if left == 0 {
                    self.state.at = from.wrapping_add(4);
                } else {
                    self.state.repeats.push((from, left));
                    self.state.at = self.memory.u16(from.wrapping_add(2));
                }
            }
            0x06 if self.state.long => self.state.fixed = [a, b],
            0x06 => self.state.fixed[1] = a,
            0x07 => self.state.fixed = [0; 2],
            0x08 => settings.slide = Slide::new(d as i8, [a, b, c, e]),
            0x09 => settings.slide = Slide::new((d as i8).wrapping_neg(), [a, b, c, e]),
            // There and back again.
            0x26 | 0x27 => {
                let step = if code == 0x26 { (d as i8).wrapping_neg() } else { d as i8 };
                settings.slide = Slide::new(step, [a, b, c.wrapping_mul(2), c]);
            }
            0x0A => settings.slide = None,
            0x0B => self.set_tempo(a),
            0x0C => self.set_tempo(self.state.tempo.wrapping_add(a)),
            0x0D | 0x0F => settings.vibrato = Wave::new([a, b, c, d]),
            0x0E => settings.vibrato = None,
            0x10 => settings.adsr = [a, b],
            0x11 => self.put(Param::MasterVolume, (a & 0x7F).into()),
            0x12 => settings.tune = a as i8,
            0x13 => self.state.transpose = a,
            0x14 => self.state.transpose = self.state.transpose.wrapping_add(a),
            0x15 => {
                self.put(Param::EchoFeedback, (a as i8).into());
                self.put(Param::EchoLeft, (b as i8).into());
                self.put(Param::EchoRight, (c as i8).into());
            }
            0x16 | 0x17 => {
                self.state.echo = code == 0x16;
                self.put(Param::EchoSend, self.state.echo.into());
            }
            0x18 => {
                let filter = bytes.map(|b| b as i8);
                let known = self.filters.iter().position(|f| *f == filter);
                let number = known.unwrap_or_else(|| {
                    self.filters.push(filter);
                    self.filters.len() - 1
                });
                self.put(Param::EchoFilter, number as i32);
            }
            0x2A if f64::from(a) == TIMER => {}
            0x2B | 0x2C => self.state.long = code == 0x2B,
            // The game can choose between places. This is the one it usually takes.
            0x2D => self.state.at = self.memory.u16(self.state.at),
            0x2F => settings.tremolo = Wave::new([a, b, c, d]),
            0x30 => settings.tremolo = None,
            _ => {
                let label = match code {
                    0x19 => "Noise speed",
                    0x1A | 0x1B => "Play noise",
                    0x1C..=0x20 => "Keep volume and envelope",
                    0x21..=0x25 => "Use the volume and envelope kept",
                    0x29 => "Fade out the song",
                    0x2A => "Updates per second",
                    _ => "Choose between places",
                };
                let bytes = (0..=count).map(|i| self.memory.u8(start.wrapping_add(i.into()))).collect();
                self.voice.raw.push(RawEvent { tick: self.tick, label: label.into(), bytes });
            }
        }
        true
    }
}
