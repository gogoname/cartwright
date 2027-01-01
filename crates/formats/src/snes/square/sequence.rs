//! Songs: eight voices, each a list of notes and commands. This runs them as the
//! driver does, tick by tick, and writes down what it plays.

use std::collections::{BTreeMap, HashMap};

use cartwright_core::{LoopRange, Param, Point, RawEvent, TempoPoint};

use super::LOWEST_KEY;
use super::bank::Tuning;
use crate::parsed::{ParsedNote, ParsedTrack};

pub(super) const VOICES: usize = 8;
pub(super) const TICKS_PER_QUARTER: u16 = 48;
/// Updates a second: the chip's 8 kHz timer, divided by 39.
pub(super) const FRAME_RATE: f64 = 8000.0 / 39.0;
/// Semitones at the ends of the pitch bend lane, which has 256 steps for each.
pub(super) const BEND_RANGE: i32 = 32;
/// For notes that slide further than that.
const FAR_BEND_RANGE: i32 = 127;
pub(super) const MAX_BEND: i32 = BEND_RANGE * 256 - 1;
/// Instruments from here on play noise instead of their samples. The chip's speed
/// setting is in the bits above the instrument's number.
pub(super) const NOISE: u16 = 0x8000;

const FIRST_COMMAND: u8 = 0xC4;
const END: u8 = 0xEB;
/// Each of the 12 notes, then a tie and a rest, comes in this many lengths.
const LENGTHS: u8 = 14;
const TIE: u8 = 12;
const REST: u8 = 13;
/// How many bytes follow each command. Square changed its commands for most games,
/// so this is also how to tell that it's this version.
pub(crate) const ARGUMENTS: [u8; 60] = [
    1, 2, 1, 2, 2, 3, 0, 3, 0, 2, 0, 1, 0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1, 0, 0, 0, 0,
    0, 1, 1, 1, 0, 0, 0, 0, 0, 1, 2, 1, 2, 1, 3, 2, 2, 2, 0, 0, 0, 2, 0, 0, 0,
];
const MAX_TICKS: u32 = 200_000;
const MAX_COMMANDS: usize = 10_000;
/// Times round a loop to wait for it to sound the same twice.
const MAX_PASSES: usize = 6;
const MAX_REPEATS: usize = 4;

/// The song's data. Its addresses count from where it was when it was written.
#[derive(Clone, Copy)]
pub(super) struct Data<'a> {
    pub bytes: &'a [u8],
    pub base: u16,
}

impl Data<'_> {
    /// Past the end, songs stop.
    fn u8(&self, at: u16) -> u8 {
        self.bytes.get(usize::from(at.wrapping_sub(self.base))).copied().unwrap_or(END)
    }

    fn u16(&self, at: u16) -> u16 {
        u16::from_le_bytes([self.u8(at), self.u8(at.wrapping_add(1))])
    }
}

/// What the driver knows besides the song.
pub(super) struct Tables {
    /// The lengths notes can have, in ticks.
    pub lengths: [u8; LENGTHS as usize],
    /// The chip's pitch for each semitone of octave 4.
    pub pitches: [u16; 12],
    /// Tuning of each of the song's instruments.
    pub tunings: BTreeMap<u16, Tuning>,
}

impl Tables {
    /// The chip's pitch, for a key counted from the lowest the driver can play.
    fn pitch(&self, key: u8, program: u16, detune: u8) -> u16 {
        self.full_pitch(key, program, detune) as u16
    }

    /// The same before the driver cuts it down to 16 bits.
    fn full_pitch(&self, key: u8, program: u16, detune: u8) -> u32 {
        let tuning = self.tunings.get(&program).copied().unwrap_or_default();
        tuning.detuned(detune).pitch(self.pitches[usize::from(key % 12)], key / 12)
    }
}

pub(super) struct Song {
    pub tracks: Vec<ParsedTrack>,
    pub tempo: Vec<TempoPoint>,
    pub warnings: Vec<String>,
}

/// A setting that can move to another value over some ticks.
#[derive(Clone, Copy, Default)]
struct Slide {
    /// In 1/256.
    value: i32,
    step: i32,
    left: u8,
}

impl Slide {
    fn set(&mut self, value: i32) {
        *self = Self { value: value << 8, ..Self::default() };
    }

