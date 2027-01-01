//! Nintendo's own sound driver (N-SPC). It updates 500 times a second, and its sums
//! keep only whole bytes.

use cartwright_core::{DriverProfile, Param, SnesTables};

use super::chip::{CHIP_RATE, Voice};
use super::{Driver, Start, TrackState};

/// The driver's key 0, as a MIDI key.
const LOWEST_KEY: i32 = 24;
/// Highest key, in 1/256 semitones, that the driver can work out.
const HIGHEST: i32 = 0x53FF;
const OCTAVES: i32 = 7;
/// The chip's pitch for each semitone of the highest octave, and the next.
const PITCHES: [i32; 13] =
    [0x10BE, 0x11BC, 0x12CA, 0x13E8, 0x1518, 0x1658, 0x17AC, 0x1916, 0x1A94, 0x1C28, 0x1DD4, 0x1F9A, 0x217C];
/// The chip's pitch at middle C for a tuning of 1.
const MIDDLE_C_PITCH: f64 = 535.0;

#[derive(Clone, Copy, Debug, Default)]
pub struct Note {
    /// Pitch multiplier, where 256 is 1.
    tuning: i32,
    /// In 1/256 semitones, with the track's fine tuning when the note began.
    key: i32,
    /// 0 to 255.
    velocity: i32,

    vibrato_wait: i32,
    vibrato_grown: i32,
    vibrato_phase: i32,
    tremolo_wait: i32,
    tremolo_phase: i32,
}

/// The driver's triangle wave: up to 252 and back, twice in 256.
fn triangle(phase: i32) -> i32 {
    let wave = phase << 2 & 0xFF;
    if phase & 0x40 != 0 { wave ^ 0xFF } else { wave }
}

fn times(a: i32, b: i32) -> i32 {
    (a * b) >> 8
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Track {
    volume: i32,
    /// From 0 at the right to 20 at the left, in 1/256.
    pan: i32,
    /// How far this will have moved by the next tick.
    pan_step: i32,
    surround: i32,
    bend: i32,
    /// In 1/256 semitones, unlike the bend.
    bend_step: i32,
    bend_range: i32,
    tune: i32,
    vibrato_delay: i32,
    vibrato_speed: i32,
    vibrato_depth: i32,
    vibrato_fade: i32,
    /// The depth now, which grows during a note. Carries over to the next.
    vibrato_now: i32,
    /// The vibrato stands still on the next tick. Slides have no point there.
    stalled: bool,
    tremolo_delay: i32,
    tremolo_speed: i32,
    tremolo_depth: i32,
}

/// The driver's pan for one of ours, exact for its 21 positions.
fn driver_pan(value: i32) -> i32 {
    if value == 63 {
        return 0;
    }
    let pan = 10 * 256 - value * 40;
    let whole = (pan + 128) >> 8;
    if (pan - (whole << 8)).abs() <= 20 { whole << 8 } else { pan }.clamp(-255, 21 * 256 - 1)
}

impl Track {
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
            Param::Stall => self.stalled = value != 0,
            Param::TremoloDelay => self.tremolo_delay = value,
            Param::TremoloSpeed => self.tremolo_speed = value,
            Param::TremoloDepth => self.tremolo_depth = value,
            // The rest are for the whole song, or not this driver's.
            _ => {}
        }
    }

    /// Bend in 1/256 semitones.
    fn bent(&self, value: i32) -> i32 {
        value * self.bend_range / 32
    }
}

pub struct Nspc {
    tables: SnesTables,
    master: i32,
}

impl Nspc {
    /// Moves a note's vibrato and tremolo on by a tick.
    fn step_modulation(note: &mut Note, track: &mut Track) {
        if track.vibrato_depth > 0 {
            if note.vibrato_wait < track.vibrato_delay {
                note.vibrato_wait += 1;
            } else {
                // The delay may have been shortened.
                note.vibrato_wait = track.vibrato_delay;
                if note.vibrato_grown == track.vibrato_fade {
                    track.vibrato_now = track.vibrato_depth;
                } else {
                    let before = if note.vibrato_grown == 0 { 0 } else { track.vibrato_now };
                    let step = track.vibrato_depth / track.vibrato_fade.max(1);
                    track.vibrato_now = (before + step).min(track.vibrato_depth);
                    note.vibrato_grown += 1;
                }
                note.vibrato_phase = (note.vibrato_phase + track.vibrato_speed) & 0xFF;
            }
        }
    }

