//! Plays a song's data the way the driver does, tick by tick, and writes down what
//! happens as notes and settings.
//!
//! A song is a list of patterns, each with one stream of commands for each of the
//! eight voices. The driver's fades and slides are written out step by step.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use cartwright_core::{LoopRange, Param, Point, RawEvent, TempoPoint};

use super::driver::Driver;
use crate::parsed::{ParsedNote, ParsedTrack};
use crate::snes::upload::Memory;

pub(super) const VOICES: usize = 8;
/// What the driver calls key 0, as a MIDI key.
pub(super) const LOWEST_KEY: u8 = 24;
/// Drum kits are numbered from here, plus the first instrument they use.
pub(super) const DRUM_KITS: u16 = 0x100;
/// What plays the first drum, in all but the first version.
const FIRST_DRUM: u8 = 0xCA;
/// MIDI key of a kit's first drum.
pub(super) const FIRST_DRUM_KEY: u8 = 36;
/// Pitch bends count in 1/256 semitones with this range.
pub(super) const BEND_RANGE: i32 = 32;
pub(super) const MAX_BEND: i32 = BEND_RANGE * 256 - 1;
const WIDEST_BEND: i32 = 127;
/// The driver counts 500 times a second, adding the tempo each time, and a tick
/// passes every 256.
const TICKS_PER_MINUTE: f64 = 500.0 * 60.0 / 256.0;

const MAX_TICKS: u32 = 60_000;
/// Times to go round a song, waiting for it to repeat exactly.
const MAX_PASSES: usize = 8;
const MAX_PATTERNS: usize = 2_000;
/// Commands a song may use in all. Real ones need far fewer.
const MAX_COMMANDS: usize = 300_000;
const DEFAULT_MASTER: u8 = 0xC0;

pub(super) fn bpm(tempo: u8, ticks_per_quarter: u16) -> f64 {
    f64::from(tempo.max(1)) * TICKS_PER_MINUTE / f64::from(ticks_per_quarter)
}

pub(super) struct Song {
    pub tracks: Vec<ParsedTrack>,
    /// In the driver's units.
    pub tempo: Vec<(u32, u8)>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Command {
    Instrument,
    Pan,
    PanFade,
    Vibrato,
    VibratoOff,
    MasterVolume,
    MasterFade,
    Tempo,
    TempoFade,
    TransposeAll,
    Transpose,
    Tremolo,
    TremoloOff,
    Volume,
    VolumeFade,
    Call,
    VibratoFade,
    SlideTo,
    SlideFrom,
    SlideOff,
    Tune,
    EchoOn,
    EchoOff,
    EchoSetup,
    EchoFade,
    /// Bends the note before it, so only looked for after a note.
    PitchSlide,
    Drums,
    Other,
}

use Command::*;

const STANDARD: [(Command, u8); 31] = [
    (Instrument, 1),
    (Pan, 1),
    (PanFade, 2),
    (Vibrato, 3),
    (VibratoOff, 0),
    (MasterVolume, 1),
    (MasterFade, 2),
    (Tempo, 1),
    (TempoFade, 2),
    (TransposeAll, 1),
    (Transpose, 1),
    (Tremolo, 3),
    (TremoloOff, 0),
    (Volume, 1),
    (VolumeFade, 2),
    (Call, 3),
    (VibratoFade, 1),
    (SlideTo, 3),
    (SlideFrom, 3),
    (SlideOff, 0),
    (Tune, 1),
    (EchoOn, 3),
    (EchoOff, 0),
    (EchoSetup, 3),
    (EchoFade, 3),
    (PitchSlide, 3),
    (Drums, 1),
    (Other, 2),
    (Other, 0),
    (Other, 0),
    (Other, 0),
];

const EARLY: [(Command, u8); 25] = [
    (Instrument, 1),
    (Pan, 1),
    (PanFade, 2),
    (PitchSlide, 3),
    (Vibrato, 3),
    (VibratoOff, 0),
    (MasterVolume, 1),
    (MasterFade, 2),
    (Tempo, 1),
    (TempoFade, 2),
    (TransposeAll, 1),
    (Tremolo, 3),
    (TremoloOff, 0),
    (Volume, 1),
    (VolumeFade, 2),
    (Call, 3),
    (VibratoFade, 1),
    (SlideTo, 3),
    (SlideFrom, 3),
    (Other, 0),
    (Tune, 1),
    (EchoOn, 3),
    (EchoOff, 0),
    (EchoSetup, 3),
    (EchoFade, 3),
];

/// What the bytes from 0x80 up mean.
struct Dialect {
    tie: u8,
    rest: u8,
    commands: u8,
    list: &'static [(Command, u8)],
}

impl Dialect {
    fn of(driver: &Driver) -> Self {
        if driver.early {
            Self { tie: 0xC6, rest: 0xC7, commands: 0xDA, list: &EARLY }
        } else {
            Self { tie: 0xC8, rest: 0xC9, commands: 0xE0, list: &STANDARD }
        }
    }

