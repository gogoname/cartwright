//! Reproduces Nintendo's SNES sound driver (N-SPC) and the console's sound chip.
//!
//! The driver updates 500 times a second, and its sums keep only whole bytes. The
//! chip plays eight voices at 32 kHz, smooths samples in its own way, and adds an
//! echo. Rounding is reproduced throughout, as it's part of the sound.

use std::collections::BTreeMap;
use std::sync::Arc;

use cartwright_core::{DriverProfile, Envelope, Param, SnesTables};

use crate::Mode;
use crate::bank::{Pcm, Sound, SoundBank};
use crate::pcm::cubic;
use crate::sequence::{Event, Sequence};
use crate::sequencer::{MAX_TRACKS, Sequencer};
use crate::synth::Console;

mod smoothing;
use smoothing::SMOOTHING;

const CHIP_RATE: f64 = 32_000.0;
/// Chip samples between two updates of the driver.
const FRAME: u32 = 64;
const CHIP_VOICES: usize = 8;
const MAX_VOICES: usize = 64;
/// The driver's key 0, as a MIDI key.
const LOWEST_KEY: i32 = 24;
/// Highest key, in 1/256 semitones, that the driver can work out.
const HIGHEST: i32 = 0x53FF;
/// The chip's pitch for each semitone of the highest octave, and the next.
const PITCHES: [i32; 13] =
    [0x10BE, 0x11BC, 0x12CA, 0x13E8, 0x1518, 0x1658, 0x17AC, 0x1916, 0x1A94, 0x1C28, 0x1DD4, 0x1F9A, 0x217C];
/// The chip's pitch at middle C for a tuning of 1.
const MIDDLE_C_PITCH: f64 = 535.0;
/// Samples between steps of the envelopes and noise, for each speed setting.
const PERIODS: [u32; 32] = [
    0, 2048, 1536, 1280, 1024, 768, 640, 512, 384, 320, 256, 192, 160, 128, 96, 80, 64, 48, 40, 32, 24, 20,
    16, 12, 10, 8, 6, 5, 4, 3, 2, 1,
];
/// The chip's counter, which all speeds share, starts over after this many samples.
const COUNTER: u32 = 30_720;
/// Silence between a note's start and its sound.
const START_DELAY: u8 = 5;
const LONGEST_ECHO: usize = 15 * 512;
const DEFAULT_BPM: f64 = 120.0;

/// How long the envelopes take, for turning them into other formats.
pub mod shape {
    use super::{CHIP_RATE, PERIODS};

    /// Seconds to rise to full volume.
    pub fn attack_seconds(adsr1: u8) -> f64 {
        match adsr1 & 15 {
            15 => 2.0 / CHIP_RATE,
            rate => 64.0 * f64::from(PERIODS[usize::from(rate) * 2 + 1]) / CHIP_RATE,
        }
    }

    /// Seconds to fall by 100 dB at one of the 32 speeds, or `None` if it stays.
    pub fn fall_seconds(speed: u8) -> Option<f64> {
        let period = PERIODS[usize::from(speed & 31)];
        // Each step takes away 1/256 of what's left.
        let steps = 5.0 * std::f64::consts::LN_10 / -(1.0f64 - 1.0 / 256.0).ln();
        (period > 0).then(|| steps * f64::from(period) / CHIP_RATE)
    }

    /// Values a second from the noise generator.
    pub fn noise_rate(speed: u8) -> f64 {
        CHIP_RATE / f64::from(PERIODS[usize::from(speed & 31)].max(1))
    }
}

fn due(counter: u32, speed: u8) -> bool {
    // The chip starts each group of speeds at a different point.
    const OFFSETS: [u32; 3] = [536, 0, 1040];
    let period = PERIODS[usize::from(speed)];
    let offset = if speed >= 30 { 0 } else { OFFSETS[usize::from(speed) % 3] };
    period > 0 && (counter + offset).is_multiple_of(period)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Off,
    Attack,
    Decay,
    Sustain,
    Release,
}

#[derive(Clone, Copy, Debug)]
struct Voice {
    stage: Stage,
    track: u8,
    /// Key held down, for notes played by hand.
    pressed: u8,
    /// Ticks until release, or `None` to sound until stopped.
    gate: Option<u32>,
    sample: Option<u32>,
    noise: u8,
    adsr1: u8,
    adsr2: u8,
    gain: u8,
    /// Pitch multiplier, where 256 is 1.
    tuning: i32,
    /// In 1/256 semitones, with the track's fine tuning when the note began.
    key: i32,
    /// 0 to 255.
    velocity: i32,