    fn step_tremolo(note: &mut Note, track: &Track) {
        if track.tremolo_depth > 0 {
            if note.tremolo_wait < track.tremolo_delay {
                note.tremolo_wait += 1;
            } else {
                note.tremolo_wait = track.tremolo_delay + 1;
                if note.tremolo_phase & 0x80 != 0 && track.tremolo_depth == 0xFF {
                    note.tremolo_phase = 0x80;
                } else {
                    note.tremolo_phase = (note.tremolo_phase + track.tremolo_speed) & 0xFF;
                }
            }
        }
    }
}

impl Driver for Nspc {
    type Track = Track;
    type Note = Note;

    const FRAME: u32 = 64;

    fn new(profile: &DriverProfile) -> Self {
        let mut tables = profile.snes.clone().unwrap_or(SnesTables {
            early: false,
            main_volume: 0x60,
            velocities: Vec::new(),
            pan: Vec::new(),
            echo_filters: Vec::new(),
        });
        // Never trust a project file to be complete.
        if tables.pan.len() < 22 {
            tables.pan.resize(22, 0x7F);
        }
        tables.pan.resize(24, 0);
        Self { tables, master: 0 }
    }

    fn set(track: &mut Track, param: Param, value: i32) {
        track.set(param, value);
    }

    fn set_master(&mut self, value: i32) {
        self.master = value;
    }

    fn glide(track: &mut Track, param: Param, next: i32) {
        if param == Param::Pan {
            track.pan_step = driver_pan(next) - track.pan;
        } else {
            // The short way round, as keys wrap in two bytes.
            track.bend_step = track.bent(next).wrapping_sub(track.bent(track.bend)) as i16 as i32;
        }
    }

    fn resume(track: &mut Track, before: &Track) {
        track.vibrato_now = before.vibrato_now.min(track.vibrato_depth);
        // Meant for one tick only, which may be long gone.
        track.stalled = before.stalled;
        // Moves in the middle of a tick go on, unless this edit changed them.
        if track.pan == before.pan {
            track.pan_step = before.pan_step;
        }
        if track.bend == before.bend {
            track.bend_step = before.bend_step;
        }
    }

    fn start(&self, track: &Track, start: &Start) -> Note {
        let &Start { key, root_key, rate, velocity, .. } = start;
        // Between the driver's 16 loudnesses, use the number as it is.
        let exact = self.tables.velocities.iter().find(|v| **v / 2 == velocity);
        Note {
            tuning: (rate / CHIP_RATE * 4096.0 * 256.0 / MIDDLE_C_PITCH).round().clamp(0.0, 65_535.0) as i32,
            key: (key - LOWEST_KEY - (root_key - 60)) * 256 + track.tune,
            velocity: exact.map_or(i32::from(velocity) * 2 + 1, |v| i32::from(*v)),
            // An odd growing time starts the wave from its other half.
            vibrato_phase: if self.tables.early { 0 } else { (track.vibrato_fade & 1) << 7 },
            ..Note::default()
        }
    }

    fn begin_tick(track: &mut Track, voices: &mut [Voice<Note>], index: usize) {
        (track.pan_step, track.bend_step) = (0, 0);
        if std::mem::take(&mut track.stalled) {
            return;
        }
        for voice in voices.iter_mut().filter(|v| v.active() && usize::from(v.track) == index) {
            Self::step_modulation(&mut voice.note, track);
        }
    }

    fn end_tick(tracks: &mut [TrackState<Track>], voices: &mut [Voice<Note>]) {
        for voice in voices.iter_mut().filter(|v| v.active()) {
            Self::step_tremolo(&mut voice.note, &tracks[usize::from(voice.track)].own);
        }
    }