    fn command(&self, byte: u8) -> Option<(Command, u8)> {
        self.list.get(usize::from(byte.checked_sub(self.commands)?)).copied()
    }
}

/// A value moving in even steps, in 1/256 units.
#[derive(Clone, Copy, Debug, Default)]
struct Fade {
    value: i32,
    step: i32,
    left: u8,
    target: u8,
}

impl Fade {
    fn at(value: u8) -> Self {
        Self { value: i32::from(value) << 8, ..Self::default() }
    }

    fn whole(self) -> i32 {
        self.value >> 8
    }

    /// Steps are rounded towards zero, and count from the whole part.
    fn start(&mut self, length: u8, target: u8) {
        self.step = slope(i32::from(target) - self.whole(), length);
        self.left = length;
        self.target = target;
    }

    /// Whether it moved. Some drivers forget to end exactly on the target.
    fn advance(&mut self, exact: bool) -> bool {
        if self.left == 0 {
            return false;
        }
        self.left -= 1;
        self.value =
            if exact && self.left == 0 { i32::from(self.target) << 8 } else { self.value + self.step };
        true
    }
}

fn slope(distance: i32, length: u8) -> i32 {
    (distance << 8) / i32::from(length.max(1))
}

/// The part of a voice's state that is written into its notes.
#[derive(Clone, Copy, Debug, Default)]
struct Baked {
    duration: u8,
    gate: u8,
    velocity: u8,
    instrument: u8,
    transpose: u8,
    /// Length, delay and distance of the slide each note begins with.
    slide: Option<(u8, u8, u8, bool)>,
}

struct Voice {
    at: u16,
    active: bool,
    /// Ticks until the next command, and until the note is let go.
    wait: u8,
    gate_left: u8,
    baked: Baked,
    /// Where a repeated section begins, where to go after it, and turns left.
    section: u16,
    back: u16,
    turns: u8,
    volume: Fade,
    pan: Fade,
    /// Sides with the wave upside down, as [`Param::Surround`].
    surround: i32,
    tremolo: bool,
    /// Wider during notes that slide further than usual.
    bend_range: i32,
    /// Number of the note sounding now, and the driver's number for its loudness.
    held: Option<usize>,
    loudness: u8,
    key: i32,
    /// Fine tuning, as set last and as the note began with.
    tune: u8,
    key_tune: u8,
    vibrato: bool,
    /// Whether a note has begun since the last rest.
    fading: bool,
    /// Ticks on which vibrato and slides stand still.
    stalls: BTreeSet<u32>,
    /// How far the note is bent, in 1/256 semitones, and where the slide is going.
    bend: i32,
    bend_step: i32,
    bend_left: u8,
    bend_delay: u8,
    bend_target: i32,
    /// Ticks from which the pitch moves smoothly.
    bend_starts: BTreeSet<u32>,
    track: ParsedTrack,
}

struct Player<'a> {
    memory: &'a Memory,
    driver: &'a Driver,
    dialect: Dialect,
    voices: Vec<Voice>,
    tick: u32,
    order: u16,
    repeat: u8,
    transpose: u8,
    drums: u8,
    master: Fade,
    tempo: Fade,
    echo: [Fade; 2],
    echo_mask: u8,
    tempo_changes: Vec<(u32, u8)>,
    /// Voice that last changed something for the whole song.
    speaker: usize,
    budget: usize,
    warnings: Vec<String>,
}

