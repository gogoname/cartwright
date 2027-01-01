//! Decodes a sequence's command streams into notes and automation.
//!
//! Sequences can do arithmetic, make choices and roll dice. Sound effects use this to
//! follow the game, such as an engine's speed. What the game would decide is unknown
//! here, so one plausible version is read and the originals are kept as raw events.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};

use cartwright_core::{LoopRange, Param, Point, RawEvent, TempoPoint};

use crate::parsed::{ParsedNote, ParsedTrack};
use crate::rom::Reader;

pub(super) const TICKS_PER_QUARTER: u16 = 48;
pub(super) const DEFAULT_BPM: f64 = 120.0;
pub(super) const MAX_TRACKS: u8 = 16;
/// Limits for damaged or hostile data. Real songs stay far below both.
/// Commands count over all of a song's tracks.
const MAX_COMMANDS: usize = 100_000;
const MAX_TICKS: u32 = 400_000;
/// The driver's own limit on nested calls and repeats.
const MAX_DEPTH: usize = 3;
/// Used where only the game knows how long to hold or wait.
const UNKNOWN_LENGTH: i32 = 48;

/// Far beyond any use, and small enough to store in a MIDI file.
pub(super) const LIMIT: i32 = 8191;

type Variables = [Option<i16>; 32];

pub(super) struct Parsed {
    /// Sorted by track number.
    pub tracks: Vec<(u8, ParsedTrack)>,
    /// Whether chance or the game changes how it plays.
    pub varies: bool,
}

/// `ring` gives the seconds a program and key sound for, or `None` for ever.
pub(super) fn parse(data: Reader, start: u32, ring: &dyn Fn(u16, u8) -> Option<f64>) -> Parsed {
    let mut waiting = VecDeque::from([(0, start, 0, [None; 32])]);
    let mut opened = 1u16;
    let mut tempo: Vec<TempoPoint> = Vec::new();
    let mut budget = MAX_COMMANDS;
    let mut out = Parsed { tracks: Vec::new(), varies: false };
    while let Some((number, at, tick, variables)) = waiting.pop_front() {
        let mut parser = Parser {
            data,
            ring,
            at,
            tick,
            variables,
            state: 0,
            note_wait: true,
            legato: false,
            program: 0,
            transpose: 0,
            condition: true,
            stack: Vec::new(),
            visited: HashMap::new(),
            open: Vec::new(),
            starts: Vec::new(),
            varies: false,
            tempo: &mut tempo,
            budget: &mut budget,
            out: ParsedTrack::default(),
        };
        // Tracks have an instrument from the start, unlike in most drivers.
        parser.out.programs.push((0, 0));
        parser.remember();
        let stop = parser.run();
        for (number, at, tick) in std::mem::take(&mut parser.starts) {
            if number < MAX_TRACKS && opened >> number & 1 == 0 {
                opened |= 1 << number;
                waiting.push_back((number, at, tick, parser.variables));
            }
        }
        out.varies |= parser.varies;
        out.tracks.push((number, parser.finish(stop)));
    }
    out.tracks.sort_by_key(|(number, _)| *number);
    out
}

enum Stop {
    /// The track ended, which also cuts off its notes.
    Fine,
    Looped,
    Damaged(String),
}

#[derive(Clone, Copy)]
enum Frame {
    Call { back: u32 },
    Repeat { start: u32, left: u8 },
}

/// Where a command's last argument comes from.
#[derive(Clone, Copy, PartialEq)]
enum Argument {
    Plain,
    Random,
    Variable,
}

#[derive(Clone, Copy)]
enum Width {
    Byte,
    Word,
    /// Seven bits a byte, highest first.
    Variable,
}

struct Parser<'a> {
    data: Reader<'a>,
    ring: &'a dyn Fn(u16, u8) -> Option<f64>,
    at: u32,
    tick: u32,
    variables: Variables,
    /// Hash of the variables. Returning to a command only counts as a loop if they
    /// are as they were.
    state: u64,
    /// Whether each note holds up the track until it ends.
    note_wait: bool,
    legato: bool,
    program: u16,
    transpose: i32,
    condition: bool,
    stack: Vec<Frame>,
    /// Tick at which each command was first reached, to resolve loops.
    visited: HashMap<(u32, usize, u64), u32>,
    /// Notes that last until something ends them.
    open: Vec<usize>,
    /// Tracks this one starts: number, address, tick.
    starts: Vec<(u8, u32, u32)>,
    varies: bool,
    /// Of all tracks read so far.
    tempo: &'a mut Vec<TempoPoint>,
    /// Commands this song may still use.
    budget: &'a mut usize,
    out: ParsedTrack,
}