    fn update(&mut self, tracks: &mut [TrackState<Track>], voices: &mut [Voice<Note>], between: Option<i32>) {
        for voice in voices.iter_mut().filter(|v| v.active()) {
            let track = &tracks[usize::from(voice.track)].own;
            let note = &voice.note;
            let part = |step: i32| between.map_or(0, |now| times(step.abs(), now) * step.signum());

            let loudness = self.tables.loudness(note, track, self.master, between);
            let pan = track.pan + part(track.pan_step);
            for (side, pan) in [pan, 20 * 256 - pan].into_iter().enumerate() {
                let pan = pan.clamp(-256, 21 * 256 - 1);
                // Just below 0 is kept after the others.
                let place = if pan < 0 { 22 } else { (pan >> 8) as usize };
                let [low, high] = [place, place + 1].map(|i| i32::from(self.tables.pan[i]));
                let share = (low + times((high - low) & 0xFF, pan & 0xFF)) & 0xFF;
                let volume = i32::from(times(share, loudness) as u8 as i8);
                voice.volume[side] = if track.surround >> side & 1 != 0 { -volume } else { volume };
            }

            let mut pitch = note.key + track.bent(track.bend) + part(track.bend_step);
            if track.vibrato_now > 0 && note.vibrato_wait == track.vibrato_delay {
                let phase =
                    note.vibrato_phase + between.map_or(0, |now| times(track.vibrato_speed & 0xFF, now));
                let wave = triangle(phase & 0xFF);
                let depth = track.vibrato_now;
                // From here on depths are whole semitones.
                let bend = if depth >= 0xF1 { (depth & 15) * wave } else { times(depth, wave) };
                pitch += if phase & 0x80 != 0 { -bend } else { bend };
            }
            voice.pitch = self.tables.pitch(pitch, note.tuning);
        }
    }
}

/// The driver's sums that depend on its version.
trait Sums {
    fn loudness(&self, note: &Note, track: &Track, master: i32, between: Option<i32>) -> i32;
    fn pitch(&self, key: i32, tuning: i32) -> i32;
}

impl Sums for SnesTables {
    /// 0 to 255. Squared at the end, so volumes follow a curve.
    fn loudness(&self, note: &Note, track: &Track, master: i32, between: Option<i32>) -> i32 {
        let wobbling = track.tremolo_depth > 0
            && if between.is_some() {
                note.tremolo_wait >= track.tremolo_delay
            } else {
                note.tremolo_wait > track.tremolo_delay
            };
        let dip = if wobbling {
            let phase = note.tremolo_phase + between.map_or(0, |now| times(track.tremolo_speed & 0xFF, now));
            let wave = phase << 1 & 0xFF;
            let wave = if phase & 0x80 != 0 { wave ^ 0xFF } else { wave };
            times(wave, track.tremolo_depth)
        } else {
            0
        };
        let sum = if self.early {
            let velocity = note.velocity - times(dip, note.velocity);
            times(times(velocity, track.volume), master)
        } else {
            times(times(times(0xFF - dip, master), note.velocity), track.volume)
        };
        times(sum, sum)
    }

    /// The chip's pitch for a key in 1/256 semitones.
    fn pitch(&self, mut key: i32, tuning: i32) -> i32 {
        if self.early {
            key = key.clamp(0, HIGHEST);
        } else {
            // Keys wrap around in two bytes, so that the lowest count as the highest.
            key &= 0xFFFF;
        }
        // High and low keys are stretched a little, as pianos are tuned.
        let whole = key >> 8;
        if whole >= 0x34 {
            key += whole - 0x34;
        } else if whole < 0x13 {
            key += (whole - 0x13) * 2;
        }
        if self.early {
            if key < 0 {
                // The lowest key slips below what the driver can work out.
                return 0;
            }
        } else {
            key &= 0x7FFF;
            if key >= OCTAVES * 12 * 256 {
                return 0;
            }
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