/// Reads the song whose list of patterns is at `order`.
pub(super) fn parse(memory: &Memory, driver: &Driver, order: u16) -> Song {
    let voice = |_| Voice {
        at: 0,
        active: false,
        wait: 1,
        gate_left: 0,
        baked: Baked { duration: 24, gate: 0xFC, velocity: 0xFC, ..Baked::default() },
        section: 0,
        back: 0,
        turns: 0,
        volume: Fade::at(0xFF),
        pan: Fade::at(10),
        surround: 0,
        tremolo: false,
        bend_range: BEND_RANGE,
        held: None,
        loudness: 0,
        key: 0,
        tune: 0,
        key_tune: 0,
        vibrato: false,
        fading: false,
        stalls: BTreeSet::new(),
        bend: 0,
        bend_step: 0,
        bend_left: 0,
        bend_delay: 0,
        bend_target: 0,
        bend_starts: BTreeSet::new(),
        track: ParsedTrack::default(),
    };
    let start = if driver.early { 0x36 } else { 0x20 };
    let mut player = Player {
        memory,
        driver,
        dialect: Dialect::of(driver),
        voices: (0..VOICES).map(voice).collect(),
        tick: 0,
        order,
        repeat: 0,
        transpose: 0,
        drums: 0,
        master: Fade::at(DEFAULT_MASTER),
        tempo: Fade::at(start),
        echo: [Fade::default(); 2],
        echo_mask: 0,
        tempo_changes: vec![(0, start)],
        speaker: 0,
        budget: MAX_COMMANDS,
        warnings: Vec::new(),
    };
    let loop_range = player.run();
    player.finish(loop_range)
}