    /// Driver state for vibrato and tremolo.
    vibrato_wait: i32,
    vibrato_grown: i32,
    vibrato_phase: i32,
    tremolo_wait: i32,
    tremolo_phase: i32,

    /// What the driver tells the chip.
    volume: [i32; 2],
    pitch: i32,

    delay: u8,
    level: i32,
    /// The envelope before limiting, which decides how a bent rise goes on.
    unlimited: i32,
    index: u32,
    /// In 1/4096 of a sample.
    fraction: i32,
}

const SILENT: Voice = Voice {
    stage: Stage::Off,
    track: 0,
    pressed: 0,
    gate: None,
    sample: None,
    noise: 0,
    adsr1: 0,
    adsr2: 0,
    gain: 0,
    tuning: 0,
    key: 0,
    velocity: 0,
    vibrato_wait: 0,
    vibrato_grown: 0,
    vibrato_phase: 0,
    tremolo_wait: 0,
    tremolo_phase: 0,
    volume: [0; 2],
    pitch: 0,
    delay: 0,
    level: 0,
    unlimited: 0,
    index: 0,
    fraction: 0,
};

impl Voice {
    fn active(&self) -> bool {
        self.stage != Stage::Off
    }

    fn held(&self) -> bool {
        self.active() && self.stage != Stage::Release
    }

    /// One sample's step of the chip's envelope.
    fn step_envelope(&mut self, counter: u32) {
        if self.stage == Stage::Release {
            self.level -= 8;
            if self.level <= 0 {
                self.level = 0;
                self.stage = Stage::Off;
            }
            return;
        }
        let mut level = self.level;
        let speed;
        let mut floor = self.adsr2 >> 5;
        if self.adsr1 & 0x80 != 0 {
            if self.stage == Stage::Attack {
                speed = (self.adsr1 & 15) * 2 + 1;
                level += if speed < 31 { 0x20 } else { 0x400 };
            } else {
                level -= 1;
                level -= level >> 8;
                let decaying = self.stage == Stage::Decay;
                speed = if decaying { (self.adsr1 >> 3 & 14) + 16 } else { self.adsr2 & 31 };
            }
        } else {
            floor = self.gain >> 5;
            if self.gain & 0x80 == 0 {
                level = i32::from(self.gain) * 16;
                speed = 31;
            } else {
                speed = self.gain & 31;
                match self.gain >> 5 {
                    4 => level -= 0x20,
                    5 => {
                        level -= 1;
                        level -= level >> 8;
                    }
                    6 => level += 0x20,
                    _ => level += if self.unlimited >= 0x600 { 8 } else { 0x20 },
                }
            }
        }
        if self.stage == Stage::Decay && level >> 8 == i32::from(floor) {
            self.stage = Stage::Sustain;
        }
        self.unlimited = level;
        if !(0..=0x7FF).contains(&level) {
            level = level.clamp(0, 0x7FF);
            if self.stage == Stage::Attack {
                self.stage = Stage::Decay;
            }
        }
        if due(counter, speed) {
            self.level = level;
        }
    }

    /// Value between samples, or `None` past the end.
    fn read(&self, sample: &Pcm, clean: bool) -> Option<i32> {
        let length = sample.data.len() as u32;
        if self.index >= length {
            return None;
        }
        if clean {
            let position = f64::from(self.index) + f64::from(self.fraction) / 4096.0;
            // The chip's own smoothing lags by a sample and a half.
            return Some((cubic(&sample.data, sample.loop_start, false, position)? * 256.0) as i32);
        }
        let at = |offset: u32| {
            let index = self.index + offset;
            let index = match sample.loop_start {
                Some(start) if index >= length => start + (index - length) % (length - start),
                _ => index,
            };
            sample.data.get(index as usize).copied().map_or(0, i32::from)
        };
        let place = (self.fraction >> 4 & 0xFF) as usize;
        let part = |table: usize, offset| (i32::from(SMOOTHING[table]) * at(offset)) >> 11;
        // The chip only checks for overflow at the last step.
        let sum = part(255 - place, 0) + part(511 - place, 1) + part(256 + place, 2);
        let sum = i32::from(sum as i16) + part(place, 3);
        Some(sum.clamp(-0x8000, 0x7FFF) & !1)
    }

