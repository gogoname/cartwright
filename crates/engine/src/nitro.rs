//! Reproduces Nintendo's DS sound driver and the console's 16 sound channels.
//!
//! The driver runs about 192 times a second. Volumes are added up in tenths of a
//! decibel and pitches in 1/64 semitones, then turned into the few bits the hardware
//! takes. That rounding, and the hardware's lack of smoothing, are part of the sound.

use std::sync::Arc;

use cartwright_core::{DriverProfile, Envelope, Param};

use crate::Mode;
use crate::bank::{Sound, SoundBank};
use crate::pcm::{advance, cubic, read_at};
use crate::sequence::{Event, Sequence};
use crate::sequencer::{MAX_TRACKS, Sequencer};
use crate::synth::Console;

/// Half the console's clock, which the channels' timers count.
const TIMER_RATE: f64 = 33_513_982.0 / 2.0;
/// Timer counts in one step of the mixer.
const MIXER_PERIOD: f64 = 512.0;
/// Channel timer that plays chip sounds at middle C.
const CHIP_TIMER: f64 = 8006.0;
const CHIP_ROOT: u8 = 60;

const HARDWARE_VOICES: usize = 16;
/// Enough voices that clean mode never audibly runs out.
const MAX_VOICES: usize = 64;
/// Order in which the driver looks for a channel. Only channels 8 to 13 can play
/// pulses, and only 14 and 15 noise.
const SEARCH_ORDER: [usize; HARDWARE_VOICES] = [4, 5, 6, 7, 2, 0, 3, 1, 8, 9, 10, 11, 14, 12, 15, 13];
const PULSE_VOICES: std::ops::Range<usize> = 8..14;
const NOISE_VOICES: std::ops::Range<usize> = 14..16;

/// Silence, in tenths of a decibel.
const SILENCE: i32 = -723;
/// Envelopes are finer by this factor.
const FINE: i32 = 128;
const DEFAULT_BPM: f64 = 120.0;
const MAX_TICKS_PER_FRAME: f64 = 32.0;
/// The converter has 10 bits.
const OUTPUT_STEPS: f32 = 512.0;
/// Chip sounds average this many points an output sample, against false low notes.
const OVERSAMPLE: u32 = 8;

/// Loudness of a 0 to 127 setting in tenths of a decibel. It follows a square law.
fn decibels(value: i32) -> i32 {
    match value {
        ..=0 => -32_768,
        value => ((400.0 * (f64::from(value.min(127)) / 127.0).log10()).round() as i32).max(-722),
    }
}

/// Fraction of the distance to full volume, in 1/256, left after one step.
fn attack_factor(value: i32) -> i32 {
    const FASTEST: [i32; 19] =
        [0, 1, 5, 14, 26, 38, 51, 63, 73, 84, 92, 100, 109, 116, 123, 127, 132, 137, 143];
    let value = value.clamp(0, 127);
    if value < 109 { 255 - value } else { FASTEST[(127 - value) as usize] }
}

/// Fall in each step, in 1/128 of a tenth of a decibel.
fn fall(value: i32) -> i32 {
    match value.clamp(0, 127) {
        127 => 0xFFFF,
        126 => 0x3C00,
        value if value < 50 => value * 2 + 1,
        value => 0x1E00 / (126 - value),
    }
}

/// How long and how far the envelopes go, for turning them into other formats.
pub mod shape {
    /// Seconds from silence to within 6 dB of full volume.
    pub fn attack_seconds(attack: u8, frame_rate: f64) -> f64 {
        let factor = f64::from(super::attack_factor(attack.into())) / 256.0;
        if factor <= 0.0 { 0.0 } else { (60.0 / 723.0f64).ln() / factor.ln() / frame_rate }
    }

    /// Decibels a second for a decay or release setting.
    pub fn fall_rate(value: u8, frame_rate: f64) -> f64 {
        f64::from(super::fall(value.into())) / f64::from(super::FINE) / 10.0 * frame_rate
    }

    /// Decibels below full volume of a sustain, volume or velocity setting.
    pub fn depth(value: u8) -> f64 {
        -f64::from(super::decibels(value.into()).max(super::SILENCE)) / 10.0
    }