impl Player<'_> {
    fn run(&mut self) -> Option<LoopRange> {
        // Where the song was in its list, and when.
        let mut seen: HashMap<(u16, u8), u32> = HashMap::new();
        let mut passes: Vec<LoopRange> = Vec::new();
        let mut patterns = 0;
        loop {
            // The next pattern, following jumps in the list.
            let mut jumps = 0;
            let pattern = loop {
                let here = self.order;
                let value = self.memory.u16(here);
                self.order = here.wrapping_add(2);
                if value == 0 || self.memory.origin(here).is_none() {
                    return None;
                }
                if value >= 0x100 {
                    let now = self.tick;
                    // After repeating for ever the count is as good as at the start.
                    let place = (here, if self.repeat > 0x80 { 0 } else { self.repeat });
                    if let Some(start) = seen.insert(place, now)
                        && start < now
                    {
                        let pass = LoopRange { start, end: now };
                        // The first time round may differ, as voices keep whatever
                        // was set last, and slow fades can take a few times to end.
                        // So go round until nothing changes.
                        if let Some(last) = passes.last().copied()
                            && last.end == pass.start
                            && self.passes_match(last, pass)
                        {
                            self.cut(last.end);
                            return Some(last);
                        }
                        passes.push(pass);
                        if passes.len() == MAX_PASSES {
                            return self.settle(&passes);
                        }
                        seen = HashMap::from([(place, now)]);
                    }
                    break value;
                }
                // Go back this many times, or for ever if it's a large number.
                self.repeat = self.repeat.wrapping_sub(1);
                if self.repeat >= 0x80 {
                    self.repeat = value as u8;
                }
                let target = self.memory.u16(self.order);
                self.order = if self.repeat == 0 { self.order.wrapping_add(2) } else { target };
                jumps += 1;
                if jumps > 300 {
                    self.warnings.push("the list of patterns goes nowhere".into());
                    return None;
                }
            };
            patterns += 1;
            if patterns > MAX_PATTERNS || self.tick >= MAX_TICKS || self.budget == 0 {
                if !passes.is_empty() {
                    return self.settle(&passes);
                }
                self.warnings.push("never ends or repeats; cut short".into());
                return None;
            }
            self.begin_pattern(pattern);
            while self.play_tick() {
                if self.tick >= MAX_TICKS || self.budget == 0 {
                    break;
                }
            }
        }
    }

    /// For songs where every time round is different: the second time has to do.
    fn settle(&mut self, passes: &[LoopRange]) -> Option<LoopRange> {
        let pass = *passes.get(1).or(passes.first())?;
        self.cut(pass.end);
        Some(pass)
    }

    fn passes_match(&self, first: LoopRange, second: LoopRange) -> bool {
        let shift = second.start - first.start;
        // The tempo that the song begins with counts as a change too.
        let tempo = |range: LoopRange| {
            let inside =
                self.tempo_changes.iter().filter(move |(t, _)| (range.start + 1..range.end).contains(t));
            let before =
                self.tempo_changes.iter().rfind(move |(t, _)| *t <= range.start).map(|(_, tempo)| (0, tempo));
            before.into_iter().chain(inside.map(move |(tick, tempo)| (tick - range.start, tempo)))
        };
        shift == second.end - second.start
            && tempo(first).eq(tempo(second))
            && self.voices.iter().all(|voice| {
                // Every note has a program change of its own at this point.
                let all = voice.track.notes.iter().zip(&voice.track.programs);
                let within = |range: LoopRange| {
                    all.clone()
                        .filter(move |(n, _)| (range.start..range.end).contains(&n.start))
                        .map(move |(n, p)| (n.start - range.start, n.length, n.key, n.velocity, p.1))
                };
                // Fades may run on from one pass into the next.
                let lanes = voice.track.automation.values().all(|lane| {
                    let within = |range: LoopRange| {
                        let inside = lane.iter().filter(move |p| (range.start..range.end).contains(&p.tick));
                        inside.map(move |p| (p.tick - range.start, p.value))
                    };
                    within(first).eq(within(second))
                });
                lanes && within(first).eq(within(second))
            })
    }

    /// Forgets everything from here on.
    fn cut(&mut self, end: u32) {
        self.tick = end;
        self.tempo_changes.retain(|(tick, _)| *tick < end);
        for voice in &mut self.voices {
            let track = &mut voice.track;
            track.notes.retain(|n| n.start < end);
            track.programs.retain(|(tick, _)| *tick < end);
            track.raw.retain(|e| e.tick < end);
            track.automation.values_mut().for_each(|lane| lane.retain(|p| p.tick < end));
            voice.held = None;
        }
    }

    fn begin_pattern(&mut self, at: u16) {
        for (i, voice) in (0..).zip(&mut self.voices) {
            voice.at = self.memory.u16(at.wrapping_add(i * 2));
            voice.active = voice.at >= 0x100;
            voice.wait = 1;
            // The first version lets these carry on.
            if !self.driver.early {
                voice.turns = 0;
                voice.volume.left = 0;
                voice.pan.left = 0;
            }
        }
    }

    /// False at the end of the pattern, in which case the tick is still to be played.
    fn play_tick(&mut self) -> bool {
        for index in 0..VOICES {
            if !self.voices[index].active {
                continue;
            }
            let voice = &mut self.voices[index];
            voice.wait = voice.wait.wrapping_sub(1);
            if voice.wait == 0 {
                if !self.read_commands(index) {
                    return false;
                }
                // The first version only looks for a slide on the next tick.
                if !self.driver.early {
                    self.look_for_slide(index);
                }
            } else {
                self.sustain(index);
            }
        }
        if self.tempo.advance(true) {
            self.note_tempo();
        }
        let speaker = self.speaker;
        for (echo, param) in self.echo.iter_mut().zip([Param::EchoLeft, Param::EchoRight]) {
            let before = *echo;
            if echo.advance(true) {
                if self.driver.early && echo.left == 0 {
                    // The first version forgets the last step.
                    echo.value = before.whole() << 8;
                }
                let value = i32::from(echo.whole() as u8 as i8);
                self.voices[speaker].track.set(param, self.tick, value);
            }
        }
        if self.master.advance(true) {
            self.voices[speaker].track.set(Param::MasterVolume, self.tick, self.master.whole());
        }
        let exact = !self.driver.loose_fades;
        for voice in self.voices.iter_mut().filter(|v| v.active) {
            if voice.volume.advance(exact) | voice.pan.advance(exact) {
                voice.write_levels(self.tick);
            }
        }
        self.tick += 1;
        true
    }

    fn byte(&mut self, index: usize) -> u8 {
        self.budget = self.budget.saturating_sub(1);
        let at = &mut self.voices[index].at;
        let byte = self.memory.u8(*at);
        *at = at.wrapping_add(1);
        byte
    }

    /// Reads up to the next note or rest. False at the end of the pattern.
    fn read_commands(&mut self, index: usize) -> bool {
        loop {
            if self.budget == 0 {
                return false;
            }
            let mut byte = self.byte(index);
            if byte == 0 {
                let voice = &mut self.voices[index];
                if voice.turns == 0 {
                    return false;
                }
                voice.turns -= 1;
                voice.at = if voice.turns == 0 { voice.back } else { voice.section };
                continue;
            }
            if byte < 0x80 {
                self.voices[index].baked.duration = byte;
                byte = self.byte(index);
                if byte < 0x80 {
                    let gate = self.memory.u8(self.driver.gates.wrapping_add(u16::from(byte >> 4 & 7)));
                    let velocity = self.memory.u8(self.driver.velocities.wrapping_add(u16::from(byte & 15)));
                    let baked = &mut self.voices[index].baked;
                    (baked.gate, baked.velocity) = (gate, velocity);
                    self.voices[index].levels_changed(self.tick, self.driver.early);
                    byte = self.byte(index);
                }
            }
            if byte >= self.dialect.commands {
                self.command(index, byte);
                continue;
            }
            self.play_note(index, byte);
            let voice = &mut self.voices[index];
            voice.wait = voice.baked.duration;
            voice.gate_left =
                ((u16::from(voice.baked.duration) * u16::from(voice.baked.gate)) >> 8).max(1) as u8;
            return true;
        }
    }

    fn command(&mut self, index: usize, byte: u8) {
        let Some((command, length)) = self.dialect.command(byte) else { return };
        let mut arguments = [0u8; 3];
        for argument in arguments.iter_mut().take(length.into()) {
            *argument = self.byte(index);
        }
        let [a, b, c] = arguments;
        // The first version always plays slightly faster than songs ask for, because
        // of a sum that forgets to clear the carry.
        let hurry = u8::from(self.driver.early);
        let tick = self.tick;
        let voice = &mut self.voices[index];
        let mut set = |param, value: i32| voice.track.set(param, tick, value);
        match command {
            // Numbers that high are for drums, as in notes.
            Instrument if a >= 0x80 && !self.driver.early => {
                voice.baked.instrument = a.wrapping_sub(FIRST_DRUM).wrapping_add(self.drums);
            }
            Instrument => voice.baked.instrument = a,
            Pan => {
                voice.pan.value = i32::from(a & 0x1F) << 8;
                let bits = if self.driver.early { a & 0xC0 } else { a };
                // The top bit is for the left side.
                voice.surround = i32::from(bits >> 7 | (bits >> 6 & 1) << 1);
                voice.pan.left = 0;
                voice.levels_changed(tick, self.driver.early);
            }
            PanFade => voice.pan.start(a, b),
            Vibrato => {
                voice.vibrato = c > 0;
                set(Param::LfoDelay, a.into());
                set(Param::LfoSpeed, b.into());
                set(Param::ModDepth, c.into());
                set(Param::LfoFade, 0);
            }
            VibratoOff => {
                voice.vibrato = false;
                set(Param::ModDepth, 0);
            }
            VibratoFade => set(Param::LfoFade, a.into()),
            Tremolo => {
                voice.tremolo = c > 0;
                set(Param::TremoloDelay, a.into());
                set(Param::TremoloSpeed, b.into());
                set(Param::TremoloDepth, c.into());
            }
            TremoloOff => {
                voice.tremolo = false;
                set(Param::TremoloDepth, 0);
            }
            Volume => {
                voice.volume.value = i32::from(a) << 8;
                voice.levels_changed(tick, self.driver.early);
            }
            VolumeFade => voice.volume.start(a, b),
            Transpose => voice.baked.transpose = a,
            Tune => {
                voice.tune = a;
                set(Param::Tune, a.into());
            }
            SlideTo => voice.baked.slide = (b != 0).then_some((b, a, c, true)),
            SlideFrom => voice.baked.slide = (b != 0).then_some((b, a, c, false)),
            SlideOff => voice.baked.slide = None,
            Call => {
                voice.section = u16::from_le_bytes([a, b]);
                voice.turns = c;
                voice.back = voice.at;
                voice.at = voice.section;
            }
            MasterVolume => {
                self.master.value = i32::from(a) << 8;
                set(Param::MasterVolume, a.into());
            }
            MasterFade => {
                self.master.start(a, b);
                self.speaker = index;
            }
            Tempo => {
                self.tempo.value = i32::from(a.wrapping_add(hurry)) << 8;
                self.note_tempo();
            }
            TempoFade => self.tempo.start(a, b.wrapping_add(hurry)),
            TransposeAll => self.transpose = a,
            Drums => self.drums = a,
            EchoOn => {
                self.echo_mask = a;
                self.echo = [Fade { left: 0, ..Fade::at(b) }, Fade { left: 0, ..Fade::at(c) }];
                set(Param::EchoLeft, i32::from(b as i8));
                set(Param::EchoRight, i32::from(c as i8));
                for (i, voice) in self.voices.iter_mut().enumerate() {
                    voice.track.set(Param::EchoSend, tick, i32::from(a >> i & 1));
                }
            }
            EchoOff => {
                self.echo = [Fade::default(); 2];
                set(Param::EchoLeft, 0);
                set(Param::EchoRight, 0);
            }
            EchoSetup => {
                set(Param::EchoDelay, i32::from(a & 15));
                set(Param::EchoFeedback, i32::from(b as i8));
                // The driver multiplies this by 8 and keeps the lowest byte.
                set(Param::EchoFilter, i32::from(c & 31));
            }
            EchoFade => {
                self.echo[0].start(a, b);
                self.echo[1].start(a, c);
                self.speaker = index;
            }
            // Slides are read after notes. Here one would be a mistake in the song.
            PitchSlide | Other => {
                let bytes = std::iter::once(byte).chain(arguments).take(1 + usize::from(length)).collect();
                voice.track.raw.push(RawEvent { tick, label: format!("command {byte:02X}"), bytes });
            }
        }
    }

    fn note_tempo(&mut self) {
        let tempo = self.tempo.whole() as u8;
        self.tempo_changes.retain(|(tick, _)| *tick < self.tick);
        self.tempo_changes.push((self.tick, tempo));
    }

    fn play_note(&mut self, index: usize, byte: u8) {
        let tick = self.tick;
        let (tie, rest) = (self.dialect.tie, self.dialect.rest);
        if byte == tie || byte == rest {
            // A rest lets the note before fade out, so that counts too.
            let voice = &mut self.voices[index];
            if !self.driver.early && voice.fading && (voice.vibrato || voice.bend_left > 0) {
                voice.track.set(Param::Stall, tick, 1);
                voice.stalls.insert(tick);
            }
            voice.fading &= byte == tie;
        }
        if byte == tie || byte == rest {
            return;
        }
        let transpose = self.transpose;
        let first_drum = rest + 1;
        // Program and key to write down, and the key it sounds at.
        let voice = &mut self.voices[index];
        let shift = |key: u8| {
            let moved = (key & 0x7F).wrapping_add(transpose);
            // The first version has no transposition for single voices. Keys may end
            // up below the lowest, where the driver makes no sound.
            i32::from(moved.wrapping_add(voice.baked.transpose) as i8)
        };
        let written = |key: i32| (key + i32::from(LOWEST_KEY)).clamp(0, 127) as u8;
        let (program, written_key, sounding) = if byte > rest {
            let drum = if self.driver.early { byte.wrapping_sub(0xD0) } else { byte - first_drum };
            if self.driver.early && byte < 0xD0 {
                return;
            }
            let own = match self.driver.drums.filter(|_| self.driver.early) {
                Some(table) => self.memory.u8(table.wrapping_add(u16::from(drum) * 6 + 5)),
                None => 0xA4,
            };
            let kit = DRUM_KITS + u16::from(if self.driver.early { 0 } else { self.drums });
            let number = if self.driver.early { 0x80 | drum } else { drum.wrapping_add(self.drums) };
            voice.baked.instrument = number;
            let key = shift(own);
            if key == i32::from(own & 0x7F) {
                (kit, FIRST_DRUM_KEY + drum, key)
            } else {
                (number.into(), written(key), key)
            }
        } else {
            let key = shift(byte);
            (voice.baked.instrument.into(), written(key), key)
        };
        voice.let_go(tick);
        // A pattern that ends early can start a note and then the next pattern's.
        if voice.track.notes.last().is_some_and(|n| n.start == tick) {
            voice.track.notes.pop();
            voice.track.programs.pop();
        }
        voice.track.programs.push((tick, program));
        voice.held = Some(voice.track.notes.len());
        voice.track.notes.push(ParsedNote {
            start: tick,
            length: 0,
            key: written_key,
            velocity: (voice.baked.velocity / 2).max(1),
            program: None,
        });
        voice.loudness = voice.baked.velocity;
        voice.write_levels(tick);
        voice.key = sounding;
        voice.key_tune = voice.tune;
        voice.fading = true;
        if voice.bend_range != BEND_RANGE {
            voice.bend_range = BEND_RANGE;
            voice.track.set(Param::BendRange, tick, BEND_RANGE);
        }
        voice.bend = 0;
        voice.bend_left = 0;
        voice.bend_target = 0;
        if let Some((length, delay, distance, to)) = voice.baked.slide {
            let distance = i32::from(distance as i8);
            voice.bend = if to { 0 } else { -distance << 8 };
            if self.driver.early {
                voice.bend_target = if to { distance << 8 } else { 0 };
                voice.bend_step = slope((voice.bend_target - voice.bend) >> 8, length);
            } else {
                let first = voice.key_now();
                voice.slide_to(first.wrapping_add(distance as u8) & 0x7F, length);
            }
            voice.bend_left = length;
            voice.bend_delay = delay;
            if delay == 0 {
                voice.start_bending(tick);
            }
        }
        voice.write_bend(tick);
    }

    /// A tick between commands: the note may end or slide.
    fn sustain(&mut self, index: usize) {
        let voice = &mut self.voices[index];
        let due = voice.gate_left > 0 && {
            voice.gate_left -= 1;
            voice.gate_left == 0
        };
        // Notes always leave a gap before the next, unless it's tied.
        if (due || voice.wait == 2) && !self.tied(index) {
            let tick = self.tick;
            self.voices[index].let_go(tick);
        }
        if self.driver.early {
            self.look_for_slide(index);
            self.slide(index);
        } else {
            self.slide(index);
            self.look_for_slide(index);
        }
    }

    fn slide(&mut self, index: usize) {
        let tick = self.tick;
        let voice = &mut self.voices[index];
        if voice.bend_left == 0 {
            return;
        }
        if voice.bend_delay > 0 {
            voice.bend_delay -= 1;
            if voice.bend_delay == 0 {
                voice.start_bending(tick);
            }
            return;
        }
        voice.bend_left -= 1;
        voice.bend = if voice.bend_left == 0 { voice.bend_target } else { voice.bend + voice.bend_step };
        voice.write_bend(tick);
    }

    /// A slide straight after a note bends that note to another key.
    fn look_for_slide(&mut self, index: usize) {
        let voice = &self.voices[index];
        let next = self.memory.u8(voice.at);
        if voice.bend_left > 0 || !matches!(self.dialect.command(next), Some((PitchSlide, _))) {
            return;
        }
        self.byte(index);
        let [delay, length, target] = [0; 3].map(|_: u8| self.byte(index));
        let voice = &mut self.voices[index];
        let shift = self.transpose.wrapping_add(voice.baked.transpose);
        let target = target.wrapping_add(shift) & 0x7F;
        if self.driver.early {
            let target = i32::from(target) - voice.key;
            voice.bend_target = target << 8;
            voice.bend_step = slope(target - (voice.bend >> 8), length);
        } else {
            voice.slide_to(target, length);
        }
        voice.bend_left = length;
        voice.bend_delay = delay;
        if delay == 0 {
            voice.make_room(self.tick);
            if !self.driver.early {
                voice.start_bending(self.tick);
            }
        }
    }

    /// Whether the next thing the voice plays continues this note.
    fn tied(&self, index: usize) -> bool {
        let voice = &self.voices[index];
        let (mut at, mut turns) = (voice.at, voice.turns);
        for _ in 0..200 {
            let byte = self.memory.u8(at);
            if byte == 0 {
                if self.driver.early || turns == 0 {
                    return false;
                }
                turns -= 1;
                at = if turns == 0 { voice.back } else { voice.section };
            } else if byte < 0x80 {
                at = at.wrapping_add(1);
            } else if byte < self.dialect.commands {
                return byte == self.dialect.tie;
            } else {
                let (command, length) = self.dialect.command(byte).unwrap_or((Other, 0));
                at = if command == Call && !self.driver.early {
                    self.memory.u16(at.wrapping_add(1))
                } else {
                    at.wrapping_add(1 + u16::from(length))
                };
            }
        }
        false
    }

    fn finish(mut self, loop_range: Option<LoopRange>) -> Song {
        let end = self.tick;
        for voice in &mut self.voices {
            voice.let_go(end);
        }
        let restart = loop_range.map(|r| r.start);
        let finish = |voice: Voice| {
            let mut track = voice.track;
            let never = BTreeSet::new();
            track.end = end;
            track.loop_range = loop_range;
            // Settings are only worth repeating where the song starts over.
            track.programs = thin(track.programs, restart, &never);
            // Notes added before the first one should sound like it.
            if let Some((tick, program)) = track.programs.first().copied().filter(|(tick, _)| *tick > 0) {
                if restart.is_none_or(|start| tick < start) {
                    track.programs.remove(0);
                }
                track.programs.insert(0, (0, program));
            }
            track.automation = track
                .automation
                .into_iter()
                .map(|(param, points)| {
                    let points = points.into_iter().map(|p| (p.tick, p.value)).collect();
                    let points = thin(
                        points,
                        restart,
                        match param {
                            Param::PitchBend => &voice.bend_starts,
                            Param::Stall => &voice.stalls,
                            _ => &never,
                        },
                    )
                    .into_iter();
                    (param, points.map(|(tick, value)| Point { tick, value }).collect::<Vec<_>>())
                })
                .filter(|(param, points)| {
                    let unused = matches!(param, Param::PitchBend | Param::Surround | Param::LfoFade);
                    !(unused && points.iter().all(|p| p.value == 0))
                })
                .collect::<BTreeMap<_, _>>();
            track
        };
        let tracks = self.voices.into_iter().map(finish).collect();
        Song { tracks, tempo: thin(self.tempo_changes, restart, &BTreeSet::new()), warnings: self.warnings }
    }
}

