//! Reproduces the SNES's sound chip and the drivers that games run on it.

use std::collections::BTreeMap;
use std::sync::Arc;

use cartwright_core::{DriverProfile, Envelope, Param};

use crate::Mode;
use crate::bank::{Sound, SoundBank};
use crate::sequence::{Event, Sequence};
use crate::sequencer::{MAX_TRACKS, Sequencer};
use crate::synth::Console;

mod chip;
mod nspc;
mod rare;
mod smoothing;
mod square;

pub use chip::shape;
use chip::{CHIP_RATE, CHIP_VOICES, Chip, LONGEST_ECHO, MAX_VOICES, START_DELAY, Stage, Voice};
pub(crate) use nspc::Nspc;
pub(crate) use rare::Rare;
pub use rare::slide_bends;
pub(crate) use square::Square;

const DEFAULT_BPM: f64 = 120.0;

/// What a driver needs to know to begin a note.
pub(crate) struct Start {
    pub key: i32,
    pub root_key: i32,
    /// The sample's rate at the root key.
    pub rate: f64,
    pub velocity: u8,
    pub envelope: Envelope,
}

/// Works out what to tell the chip, in one game company's own way.
pub(crate) trait Driver: Send + Sized {
    /// Its settings for a track, and what it keeps about each note.
    type Track: Copy + Default + Send;
    type Note: Copy + Default + Send;

    /// Chip samples between two updates.
    const FRAME: u32;
    /// Whether changing to other noise also changes the notes that are held.
    const NOISE_FOLLOWS: bool = false;
    /// Whether the chip sets the volume of the whole song, which leaves out the echo.
    const MASTER_IN_CHIP: bool = false;

    fn new(profile: &DriverProfile) -> Self;
    fn set(track: &mut Self::Track, param: Param, value: i32);
    /// The volume of the whole song.
    fn set_master(&mut self, value: i32);
    /// The setting moves evenly to this value over the tick that follows.
    fn glide(_track: &mut Self::Track, _param: Param, _next: i32) {}
    /// Carries on from how the track was before an edit.
    fn resume(_track: &mut Self::Track, _before: &Self::Track) {}
    fn start(&self, track: &Self::Track, start: &Start) -> Self::Note;
    /// Whether a note that touches the one before goes on from it.
    fn joins(_track: &Self::Track) -> bool {
        false
    }
    /// Before the events of a tick, for each track.
    fn begin_tick(_track: &mut Self::Track, _voices: &mut [Voice<Self::Note>], _index: usize) {}
    /// After the events of a tick.
    fn end_tick(tracks: &mut [TrackState<Self::Track>], voices: &mut [Voice<Self::Note>]);
    /// Sets every voice's pitch and volumes, this far `between` ticks in 1/256, or
    /// on one.
    fn update(
        &mut self,
        tracks: &mut [TrackState<Self::Track>],
        voices: &mut [Voice<Self::Note>],
        between: Option<i32>,
    );
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TrackState<T> {
    pub own: T,
    instrument: Option<u32>,
}

/// Settings of the whole song, which any track can change.
fn is_shared(param: Param) -> bool {
    use Param::*;
    matches!(param, MasterVolume | EchoLeft | EchoRight | EchoFeedback | EchoDelay | EchoFilter)
}

fn set_bit(bits: &mut u32, index: usize, on: bool) {
    *bits = *bits & !(1 << index) | u32::from(on) << index;
}

pub(crate) struct Snes<D: Driver> {
    chip: Chip<D::Note>,
    sequencer: Sequencer,
    driver: D,
    tracks: [TrackState<D::Track>; MAX_TRACKS],
    /// Progress towards the next tick, in 1/256.
    progress: f64,
    until_frame: u32,
    /// Chip samples for each output sample, how far along, and the last few.
    step: f64,
    phase: f64,
    recent: [[f32; 2]; 4],
}

impl<D: Driver> Snes<D> {
    fn set_instrument(&mut self, index: usize, instrument: Option<u32>) {
        self.tracks[index].instrument = instrument;
        let voicing = |i| self.chip.bank.voicing(i, 60, 127);
        if let Some(Sound::Hiss { speed }) =
            instrument.and_then(voicing).map(|v| v.sound).filter(|_| D::NOISE_FOLLOWS)
        {
            let mine = |v: &&mut Voice<D::Note>| v.held() && usize::from(v.track) == index;
            self.chip.voices.iter_mut().filter(mine).for_each(|v| v.noise = speed & 31);
        }
    }