    /// Steps per second of the noise generator at a key, or eight times the pitch of
    /// a pulse.
    pub fn chip_rate(key: f64) -> f64 {
        super::TIMER_RATE / super::CHIP_TIMER * ((key - f64::from(super::CHIP_ROOT)) / 12.0).exp2()
    }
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

#[derive(Clone, Copy, Debug, Default)]
struct Vibrato {
    kind: i32,
    speed: i32,
    depth: i32,
    range: i32,
    delay: i32,
}

#[derive(Clone, Copy, Debug)]
struct Voice {
    stage: Stage,
    track: u8,
    key: i32,
    /// Key held down, for notes played by hand.
    pressed: u8,
    root_key: i32,
    velocity: i32,
    priority: i32,
    /// Ticks until release, or `None` to sound until stopped.
    gate: Option<u32>,
    sound: Sound,
    /// Attack, decay, sustain, release.
    envelope: [i32; 4],
    /// The envelope's level, 0 at full volume and negative below.
    level: i32,
    zone_pan: i32,
    sweep: i32,
    sweep_length: i32,
    sweep_position: i32,
    /// Whether the slide moves with the driver's clock rather than the song's ticks.
    timed_sweep: bool,
    vibrato: Vibrato,
    vibrato_wait: i32,
    vibrato_phase: i32,
    /// From the track. These stop following it once the note is released.
    volume: i32,
    bend: i32,
    pan: i32,

    /// Loudness worked out last, to choose which voice to give up.
    loudness: i32,
    gain: [f32; 2],
    previous: [f32; 2],
    fresh: bool,
    /// Sample frames, or waveform steps, per second.
    speed: f64,
    position: f64,
    noise: u16,
}

const SILENT: Voice = Voice {
    stage: Stage::Off,
    track: 0,
    key: 0,
    pressed: 0,
    root_key: 0,
    velocity: 0,
    priority: 0,
    gate: None,
    sound: Sound::Noise { short: false },
    envelope: [0; 4],
    level: 0,
    zone_pan: 0,
    sweep: 0,
    sweep_length: 0,
    sweep_position: 0,
    timed_sweep: false,
    vibrato: Vibrato { kind: 0, speed: 0, depth: 0, range: 0, delay: 0 },
    vibrato_wait: 0,
    vibrato_phase: 0,
    volume: 0,
    bend: 0,
    pan: 0,
    loudness: 0,
    gain: [0.0; 2],
    previous: [0.0; 2],
    fresh: false,
    speed: 0.0,
    position: 0.0,
    noise: 0x7FFF,
};

impl Voice {
    fn active(&self) -> bool {
        self.stage != Stage::Off
    }

    fn release(&mut self) {
        self.stage = Stage::Release;
        // First to go when channels run out.
        self.priority = 1;
    }

    /// Moves the envelope on and returns its level.
    fn step_envelope(&mut self) -> i32 {
        let [attack, decay, sustain, release] = self.envelope;
        match self.stage {
            Stage::Attack => {
                self.level = -((-self.level * attack_factor(attack)) >> 8);
                if self.level == 0 {
                    self.stage = Stage::Decay;
                }
            }
            Stage::Decay => {
                let floor = decibels(sustain).max(-32_768) * FINE;
                self.level -= fall(decay);
                if self.level <= floor {
                    self.level = floor;
                    self.stage = Stage::Sustain;
                }
            }
            Stage::Release => self.level = (self.level - fall(release)).max(-32_768 * FINE),
            Stage::Sustain | Stage::Off => {}
        }
        self.level >> 7
    }

    fn step_sweep(&mut self) -> i32 {
        if self.sweep == 0 || self.sweep_position >= self.sweep_length {
            return 0;
        }
        let left = i64::from(self.sweep_length - self.sweep_position);
        let now = i64::from(self.sweep) * left / i64::from(self.sweep_length);
        if self.timed_sweep {
            self.sweep_position += 1;
        }
        now as i32
    }