    fn step_position(&mut self, sample: &Pcm) {
        self.fraction += self.pitch;
        self.index += (self.fraction >> 12) as u32;
        self.fraction &= 0xFFF;
        let length = sample.data.len() as u32;
        if let Some(start) = sample.loop_start.filter(|_| self.index >= length) {
            self.index = start + (self.index - length) % (length - start);
        }
    }
}

/// The driver's triangle wave: up to 252 and back, twice in 256.
fn triangle(phase: i32) -> i32 {
    let wave = phase << 2 & 0xFF;
    if phase & 0x40 != 0 { wave ^ 0xFF } else { wave }
}

/// Settings of the whole song, which any track can change.
fn is_shared(param: Param) -> bool {
    use Param::*;
    matches!(param, MasterVolume | EchoLeft | EchoRight | EchoFeedback | EchoDelay | EchoFilter)
}

fn times(a: i32, b: i32) -> i32 {
    (a * b) >> 8
}

#[derive(Clone, Copy, Debug, Default)]
struct TrackState {
    instrument: Option<u32>,
    volume: i32,
    /// From 0 at the right to 20 at the left, in 1/256.
    pan: i32,
    /// How far this will have moved by the next tick.
    pan_step: i32,
    surround: i32,
    bend: i32,
    bend_step: i32,
    bend_range: i32,
    tune: i32,
    vibrato_delay: i32,
    vibrato_speed: i32,
    vibrato_depth: i32,
    vibrato_fade: i32,
    /// The depth now, which grows during a note. Carries over to the next.
    vibrato_now: i32,
    tremolo_delay: i32,
    tremolo_speed: i32,
    tremolo_depth: i32,
    echo: bool,
}

/// The driver's pan for one of ours, exact for its 21 positions.
fn driver_pan(value: i32) -> i32 {
    if value >= 63 {
        return 0;
    }
    let pan = 10 * 256 - value * 40;
    let whole = (pan + 128) >> 8;
    if (pan - (whole << 8)).abs() <= 20 { whole << 8 } else { pan }.clamp(0, 20 * 256)
}

impl TrackState {
    fn set(&mut self, param: Param, value: i32) {
        match param {
            Param::Volume => self.volume = value,
            Param::Pan => (self.pan, self.pan_step) = (driver_pan(value), 0),
            Param::Surround => self.surround = value,
            Param::PitchBend => (self.bend, self.bend_step) = (value, 0),
            Param::BendRange => self.bend_range = value,
            Param::Tune => self.tune = value,
            Param::LfoDelay => self.vibrato_delay = value,
            Param::LfoSpeed => self.vibrato_speed = value,
            Param::ModDepth => (self.vibrato_depth, self.vibrato_now) = (value, value),
            Param::LfoFade => self.vibrato_fade = value,
            Param::TremoloDelay => self.tremolo_delay = value,
            Param::TremoloSpeed => self.tremolo_speed = value,
            Param::TremoloDepth => self.tremolo_depth = value,
            Param::EchoSend => self.echo = value != 0,
            // The rest are for the whole song, or not this driver's.
            _ => {}
        }
    }