impl Voice {
    /// The note's key as it's bent now. The driver has one byte for it.
    fn key_now(&self) -> u8 {
        (self.key + ((self.bend + i32::from(self.key_tune)) >> 8)) as u8
    }

    /// Bends the note to a key. Ones below the lowest count as very high here, so
    /// from there it goes all the way down. The fine tuning is lost at the end.
    fn slide_to(&mut self, target: u8, length: u8) {
        let now = self.key_now();
        let distance = i32::from(target) - i32::from(now);
        let from = self.key + ((self.bend + i32::from(self.key_tune)) >> 8);
        self.bend_target = ((from - self.key + distance) << 8) - i32::from(self.key_tune);
        self.bend_step = slope(distance, length);
    }

    /// Writes down the volume and pan. The loudness belongs to notes, but may also
    /// change during one, which is written as a change in volume.
    fn write_levels(&mut self, tick: u32) {
        let mut volume = self.volume.whole();
        if let Some(held) = self.held.filter(|_| self.loudness > 0) {
            if self.baked.velocity > self.loudness {
                // Make the whole note louder, and its volume until now lower.
                let note = &mut self.track.notes[held];
                note.velocity = self.baked.velocity / 2;
                let lane = self.track.automation.entry(Param::Volume).or_default();
                for point in lane.iter_mut().rev().take_while(|p| p.tick >= note.start) {
                    point.value = point.value * i32::from(self.loudness) / i32::from(self.baked.velocity);
                }
                self.loudness = self.baked.velocity;
            }
            volume = (volume * i32::from(self.baked.velocity) / i32::from(self.loudness)).min(255);
        }
        self.track.set(Param::Volume, tick, volume);
        self.track.set(Param::Pan, tick, pan(self.pan.value));
        self.track.set(Param::Surround, tick, self.surround);
    }