    fn now(&self) -> i32 {
        self.value >> 8
    }

    fn to(&mut self, ticks: u8, target: i32) {
        let apart = target - self.now();
        if ticks == 0 {
            self.set(target);
        } else if apart == 0 {
            self.left = 0;
        } else {
            self.left = ticks;
            self.step = apart.abs() * 256 / i32::from(ticks) * apart.signum();
        }
    }

    /// Whether the whole number changed.
    fn tick(&mut self) -> bool {
        if self.left == 0 {
            return false;
        }
        let before = self.now();
        self.left -= 1;
        self.value += self.step;
        self.now() != before
    }
}

/// A repeated part that is being played.
#[derive(Clone, Copy)]
struct Repeat {
    start: u16,
    /// Times still to play it, with this one. `None` is forever.
    left: Option<u8>,
    /// Which time this is, from 1.
    pass: u8,
    /// The last time that is known to be different.
    special: u8,
}

/// Vibrato or tremolo.
#[derive(Clone, Copy, Default)]
struct Wave {
    delay: u8,
    cycle: u8,
    depth: u8,
}

impl Wave {
    /// 1 to 64, or 0 when off.
    fn size(self) -> i32 {
        if self.depth == 0 { 0 } else { i32::from(self.depth & 0x3F) + 1 }
    }

    /// 0 goes up, 1 down and 2 both ways.
    fn kind(self) -> i32 {
        i32::from(self.depth >> 6).saturating_sub(1).max(0)
    }
}

/// Moves the sound from side to side.
#[derive(Clone, Copy, Default)]
struct Sway {
    step: i32,
    cycle: u8,
    left: u8,
    offset: i32,
}

type Place = (u16, Vec<(u16, Option<u8>)>);

#[derive(Default)]
struct Voice {
    at: u16,
    playing: bool,
    /// Ticks until the next note, tie or rest is read.
    left: u8,
    octave: u8,
    transpose: u8,
    detune: u8,
    program: u16,
    noise: bool,
    repeats: Vec<Repeat>,
    /// Joins notes together, and whether the first has begun.
    slur: bool,
    joining: bool,
    /// Starts notes without letting go of the one before.
    roll: bool,
    /// Whether the note will last until the next one.
    lasting: bool,

    volume: Slide,
    pan: Slide,
    sway: Sway,
    vibrato: Wave,
    tremolo: Wave,
    /// Attack, decay, sustain level and sustain rate, or -1 for the instrument's.
    envelope: [i32; 4],
    echo: bool,
    bent: bool,
    /// Whether the last note carried on from the one before.
    joined: bool,

    key: u8,
    /// The pitch of the key we write for the note, and the driver's own in 1/256.
    written: u32,
    /// The bits of the pitch that matter.
    pitch_mask: i32,
    /// Semitones at the ends of the note's pitch bend.
    bend_range: i32,
    pitch: i32,
    pitch_step: i32,
    pitch_left: u32,
    /// Semitones to slide by once the next note is read, and over how many ticks.
    slide: (u8, u32),
    /// Fine tuning of the note, in 1/128 semitones.
    tune: i32,

    open: Option<usize>,
    notes: Vec<ParsedNote>,
    /// Every change of each setting.
    lanes: BTreeMap<Param, Vec<Point>>,
    programs: Vec<Point>,
    raw: Vec<RawEvent>,
    /// When each place was first read, to notice loops.
    seen: HashMap<Place, u32>,
    /// When each place that was jumped back to was played.
    passes: HashMap<Place, Vec<u32>>,
    end: u32,
    loop_range: Option<LoopRange>,
}

/// What all voices share, and can all change.
struct Shared {
    tempo: Slide,
    echo: Slide,
    feedback: Slide,
    noise_speed: u8,
    /// Which voice began the slides of the echo's volume and feedback.
    owners: [usize; 2],
    /// Voice, tick and number of a filter to change to.
    filter: Option<(usize, u32, i32)>,
    tempos: Vec<(u32, u8)>,
}

fn value_at(lane: &[Point], tick: u32) -> Option<i32> {
    lane[..lane.partition_point(|p| p.tick <= tick)].last().map(|p| p.value)
}