    /// Bend in 1/256 semitones.
    fn bent(&self, value: i32) -> i32 {
        value * self.bend_range / 32
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct EchoSettings {
    volume: [i32; 2],
    feedback: i32,
    delay: usize,
    filter: usize,
}

struct Echo {
    settings: EchoSettings,
    buffer: Box<[[i32; 2]; LONGEST_ECHO]>,
    at: usize,
    /// Taken from the settings when the buffer starts over.
    length: usize,
    recent: [[i32; 2]; 8],
    recent_at: usize,
    /// Samples since anything went in, to know when it has died away.
    quiet: u32,
}

impl Echo {
    fn run(&mut self, input: [i32; 2], filter: &[i8; 8]) -> [i32; 2] {
        if self.at == 0 {
            self.length = (self.settings.delay * 512).clamp(1, LONGEST_ECHO);
        }
        self.recent[self.recent_at] = self.buffer[self.at].map(|s| s >> 1);
        self.recent_at = (self.recent_at + 1) % 8;
        let mut out = [0; 2];
        let mut back = [0; 2];
        for side in 0..2 {
            let part = |i: usize| (self.recent[(self.recent_at + i) % 8][side] * i32::from(filter[i])) >> 6;
            let sum = i32::from((0..7).map(part).sum::<i32>() as i16) + part(7);
            let sum = sum.clamp(-0x8000, 0x7FFF) & !1;
            out[side] = (sum * self.settings.volume[side]) >> 7;
            let kept = input[side] + i32::from(((sum * self.settings.feedback) >> 7) as i16);
            back[side] = kept.clamp(-0x8000, 0x7FFF) & !1;
        }
        self.buffer[self.at] = back;
        self.at = if self.at + 1 >= self.length { 0 } else { self.at + 1 };
        let loud = back.iter().any(|s| s.abs() > 32);
        self.quiet = if loud { 0 } else { self.quiet.saturating_add(1) };
        out
    }
}

pub(crate) struct Snes {
    bank: Arc<SoundBank>,
    sequencer: Sequencer,
    mode: Mode,
    tables: SnesTables,
    tracks: [TrackState; MAX_TRACKS],
    voices: [Voice; MAX_VOICES],
    muted: u32,
    master: i32,
    echo: Echo,
    /// Progress towards the next tick, in 1/256.
    progress: f64,
    until_frame: u32,
    counter: u32,
    noise: i32,
    /// Chip samples for each output sample, how far along, and the last few.
    step: f64,
    phase: f64,
    recent: [[f32; 2]; 4],
}

impl Snes {
    pub fn new(
        profile: &DriverProfile,
        bank: Arc<SoundBank>,
        sequence: Arc<Sequence>,
        output_rate: f64,
        mode: Mode,
    ) -> Self {
        let mut tables = profile.snes.clone().unwrap_or(SnesTables {
            early: false,
            main_volume: 0x60,
            velocities: Vec::new(),
            pan: Vec::new(),
            echo_filters: Vec::new(),
        });
        // Never trust a project file to be complete.
        tables.pan.resize(22, 0x7F);
        if tables.echo_filters.is_empty() {
            tables.echo_filters.push([127, 0, 0, 0, 0, 0, 0, 0]);
        }
        let mut snes = Self {
            bank,
            sequencer: Sequencer::new(sequence.clone(), DEFAULT_BPM),
            mode,
            tables,
            tracks: [TrackState::default(); MAX_TRACKS],
            voices: [SILENT; MAX_VOICES],
            muted: 0,
            master: 0,
            echo: Echo {
                settings: EchoSettings::default(),
                buffer: vec![[0; 2]; LONGEST_ECHO].try_into().expect("the length is fixed"),
                at: 0,
                length: 1,
                recent: [[0; 2]; 8],
                recent_at: 0,
                quiet: u32::MAX,
            },
            // The first tick comes at once.
            progress: 256.0,
            until_frame: 0,
            counter: 0,
            noise: 0x4000,
            step: CHIP_RATE / output_rate,
            phase: 0.0,
            recent: [[0.0; 2]; 4],
        };
        for spec in &sequence.defaults {
            for track in 0..MAX_TRACKS {
                snes.set(track, spec.param, spec.default);
            }
        }
        snes
    }

    fn set(&mut self, track: usize, param: Param, value: i32) {
        match param {
            Param::MasterVolume => self.master = value,
            Param::EchoLeft => self.echo.settings.volume[0] = value,
            Param::EchoRight => self.echo.settings.volume[1] = value,
            Param::EchoFeedback => self.echo.settings.feedback = value,
            Param::EchoDelay => self.echo.settings.delay = value.clamp(0, 15) as usize,
            Param::EchoFilter => self.echo.settings.filter = value.max(0) as usize,
            _ => self.tracks[track].set(param, value),
        }
    }

    // ----- Driver -----

    fn advance_frame(&mut self) {
        if self.progress >= 256.0 {
            while self.progress >= 256.0 {
                self.progress -= 256.0;
                self.advance_tick(false);
            }
            self.update_voices(None);
        } else {
            self.update_voices(Some(self.progress as i32));
        }
        let ticks = self.sequencer.bpm / 60.0 * f64::from(self.sequencer.sequence.ticks_per_quarter);
        let tempo = ticks * 256.0 * f64::from(FRAME) / CHIP_RATE;
        // The game's own tempos are whole numbers. Don't let rounding build up.
        let whole = tempo.round();
        self.progress += if (tempo - whole).abs() < 1e-6 { whole } else { tempo }.min(2048.0);
    }

    /// Works out every voice's pitch and volumes, `between` ticks or on one.
    fn update_voices(&mut self, between: Option<i32>) {
        for voice in self.voices.iter_mut().filter(|v| v.active()) {
            let track = &self.tracks[usize::from(voice.track)];
            let part = |step: i32| between.map_or(0, |now| times(step.abs(), now) * step.signum());

            let loudness = self.tables.loudness(voice, track, self.master, between);
            let pan = track.pan + part(track.pan_step);
            for (side, pan) in [pan, 20 * 256 - pan].into_iter().enumerate() {
                let pan = pan.clamp(0, 20 * 256);
                let place = (pan >> 8) as usize;
                let [low, high] = [place, place + 1].map(|i| i32::from(self.tables.pan[i]));
                let share = low + times(high - low, pan & 0xFF);
                let volume = times(share, loudness);
                voice.volume[side] = if track.surround >> side & 1 != 0 { -volume } else { volume };
            }

            let mut pitch = voice.key + track.bent(track.bend) + part(track.bent(track.bend_step));
            if track.vibrato_now > 0 && voice.vibrato_wait == track.vibrato_delay {
                let phase =
                    voice.vibrato_phase + between.map_or(0, |now| times(track.vibrato_speed & 0xFF, now));
                let wave = triangle(phase & 0xFF);
                let depth = track.vibrato_now;
                // From here on depths are whole semitones.
                let bend = if depth >= 0xF1 { (depth & 15) * wave } else { times(depth, wave) };
                pitch += if phase & 0x80 != 0 { -bend } else { bend };
            }
            voice.pitch = self.tables.pitch(pitch.clamp(0, HIGHEST), voice.tuning);
        }
    }

    /// Moves a voice's vibrato and tremolo on by a tick.
    fn step_modulation(voice: &mut Voice, track: &mut TrackState) {
        if track.vibrato_depth > 0 {
            if voice.vibrato_wait < track.vibrato_delay {
                voice.vibrato_wait += 1;
            } else {
                // The delay may have been shortened.
                voice.vibrato_wait = track.vibrato_delay;
                if voice.vibrato_grown == track.vibrato_fade {
                    track.vibrato_now = track.vibrato_depth;
                } else {
                    let before = if voice.vibrato_grown == 0 { 0 } else { track.vibrato_now };
                    let step = track.vibrato_depth / track.vibrato_fade.max(1);
                    track.vibrato_now = (before + step).min(track.vibrato_depth);
                    voice.vibrato_grown += 1;
                }
                voice.vibrato_phase = (voice.vibrato_phase + track.vibrato_speed) & 0xFF;
            }
        }
    }

    fn step_tremolo(voice: &mut Voice, track: &TrackState) {
        if track.tremolo_depth > 0 {
            if voice.tremolo_wait < track.tremolo_delay {
                voice.tremolo_wait += 1;
            } else {
                voice.tremolo_wait = track.tremolo_delay + 1;
                if voice.tremolo_phase & 0x80 != 0 && track.tremolo_depth == 0xFF {
                    voice.tremolo_phase = 0x80;
                } else {
                    voice.tremolo_phase = (voice.tremolo_phase + track.tremolo_speed) & 0xFF;
                }
            }
        }
    }

    /// Each track has a voice of its own. Notes drawn on top of one another borrow
    /// one that isn't holding a note.
    fn find_voice(&self, track: usize) -> usize {
        let own = track % CHIP_VOICES;
        let limit = if self.mode == Mode::Clean { MAX_VOICES } else { CHIP_VOICES };
        if !self.voices[own].held() && self.mode == Mode::Faithful {
            return own;
        }
        let rank = |i: &usize| {
            let voice = &self.voices[*i];
            (voice.held(), voice.active(), *i != own, voice.level)
        };
        let best = (0..limit).min_by_key(rank).unwrap_or(own);
        if self.voices[best].held() { own } else { best }
    }

    // ----- Chip -----

    fn run_chip(&mut self) -> [f32; 2] {
        if self.until_frame == 0 {
            self.until_frame = FRAME;
            self.advance_frame();
        }
        self.until_frame -= 1;
        self.counter = if self.counter == 0 { COUNTER - 1 } else { self.counter - 1 };

        let clean = self.mode == Mode::Clean;
        let mut main = [0i32; 2];
        let mut sent = [0i32; 2];
        // All noise voices share one generator, set to the speed asked for last.
        let hiss =
            self.voices.iter().filter(|v| v.active() && v.sample.is_none()).map(|v| v.noise).next_back();
        if hiss.is_some_and(|speed| due(self.counter, speed)) {
            let bit = (self.noise << 13 ^ self.noise << 14) & 0x4000;
            self.noise = bit ^ self.noise >> 1;
        }
        for voice in self.voices.iter_mut().filter(|v| v.active()) {
            if voice.delay > 0 {
                voice.delay -= 1;
                continue;
            }
            let value = match voice.sample {
                Some(index) => {
                    let sample = &self.bank.samples[index as usize];
                    let Some(value) = voice.read(sample, clean) else {
                        voice.stage = Stage::Off;
                        continue;
                    };
                    value
                }
                None => i32::from((self.noise * 2) as i16),
            };
            let value = (value * voice.level) >> 11 & !1;
            voice.step_envelope(self.counter);
            if let Some(index) = voice.sample {
                voice.step_position(&self.bank.samples[index as usize]);
            }
            if self.muted >> voice.track & 1 != 0 {
                continue;
            }
            let echo = self.tracks[usize::from(voice.track)].echo;
            for side in 0..2 {
                let out = (value * voice.volume[side]) >> 7;
                main[side] = (main[side] + out).clamp(-0x8000, 0x7FFF);
                if echo {
                    sent[side] = (sent[side] + out).clamp(-0x8000, 0x7FFF);
                }
            }
        }
        let filters = &self.tables.echo_filters;
        let filter = filters[self.echo.settings.filter.min(filters.len() - 1)];
        let echo = self.echo.run(sent, &filter);
        let volume = i32::from(self.tables.main_volume);
        std::array::from_fn(|side| {
            let main = i32::from(((main[side] * volume) >> 7) as i16);
            (main + echo[side]).clamp(-0x8000, 0x7FFF) as f32 / 32_768.0
        })
    }
}

/// The driver's sums that depend on its version.
trait Sums {
    fn loudness(&self, voice: &Voice, track: &TrackState, master: i32, between: Option<i32>) -> i32;
    fn pitch(&self, key: i32, tuning: i32) -> i32;
}

impl Sums for SnesTables {
    /// 0 to 255. Squared at the end, so volumes follow a curve.
    fn loudness(&self, voice: &Voice, track: &TrackState, master: i32, between: Option<i32>) -> i32 {
        let wobbling = track.tremolo_depth > 0
            && if between.is_some() {
                voice.tremolo_wait >= track.tremolo_delay
            } else {
                voice.tremolo_wait > track.tremolo_delay
            };
        let dip = if wobbling {
            let phase = voice.tremolo_phase + between.map_or(0, |now| times(track.tremolo_speed & 0xFF, now));
            let wave = phase << 1 & 0xFF;
            let wave = if phase & 0x80 != 0 { wave ^ 0xFF } else { wave };
            times(wave, track.tremolo_depth)
        } else {
            0
        };
        let sum = if self.early {
            let velocity = voice.velocity - times(dip, voice.velocity);
            times(times(velocity, track.volume), master)
        } else {
            times(times(times(0xFF - dip, master), voice.velocity), track.volume)
        };
        times(sum, sum)
    }

    /// The chip's pitch for a key in 1/256 semitones.
    fn pitch(&self, mut key: i32, tuning: i32) -> i32 {
        // High and low keys are stretched a little, as pianos are tuned.
        let whole = key >> 8;
        if whole >= 0x34 {
            key += whole - 0x34;
        } else if whole < 0x13 {
            key += (whole - 0x13) * 2;
        }
        if key < 0 {
            // The lowest key slips below what the driver can work out.
            return 0;
        }
        let (whole, part) = (key >> 8, key & 0xFF);
        let of = |key: i32| (PITCHES[(key % 12) as usize], (6 - key / 12).max(0));
        let pitch = if self.early {
            let [low, high] = [whole, whole + 1].map(|key| {
                let (pitch, shift) = of(key);
                pitch >> shift
            });
            low + times(high - low, part)
        } else {
            let (low, shift) = of(whole);
            // Tabled at half this, so the lowest bit is always clear.
            let (low, high) = (low / 2, PITCHES[(whole % 12) as usize + 1] / 2);
            ((low + times(high - low, part)) * 2) >> shift
        };
        times(pitch, tuning) & 0x3FFF
    }
}

impl Console for Snes {
    fn sequencer(&self) -> &Sequencer {
        &self.sequencer
    }

    fn advance_tick(&mut self, silent: bool) {
        self.sequencer.begin_tick();
        for index in 0..self.sequencer.track_count() {
            for voice in self.voices.iter_mut().filter(|v| v.active() && usize::from(v.track) == index) {
                if let Some(gate) = &mut voice.gate {
                    *gate = gate.saturating_sub(1);
                    if *gate == 0 {
                        voice.stage = Stage::Release;
                    }
                }
            }
            if !self.sequencer.is_active(index) {
                continue;
            }
            let track = &mut self.tracks[index];
            (track.pan_step, track.bend_step) = (0, 0);
            for voice in self.voices.iter_mut().filter(|v| v.active() && usize::from(v.track) == index) {
                Self::step_modulation(voice, track);
            }
            while let Some(event) = self.sequencer.next_event(index) {
                match event {
                    Event::Instrument(instrument) => self.tracks[index].instrument = instrument,
                    Event::Param(param, value) => self.set(index, param, value),
                    Event::Glide(Param::Pan, next) => {
                        self.tracks[index].pan_step = driver_pan(next) - self.tracks[index].pan;
                    }
                    Event::Glide(_, next) => self.tracks[index].bend_step = next - self.tracks[index].bend,
                    Event::Note { length, key, velocity, instrument } => {
                        let instrument = instrument.or(self.tracks[index].instrument);
                        if !silent {
                            self.start_note(index, instrument, key, velocity, length);
                        }
                    }
                }
            }
            if !self.sequencer.is_active(index) {
                // A track that ends takes its notes with it.
                let mine = |v: &&mut Voice| v.held() && usize::from(v.track) == index;
                self.voices.iter_mut().filter(mine).for_each(|v| v.stage = Stage::Release);
            }
        }
        for voice in self.voices.iter_mut().filter(|v| v.active()) {
            Self::step_tremolo(voice, &self.tracks[usize::from(voice.track)]);
        }
        self.sequencer.end_tick();
    }

    fn start_note(&mut self, index: usize, instrument: Option<u32>, key: u8, velocity: u8, length: u32) {
        let bank = self.bank.clone();
        let Some(voicing) = instrument.and_then(|i| bank.voicing(i, key, velocity)) else { return };
        let (sample, noise, rate) = match voicing.sound {
            Sound::Sample { index, .. } => {
                (Some(index), 0, voicing.zone.rate.unwrap_or(bank.samples[index as usize].rate))
            }
            // Noise has no pitch.
            Sound::Hiss { speed } => (None, speed & 31, 0.0),
            _ => return,
        };
        let (adsr1, adsr2, gain) = match voicing.envelope {
            Envelope::Snes { adsr1, adsr2, gain } => (adsr1, adsr2, gain),
            _ => (0xFF, 0xE0, 0x7F),
        };
        let track = self.tracks[index];
        let sounding = i32::from(voicing.zone.fixed_key.unwrap_or(key));
        // Between the driver's 16 loudnesses, use the number as it is.
        let exact = self.tables.velocities.iter().find(|v| **v / 2 == velocity);
        let slot = self.find_voice(index);
        self.voices[slot] = Voice {
            stage: Stage::Attack,
            track: index as u8,
            pressed: key,
            gate: (length > 0).then_some(length),
            sample,
            noise,
            adsr1,
            adsr2,
            gain,
            tuning: (rate / CHIP_RATE * 4096.0 * 256.0 / MIDDLE_C_PITCH).round().clamp(0.0, 65_535.0) as i32,
            key: (sounding - LOWEST_KEY - (i32::from(voicing.root_key) - 60)) * 256 + track.tune,
            velocity: exact.map_or(i32::from(velocity) * 2 + 1, |v| i32::from(*v)),
            // An odd growing time starts the wave from its other half.
            vibrato_phase: if self.tables.early { 0 } else { (track.vibrato_fade & 1) << 7 },
            delay: START_DELAY,
            ..SILENT
        };
    }

    fn note_off(&mut self, key: u8) {
        let mine = |v: &&mut Voice| v.held() && v.gate.is_none() && v.pressed == key;
        self.voices.iter_mut().filter(mine).for_each(|v| v.stage = Stage::Release);
    }

    fn replace_sequence(&mut self, sequence: Arc<Sequence>) -> Arc<Sequence> {
        let before = self.tracks;
        for spec in &sequence.defaults {
            for track in 0..MAX_TRACKS {
                self.set(track, spec.param, spec.default);
            }
        }
        let mut settings: [TrackState; MAX_TRACKS] = self.tracks;
        // Any track can set what the whole song shares, so the latest change counts.
        let mut shared: BTreeMap<Param, (u32, i32)> = BTreeMap::new();
        let old = self.sequencer.replace(sequence, |track, when, event| match event {
            Event::Instrument(instrument) => settings[track].instrument = instrument,
            Event::Param(param, value) if is_shared(param) => {
                let latest = shared.entry(param).or_insert((when, value));
                if when >= latest.0 {
                    *latest = (when, value);
                }
            }
            Event::Param(param, value) => settings[track].set(param, value),
            Event::Glide(..) | Event::Note { .. } => {}
        });
        for (track, before) in settings.iter_mut().zip(before) {
            track.vibrato_now = before.vibrato_now.min(track.vibrato_depth);
            // Moves in the middle of a tick go on, unless this edit changed them.
            if track.pan == before.pan {
                track.pan_step = before.pan_step;
            }
            if track.bend == before.bend {
                track.bend_step = before.bend_step;
            }
        }
        self.tracks = settings;
        for (param, (_, value)) in shared {
            self.set(0, param, value);
        }
        old
    }

    fn set_muted(&mut self, tracks: u32) {
        self.muted = tracks;
    }

    fn levels(&self, report: &mut dyn FnMut(usize, f32)) {
        for voice in self.voices.iter().filter(|v| v.active()) {
            let volume = voice.volume.iter().map(|v| v.abs()).max().unwrap_or(0);
            report(voice.track.into(), (volume * voice.level) as f32 / (128.0 * 2048.0));
        }
    }

    fn active_voices(&self) -> usize {
        self.voices.iter().filter(|v| v.active()).count()
    }

    fn ringing(&self) -> bool {
        self.echo.settings.volume != [0; 2] && self.echo.quiet < LONGEST_ECHO as u32
    }

    fn render(&mut self, out: &mut [[f32; 2]]) {
        for out in out {
            while self.phase >= 1.0 {
                self.phase -= 1.0;
                self.recent.rotate_left(1);
                self.recent[3] = self.run_chip();
            }
            let t = self.phase as f32;
            *out = std::array::from_fn(|side| {
                let [a, b, c, d] = self.recent.map(|s| s[side]);
                let (m0, m1) = ((c - a) / 2.0, (d - b) / 2.0);
                let (t2, t3) = (t * t, t * t * t);
                (2.0 * t3 - 3.0 * t2 + 1.0) * b
                    + (t3 - 2.0 * t2 + t) * m0
                    + (3.0 * t2 - 2.0 * t3) * c
                    + (t3 - t2) * m1
            });
            self.phase += self.step;
        }
    }
}

/// What the driver last told the chip about one voice.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Registers {
    pub volume: [i32; 2],
    pub pitch: i32,
    /// Whether a note began in this update.
    pub started: bool,
    /// Whether it's held and can still be heard.
    pub held: bool,
}

/// The state after one update of the driver.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct Trace {
    /// How many ticks have been played.
    pub ticks: u32,
    pub voices: [Registers; CHIP_VOICES],
    /// Volume left and right, feedback, and which voices are sent there.
    pub echo: [u8; 4],
}