    pub fn new(
        profile: &DriverProfile,
        bank: Arc<SoundBank>,
        sequence: Arc<Sequence>,
        output_rate: f64,
        mode: Mode,
    ) -> Self {
        let tables = profile.snes.as_ref();
        let filters = tables.map(|t| t.echo_filters.clone()).unwrap_or_default();
        let mut snes = Self {
            chip: Chip::new(bank, mode, filters, tables.map_or(0x60, |t| t.main_volume)),
            sequencer: Sequencer::new(sequence.clone(), DEFAULT_BPM),
            driver: D::new(profile),
            tracks: [TrackState::default(); MAX_TRACKS],
            // The first tick comes at once.
            progress: 256.0,
            until_frame: 0,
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
        let echo = &mut self.chip.echo.settings;
        match param {
            Param::MasterVolume if D::MASTER_IN_CHIP => self.chip.main_volume = value.clamp(0, 127) as u8,
            Param::MasterVolume => self.driver.set_master(value),
            Param::EchoLeft => echo.volume[0] = value,
            Param::EchoRight => echo.volume[1] = value,
            Param::EchoFeedback => echo.feedback = value,
            Param::EchoDelay => echo.delay = value.clamp(0, 15) as usize,
            Param::EchoFilter => echo.filter = value.max(0) as usize,
            Param::EchoSend => set_bit(&mut self.chip.sent, track, value != 0),
            Param::PitchModulation => set_bit(&mut self.chip.bent, track, value != 0),
            _ => D::set(&mut self.tracks[track].own, param, value),
        }
    }

    fn advance_frame(&mut self) {
        let between = if self.progress >= 256.0 {
            while self.progress >= 256.0 {
                self.progress -= 256.0;
                self.advance_tick(false);
            }
            None
        } else {
            Some(self.progress as i32)
        };
        self.driver.update(&mut self.tracks, &mut self.chip.voices, between);
        let ticks = self.sequencer.bpm / 60.0 * f64::from(self.sequencer.sequence.ticks_per_quarter);
        let tempo = ticks * 256.0 * f64::from(D::FRAME) / CHIP_RATE;
        // The game's own tempos are whole numbers. Don't let rounding build up.
        let whole = tempo.round();
        self.progress += if (tempo - whole).abs() < 1e-6 { whole } else { tempo }.min(2048.0);
    }

    /// Each track has a voice of its own. Notes drawn on top of one another borrow
    /// one that isn't holding a note.
    fn find_voice(&self, track: usize) -> usize {
        let own = track % CHIP_VOICES;
        let limit = if self.chip.mode == Mode::Clean { MAX_VOICES } else { CHIP_VOICES };
        if !self.chip.voices[own].held() && self.chip.mode == Mode::Faithful {
            return own;
        }
        let rank = |i: &usize| {
            let voice = &self.chip.voices[*i];
            (voice.held(), voice.active(), *i != own, voice.level)
        };
        let best = (0..limit).min_by_key(rank).unwrap_or(own);
        if self.chip.voices[best].held() { own } else { best }
    }

    fn run_chip(&mut self) -> [f32; 2] {
        if self.until_frame == 0 {
            self.until_frame = D::FRAME;
            self.advance_frame();
        }
        self.until_frame -= 1;
        self.chip.run()
    }
}

impl<D: Driver> Console for Snes<D> {
    fn sequencer(&self) -> &Sequencer {
        &self.sequencer
    }