fn put(lane: &mut Vec<Point>, tick: u32, value: i32) {
    let at = lane.partition_point(|p| p.tick < tick);
    match lane.get_mut(at).filter(|p| p.tick == tick) {
        Some(point) => point.value = value,
        None => lane.insert(at, Point { tick, value }),
    }
}

fn start_of(param: Param) -> i32 {
    super::params().iter().find(|s| s.param == param).map_or(0, |s| s.default)
}

pub(super) fn parse(data: Data, starts: [Option<u16>; VOICES], tables: &Tables) -> Song {
    let mut voices: [Voice; VOICES] = starts.map(|at| Voice {
        at: at.unwrap_or(0),
        playing: at.is_some(),
        left: 1,
        envelope: [-1; 4],
        ..Voice::default()
    });
    let mut shared = Shared {
        tempo: Slide { value: 256, ..Slide::default() },
        echo: Slide::default(),
        feedback: Slide::default(),
        noise_speed: 0,
        owners: [0; 2],
        filter: None,
        tempos: Vec::new(),
    };
    let mut warnings = Vec::new();
    let mut tick = 0;
    while voices.iter().any(|v| v.playing) && tick < MAX_TICKS {
        for (index, voice) in voices.iter_mut().enumerate().filter(|(_, v)| v.playing) {
            voice.tick(tick, index, data, tables, &mut shared);
        }
        if shared.tempo.tick() {
            shared.tempos.push((tick, shared.tempo.now() as u8));
        }
        if shared.echo.tick() {
            voices[shared.owners[0]].set_echo(tick, shared.echo.now());
        }
        if shared.feedback.tick() {
            let value = shared.feedback.now();
            put(voices[shared.owners[1]].lanes.entry(Param::EchoFeedback).or_default(), tick, value);
        }
        if let Some((owner, _, number)) = shared.filter.take_if(|(_, at, _)| *at <= tick) {
            put(voices[owner].lanes.entry(Param::EchoFilter).or_default(), tick, number);
        }
        tick += 1;
    }
    for (i, voice) in voices.iter_mut().enumerate().filter(|(_, v)| v.playing) {
        voice.stop(tick);
        warnings.push(format!("has no end in track {}", i + 1));
    }

    let end = voices.iter().map(|v| v.end).max().unwrap_or(0);
    let bpm = |tempo: u8| f64::from(tempo.max(1)) / 256.0 * FRAME_RATE * 60.0 / f64::from(TICKS_PER_QUARTER);
    let mut tempo: Vec<TempoPoint> = Vec::new();
    for (tick, value) in shared.tempos.into_iter().filter(|(tick, _)| *tick < end.max(1)) {
        let point = TempoPoint { tick, bpm: bpm(value) };
        match tempo.last_mut().filter(|last| last.tick == tick) {
            Some(last) => *last = point,
            None => tempo.push(point),
        }
    }
    if tempo.first().is_none_or(|t| t.tick > 0) {
        tempo.insert(0, TempoPoint { tick: 0, bpm: bpm(1) });
    }
    Song { tracks: voices.into_iter().map(Voice::finish).collect(), tempo, warnings }
}

impl Voice {
    fn set_echo(&mut self, tick: u32, value: i32) {
        for param in [Param::EchoLeft, Param::EchoRight] {
            put(self.lanes.entry(param).or_default(), tick, value);
        }
    }

    fn note_ends(&mut self, tick: u32) {
        if let Some(note) = self.open.take() {
            let note = &mut self.notes[note];
            note.length = (tick - note.start).max(1);
        }
    }

    fn stop(&mut self, tick: u32) {
        self.note_ends(tick);
        self.playing = false;
        if self.loop_range.is_none() {
            self.end = tick;
        }
    }

