//! Decodes one track's command stream into notes and automation.

use std::collections::HashMap;

use cartwright_core::{LoopRange, Param, Point, RawEvent, TempoPoint};

use crate::parsed::{ParsedNote, ParsedTrack};
use crate::rom::Reader;

/// Lengths for wait commands (0x80 up) and notes (0xCF up).
const LENGTHS: [u8; 49] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 28, 30, 32, 36,
    40, 42, 44, 48, 52, 54, 56, 60, 64, 66, 68, 72, 76, 78, 80, 84, 88, 90, 92, 96,
];
/// Limits for damaged or hostile data. Real songs stay far below both.
const MAX_COMMANDS: usize = 200_000;
const MAX_TICKS: u32 = 1_000_000;
/// The driver's own limit on nested patterns.
const MAX_PATTERN_DEPTH: usize = 3;

pub(super) fn parse(rom: Reader, start: u32) -> ParsedTrack {
    let mut parser = Parser {
        rom,
        at: start,
        tick: 0,
        running: 0,
        key: 0,
        velocity: 0,
        program: None,
        returns: Vec::new(),
        repeats: 0,
        visited: HashMap::new(),
        held: Vec::new(),
        ringing_until: None,
        out: ParsedTrack::default(),
    };
    let stop = parser.run();
    parser.finish(stop)
}

enum Stop {
    /// The track ended, which also cuts off its notes.
    Fine,
    Looped,
    Damaged(String),
}

struct Parser<'a> {
    rom: Reader<'a>,
    at: u32,
    tick: u32,
    /// Last repeatable command, reused when an argument appears in its place.
    running: u8,
    key: u8,
    velocity: u8,
    program: Option<u8>,
    returns: Vec<u32>,
    repeats: u8,
    /// Tick at which each command was first reached, to resolve loop targets.
    visited: HashMap<u32, u32>,
    /// Tied notes awaiting their end: key and index into the output. Ties begun
    /// after the loop point have no index.
    held: Vec<(u8, Option<usize>)>,
    /// Set once the track has looped with notes still held. Reading then goes on
    /// only to find where those notes end, up to this tick.
    ringing_until: Option<u32>,
    out: ParsedTrack,
}

