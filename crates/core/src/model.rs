use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

macro_rules! id_type {
    ($($name:ident),*) => {$(
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub u32);
    )*};
}
id_type!(SongId, InstrumentId, SampleId, BankId);

/// Everything extracted from one game, plus the user's own work.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub source: Option<SourceInfo>,
    pub driver: DriverProfile,
    #[serde(skip)]
    pub songs: BTreeMap<SongId, Song>,
    pub instruments: BTreeMap<InstrumentId, Instrument>,
    pub banks: BTreeMap<BankId, Bank>,
    pub samples: BTreeMap<SampleId, Sample>,
    /// Problems met during extraction, kept so they can be reviewed later.
    pub warnings: Vec<String>,
}

/// Identifies the ROM without containing any of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceInfo {
    pub system: String,
    pub title: String,
    pub game_code: String,
    pub size: u64,
    pub sha1: String,
    /// Where the driver's song list was found.
    pub song_table: u32,
}

/// What a console's sound driver can do. The engine uses this to sound right;
/// the editor uses it to warn when a song exceeds the original hardware.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DriverProfile {
    pub id: String,
    pub name: String,
    pub ticks_per_quarter: u16,
    pub max_tracks: u16,
    /// Voices that can play samples. On some consoles these play everything.
    pub max_sample_voices: u16,
    /// Voices among them that can play a [`Source::Pulse`].
    #[serde(default)]
    pub max_pulse_voices: u16,
    #[serde(default = "one")]
    pub max_noise_voices: u16,
    /// Rate at which the console mixes samples, in Hz.
    pub mix_rate: u32,
    /// Envelope and sequencer updates per second.
    pub frame_rate: f64,
    /// 0.0 to 1.0.
    pub master_volume: f32,
    /// 0 to 127, used by songs that don't set their own.
    pub default_reverb: u8,
    pub params: Vec<ParamSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snes: Option<SnesTables>,
}

/// What differs between SNES games. Some of it is only for Nintendo's driver.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnesTables {
    /// The first version of the driver, which rounds some things differently.
    pub early: bool,
    /// The sound chip's main volume, 0 to 127.
    pub main_volume: u8,
    /// The 16 loudnesses songs choose between, 0 to 255.
    pub velocities: Vec<u8>,
    /// Loudness of one side for each pan position, 0 to 127. Then what the driver
    /// finds past the end, and on both sides of a position just below 0.
    pub pan: Vec<u8>,
    /// Tone filters for the echo.
    pub echo_filters: Vec<[i8; 8]>,
}