    fn tick(&mut self, tick: u32, index: usize, data: Data, tables: &Tables, shared: &mut Shared) {
        self.left = self.left.wrapping_sub(1);
        if self.left == 0 {
            let mut budget = MAX_COMMANDS;
            let code = loop {
                let place = (self.at, self.repeats.iter().map(|r| (r.start, r.left)).collect());
                self.seen.entry(place).or_insert(tick);
                let code = data.u8(self.at);
                self.at = self.at.wrapping_add(1);
                if code < FIRST_COMMAND {
                    break code;
                }
                budget -= 1;
                self.command(code, tick, index, data, shared);
                if budget == 0 {
                    self.stop(tick);
                }
                if !self.playing {
                    return;
                }
            };
            if self.left == 0 {
                self.left = tables.lengths[usize::from(code % LENGTHS)];
            }
            let kind = code / LENGTHS;
            if kind < TIE {
                self.note(kind, tick, tables);
            }
            self.look_ahead(data);
            self.begin_slide(tables);
        } else if self.left == 2 && !self.lasting {
            self.note_ends(tick);
        }
        self.volume.tick();
        self.pan.tick();
        if self.pitch_left > 0 {
            self.pitch_left -= 1;
            self.pitch += self.pitch_step;
        }
        if self.sway.step != 0 {
            self.sway.offset += self.sway.step;
            self.sway.left = self.sway.left.wrapping_sub(1);
            if self.sway.left == 0 {
                self.sway.step = -self.sway.step;
                self.sway.left = self.sway.cycle;
            }
        }
        self.write_down(tick, shared);
    }

    fn note(&mut self, kind: u8, tick: u32, tables: &Tables) {
        let touching = self.open.is_some();
        self.note_ends(tick);
        let whole = self.octave.wrapping_mul(12).wrapping_add(kind).wrapping_add(self.transpose);
        // The driver counts from 10 semitones up.
        self.key = whole.wrapping_sub(LOWEST_KEY);
        self.pitch = i32::from(tables.pitch(self.key, self.program, self.detune)) << 8;
        let full = |key: u8, detune| tables.full_pitch(key, self.program, detune).max(1);
        // The chip only takes 14 bits of the pitch, but that's after adding the vibrato.
        self.pitch_mask = if self.vibrato.depth > 0 { 0xFFFF } else { 0x3FFF };
        let from = f64::from(self.heard());
        let to = tables.pitch(self.key.wrapping_add(self.slide.0), self.program, self.detune);
        let wraps = (self.pitch >> 8).max(to.into()) > self.pitch_mask;
        let semitones = (f64::from(to.max(1)) / from).log2().abs() * 12.0;
        let far = self.slide.0 != 0 && (wraps || semitones > f64::from(BEND_RANGE - 1));
        let key =
            if (LOWEST_KEY..128).contains(&whole) && full(self.key, self.detune) <= self.pitch_mask as u32 {
                self.key
            } else {
                // Sound effects use keys so high that their pitch starts over from 0.
                let apart = |key: &u8| (f64::from(full(*key, self.detune)) / from).log2().abs();
                (0..128 - LOWEST_KEY).min_by(|a, b| apart(a).total_cmp(&apart(b))).unwrap_or(0)
            };
        let (plain, written) = (full(key, 0), full(key, self.detune));
        let apart = (f64::from(written) / f64::from(plain)).log2() * 12.0 * 128.0;
        self.tune = (apart.round() as i32).clamp(-128, 127);
        self.written = written;
        self.bend_range = if far { FAR_BEND_RANGE } else { BEND_RANGE };
        (self.pitch_step, self.pitch_left) = (0, 0);
        self.joined = self.slur && !self.roll && self.joining && touching;
        self.joining |= self.slur && !self.roll;
        self.open = Some(self.notes.len());
        self.notes.push(ParsedNote {
            start: tick,
            length: 1,
            key: key + LOWEST_KEY,
            velocity: 127,
            program: None,
        });
    }

    /// The pitch now, for dividing by.
    fn heard(&self) -> i32 {
        (self.pitch >> 8 & self.pitch_mask).max(1)
    }

    fn begin_slide(&mut self, tables: &Tables) {
        let (by, ticks) = std::mem::take(&mut self.slide);
        if by == 0 {
            return;
        }
        self.key = self.key.wrapping_add(by);
        let target = i32::from(tables.pitch(self.key, self.program, self.detune));
        let apart = target - (self.pitch >> 8);
        self.pitch &= !0xFF;
        self.pitch_step = (i64::from(apart.abs()) * 256 / i64::from(ticks)) as i32 * apart.signum();
        self.pitch_left = ticks;
    }