    /// The later driver keeps a note's volume until something moves or the next note.
    fn levels_changed(&mut self, tick: u32, early: bool) {
        if early || self.tremolo || self.held.is_none() {
            self.write_levels(tick);
        }
    }

    fn start_bending(&mut self, tick: u32) {
        self.make_room(tick);
        self.write_bend(tick);
        self.bend_starts.insert(tick);
    }

    /// Some notes slide further than bends usually reach.
    fn make_room(&mut self, tick: u32) {
        let furthest = self.bend.abs().max(self.bend_target.abs());
        let needed = match furthest {
            0..=MAX_BEND => BEND_RANGE,
            _ if furthest <= MAX_BEND * 2 => BEND_RANGE * 2,
            _ => WIDEST_BEND,
        };
        if needed > self.bend_range {
            self.bend_range = needed;
            self.track.set(Param::BendRange, tick, self.bend_range);
            self.write_bend(tick);
        }
    }

    fn write_bend(&mut self, tick: u32) {
        // Keys wrap around in the driver, so a bend that goes too far down is as good
        // as one from above.
        let bend = self.bend as i16;
        let value = i32::from(bend) * BEND_RANGE / self.bend_range;
        self.track.set(Param::PitchBend, tick, value.clamp(-MAX_BEND, MAX_BEND));
    }