/// Range of an automation parameter, in the driver's native units.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParamSpec {
    pub param: Param,
    pub min: i32,
    pub max: i32,
    pub default: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Param {
    Volume,
    Pan,
    PitchBend,
    BendRange,
    Tune,
    KeyShift,
    LfoSpeed,
    LfoDelay,
    ModDepth,
    ModType,
    EchoVolume,
    EchoLength,
    Priority,
    /// A second volume, for swells within a part.
    Expression,
    /// Volume of the whole song, from any track.
    MasterVolume,
    /// Multiplies the vibrato depth.
    ModRange,
    /// Notes begin this many 1/64 semitones away and slide to their key.
    Sweep,
    /// 1 slides each note from the one before.
    Portamento,
    /// Replaces the key the next slide starts from.
    PortamentoKey,
    PortamentoTime,
    /// 1 joins notes that touch into one, without a new attack.
    Legato,
    /// These replace the instrument's own envelope. -1 leaves it alone.
    Attack,
    Decay,
    Sustain,
    Release,
    /// Ticks over which a note's vibrato grows to its full depth.
    LfoFade,
    /// A regular wobble in volume.
    TremoloDepth,
    TremoloSpeed,
    TremoloDelay,
    /// 0 to get louder, 1 quieter and 2 both.
    TremoloType,
    /// Turns the wave upside down on the left (1), the right (2) or both (3).
    Surround,
    /// 1 sends the track to the echo. The other echo settings are for the whole
    /// song, from any track.
    EchoSend,
    EchoLeft,
    EchoRight,
    /// In steps of 16 ms.
    EchoDelay,
    EchoFeedback,
    /// Which of [`SnesTables::echo_filters`] to use.
    EchoFilter,
    /// 1 makes the pitch follow the sound of the track before.
    PitchModulation,
    /// Keeps vibrato and slides where they are on this one tick, as some drivers do
    /// while they read that a note goes on.
    Stall,
    /// Updates between two steps of the vibrato or tremolo, for drivers that count
    /// both.
    LfoPause,
    TremoloPause,
    /// Notes slide by this much of the chip's pitch in each step.
    SlideStep,
    /// How many steps, and how many of those go the other way at the start.
    SlideLength,
    SlideBack,
    /// Updates between two steps, and before the first.
    SlidePause,
    SlideDelay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Music,
    SoundEffect,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Song {
    pub name: String,
    pub category: Category,
    #[serde(default)]
    pub favourite: bool,
    pub ticks_per_quarter: u16,
    /// Sorted by tick; always has a point at tick 0.
    pub tempo: Vec<TempoPoint>,
    pub tracks: Vec<Track>,
    /// The game's own instrument set for this song.
    pub bank: Option<BankId>,
    /// 0 to 127. `None` uses the driver's default.
    pub reverb: Option<u8>,
    /// 0 to 127, for the song as a whole.
    #[serde(default = "full_volume")]
    pub volume: u8,
    pub priority: u8,
    pub origin: Option<SongOrigin>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SongOrigin {
    pub index: u32,
    pub address: u32,
    /// Which of the game's music players runs this song.
    pub player: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TempoPoint {
    pub tick: u32,
    pub bpm: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub name: String,
    /// Sorted by start tick.
    pub notes: Vec<Note>,
    /// Sorted by tick. A change applies to notes starting on the same tick.
    pub programs: Vec<ProgramChange>,
    /// Each lane is sorted by tick.
    pub automation: BTreeMap<Param, Vec<Point>>,
    /// Driver commands the model has no equivalent for. Never dropped.
    pub raw: Vec<RawEvent>,
    /// Tracks may loop at different places.
    pub loop_range: Option<LoopRange>,
    pub end: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub start: u32,
    /// May run past the loop end, in which case the note rings into the next pass.
    pub length: u32,
    pub key: u8,
    pub velocity: u8,
    /// Set only when the note differs from the track's current instrument, e.g.
    /// when a game switches instruments between two notes of one chord.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instrument: Option<InstrumentId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProgramChange {
    pub tick: u32,
    pub program: u16,
    /// `None` if the game selected an instrument that could not be read.
    pub instrument: Option<InstrumentId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub tick: u32,
    pub value: i32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RawEvent {
    pub tick: u32,
    pub label: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopRange {
    pub start: u32,
    pub end: u32,
}

/// A numbered set of instruments, as the game groups them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bank {
    pub name: String,
    pub programs: BTreeMap<u16, InstrumentId>,
    pub address: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Instrument {
    pub name: String,
    /// Drum kits and key splits are just instruments with several zones.
    pub zones: Vec<Zone>,
    pub origin: Option<InstrumentOrigin>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InstrumentOrigin {
    pub address: u32,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Zone {
    pub key_low: u8,
    pub key_high: u8,
    pub velocity_low: u8,
    pub velocity_high: u8,
    /// Drums play at this key whichever key triggers them.
    pub fixed_key: Option<u8>,
    /// Key at which a sample plays at its own rate, if not the sample's `root_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_key: Option<u8>,
    /// The sample's rate at the root key, if not the sample's own `rate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate: Option<f64>,
    /// -64 (left) to 63 (right), added to the track's pan.
    pub pan: Option<i8>,
    pub source: Source,
    pub envelope: Envelope,
    /// Hardware length counter of chip channels; 0 is off.
    pub hardware_length: u8,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Source {
    Sample {
        sample: SampleId,
        /// Ignore the key and play at the console's mixing rate.
        fixed_rate: bool,
        reverse: bool,
    },
    Square {
        /// 0 to 3: 12.5%, 25%, 50%, 75%.
        duty: u8,
        /// Raw sweep register. Only the first square channel has one.
        sweep: Option<u8>,
    },
    /// A pulse that is high for this many eighths of its cycle, 0 to 7.
    Pulse {
        eighths: u8,
    },
    /// 32 four-bit steps, high nibble first.
    Wave {
        steps: [u8; 16],
    },
    Noise {
        short: bool,
    },
    /// The SNES sound chip's noise at one of its 32 speeds, whatever the key.
    Hiss {
        speed: u8,
    },
}

/// Envelopes keep the driver's own numbers: converting them to milliseconds
/// would lose the exact shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Envelope {
    /// MP2K samples: linear attack, exponential decay and release, per frame.
    Mp2k { attack: u8, decay: u8, sustain: u8, release: u8 },
    /// Game Boy channels: 16 volume steps.
    Psg { attack: u8, decay: u8, sustain: u8, release: u8 },
    /// Nintendo DS: every stage in decibels, 0 to 127. Release 255 rings to the end.
    Nitro { attack: u8, decay: u8, sustain: u8, release: u8 },
    /// The SNES sound chip's own registers.
    Snes { adsr1: u8, adsr2: u8, gain: u8 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub name: String,
    /// Exact playback rate at `root_key`.
    pub rate: f64,
    pub root_key: u8,
    /// Loops run from here to the end of the sample.
    pub loop_start: Option<u32>,
    pub address: Option<u32>,
    #[serde(skip, default = "empty_pcm")]
    pub pcm: Arc<[i16]>,
}

fn one() -> u16 {
    1
}

fn full_volume() -> u8 {
    127
}

fn empty_pcm() -> Arc<[i16]> {
    Arc::from([])
}

impl Track {
    /// Notes, commands and automation are all optional; this is what "empty" means.
    pub fn is_silent(&self) -> bool {
        self.notes.is_empty()
    }

    /// Where in the track playback is after `tick` ticks, following its loop.
    pub fn position(&self, tick: u64) -> u32 {
        match self.loop_range {
            Some(LoopRange { start, end }) if tick >= u64::from(end) && end > start => {
                start + ((tick - u64::from(start)) % u64::from(end - start)) as u32
            }
            _ => tick.min(u64::from(self.end)) as u32,
        }
    }
}

impl Song {
    pub fn end(&self) -> u32 {
        self.tracks.iter().map(|t| t.end).max().unwrap_or(0)
    }

    pub fn note_count(&self) -> usize {
        self.tracks.iter().map(|t| t.notes.len()).sum()
    }

    pub fn loops(&self) -> bool {
        self.tracks.iter().any(|t| t.loop_range.is_some())
    }

    /// Seconds from the start to `tick`, ignoring loops.
    pub fn seconds_at(&self, tick: u32) -> f64 {
        let mut seconds = 0.0;
        for (i, point) in self.tempo.iter().enumerate() {
            if point.tick >= tick {
                break;
            }
            let until = self.tempo.get(i + 1).map_or(tick, |next| next.tick.min(tick));
            let beats = f64::from(until - point.tick) / f64::from(self.ticks_per_quarter.max(1));
            seconds += beats * 60.0 / point.bpm;
        }
        seconds
    }

    pub fn duration(&self) -> f64 {
        self.seconds_at(self.end())
    }
}

impl Instrument {
    /// Whether each key has a sound of its own.
    pub fn is_drum_kit(&self) -> bool {
        let single = |z: &Zone| z.key_low == z.key_high;
        self.zones.len() > 1
            && (self.zones.iter().any(|z| z.fixed_key.is_some()) || self.zones.iter().all(single))
    }

    pub fn zone(&self, key: u8, velocity: u8) -> Option<&Zone> {
        self.zones.iter().find(|z| {
            (z.key_low..=z.key_high).contains(&key) && (z.velocity_low..=z.velocity_high).contains(&velocity)
        })
    }
}

impl DriverProfile {
    pub fn param(&self, param: Param) -> Option<&ParamSpec> {
        self.params.iter().find(|p| p.param == param)
    }

    /// A usual volume for new tracks, as some drivers begin with silence.
    pub fn new_track_volume(&self) -> i32 {
        self.param(Param::Volume).map_or(127, |spec| spec.max) * 100 / 127
    }
}