    fn step_vibrato(&mut self) -> i32 {
        let Vibrato { kind, speed, depth, range, delay } = self.vibrato;
        if self.vibrato_wait < delay {
            self.vibrato_wait += 1;
            return 0;
        }
        let angle = f64::from(self.vibrato_phase >> 8) / 128.0 * std::f64::consts::TAU;
        let wave = (angle.sin() * 127.0).round() as i32 * depth * range;
        self.vibrato_phase = (self.vibrato_phase + (speed << 6)) & 0x7FFF;
        // At most 6 dB, nearly a semitone, or the full width.
        if kind == 1 { (wave * 60) >> 14 } else { (wave << 6) >> 14 }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct TrackState {
    instrument: Option<u32>,
    volume: i32,
    expression: i32,
    pan: i32,
    bend: i32,
    bend_range: i32,
    key_shift: i32,
    priority: i32,
    vibrato: Vibrato,
    /// Attack, decay, sustain, release, or -1 to use the instrument's.
    envelope: [i32; 4],
    portamento: bool,
    portamento_key: i32,
    portamento_time: i32,
    sweep: i32,
    legato: bool,
}

impl TrackState {
    fn set(&mut self, param: Param, value: i32) {
        match param {
            Param::Volume => self.volume = value,
            Param::Expression => self.expression = value,
            Param::Pan => self.pan = value,
            Param::PitchBend => self.bend = value,
            Param::BendRange => self.bend_range = value,
            Param::KeyShift => self.key_shift = value,
            Param::Priority => self.priority = value,
            Param::ModType => self.vibrato.kind = value,
            Param::LfoSpeed => self.vibrato.speed = value,
            Param::ModDepth => self.vibrato.depth = value,
            Param::ModRange => self.vibrato.range = value,
            Param::LfoDelay => self.vibrato.delay = value,
            Param::Attack => self.envelope[0] = value,
            Param::Decay => self.envelope[1] = value,
            Param::Sustain => self.envelope[2] = value,
            Param::Release => self.envelope[3] = value,
            Param::Portamento => self.portamento = value != 0,
            Param::PortamentoKey => self.portamento_key = value,
            Param::PortamentoTime => self.portamento_time = value,
            Param::Sweep => self.sweep = value,
            Param::Legato => self.legato = value != 0,
            // The song's own volume is kept elsewhere; the rest aren't this driver's.
            _ => {}
        }
    }
}

pub(crate) struct Nitro {
    bank: Arc<SoundBank>,
    sequencer: Sequencer,
    mode: Mode,
    output_rate: f64,
    frame_rate: f64,
    tracks: [TrackState; MAX_TRACKS],
    voices: [Voice; MAX_VOICES],
    muted: u32,
    main_volume: i32,
    tick_fraction: f64,
    /// Position within the driver's current step, 0.0 to 1.0.
    frame_position: f64,
    /// Faithful mode: the mixer's current output and how much of it is still to come.
    held: [f32; 2],
    held_left: f64,
}

impl Nitro {
    pub fn new(
        profile: &DriverProfile,
        bank: Arc<SoundBank>,
        sequence: Arc<Sequence>,
        output_rate: f64,
        mode: Mode,
    ) -> Self {
        let mut tracks = [TrackState::default(); MAX_TRACKS];
        let mut main_volume = 127;
        for spec in &sequence.defaults {
            tracks.iter_mut().for_each(|track| track.set(spec.param, spec.default));
            if spec.param == Param::MasterVolume {
                main_volume = spec.default;
            }
        }
        Self {
            bank,
            sequencer: Sequencer::new(sequence, DEFAULT_BPM),
            mode,
            output_rate,
            frame_rate: profile.frame_rate.clamp(20.0, 1000.0),
            tracks,
            voices: [SILENT; MAX_VOICES],
            muted: 0,
            main_volume,
            // The driver plays the first tick at once.
            tick_fraction: 1.0,
            frame_position: 1.0,
            held: [0.0; 2],
            held_left: 0.0,
        }
    }

    fn advance_frame(&mut self) {
        while self.tick_fraction >= 1.0 {
            self.tick_fraction -= 1.0;
            self.advance_tick(false);
        }
        let quarters = self.sequencer.bpm / 60.0 / FRAMES_PER_SECOND_NOMINAL;
        let per_frame = quarters * f64::from(self.sequencer.sequence.ticks_per_quarter);
        self.tick_fraction += per_frame.min(MAX_TICKS_PER_FRAME);
        self.follow_tracks();
        self.update_voices();
    }

    /// Passes the tracks' settings on to their notes, and ends notes that are due.
    fn follow_tracks(&mut self) {
        let song = decibels(self.sequencer.sequence.volume.into());
        for voice in self.voices.iter_mut().filter(|v| v.active() && v.stage != Stage::Release) {
            let track = &self.tracks[usize::from(voice.track)];
            voice.volume =
                decibels(track.volume) + decibels(track.expression) + decibels(self.main_volume) + song;
            voice.bend = (track.bend * (track.bend_range << 6)) >> 7;
            voice.pan = track.pan;
            voice.vibrato = track.vibrato;
            if voice.gate == Some(0) {
                voice.release();
            }
        }
    }

    fn update_voices(&mut self) {
        let clean = self.mode == Mode::Clean;
        for voice in self.voices.iter_mut().filter(|v| v.active()) {
            let mut volume = decibels(voice.velocity) + voice.step_envelope() + voice.volume;
            let mut pitch = (voice.key - voice.root_key) * 64 + voice.step_sweep() + voice.bend;
            let mut pan = voice.zone_pan + voice.pan + 64;
            let vibrato = voice.step_vibrato();
            match voice.vibrato.kind {
                0 => pitch += vibrato,
                1 => volume += vibrato,
                _ => pan += vibrato,
            }
            if voice.stage == Stage::Release && volume <= SILENCE {
                voice.stage = Stage::Off;
                continue;
            }
            let volume = volume.clamp(SILENCE, 0);
            voice.loudness = volume;
            voice.previous = voice.gain;
            let level = if self.muted >> voice.track & 1 != 0 || volume == SILENCE {
                0.0
            } else if clean {
                10f32.powf(volume as f32 / 200.0)
            } else {
                hardware_volume(volume)
            };
            let pan = pan.clamp(0, 127);
            let right = if pan == 127 { 1.0 } else { pan as f32 / 128.0 };
            voice.gain = [level * (1.0 - right), level * right];
            if std::mem::take(&mut voice.fresh) {
                voice.previous = voice.gain;
            }

            let base = match voice.sound {
                Sound::Sample { index, .. } => TIMER_RATE / self.bank.samples[index as usize].rate,
                _ => CHIP_TIMER,
            };
            let mut timer = base.round() * (-f64::from(pitch) / 768.0).exp2();
            if !clean {
                timer = timer.floor().clamp(16.0, 65_535.0);
                if matches!(voice.sound, Sound::Pulse { .. }) {
                    // The driver keeps pulses to every fourth setting.
                    timer = (timer / 4.0).floor() * 4.0;
                }
            }
            voice.speed = TIMER_RATE / timer;
        }
    }

    /// Picks a channel for a new note, or `None` if all are busy with more important
    /// ones. The least important goes first, then the quietest.
    fn find_voice(&self, sound: Sound, priority: i32) -> Option<usize> {
        let rank = |i: usize| {
            let voice = &self.voices[i];
            if voice.active() { (voice.priority, voice.loudness) } else { (-1, i32::MIN) }
        };
        let best = match (self.mode, sound) {
            (Mode::Clean, _) => (0..MAX_VOICES).min_by_key(|i| rank(*i)),
            (_, Sound::Pulse { .. }) => {
                SEARCH_ORDER.into_iter().filter(|i| PULSE_VOICES.contains(i)).min_by_key(|i| rank(*i))
            }
            (_, Sound::Noise { .. }) => {
                SEARCH_ORDER.into_iter().filter(|i| NOISE_VOICES.contains(i)).min_by_key(|i| rank(*i))
            }
            _ => SEARCH_ORDER.into_iter().min_by_key(|i| rank(*i)),
        };
        best.filter(|i| rank(*i).0 <= priority)
    }

    fn count_gates(&mut self, track: u8) {
        for voice in self.voices.iter_mut().filter(|v| v.active() && v.track == track) {
            if let Some(gate) = &mut voice.gate {
                *gate = gate.saturating_sub(1);
            }
            if !voice.timed_sweep && voice.sweep_position < voice.sweep_length {
                voice.sweep_position += 1;
            }
        }
    }

    // ----- Mixing -----

    /// One step of the console's mixer: no smoothing between sample values, and only
    /// ten bits of output.
    fn mix_faithful(&mut self) -> [f32; 2] {
        let mut out = [0.0f32; 2];
        for voice in self.voices[..HARDWARE_VOICES].iter_mut().filter(|v| v.active()) {
            let value = match voice.sound {
                Sound::Sample { index, .. } => {
                    let sample = &self.bank.samples[index as usize];
                    if voice.position >= sample.data.len() as f64 {
                        voice.stage = Stage::Off;
                        continue;
                    }
                    let value = read_at(&sample.data, sample.loop_start, false, voice.position as i64);
                    let step = voice.speed * MIXER_PERIOD / TIMER_RATE;
                    voice.position = advance(voice.position, step, &sample.data, sample.loop_start);
                    value / 128.0
                }
                _ => voice.chip(voice.speed * MIXER_PERIOD / TIMER_RATE, 1),
            };
            out[0] += value * voice.gain[0];
            out[1] += value * voice.gain[1];
        }
        out.map(|s| ((s * OUTPUT_STEPS).floor() / OUTPUT_STEPS).clamp(-1.0, 1.0 - 1.0 / OUTPUT_STEPS))
    }

    /// Mixes one sample at the output rate, with smooth volume changes.
    fn mix_clean(&mut self) -> [f32; 2] {
        let blend = self.frame_position as f32;
        let mut out = [0.0f32; 2];
        for voice in self.voices.iter_mut().filter(|v| v.active()) {
            let step = voice.speed / self.output_rate;
            let value = match voice.sound {
                Sound::Sample { index, .. } => {
                    let sample = &self.bank.samples[index as usize];
                    let Some(value) = cubic(&sample.data, sample.loop_start, false, voice.position) else {
                        voice.stage = Stage::Off;
                        continue;
                    };
                    voice.position = advance(voice.position, step, &sample.data, sample.loop_start);
                    value / 128.0
                }
                _ => voice.chip(step, OVERSAMPLE),
            };
            for (side, out) in out.iter_mut().enumerate() {
                *out += value * (voice.previous[side] + (voice.gain[side] - voice.previous[side]) * blend);
            }
        }
        out
    }
}

/// The driver counts on exactly this rate, though the clock runs slightly slower.
const FRAMES_PER_SECOND_NOMINAL: f64 = 192.0;

/// Loudness as the hardware can set it: seven bits, and a coarse divider.
fn hardware_volume(decibels: i32) -> f32 {
    let shift = match decibels {
        ..-240 => 4,
        -240..-120 => 2,
        -120..-60 => 1,
        _ => 0,
    };
    let steps = (127.0 * 10f32.powf(decibels as f32 / 200.0) * (1 << shift) as f32).round().min(127.0);
    // The highest setting counts as one more.
    let steps = if steps == 127.0 { 128.0 } else { steps };
    steps / 128.0 / (1 << shift) as f32
}

impl Voice {
    /// The pulse or noise generator's average over `step` of its own steps.
    fn chip(&mut self, step: f64, points: u32) -> f32 {
        let mut sum = 0.0;
        for _ in 0..points {
            let high = match self.sound {
                Sound::Pulse { eighths } => self.position as u32 & 7 >= 8 - u32::from(eighths.min(7)),
                _ => self.noise & 0x8000 == 0,
            };
            sum += if high { 1.0 } else { -1.0 };
            self.position += step / f64::from(points);
            if let Sound::Pulse { .. } = self.sound {
                self.position %= 8.0;
            } else {
                while self.position >= 1.0 {
                    self.position -= 1.0;
                    // Fifteen bits of state; the highest here is the output.
                    let state = self.noise & 0x7FFF;
                    self.noise = if state & 1 != 0 { (state >> 1 ^ 0x6000) | 0x8000 } else { state >> 1 };
                }
            }
        }
        sum / points as f32
    }
}

impl Console for Nitro {
    fn sequencer(&self) -> &Sequencer {
        &self.sequencer
    }

    fn advance_tick(&mut self, silent: bool) {
        self.sequencer.begin_tick();
        for index in 0..self.sequencer.track_count() {
            self.count_gates(index as u8);
            if !self.sequencer.is_active(index) {
                continue;
            }
            while let Some(event) = self.sequencer.next_event(index) {
                match event {
                    Event::Instrument(instrument) => self.tracks[index].instrument = instrument,
                    Event::Param(Param::MasterVolume, value) => self.main_volume = value,
                    Event::Param(param, value) => self.tracks[index].set(param, value),
                    Event::Glide(..) => {}
                    Event::Note { length, key, velocity, instrument } => {
                        let instrument = instrument.or(self.tracks[index].instrument);
                        if !silent {
                            self.start_note(index, instrument, key, velocity, length);
                        }
                        let track = &mut self.tracks[index];
                        track.portamento_key = (i32::from(key) + track.key_shift).clamp(0, 127);
                    }
                }
            }
            if !self.sequencer.is_active(index) {
                // A track that ends takes its notes with it, even endless ones.
                let mine = |v: &&mut Voice| v.active() && usize::from(v.track) == index;
                self.voices.iter_mut().filter(mine).for_each(|v| v.gate = Some(0));
            }
        }
        self.sequencer.end_tick();
    }

    fn start_note(&mut self, index: usize, instrument: Option<u32>, key: u8, velocity: u8, length: u32) {
        let track = self.tracks[index];
        let shifted = (i32::from(key) + track.key_shift).clamp(0, 127);
        let gate = (length > 0).then_some(length);
        let mine = |v: &Voice| v.active() && v.stage != Stage::Release && usize::from(v.track) == index;
        let joined = if track.legato { self.voices.iter().rposition(mine) } else { None };
        let slot = match joined {
            Some(slot) => slot,
            None => {
                let bank = self.bank.clone();
                let voicing = instrument.and_then(|i| bank.voicing(i, shifted as u8, velocity));
                let Some(voicing) = voicing else { return };
                let envelope = match voicing.envelope {
                    Envelope::Nitro { attack, decay, sustain, release }
                    | Envelope::Mp2k { attack, decay, sustain, release }
                    | Envelope::Psg { attack, decay, sustain, release } => {
                        [attack, decay, sustain, release].map(i32::from)
                    }
                    // Another console's. Just hold the note.
                    Envelope::Snes { .. } => [127; 4],
                };
                let priority = (i32::from(self.sequencer.sequence.priority) + track.priority).min(255);
                let Some(slot) = self.find_voice(voicing.sound, priority) else { return };
                self.voices[slot] = Voice {
                    stage: Stage::Attack,
                    track: index as u8,
                    root_key: match voicing.sound {
                        Sound::Sample { .. } => voicing.root_key.into(),
                        _ => CHIP_ROOT.into(),
                    },
                    priority,
                    sound: voicing.sound,
                    envelope,
                    level: SILENCE * FINE,
                    zone_pan: voicing.zone.pan.unwrap_or(0).into(),
                    fresh: true,
                    ..SILENT
                };
                slot
            }
        };
        let voice = &mut self.voices[slot];
        voice.key = shifted;
        voice.pressed = key;
        voice.velocity = velocity.into();
        voice.gate = gate;
        for (own, from_track) in voice.envelope.iter_mut().zip(track.envelope) {
            if from_track >= 0 {
                *own = from_track;
            }
        }
        if voice.envelope[3] == 255 {
            // Lets the whole sample play, however short the note.
            voice.gate = None;
            voice.envelope[3] = 0;
        }
        voice.sweep = track.sweep;
        if track.portamento {
            voice.sweep += (track.portamento_key - shifted) * 64;
        }
        voice.sweep_position = 0;
        voice.timed_sweep = track.portamento_time != 0;
        voice.sweep_length = if voice.timed_sweep {
            let time = i64::from(track.portamento_time).pow(2);
            ((time * i64::from(voice.sweep.abs())) >> 11).min(i64::from(i32::MAX)) as i32
        } else {
            length.min(i32::MAX as u32) as i32
        };
    }

    fn note_off(&mut self, key: u8) {
        for voice in self.voices.iter_mut().filter(|v| v.active() && v.pressed == key) {
            if voice.stage != Stage::Release {
                voice.release();
                // Some instruments barely fade, as games end them in other ways.
                if voice.envelope[3] == 0 {
                    voice.envelope[3] = 100;
                }
            }
        }
    }

    fn replace_sequence(&mut self, sequence: Arc<Sequence>) -> Arc<Sequence> {
        let before = self.tracks;
        for spec in &sequence.defaults {
            self.tracks.iter_mut().for_each(|track| track.set(spec.param, spec.default));
            if spec.param == Param::MasterVolume {
                self.main_volume = spec.default;
            }
        }
        let (tracks, main_volume) = (&mut self.tracks, &mut self.main_volume);
        tracks.iter_mut().for_each(|track| track.instrument = None);
        let old = self.sequencer.replace(sequence, |index, _, event| match event {
            Event::Instrument(instrument) => tracks[index].instrument = instrument,
            Event::Param(Param::MasterVolume, value) => *main_volume = value,
            Event::Param(param, value) => tracks[index].set(param, value),
            Event::Note { .. } | Event::Glide(..) => {}
        });
        for (track, before) in self.tracks.iter_mut().zip(&before) {
            // Slides start from the last note played, which hasn't changed.
            track.portamento_key = before.portamento_key;
        }
        old
    }

    fn set_muted(&mut self, tracks: u32) {
        self.muted = tracks;
    }

    fn levels(&self, report: &mut dyn FnMut(usize, f32)) {
        for voice in self.voices.iter().filter(|v| v.active()) {
            report(voice.track.into(), voice.gain[0].max(voice.gain[1]));
        }
    }

    fn active_voices(&self) -> usize {
        self.voices.iter().filter(|v| v.active()).count()
    }

    fn render(&mut self, out: &mut [[f32; 2]]) {
        let mixer_rate = TIMER_RATE / MIXER_PERIOD;
        for sample in out {
            if self.mode == Mode::Clean {
                if self.frame_position >= 1.0 {
                    self.frame_position -= 1.0;
                    self.advance_frame();
                }
                *sample = self.mix_clean();
                self.frame_position += self.frame_rate / self.output_rate;
                continue;
            }
            // Each value from the mixer is held until the next. Averaging over the
            // output sample limits added aliasing.
            let width = mixer_rate / self.output_rate;
            let mut wanted = width;
            let mut sum = [0.0f64; 2];
            while wanted > 1e-9 {
                if self.held_left <= 1e-9 {
                    if self.frame_position >= 1.0 {
                        self.frame_position -= 1.0;
                        self.advance_frame();
                    }
                    self.held = self.mix_faithful();
                    self.held_left = 1.0;
                    self.frame_position += self.frame_rate / mixer_rate;
                }
                let part = wanted.min(self.held_left);
                sum[0] += f64::from(self.held[0]) * part;
                sum[1] += f64::from(self.held[1]) * part;
                wanted -= part;
                self.held_left -= part;
            }
            *sample = sum.map(|s| (s / width) as f32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_table_values() {
        // Spot checks against values known from the console's driver.
        let expected =
            [(1, -722), (2, -721), (3, -651), (10, -442), (64, -119), (100, -42), (126, -1), (127, 0)];
        for (value, tenths) in expected {
            assert_eq!(decibels(value), tenths, "{value}");
        }
        assert_eq!([0, 108, 109, 126, 127].map(attack_factor), [255, 147, 143, 1, 0]);
        assert_eq!([0, 49, 50, 125, 126, 127].map(fall), [1, 99, 101, 7680, 15_360, 65_535]);
        assert_eq!(hardware_volume(0), 1.0);
        assert!((hardware_volume(-60) - 0.5).abs() < 0.01);
        assert!((hardware_volume(-400) - 0.01).abs() < 0.001);
    }

    #[test]
    fn noise_repeats_after_every_state() {
        let mut voice = SILENT;
        let mut length = 0;
        loop {
            voice.chip(1.0, 1);
            length += 1;
            if voice.noise & 0x7FFF == 0x7FFF {
                break;
            }
        }
        assert_eq!(length, 32_767);
    }
}