    /// Finds what comes after this note, which decides whether to let go of it early.
    /// Commands that end a slur work from here.
    fn look_ahead(&mut self, data: Data) {
        let mut at = self.at;
        let mut depth = self.repeats.len();
        let mut next = END;
        for _ in 0..MAX_COMMANDS {
            let code = data.u8(at);
            if code < FIRST_COMMAND || code == END {
                next = code;
                break;
            }
            at = at.wrapping_add(1);
            let repeat = depth.checked_sub(1).map(|i| self.repeats[i]);
            match code {
                0xF6 => at = data.u16(at),
                0xE3 => match repeat {
                    Some(repeat) if repeat.left == Some(1) => depth -= 1,
                    Some(repeat) => at = repeat.start,
                    None => {}
                },
                0xF5 => {
                    let here = repeat.filter(|r| r.pass == data.u8(at));
                    if let Some(repeat) = here {
                        depth -= usize::from(repeat.left == Some(1));
                        at = data.u16(at.wrapping_add(1));
                    } else {
                        at = at.wrapping_add(3);
                    }
                }
                0xE5 => self.slur = false,
                0xE7 => self.roll = false,
                0xDC => {
                    (self.slur, self.roll) = (false, false);
                    at = at.wrapping_add(1);
                }
                _ => at = at.wrapping_add(ARGUMENTS[usize::from(code - FIRST_COMMAND)].into()),
            }
        }
        if next >= REST * LENGTHS {
            (self.slur, self.roll) = (false, false);
        }
        let tie = (TIE * LENGTHS..REST * LENGTHS).contains(&next);
        self.lasting = tie || self.slur || self.roll;
    }