impl Parser<'_> {
    fn run(&mut self) -> Stop {
        for _ in 0..MAX_COMMANDS {
            if self.tick > MAX_TICKS {
                return Stop::Damaged("track is implausibly long; cut short".into());
            }
            if self.ringing_until.is_some_and(|limit| self.tick >= limit) {
                return Stop::Looped;
            }
            match self.step() {
                Some(None) => {}
                Some(Some(stop)) => return stop,
                None => return Stop::Damaged(format!("sequence runs outside the ROM at {:#x}", self.at)),
            }
        }
        Stop::Damaged("sequence never ends; cut short".into())
    }

    fn next(&mut self) -> Option<u8> {
        let byte = self.rom.u8(self.at)?;
        self.at += 1;
        Some(byte)
    }

    /// Takes the next byte only if it is an argument rather than a command.
    fn optional(&mut self) -> Option<u8> {
        let byte = self.rom.u8(self.at).filter(|b| *b < 0x80)?;
        self.at += 1;
        Some(byte)
    }

    fn pointer(&mut self) -> Option<u32> {
        // Embedded pointers aren't aligned.
        let target = self.rom.gba_pointer(self.at)?;
        self.at += 4;
        Some(target)
    }

    fn set(&mut self, param: Param, value: i32) {
        if self.ringing_until.is_some() {
            return;
        }
        let lane = self.out.automation.entry(param).or_default();
        match lane.last_mut() {
            Some(last) if last.tick == self.tick => last.value = value,
            _ => lane.push(Point { tick: self.tick, value }),
        }
    }

    fn raw(&mut self, label: &str, bytes: Vec<u8>) {
        if self.ringing_until.is_none() {
            self.out.raw.push(RawEvent { tick: self.tick, label: label.into(), bytes });
        }
    }

    /// Handles one command. Outer `None` means the data ran out.
    fn step(&mut self) -> Option<Option<Stop>> {
        self.visited.entry(self.at).or_insert(self.tick);
        let first = self.rom.u8(self.at)?;
        let command = if first < 0x80 {
            if self.running == 0 {
                return Some(Some(Stop::Damaged("argument without a command".into())));
            }
            self.running
        } else {
            self.at += 1;
            if first >= 0xBD {
                self.running = first;
            }
            first
        };

        let centred = |byte: u8| i32::from(byte) - 64;
        match command {
            0x80..=0xB0 => self.tick += u32::from(LENGTHS[usize::from(command - 0x80)]),
            0xB2 => {
                let target = self.pointer()?;
                return Some(self.jump(target));
            }
            0xB3 => {
                let target = self.pointer()?;
                if self.returns.len() >= MAX_PATTERN_DEPTH {
                    return Some(Some(Stop::Damaged("patterns nested too deeply".into())));
                }
                self.returns.push(self.at);
                self.at = target;
            }
            0xB4 => {
                if let Some(back) = self.returns.pop() {
                    self.at = back;
                }
            }
            0xB5 => {
                let count = self.next()?;
                let target = self.pointer()?;
                if count == 0 {
                    return Some(self.jump(target));
                }
                self.repeats += 1;
                if self.repeats < count {
                    self.at = target;
                } else {
                    self.repeats = 0;
                }
            }
            0xB9 => {
                let mut bytes = vec![self.next()?, self.next()?, self.next()?];
                // Operations 6 and up compare game memory and may jump.
                if (6..=17).contains(&bytes[0]) {
                    bytes.extend_from_slice(&self.rom.array::<4>(self.at)?);
                    self.at += 4;
                    if self.ringing_until.is_none() {
                        self.out.warnings.push(format!(
                            "branches on game state at tick {}; only the default path was read",
                            self.tick
                        ));
                    }
                }
                self.raw("MEMACC", bytes);
            }
            0xBA => {
                let value = self.next()?;
                self.set(Param::Priority, value.into());
            }
            0xBB => {
                let half = self.next()?;
                if half > 0 && self.ringing_until.is_none() {
                    self.out.tempo.push(TempoPoint { tick: self.tick, bpm: f64::from(half) * 2.0 });
                }
            }
            0xBC => {
                let value = self.next()?;
                self.set(Param::KeyShift, i32::from(value as i8));
            }
            0xBD => {
                let program = self.next()?;
                self.program = Some(program);
                if self.ringing_until.is_none() {
                    self.out.programs.push((self.tick, program.into()));
                }
            }
            0xBE => {
                let value = self.next()?;
                self.set(Param::Volume, value.into());
            }
            0xBF => {
                let value = self.next()?;
                self.set(Param::Pan, centred(value));
            }
            0xC0 => {
                let value = self.next()?;
                self.set(Param::PitchBend, centred(value));
            }
            0xC1 => {
                let value = self.next()?;
                self.set(Param::BendRange, value.into());
            }
            0xC2 => {
                let value = self.next()?;
                self.set(Param::LfoSpeed, value.into());
            }
            0xC3 => {
                let value = self.next()?;
                self.set(Param::LfoDelay, value.into());
            }
            0xC4 => {
                let value = self.next()?;
                self.set(Param::ModDepth, value.into());
            }
            0xC5 => {
                let value = self.next()?;
                self.set(Param::ModType, value.into());
            }
            0xC8 => {
                let value = self.next()?;
                self.set(Param::Tune, centred(value));
            }
            0xCC => {
                let bytes = vec![self.next()?, self.next()?];
                self.raw("PORT", bytes);
            }
            0xCD => {
                let kind = self.next()?;
                match kind {
                    0x08 => {
                        let value = self.next()?;
                        self.set(Param::EchoVolume, value.into());
                    }
                    0x09 => {
                        let value = self.next()?;
                        self.set(Param::EchoLength, value.into());
                    }
                    _ => {
                        let arguments = match kind {
                            0x01 | 0x0D => 4,
                            0x0C => 2,
                            0x02 | 0x04..=0x07 | 0x0A | 0x0B => 1,
                            _ => 0,
                        };
                        let mut bytes = vec![kind];
                        bytes.extend_from_slice(self.rom.bytes(self.at, arguments)?);
                        self.at += arguments as u32;
                        self.raw("XCMD", bytes);
                    }
                }
            }
            0xCE => {
                if let Some(key) = self.optional() {
                    self.key = key;
                }
                // The driver stops the most recent matching note.
                if let Some(i) = self.held.iter().rposition(|(key, _)| *key == self.key) {
                    if let (_, Some(note)) = self.held.remove(i) {
                        self.end_note(note, self.tick);
                    }
                    if self.ringing_until.is_some() && self.held.iter().all(|(_, note)| note.is_none()) {
                        return Some(Some(Stop::Looped));
                    }
                }
            }
            0xCF..=0xFF => self.note(command),
            // FINE, and unassigned commands, which the driver treats the same way.
            _ => return Some(Some(Stop::Fine)),
        }
        Some(None)
    }

    fn note(&mut self, command: u8) {
        let mut length = u32::from(LENGTHS[usize::from(command - 0xCF)]);
        if let Some(key) = self.optional() {
            self.key = key;
            if let Some(velocity) = self.optional() {
                self.velocity = velocity;
                if let Some(extra) = self.optional() {
                    length += u32::from(extra);
                }
            }
        }
        // A zero length means "tie": hold until told otherwise.
        let tied = length == 0;
        if self.ringing_until.is_some() {
            if tied {
                self.held.push((self.key, None));
            }
            return;
        }
        if tied {
            self.held.push((self.key, Some(self.out.notes.len())));
        }
        self.out.notes.push(ParsedNote {
            start: self.tick,
            length,
            key: self.key,
            velocity: self.velocity,
            program: self.program.map(u16::from),
        });
    }

    fn end_note(&mut self, index: usize, tick: u32) {
        let note = &mut self.out.notes[index];
        note.length = (tick - note.start).max(1);
    }

    fn jump(&mut self, target: u32) -> Option<Stop> {
        let from = self.at;
        self.at = target;
        // Jumping to unread data just continues the track elsewhere.
        let start = *self.visited.get(&target)?;
        if self.ringing_until.is_some() {
            return Some(Stop::Looped);
        }
        self.out.end = self.tick;
        if start >= self.tick {
            self.out.warnings.push(format!("ignored an empty loop at {from:#x}"));
            return Some(Stop::Looped);
        }
        self.out.loop_range = Some(LoopRange { start, end: self.tick });
        if self.held.is_empty() {
            return Some(Stop::Looped);
        }
        self.ringing_until = Some(self.tick + (self.tick - start));
        None
    }

    fn finish(mut self, stop: Stop) -> ParsedTrack {
        if self.ringing_until.is_none() && !matches!(stop, Stop::Looped) {
            self.out.end = self.tick;
        }
        for (_, note) in std::mem::take(&mut self.held) {
            if let Some(note) = note {
                self.end_note(note, self.tick);
            }
        }
        if self.out.loop_range.is_none() {
            let end = self.out.end;
            for note in &mut self.out.notes {
                note.length = note.length.min(end - note.start).max(1);
            }
        }
        if let Stop::Damaged(reason) = stop {
            self.out.warnings.push(reason);
        }
        self.out
    }
}