/// Runs a song and reports every update of the chip, to compare with a real driver.
/// `phase` is how far past a tick the song starts, in 1/256.
#[doc(hidden)]
pub fn trace(
    profile: &DriverProfile,
    bank: Arc<SoundBank>,
    sequence: Arc<Sequence>,
    updates: usize,
    phase: u8,
) -> Vec<Trace> {
    let mut snes = Snes::new(profile, bank, sequence, CHIP_RATE, Mode::Faithful);
    snes.progress += f64::from(phase);
    let mut ticks = 0;
    let mut step = || {
        ticks += (snes.progress / 256.0) as u32;
        snes.advance_frame();
        let echo = &snes.echo.settings;
        let sent = (0..CHIP_VOICES).filter(|i| snes.tracks[*i].echo).fold(0, |all, i| all | 1 << i);
        let trace = Trace {
            ticks,
            voices: std::array::from_fn(|i| {
                let voice = &snes.voices[i];
                Registers {
                    volume: voice.volume,
                    pitch: voice.pitch,
                    started: voice.delay == START_DELAY,
                    held: voice.held() && (voice.stage == Stage::Attack || voice.level > 0),
                }
            }),
            echo: [echo.volume[0] as u8, echo.volume[1] as u8, echo.feedback as u8, sent],
        };
        for _ in 0..FRAME {
            // Never reaches the next update, which comes with the next step.
            snes.until_frame = FRAME;
            snes.run_chip();
        }
        trace
    };
    (0..updates).map(|_| step()).collect()
}