    fn command(&mut self, code: u8, tick: u32, index: usize, data: Data, shared: &mut Shared) {
        let length = ARGUMENTS[usize::from(code - FIRST_COMMAND)];
        let [a, b, c] =
            [0, 1, 2].map(|i| if i < length { data.u8(self.at.wrapping_add(i.into())) } else { 0 });
        let start = self.at.wrapping_sub(1);
        self.at = self.at.wrapping_add(length.into());
        match code {
            0xC4 => self.volume.set((a & 0x7F).into()),
            0xC5 => self.volume.to(a, (b & 0x7F).into()),
            0xC6 => self.pan.set((a << 1).into()),
            0xC7 => self.pan.to(a, (b << 1).into()),
            0xC8 => self.slide = (b, u32::from(a) + 1),
            0xC9 | 0xCA => {
                self.vibrato = Wave { delay: a, cycle: b, depth: c };
                // Starts again even if nothing changed.
                put(self.lanes.entry(Param::ModDepth).or_default(), tick, self.vibrato.size());
            }
            0xCB | 0xCC => {
                self.tremolo = Wave { delay: a, cycle: b, depth: c };
                put(self.lanes.entry(Param::TremoloDepth).or_default(), tick, self.tremolo.size());
            }
            0xCD => {
                let cycle = match a.wrapping_add(1) & 0xFE {
                    0 if a == 0 => 2,
                    cycle => cycle,
                };
                let half = if cycle == 0 { 128 } else { cycle / 2 };
                let size = i32::from(if b & 0x80 != 0 { !b & 0x7F } else { b });
                let step = if half == 128 { size } else { size * 256 / i32::from(half) }.max(1);
                let step = if b & 0x80 != 0 { -step } else { step };
                self.sway = Sway { step, cycle, left: half, offset: 0 };
            }
            0xCE => self.sway = Sway::default(),
            0xCF => shared.noise_speed = a & 0x1F,
            0xD0 | 0xD1 => self.noise = code == 0xD0,
            0xD2 | 0xD3 => self.bent = code == 0xD2,
            0xD4 | 0xD5 => self.echo = code == 0xD4,
            0xD6 => self.octave = a,
            0xD7 => self.octave = self.octave.wrapping_add(1),
            0xD8 => self.octave = self.octave.wrapping_sub(1),
            0xD9 => self.transpose = a,
            0xDA => self.transpose = self.transpose.wrapping_add(a),
            0xDB => self.detune = a,
            0xDC => {
                self.program = a.into();
                self.envelope = [-1; 4];
            }
            0xDD => self.envelope[0] = (a & 15).into(),
            0xDE => self.envelope[1] = (a & 7).into(),
            0xDF => self.envelope[2] = (a & 7).into(),
            0xE0 => self.envelope[3] = (a & 31).into(),
            0xE1 => self.envelope = [-1; 4],
            0xE2 => {
                if self.repeats.len() == MAX_REPEATS {
                    self.repeats.remove(0);
                }
                let left = (a > 0).then(|| a.saturating_add(1));
                self.repeats.push(Repeat { start: self.at, left, pass: 1, special: 0 });
            }
            0xE3 => {
                let Some(repeat) = self.repeats.last_mut() else { return };
                repeat.pass = repeat.pass.wrapping_add(1);
                match &mut repeat.left {
                    Some(1) => {
                        self.repeats.pop();
                    }
                    Some(left) => {
                        *left -= 1;
                        self.at = repeat.start;
                    }
                    None => {
                        let (start, done) = (repeat.start, repeat.pass > repeat.special);
                        self.jump(start, tick, done);
                    }
                }
            }
            0xE4 => (self.slur, self.joining, self.roll) = (true, false, false),
            0xE6 => (self.roll, self.slur) = (true, false),
            0xE8 => self.left = a,
            0xF0 => {
                shared.tempo.set(a.into());
                shared.tempos.push((tick, a));
            }
            0xF1 => {
                shared.tempo.to(a, b.into());
                shared.tempos.push((tick, shared.tempo.now() as u8));
            }
            0xF2 => {
                shared.echo.set((a as i8 >> 1).into());
                self.set_echo(tick, shared.echo.now());
            }
            0xF3 => {
                shared.echo.to(a, (b as i8 >> 1).into());
                shared.owners[0] = index;
                self.set_echo(tick, shared.echo.now());
            }
            0xF4 => put(self.lanes.entry(Param::MasterVolume).or_default(), tick, a.into()),
            0xF5 => {
                let target = u16::from_le_bytes([b, c]);
                let Some(repeat) = self.repeats.last_mut() else { return };
                repeat.special = repeat.special.max(a);
                if repeat.pass == a {
                    if repeat.left == Some(1) {
                        self.repeats.pop();
                    }
                    self.jump(target, tick, true);
                }
            }
            0xF6 => self.jump(u16::from_le_bytes([a, b]), tick, true),
            0xF7 => {
                shared.feedback.to(a, (b as i8).into());
                shared.owners[1] = index;
                let value = shared.feedback.now();
                put(self.lanes.entry(Param::EchoFeedback).or_default(), tick, value);
            }
            // Each part of the filter moves on its own. Change halfway instead.
            0xF8 => shared.filter = Some((index, tick + u32::from(a) / 2, (b & 3).into())),
            0xF9..=0xFC => {
                let label = match code {
                    0xF9 => "Tell the game",
                    0xFA => "Clear what the game was told",
                    0xFB => "Ignore the song's volume",
                    _ => "Jump if the game says so",
                };
                let bytes = (0..=u16::from(length)).map(|i| data.u8(start.wrapping_add(i))).collect();
                self.raw.push(RawEvent { tick, label: label.into(), bytes });
            }
            // These only work with the command that comes before the next note.
            0xE5 | 0xE7 => {}
            _ => self.stop(tick),
        }
    }

    /// Goes to another place, and stops if it's a loop that has nothing new to play.
    fn jump(&mut self, to: u16, tick: u32, may_loop: bool) {
        self.at = to;
        let place = (to, self.repeats.iter().map(|r| (r.start, r.left)).collect());
        let Some(first) = self.seen.get(&place).copied().filter(|_| may_loop) else { return };
        let passes = self.passes.entry(place).or_insert_with(|| vec![first]);
        if passes.last() == Some(&tick) {
            // It would go round forever without playing anything.
            self.stop(tick);
            return;
        }
        passes.push(tick);
        let (count, &[.., start, end, again]) = (passes.len(), &passes[..]) else { return };
        if count > MAX_PASSES || self.alike(start, end, again) {
            self.loop_range = Some(LoopRange { start, end });
            self.end = end;
            self.stop(tick);
        }
    }

    /// Whether two times round a loop play the same.
    fn alike(&self, start: u32, end: u32, again: u32) -> bool {
        let part = |from: u32, to: u32| {
            let notes = self.notes.iter().filter(move |n| (from..to).contains(&n.start));
            notes.map(move |n| (n.start - from, n.key))
        };
        let mut lanes = self.lanes.values().chain([&self.programs]);
        end - start == again - end
            && part(start, end).eq(part(end, again))
            && lanes.all(|lane| value_at(lane, start) == value_at(lane, end))
    }