impl Parser<'_> {
    fn run(&mut self) -> Stop {
        while *self.budget > 0 {
            *self.budget -= 1;
            if self.tick > MAX_TICKS {
                return Stop::Damaged("track is implausibly long; cut short".into());
            }
            match self.step() {
                Some(None) => {}
                Some(Some(stop)) => return stop,
                None => return Stop::Damaged(format!("sequence runs outside its file at {:#x}", self.at)),
            }
        }
        Stop::Damaged("sequence never ends; cut short".into())
    }

    fn next(&mut self) -> Option<u8> {
        let byte = self.data.u8(self.at)?;
        self.at += 1;
        Some(byte)
    }

    fn word(&mut self) -> Option<i32> {
        Some(i16::from_le_bytes([self.next()?, self.next()?]).into())
    }

    fn address(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes([self.next()?, self.next()?, self.next()?, 0]))
    }

    fn remember(&mut self) {
        let mut hasher = DefaultHasher::new();
        self.variables.hash(&mut hasher);
        self.state = hasher.finish();
    }

    /// A command's last argument. `Some(None)` means only the game knows it.
    fn argument(&mut self, kind: Argument, width: Width) -> Option<Option<i32>> {
        Some(match (kind, width) {
            (Argument::Random, _) => {
                self.varies = true;
                let (low, high) = (self.word()?, self.word()?);
                Some((low + high) / 2)
            }
            (Argument::Variable, _) => {
                let number = usize::from(self.next()?) & 31;
                let value = self.variables[number];
                self.varies |= value.is_none();
                value.map(i32::from)
            }
            (_, Width::Byte) => Some(self.next()?.into()),
            (_, Width::Word) => Some(self.word()?),
            (_, Width::Variable) => {
                let mut value = 0u32;
                loop {
                    let byte = self.next()?;
                    value = value << 7 | u32::from(byte & 0x7F);
                    if byte & 0x80 == 0 {
                        break;
                    }
                }
                Some((value & 0x7FFF_FFFF) as i32)
            }
        })
    }

    fn set(&mut self, param: Param, value: i32) {
        let lane = self.out.automation.entry(param).or_default();
        match lane.last_mut() {
            Some(last) if last.tick == self.tick => last.value = value,
            _ => lane.push(Point { tick: self.tick, value }),
        }
    }

    fn raw(&mut self, label: &str, from: u32) {
        let bytes = self.data.bytes(from, (self.at - from) as usize).unwrap_or_default().to_vec();
        self.out.raw.push(RawEvent { tick: self.tick, label: label.into(), bytes });
    }

    /// Handles one command. Outer `None` means the data ran out.
    fn step(&mut self) -> Option<Option<Stop>> {
        self.visited.entry((self.at, self.stack.len(), self.state)).or_insert(self.tick);
        let from = self.at;
        let mut command = self.next()?;
        let mut wanted = true;
        if command == 0xA2 {
            wanted = self.condition;
            command = self.next()?;
        }
        let kind = match command {
            0xA0 => Argument::Random,
            0xA1 => Argument::Variable,
            _ => Argument::Plain,
        };
        if kind != Argument::Plain {
            command = self.next()?;
        }
        let stop = self.perform(command, kind, wanted)?;
        if self.data.u8(from) == Some(0xA2) || kind != Argument::Plain || matches!(command, 0xB0..=0xBF) {
            // Jumps have moved on, so only what was read in place is kept.
            if self.at > from && self.at - from <= 16 {
                self.raw("CONDITIONAL", from);
            }
        }
        Some(stop)
    }

    fn perform(&mut self, command: u8, kind: Argument, wanted: bool) -> Option<Option<Stop>> {
        match command {
            0x00..=0x7F => {
                // At 1 a note is already as good as silent, and 0 has other meanings elsewhere.
                let velocity = self.next()?;
                let length = self.argument(kind, Width::Variable)?;
                if wanted {
                    return Some(self.note(
                        command,
                        velocity.clamp(1, 127),
                        length.unwrap_or(UNKNOWN_LENGTH),
                    ));
                }
            }
            0x80 => {
                let ticks = self.argument(kind, Width::Variable)?.unwrap_or(UNKNOWN_LENGTH);
                if wanted {
                    self.tick = self.tick.saturating_add(ticks.max(0) as u32);
                }
            }
            0x81 => {
                let program = self.argument(kind, Width::Variable)?;
                if let Some(program) = program.filter(|_| wanted) {
                    self.program = program as u16;
                    match self.out.programs.last_mut() {
                        Some(last) if last.0 == self.tick && self.out.notes.is_empty() => {
                            last.1 = self.program
                        }
                        _ => self.out.programs.push((self.tick, self.program)),
                    }
                }
            }
            0x93 => {
                let (number, at) = (self.next()?, self.address()?);
                if wanted {
                    self.starts.push((number, at, self.tick));
                }
            }
            0x94 => {
                let target = self.address()?;
                if wanted {
                    return Some(self.jump(target));
                }
            }
            0x95 => {
                let target = self.address()?;
                if wanted {
                    if self.stack.len() >= MAX_DEPTH {
                        return Some(Some(Stop::Damaged("patterns nested too deeply".into())));
                    }
                    self.stack.push(Frame::Call { back: self.at });
                    self.at = target;
                }
            }
            0xB0..=0xBF => {
                let number = usize::from(self.next()?) & 31;
                let value = self.argument(kind, Width::Word)?;
                if let Some(value) = value.filter(|_| wanted) {
                    self.calculate(command, number, value);
                }
            }
            0xC0..=0xDF => {
                let value = self.argument(kind, Width::Byte)?;
                if command == 0xD4 {
                    if wanted {
                        if self.stack.len() >= MAX_DEPTH {
                            return Some(Some(Stop::Damaged("repeats nested too deeply".into())));
                        }
                        self.stack.push(Frame::Repeat { start: self.at, left: value.unwrap_or(1) as u8 });
                    }
                } else if let Some(value) = value.filter(|_| wanted) {
                    self.setting(command, value);
                }
            }
            0xE0..=0xEF => {
                let value = self.argument(kind, Width::Word)?;
                if let Some(value) = value.filter(|_| wanted) {
                    self.setting(command, value);
                }
            }
            0xFC => {
                if let Some(Frame::Repeat { start, left }) = self.stack.last().copied().filter(|_| wanted) {
                    match left {
                        0 => return Some(self.jump(start)),
                        1 => drop(self.stack.pop()),
                        _ => {
                            self.stack.pop();
                            self.stack.push(Frame::Repeat { start, left: left - 1 });
                            self.at = start;
                        }
                    }
                }
            }
            0xFD => {
                if wanted && let Some(Frame::Call { back }) = self.stack.last().copied() {
                    self.stack.pop();
                    self.at = back;
                }
            }
            // States which tracks will be used.
            0xFE => drop(self.word()?),
            0xFF if !wanted => {}
            0xFF => return Some(Some(Stop::Fine)),
            _ => return Some(Some(Stop::Damaged(format!("unknown command {command:#04x}")))),
        }
        Some(None)
    }

    fn setting(&mut self, command: u8, value: i32) {
        let level = |value: i32| value & 0x7F;
        let own = |value: i32| if value > 127 { -1 } else { value };
        let (param, value) = match command {
            0xC0 => (Param::Pan, level(value) - 64),
            0xC1 => (Param::Volume, level(value)),
            0xC2 => (Param::MasterVolume, level(value)),
            0xC3 => {
                self.transpose = i32::from(value as i8);
                (Param::KeyShift, self.transpose)
            }
            0xC4 => (Param::PitchBend, i32::from(value as i8)),
            0xC5 => (Param::BendRange, level(value)),
            0xC6 => (Param::Priority, level(value)),
            0xC7 => {
                self.note_wait = value & 1 != 0;
                return;
            }
            0xC8 => {
                self.close_notes();
                self.legato = value & 1 != 0;
                (Param::Legato, value & 1)
            }
            0xC9 => {
                self.set(Param::PortamentoKey, (value + self.transpose).clamp(0, 127));
                (Param::Portamento, 1)
            }
            0xCA => (Param::ModDepth, level(value)),
            0xCB => (Param::LfoSpeed, level(value)),
            0xCC => (Param::ModType, value.clamp(0, 2)),
            0xCD => (Param::ModRange, level(value)),
            0xCE => (Param::Portamento, value & 1),
            0xCF => (Param::PortamentoTime, value & 0xFF),
            0xD0 => (Param::Attack, own(value & 0xFF)),
            0xD1 => (Param::Decay, own(value & 0xFF)),
            0xD2 => (Param::Sustain, own(value & 0xFF)),
            0xD3 => (Param::Release, own(value & 0xFF)),
            0xD5 => (Param::Expression, level(value)),
            0xE0 => (Param::LfoDelay, value.clamp(0, LIMIT)),
            0xE1 => {
                if value > 0 {
                    let point = TempoPoint { tick: self.tick, bpm: value.into() };
                    self.out.tempo.push(point);
                    self.tempo.push(point);
                }
                return;
            }
            0xE3 => (Param::Sweep, value.clamp(-LIMIT, LIMIT)),
            _ => return,
        };
        self.set(param, value);
    }

    fn calculate(&mut self, command: u8, number: usize, value: i32) {
        let known = self.variables[number];
        // The driver starts every variable at -1.
        let old = i32::from(known.unwrap_or(-1));
        let new = match command {
            0xB0 => value,
            0xB1 => old + value,
            0xB2 => old - value,
            0xB3 => old * value,
            0xB4 if value != 0 => old / value,
            0xB5 if value >= 0 => old << value.min(15),
            0xB5 => old >> (-value).min(15),
            0xB6 => {
                self.varies = true;
                value / 2
            }
            _ => {
                self.varies |= known.is_none();
                self.condition = match command {
                    0xB8 => old == value,
                    0xB9 => old >= value,
                    0xBA => old > value,
                    0xBB => old <= value,
                    0xBC => old < value,
                    0xBD => old != value,
                    _ => self.condition,
                };
                return;
            }
        };
        self.variables[number] = Some(new as i16);
        self.remember();
    }

    fn note(&mut self, key: u8, velocity: u8, length: i32) -> Option<Stop> {
        if self.legato {
            self.close_notes();
        }
        let mut length = length.max(0) as u32;
        let mut endless = false;
        if length == 0 {
            // It sounds until its sample ends, which for most is soon.
            let shifted = (i32::from(key) + self.transpose).clamp(0, 127) as u8;
            let bpm = self.tempo.iter().rfind(|t| t.tick <= self.tick).map_or(DEFAULT_BPM, |t| t.bpm);
            match (self.ring)(self.program, shifted) {
                Some(seconds) => {
                    let ticks = seconds * bpm / 60.0 * f64::from(TICKS_PER_QUARTER);
                    length = ticks.ceil().clamp(1.0, f64::from(MAX_TICKS)) as u32;
                }
                None => endless = true,
            }
        }
        if endless || self.legato {
            self.open.push(self.out.notes.len());
        }
        self.out.notes.push(ParsedNote {
            start: self.tick,
            length: length.max(1),
            key,
            velocity,
            program: Some(self.program),
        });
        if self.note_wait {
            if endless {
                // Nothing after this is ever reached.
                self.tick += UNKNOWN_LENGTH as u32;
                return Some(Stop::Fine);
            }
            self.tick = self.tick.saturating_add(length);
        }
        None
    }

    fn close_notes(&mut self) {
        for index in self.open.drain(..) {
            let note = &mut self.out.notes[index];
            note.length = self.tick.saturating_sub(note.start).max(1);
        }
    }

    fn jump(&mut self, target: u32) -> Option<Stop> {
        self.at = target;
        // Jumping to unread data just continues the track elsewhere.
        let start = *self.visited.get(&(target, self.stack.len(), self.state))?;
        if start < self.tick {
            self.out.loop_range = Some(LoopRange { start, end: self.tick });
        }
        Some(Stop::Looped)
    }

    fn finish(mut self, stop: Stop) -> ParsedTrack {
        self.close_notes();
        self.out.end = self.tick;
        if self.out.loop_range.is_none() {
            let end = self.tick;
            for note in &mut self.out.notes {
                note.length = note.length.min(end.saturating_sub(note.start)).max(1);
            }
        }
        if let Stop::Damaged(reason) = stop {
            self.out.warnings.push(reason);
        }
        self.out
    }
}