    fn let_go(&mut self, tick: u32) {
        if let Some(held) = self.held.take() {
            let note = &mut self.track.notes[held];
            note.length = (tick - note.start).max(1);
        }
    }
}

impl ParsedTrack {
    /// Keeps only the last value set on each tick.
    fn set(&mut self, param: Param, tick: u32, value: i32) {
        let lane = self.automation.entry(param).or_default();
        lane.pop_if(|p| p.tick == tick);
        lane.push(Point { tick, value });
    }
}

/// Drops changes to what is already set, except at the ticks in `keep`. After a loop
/// goes back, things may be set differently, so the first change from there on always
/// stays.
fn thin<T: Copy + PartialEq>(
    points: Vec<(u32, T)>,
    restart: Option<u32>,
    keep: &BTreeSet<u32>,
) -> Vec<(u32, T)> {
    let mut kept: Vec<(u32, T)> = Vec::new();
    let mut restarted = false;
    for (tick, value) in points {
        let first = !restarted && restart.is_some_and(|start| tick >= start);
        restarted |= first;
        if first || keep.contains(&tick) || kept.last().is_none_or(|(_, last)| *last != value) {
            kept.push((tick, value));
        }
    }
    kept
}

/// The driver counts from 0 at the right to 20 at the left; songs here from -64 at
/// the left to 63 at the right.
fn pan(value: i32) -> i32 {
    let pan = (f64::from(10 * 256 - value) / 40.0).round() as i32;
    // Fades may overshoot either side.
    if (0..=20 * 256).contains(&value) { pan.clamp(-64, 63) } else { pan }
}

pub(super) fn tempo_points(tempo: &[(u32, u8)], ticks_per_quarter: u16) -> Vec<TempoPoint> {
    tempo.iter().map(|&(tick, t)| TempoPoint { tick, bpm: bpm(t, ticks_per_quarter) }).collect()
}