    /// Notes the settings that changed on this tick.
    fn write_down(&mut self, tick: u32, shared: &Shared) {
        let pan = (self.pan.now() + (self.sway.offset >> 8)).clamp(0, 255) / 2 - 64;
        let bend = (f64::from(self.heard()) / f64::from(self.written.max(1))).log2() * 12.0;
        let bend = self.open.map(|_| {
            ((bend * f64::from(256 * BEND_RANGE) / f64::from(self.bend_range.max(1))).round() as i32)
                .clamp(-MAX_BEND - 1, MAX_BEND)
        });
        let wave = |wave: Wave, value: i32| (wave.depth > 0).then_some(value);
        let settings = [
            (Param::Volume, Some(self.volume.now())),
            (Param::Pan, Some(pan)),
            (Param::BendRange, self.open.map(|_| self.bend_range)),
            (Param::PitchBend, bend),
            (Param::Tune, self.open.map(|_| self.tune)),
            (Param::ModDepth, Some(self.vibrato.size())),
            (Param::ModType, wave(self.vibrato, self.vibrato.kind())),
            (Param::LfoDelay, wave(self.vibrato, self.vibrato.delay.into())),
            (Param::LfoSpeed, wave(self.vibrato, self.vibrato.cycle.into())),
            (Param::TremoloDepth, Some(self.tremolo.size())),
            (Param::TremoloType, wave(self.tremolo, self.tremolo.kind())),
            (Param::TremoloDelay, wave(self.tremolo, self.tremolo.delay.into())),
            (Param::TremoloSpeed, wave(self.tremolo, self.tremolo.cycle.into())),
            (Param::Attack, Some(self.envelope[0])),
            (Param::Decay, Some(self.envelope[1])),
            (Param::Sustain, Some(self.envelope[2])),
            (Param::Release, Some(self.envelope[3])),
            (Param::EchoSend, Some(self.echo.into())),
            (Param::PitchModulation, Some(self.bent.into())),
        ];
        for (param, value) in settings {
            let Some(value) = value else { continue };
            let before = self.lanes.get(&param).and_then(|lane| lane.last()).map(|p| p.value);
            if before.unwrap_or_else(|| start_of(param)) != value {
                put(self.lanes.entry(param).or_default(), tick, value);
            }
        }
        if self.open.is_some_and(|i| self.notes[i].start == tick) {
            let on = value_at(self.lanes.get(&Param::Legato).map_or(&[], |l| l), tick) == Some(1);
            if on != self.joined {
                let value = self.joined.into();
                put(self.lanes.entry(Param::Legato).or_default(), tick, value);
            }
        }
        let noise = NOISE | u16::from(shared.noise_speed) << 8;
        let program = i32::from(if self.noise { noise | self.program } else { self.program });
        if self.programs.last().is_none_or(|p| p.value != program) {
            self.programs.push(Point { tick, value: program });
        }
    }

    fn finish(mut self) -> ParsedTrack {
        if let Some(LoopRange { start, end }) = self.loop_range {
            let lanes = self.lanes.iter_mut().map(|(param, lane)| (start_of(*param), lane));
            for (default, lane) in lanes.chain([(0, &mut self.programs)]) {
                let value = |tick| value_at(lane, tick).unwrap_or(default);
                let (first, last, next) = (value(start), value(end - 1), value(end));
                // Something the game sets at the start of each pass may not have been a
                // change the first time.
                if last != first && next == first {
                    put(lane, start, first);
                }
                lane.retain(|p| p.tick < end);
            }
            self.notes.retain(|n| n.start < end);
            self.raw.retain(|r| r.tick < end);
        }
        self.lanes.retain(|_, lane| !lane.is_empty());
        ParsedTrack {
            notes: self.notes,
            programs: self.programs.iter().map(|p| (p.tick, p.value as u16)).collect(),
            automation: self.lanes,
            raw: self.raw,
            loop_range: self.loop_range,
            end: self.end,
            ..ParsedTrack::default()
        }
    }
}