    fn advance_tick(&mut self, silent: bool) {
        self.sequencer.begin_tick();
        for index in 0..self.sequencer.track_count() {
            let mine = |v: &&mut Voice<D::Note>| v.active() && usize::from(v.track) == index;
            for voice in self.chip.voices.iter_mut().filter(mine) {
                voice.ended = None;
                if let Some(gate) = &mut voice.gate {
                    *gate = gate.saturating_sub(1);
                    if *gate == 0 {
                        voice.ended = Some(voice.stage);
                        voice.stage = Stage::Release;
                    }
                }
            }
            if !self.sequencer.is_active(index) {
                continue;
            }
            D::begin_tick(&mut self.tracks[index].own, &mut self.chip.voices, index);
            while let Some(event) = self.sequencer.next_event(index) {
                match event {
                    Event::Instrument(instrument) => self.set_instrument(index, instrument),
                    Event::Param(param, value) => self.set(index, param, value),
                    Event::Glide(param, next) => D::glide(&mut self.tracks[index].own, param, next),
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
                let mine = |v: &&mut Voice<D::Note>| v.held() && usize::from(v.track) == index;
                self.chip.voices.iter_mut().filter(mine).for_each(|v| v.stage = Stage::Release);
            }
        }
        D::end_tick(&mut self.tracks, &mut self.chip.voices);
        self.sequencer.end_tick();
    }

    fn start_note(&mut self, index: usize, instrument: Option<u32>, key: u8, velocity: u8, length: u32) {
        let bank = self.chip.bank.clone();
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
        let start = Start {
            key: voicing.zone.fixed_key.unwrap_or(key).into(),
            root_key: voicing.root_key.into(),
            rate,
            velocity,
            envelope: voicing.envelope,
        };
        let note = self.driver.start(&self.tracks[index].own, &start);
        let gate = (length > 0).then_some(length);
        if D::joins(&self.tracks[index].own) {
            let before = |v: &&mut Voice<D::Note>| usize::from(v.track) == index && v.sample == sample;
            let mut voices = self.chip.voices.iter_mut().filter(before);
            if let Some((voice, stage)) = voices.find_map(|v| v.ended.take().map(|stage| (v, stage))) {
                (voice.note, voice.stage, voice.gate, voice.pressed) = (note, stage, gate, key);
                return;
            }
        }
        let slot = self.find_voice(index);
        self.chip.voices[slot] = Voice {
            note,
            stage: Stage::Attack,
            track: index as u8,
            pressed: key,
            gate,
            sample,
            noise,
            adsr1,
            adsr2,
            gain,
            delay: START_DELAY,
            ..Voice::default()
        };
    }

    fn note_off(&mut self, key: u8) {
        let mine = |v: &&mut Voice<D::Note>| v.held() && v.gate.is_none() && v.pressed == key;
        self.chip.voices.iter_mut().filter(mine).for_each(|v| v.stage = Stage::Release);
    }

    fn replace_sequence(&mut self, sequence: Arc<Sequence>) -> Arc<Sequence> {
        let before = self.tracks;
        for spec in &sequence.defaults {
            for track in 0..MAX_TRACKS {
                self.set(track, spec.param, spec.default);
            }
        }
        let mut settings = self.tracks;
        let chip = &mut self.chip;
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
            Event::Param(Param::EchoSend, value) => set_bit(&mut chip.sent, track, value != 0),
            Event::Param(Param::PitchModulation, value) => set_bit(&mut chip.bent, track, value != 0),
            Event::Param(param, value) => D::set(&mut settings[track].own, param, value),
            Event::Glide(..) | Event::Note { .. } => {}
        });
        for (track, before) in settings.iter_mut().zip(&before) {
            D::resume(&mut track.own, &before.own);
        }
        self.tracks = settings;
        for (param, (_, value)) in shared {
            self.set(0, param, value);
        }
        old
    }

    fn set_muted(&mut self, tracks: u32) {
        self.chip.muted = tracks;
    }

    fn levels(&self, report: &mut dyn FnMut(usize, f32)) {
        for voice in self.chip.voices.iter().filter(|v| v.active()) {
            let volume = voice.volume.iter().map(|v| v.abs()).max().unwrap_or(0);
            report(voice.track.into(), (volume * voice.level) as f32 / (128.0 * 2048.0));
        }
    }

    fn active_voices(&self) -> usize {
        self.chip.voices.iter().filter(|v| v.active()).count()
    }

    fn ringing(&self) -> bool {
        let echo = &self.chip.echo;
        echo.settings.volume != [0; 2] && echo.quiet < LONGEST_ECHO as u32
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
    /// The speed of the noise it plays instead of a sample.
    pub noise: Option<u8>,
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
    pub main_volume: u8,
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
    fn run<D: Driver>(snes: Snes<D>, updates: usize, phase: u8) -> Vec<Trace> {
        snes.trace(updates, phase)
    }
    let (rate, mode) = (CHIP_RATE, Mode::Faithful);
    match profile.id.as_str() {
        "square" => run(Snes::<Square>::new(profile, bank, sequence, rate, mode), updates, phase),
        "rare" => run(Snes::<Rare>::new(profile, bank, sequence, rate, mode), updates, phase),
        _ => run(Snes::<Nspc>::new(profile, bank, sequence, rate, mode), updates, phase),
    }
}

impl<D: Driver> Snes<D> {
    fn trace(mut self, updates: usize, phase: u8) -> Vec<Trace> {
        self.progress += f64::from(phase);
        let mut ticks = 0;
        let mut step = || {
            ticks += (self.progress / 256.0) as u32;
            self.advance_frame();
            let echo = &self.chip.echo.settings;
            let trace = Trace {
                ticks,
                voices: std::array::from_fn(|i| {
                    let voice = &self.chip.voices[i];
                    Registers {
                        volume: voice.volume,
                        pitch: voice.pitch,
                        noise: voice.sample.is_none().then_some(voice.noise),
                        started: voice.delay == START_DELAY,
                        held: voice.held() && (voice.stage == Stage::Attack || voice.level > 0),
                    }
                }),
                main_volume: self.chip.main_volume,
                echo: [echo.volume[0] as u8, echo.volume[1] as u8, echo.feedback as u8, self.chip.sent as u8],
            };
            for _ in 0..D::FRAME {
                self.chip.run();
            }
            trace
        };
        (0..updates).map(|_| step()).collect()
    }
}
