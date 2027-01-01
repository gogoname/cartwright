//! Reproduces the MP2K driver: sequencer, envelopes, voice stealing and mixer.
//!
//! The driver works in screen frames (about 60 a second). Each frame it advances
//! the song, updates every voice's envelope and volume, then mixes one frame of
//! audio. Integer arithmetic here is deliberate: its rounding is audible.

use std::sync::Arc;

use cartwright_core::{DriverProfile, Envelope, Param};

use crate::Mode;
use crate::bank::{Sound, SoundBank};
use crate::pcm::{advance, cubic, read_at};
use crate::psg::{Oscillator, wave_volume};
use crate::sequence::{Event, Sequence};
use crate::sequencer::{MAX_TRACKS, Sequencer};
use crate::synth::Console;

/// Enough voices that clean mode never audibly runs out.
const MAX_VOICES: usize = 64;
const PSG_VOICES: usize = 4;
/// Size of the console's playback buffer, which sets the reverb's delay.
const REVERB_BUFFER: usize = 1584;
/// Eight-bit samples span the console's full output range.
const PCM_SCALE: f32 = 1.0 / 128.0;
/// Each chip channel spans a quarter of it.
const PSG_SCALE: f32 = 0.25;
const DEFAULT_BPM: f64 = 150.0;
/// A song can't usefully run faster than this many ticks per frame.
const MAX_TICKS_PER_FRAME: f64 = 32.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Off,
    Start,
    Attack,
    Decay,
    Sustain,
    Release,
    Echo,
}

#[derive(Clone, Copy, Debug, Default)]
struct Common {
    stage: Stage,
    track: u8,
    key: u8,
    /// Key held down, for notes played by hand.
    pressed: u8,
    velocity: i32,
    priority: i32,
    /// Ticks until release.
    gate: u32,
    pan: i32,
    volume: [i32; 2],
    level: i32,
    echo_volume: i32,
    echo_length: i32,
}

impl Common {
    fn active(&self) -> bool {
        self.stage != Stage::Off
    }

    fn releasing(&self) -> bool {
        matches!(self.stage, Stage::Release | Stage::Echo)
    }

    fn set_volume(&mut self, track: &TrackState) {
        let [left, right] = track.volume;
        let scale = |pan: i32, side: i32| ((self.velocity * pan * side) >> 14).clamp(0, 255);
        self.volume = [scale(127 - self.pan, left), scale(128 + self.pan, right)];
    }

    /// Starts the quiet tail some instruments leave after release.
    fn start_echo(&mut self, level: i32) {
        self.level = level;
        self.stage = if level > 0 && self.echo_length > 0 { Stage::Echo } else { Stage::Off };
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct SampleVoice {
    common: Common,
    sample: u32,
    root_key: u8,
    fixed_rate: bool,
    reverse: bool,
    envelope: [i32; 4],
    position: f64,
    /// Sample frames per second.
    speed: f64,
    /// Mixing gain now and at the previous frame.
    gain: [f32; 2],
    previous: [f32; 2],
}

#[derive(Clone, Copy, Debug)]
struct PsgVoice {
    common: Common,
    envelope: [i32; 4],
    counter: i32,
    /// Whether the release has begun counting.
    fading: bool,
    goal: i32,
    sustain_goal: i32,
    is_wave: bool,
    oscillator: Oscillator,
    gain: [f32; 2],
}

#[derive(Clone, Copy, Debug, Default)]
struct TrackState {
    instrument: Option<u32>,
    volume_param: i32,
    pan: i32,
    bend: i32,
    bend_range: i32,
    tune: i32,
    key_shift: i32,
    lfo_speed: i32,
    lfo_delay: i32,
    mod_depth: i32,
    mod_type: i32,
    echo_volume: i32,
    echo_length: i32,
    priority: i32,
    lfo_wait: i32,
    lfo_phase: u8,
    lfo: i32,
    /// Derived each frame: left and right volume, then pitch in 1/256 semitones.
    volume: [i32; 2],
    pitch: i32,
}

impl TrackState {
    fn set(&mut self, param: Param, value: i32) {
        match param {
            Param::Volume => self.volume_param = value,
            Param::Pan => self.pan = value,
            Param::PitchBend => self.bend = value,
            Param::BendRange => self.bend_range = value,
            Param::Tune => self.tune = value,
            Param::KeyShift => self.key_shift = value,
            Param::LfoSpeed => {
                self.lfo_speed = value;
                if value == 0 {
                    self.reset_lfo();
                }
            }
            Param::LfoDelay => self.lfo_delay = value,
            Param::ModDepth => {
                self.mod_depth = value;
                if value == 0 {
                    self.reset_lfo();
                }
            }
            Param::ModType => self.mod_type = value,
            Param::EchoVolume => self.echo_volume = value,
            Param::EchoLength => self.echo_length = value,
            Param::Priority => self.priority = value,
            // This driver has no such settings.
            _ => {}
        }
    }

    fn reset_lfo(&mut self) {
        self.lfo = 0;
        self.lfo_phase = 0;
    }

    fn advance_lfo(&mut self) {
        if self.lfo_speed == 0 || self.mod_depth == 0 {
            return;
        }
        if self.lfo_wait > 0 {
            self.lfo_wait -= 1;
            return;
        }
        self.lfo_phase = self.lfo_phase.wrapping_add(self.lfo_speed as u8);
        // Triangle wave, -64 to 64.
        let wave = match self.lfo_phase {
            0x40..=0xBF => 0x80 - i32::from(self.lfo_phase),
            phase => i32::from(phase as i8),
        };
        self.lfo = (self.mod_depth * wave) >> 6;
    }

    fn derive(&mut self) {
        let mut volume = self.volume_param * 2;
        if self.mod_type == 1 {
            volume = (volume * (self.lfo + 128)) >> 7;
        }
        let mut pan = self.pan * 2;
        if self.mod_type == 2 {
            pan += self.lfo;
        }
        let pan = pan.clamp(-128, 127);
        self.volume = [((127 - pan) * volume) >> 8, ((pan + 128) * volume) >> 8];
        self.pitch = (self.tune + self.bend * self.bend_range) * 4 + (self.key_shift << 8);
        if self.mod_type == 0 {
            self.pitch += self.lfo * 16;
        }
    }
}

pub(crate) struct Mp2k {
    bank: Arc<SoundBank>,
    sequencer: Sequencer,
    mode: Mode,
    output_rate: f64,
    frame_rate: f64,
    mix_rate: f64,
    master: i32,
    voice_limit: usize,

    tracks: [TrackState; MAX_TRACKS],
    samples: [SampleVoice; MAX_VOICES],
    psg: [PsgVoice; PSG_VOICES],
    muted: u32,
    tick_fraction: f64,
    frame: u64,

    /// Position within the current frame, 0.0 to 1.0.
    frame_position: f64,
    /// Faithful mode: the current frame at the console's rate.
    frame_length: usize,
    mix: Vec<[f32; 2]>,
    reverb: Vec<[f32; 2]>,
    reverb_position: usize,
}

impl Mp2k {
    pub fn new(
        profile: &DriverProfile,
        bank: Arc<SoundBank>,
        sequence: Arc<Sequence>,
        output_rate: f64,
        mode: Mode,
    ) -> Self {
        let frame_rate = profile.frame_rate.clamp(20.0, 240.0);
        let frame_length = (f64::from(profile.mix_rate) / frame_rate).round().clamp(16.0, 4096.0) as usize;
        let periods = (REVERB_BUFFER / frame_length).max(2);
        let reverb_length = match mode {
            Mode::Faithful => periods * frame_length,
            Mode::Clean => (periods as f64 * output_rate / frame_rate) as usize,
        };
        let silent = PsgVoice {
            common: Common::default(),
            envelope: [0; 4],
            counter: 0,
            fading: false,
            goal: 0,
            sustain_goal: 0,
            is_wave: false,
            oscillator: Oscillator::new(Sound::Noise { short: false }, 0),
            gain: [0.0; 2],
        };
        let mut synth = Self {
            bank,
            sequencer: Sequencer::new(sequence, DEFAULT_BPM),
            mode,
            output_rate,
            frame_rate,
            mix_rate: frame_length as f64 * frame_rate,
            master: (profile.master_volume * 16.0).round().clamp(0.0, 16.0) as i32,
            voice_limit: match mode {
                Mode::Faithful => usize::from(profile.max_sample_voices).clamp(1, MAX_VOICES),
                Mode::Clean => MAX_VOICES,
            },
            tracks: [TrackState::default(); MAX_TRACKS],
            samples: [SampleVoice::default(); MAX_VOICES],
            psg: [silent; PSG_VOICES],
            muted: 0,
            tick_fraction: 0.0,
            frame: 0,
            frame_position: 1.0,
            frame_length,
            mix: vec![[0.0; 2]; frame_length],
            reverb: vec![[0.0; 2]; reverb_length],
            reverb_position: 0,
        };
        for state in &mut synth.tracks {
            for spec in &synth.sequencer.sequence.defaults {
                state.set(spec.param, spec.default);
            }
        }
        synth
    }

    fn voices_mut(&mut self) -> impl Iterator<Item = &mut Common> {
        self.samples.iter_mut().map(|v| &mut v.common).chain(self.psg.iter_mut().map(|v| &mut v.common))
    }

    fn advance_frame(&mut self) {
        // At 150 beats per minute the driver plays one 1/24-beat tick per frame.
        let per_frame =
            self.sequencer.bpm / 150.0 * f64::from(self.sequencer.sequence.ticks_per_quarter) / 24.0;
        self.tick_fraction += per_frame.min(MAX_TICKS_PER_FRAME);
        while self.tick_fraction >= 1.0 {
            self.tick_fraction -= 1.0;
            self.advance_tick(false);
        }
        for track in self.tracks.iter_mut().take(self.sequencer.track_count()) {
            track.derive();
        }
        self.update_samples();
        // The chip envelopes run at 64 Hz, slightly faster than the screen.
        self.update_psg();
        if self.frame % 15 == 14 {
            self.step_psg_envelopes();
        }
        self.update_psg_gain();
        self.frame += 1;
        if self.mode == Mode::Faithful {
            self.mix_faithful();
        }
    }

    // ----- Sequencer -----

    fn count_gates(&mut self, track: u8) {
        for voice in self.voices_mut() {
            if voice.track == track && voice.active() && voice.gate > 0 {
                voice.gate -= 1;
                if voice.gate == 0 && !voice.releasing() {
                    // A note released before it ever sounded is dropped.
                    voice.stage = if voice.stage == Stage::Start { Stage::Off } else { Stage::Release };
                }
            }
        }
    }

    /// Picks a free voice, or else steals: fading voices first, then the lowest
    /// priority, then the latest track. A more important voice is never stolen.
    fn find_sample_voice(&self, new: &Common) -> Option<usize> {
        let voices = &self.samples[..self.voice_limit];
        if let Some(free) = voices.iter().position(|v| !v.common.active()) {
            return Some(free);
        }
        let mut best = None;
        let (mut priority, mut track) = (new.priority, new.track);
        let mut fading = false;
        for (i, voice) in voices.iter().enumerate() {
            let voice = &voice.common;
            if voice.releasing() && !fading {
                fading = true;
            } else if voice.releasing() != fading
                || voice.priority > priority
                || (voice.priority == priority && voice.track < track)
            {
                continue;
            }
            (best, priority, track) = (Some(i), voice.priority, voice.track);
        }
        best
    }

    // ----- Envelopes, once per frame -----

    fn update_samples(&mut self) {
        for voice in self.samples[..self.voice_limit].iter_mut().filter(|v| v.common.active()) {
            let track = &self.tracks[usize::from(voice.common.track)];
            let sample = &self.bank.samples[voice.sample as usize];
            let [attack, decay, sustain, release] = voice.envelope;
            let common = &mut voice.common;
            common.set_volume(track);
            match common.stage {
                Stage::Start | Stage::Attack => {
                    common.level += attack;
                    common.stage = Stage::Attack;
                    if common.level >= 255 {
                        common.level = 255;
                        common.stage = Stage::Decay;
                    }
                }
                Stage::Decay => {
                    common.level = (common.level * decay) >> 8;
                    if common.level <= sustain {
                        common.level = sustain;
                        common.stage = Stage::Sustain;
                        if sustain == 0 {
                            common.start_echo(common.echo_volume);
                        }
                    }
                }
                Stage::Release => {
                    common.level = (common.level * release) >> 8;
                    if common.level <= common.echo_volume {
                        common.start_echo(common.echo_volume);
                    }
                }
                Stage::Echo => {
                    common.echo_length -= 1;
                    if common.echo_length <= 0 {
                        common.stage = Stage::Off;
                    }
                }
                Stage::Sustain | Stage::Off => {}
            }
            let level = (self.master * common.level) >> 4;
            voice.previous = voice.gain;
            voice.gain = if self.muted >> common.track & 1 != 0 {
                [0.0; 2]
            } else {
                common.volume.map(|side| ((side * level) >> 8) as f32 / 256.0)
            };
            voice.speed = if voice.fixed_rate {
                self.mix_rate
            } else {
                let pitch = (i32::from(common.key) << 8) + track.pitch;
                let semitone = |n: i32| (f64::from(n - i32::from(voice.root_key)) / 12.0).exp2();
                let (key, fine) = ((pitch >> 8).clamp(0, 178), f64::from(pitch & 255) / 256.0);
                // The driver interpolates linearly between semitones.
                sample.rate * (semitone(key) + (semitone(key + 1) - semitone(key)) * fine)
            };
        }
    }

    fn update_psg(&mut self) {
        for voice in self.psg.iter_mut().filter(|v| v.common.active()) {
            let track = &self.tracks[usize::from(voice.common.track)];
            voice.common.set_volume(track);
            voice.goal = (voice.common.volume.iter().sum::<i32>() >> 4).min(15);
            voice.sustain_goal = (voice.goal * voice.envelope[2] + 15) >> 4;
            let pitch = (i32::from(voice.common.key) << 8) + track.pitch;
            // Sweeping notes set their own pitch once started.
            if voice.common.stage == Stage::Start || !voice.oscillator.sweeps() {
                voice.oscillator.set_pitch(pitch >> 8, (pitch & 255) as u32);
            }
        }
        self.step_psg_envelopes();
    }

    fn step_psg_envelopes(&mut self) {
        for voice in self.psg.iter_mut().filter(|v| v.common.active()) {
            voice.step_envelope();
        }
    }

    fn update_psg_gain(&mut self) {
        for voice in self.psg.iter_mut().filter(|v| v.common.active()) {
            let level = if self.muted >> voice.common.track & 1 != 0 {
                0.0
            } else if voice.is_wave {
                wave_volume(voice.common.level)
            } else {
                voice.common.level as f32 / 15.0
            };
            // The hardware can only pan hard left, centre or hard right.
            let [left, right] = voice.common.volume;
            voice.gain = if right / 2 >= left && right > left {
                [0.0, level]
            } else if left / 2 >= right && left > right {
                [level, 0.0]
            } else {
                [level, level]
            };
        }
    }

    // ----- Mixing -----

    /// Mixes one frame at the console's rate and resolution.
    fn mix_faithful(&mut self) {
        let reverb = self.sequencer.sequence.reverb as f32;
        let length = self.reverb.len();
        for i in 0..self.frame_length {
            let at = self.reverb_position + i;
            let (old, newer) = (self.reverb[at % length], self.reverb[(at + self.frame_length) % length]);
            // Reverb is mono: four old samples averaged back into both sides.
            let echo = ((old[0] + old[1] + newer[0] + newer[1]) * reverb / 512.0).trunc();
            self.mix[i] = [echo; 2];
        }
        for voice in self.samples[..self.voice_limit].iter_mut().filter(|v| v.common.active()) {
            let sample = &self.bank.samples[voice.sample as usize];
            let step = voice.speed / self.mix_rate;
            for out in &mut self.mix {
                let Some(value) = read_linear(&sample.data, sample.loop_start, voice) else {
                    voice.common.stage = Stage::Off;
                    break;
                };
                out[0] += (value * voice.gain[0]).floor();
                out[1] += (value * voice.gain[1]).floor();
                voice.position = advance(voice.position, step, &sample.data, sample.loop_start);
            }
        }
        for (i, out) in self.mix.iter_mut().enumerate() {
            *out = out.map(|s| s.clamp(-128.0, 127.0));
            self.reverb[(self.reverb_position + i) % length] = *out;
        }
        self.reverb_position = (self.reverb_position + self.frame_length) % length;
    }

    /// Reads the frame back as the console's converter does: each value is held
    /// until the next. Averaging over the output sample limits added aliasing.
    fn read_frame(&self, step: f64) -> [f32; 2] {
        let length = self.frame_length as f64;
        let start = self.frame_position * length;
        let end = (start + step * length).min(length);
        let mut sum = [0.0f64; 2];
        let mut at = start;
        while at < end {
            let index = at as usize;
            let next = ((index + 1) as f64).min(end);
            let value = self.mix[index.min(self.frame_length - 1)];
            sum[0] += f64::from(value[0]) * (next - at);
            sum[1] += f64::from(value[1]) * (next - at);
            at = next;
        }
        let width = (end - start).max(1e-9);
        sum.map(|s| (s / width) as f32 * PCM_SCALE)
    }

    /// Mixes one sample at the output rate, with smooth volume changes.
    fn mix_clean(&mut self) -> [f32; 2] {
        let blend = self.frame_position as f32;
        let mut out = [0.0f32; 2];
        for voice in self.samples.iter_mut().filter(|v| v.common.active()) {
            let sample = &self.bank.samples[voice.sample as usize];
            let Some(value) = cubic(&sample.data, sample.loop_start, voice.reverse, voice.position) else {
                voice.common.stage = Stage::Off;
                continue;
            };
            for side in 0..2 {
                let gain = voice.previous[side] + (voice.gain[side] - voice.previous[side]) * blend;
                out[side] += value * gain * PCM_SCALE;
            }
            let step = voice.speed / self.output_rate;
            voice.position = advance(voice.position, step, &sample.data, sample.loop_start);
        }
        let length = self.reverb.len();
        let newer = self.reverb_position + (self.output_rate / self.frame_rate) as usize;
        let (old, newer) = (self.reverb[self.reverb_position], self.reverb[newer % length]);
        let echo =
            (old[0] + old[1] + newer[0] + newer[1]) * f32::from(self.sequencer.sequence.reverb) / 512.0;
        out = out.map(|s| s + echo);
        self.reverb[self.reverb_position] = out;
        self.reverb_position = (self.reverb_position + 1) % length;
        out
    }
}

impl Console for Mp2k {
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
                    Event::Param(param, value) => self.tracks[index].set(param, value),
                    Event::Note { length, key, velocity, instrument } if !silent => {
                        let instrument = instrument.or(self.tracks[index].instrument);
                        self.start_note(index, instrument, key, velocity, length);
                    }
                    Event::Note { .. } | Event::Glide(..) => {}
                }
            }
            self.tracks[index].advance_lfo();
        }
        self.sequencer.end_tick();
    }

    fn start_note(&mut self, index: usize, instrument: Option<u32>, key: u8, velocity: u8, length: u32) {
        let bank = self.bank.clone();
        let Some(voicing) = instrument.and_then(|i| bank.voicing(i, key, velocity)) else { return };
        let track = &mut self.tracks[index];
        track.lfo_wait = track.lfo_delay;
        if track.lfo_delay != 0 {
            track.reset_lfo();
        }
        let common = Common {
            stage: Stage::Start,
            track: index as u8,
            key: voicing.zone.fixed_key.unwrap_or(key),
            pressed: key,
            velocity: velocity.into(),
            priority: (i32::from(self.sequencer.sequence.priority) + track.priority).min(255),
            gate: length,
            pan: i32::from(voicing.zone.pan.unwrap_or(0)) * 2,
            volume: [0; 2],
            level: 0,
            echo_volume: track.echo_volume,
            echo_length: track.echo_length,
        };
        let envelope = match voicing.envelope {
            Envelope::Mp2k { attack, decay, sustain, release }
            | Envelope::Psg { attack, decay, sustain, release }
            | Envelope::Nitro { attack, decay, sustain, release } => {
                [attack, decay, sustain, release].map(i32::from)
            }
            // Another console's. Just hold the note.
            Envelope::Snes { .. } => [255, 255, 255, 0],
        };
        let channel = match voicing.sound {
            Sound::Sample { index, fixed_rate, reverse } => {
                if let Some(slot) = self.find_sample_voice(&common) {
                    self.samples[slot] = SampleVoice {
                        common,
                        sample: index,
                        root_key: voicing.root_key,
                        fixed_rate,
                        reverse,
                        envelope,
                        ..Default::default()
                    };
                }
                return;
            }
            // Only the first square channel can sweep, which tells the two apart.
            Sound::Square { sweep: Some(_), .. } => 0,
            Sound::Square { sweep: None, .. } => 1,
            Sound::Wave(_) => 2,
            Sound::Noise { .. } | Sound::Hiss { .. } => 3,
            Sound::Pulse { .. } => return,
        };
        let current = &self.psg[channel].common;
        let taken = current.active()
            && !current.releasing()
            && (current.priority > common.priority
                || (current.priority == common.priority && current.track < common.track));
        if !taken {
            self.psg[channel] = PsgVoice {
                common,
                envelope,
                counter: 0,
                fading: false,
                goal: 0,
                sustain_goal: 0,
                is_wave: channel == 2,
                oscillator: Oscillator::new(voicing.sound, voicing.zone.hardware_length),
                gain: [0.0; 2],
            };
        }
    }

    fn note_off(&mut self, key: u8) {
        for voice in self.voices_mut().filter(|v| v.pressed == key && v.active() && !v.releasing()) {
            voice.stage = Stage::Release;
        }
    }

    fn replace_sequence(&mut self, sequence: Arc<Sequence>) -> Arc<Sequence> {
        let before = self.tracks;
        for state in &mut self.tracks {
            for spec in &sequence.defaults {
                state.set(spec.param, spec.default);
            }
            state.instrument = None;
        }
        let tracks = &mut self.tracks;
        let old = self.sequencer.replace(sequence, |index, _, event| match event {
            Event::Instrument(instrument) => tracks[index].instrument = instrument,
            Event::Param(param, value) => tracks[index].set(param, value),
            Event::Note { .. } | Event::Glide(..) => {}
        });
        for (state, before) in self.tracks.iter_mut().zip(&before) {
            if state.lfo_speed != 0 && state.mod_depth != 0 {
                (state.lfo, state.lfo_phase, state.lfo_wait) =
                    (before.lfo, before.lfo_phase, before.lfo_wait);
            }
        }
        old
    }

    fn set_muted(&mut self, tracks: u32) {
        self.muted = tracks;
    }

    fn levels(&self, report: &mut dyn FnMut(usize, f32)) {
        let samples = self.samples.iter().map(|v| (&v.common, v.gain));
        let psg = self.psg.iter().map(|v| (&v.common, v.gain));
        for (voice, gain) in samples.chain(psg).filter(|(v, _)| v.active()) {
            report(voice.track.into(), gain[0].max(gain[1]));
        }
    }

    fn active_voices(&self) -> usize {
        self.samples.iter().filter(|v| v.common.active()).count()
            + self.psg.iter().filter(|v| v.common.active()).count()
    }

    fn render(&mut self, out: &mut [[f32; 2]]) {
        let step = self.frame_rate / self.output_rate;
        for sample in out {
            if self.frame_position >= 1.0 {
                self.frame_position -= 1.0;
                self.advance_frame();
            }
            let mut mixed = match self.mode {
                Mode::Faithful => self.read_frame(step),
                Mode::Clean => self.mix_clean(),
            };
            for voice in self.psg.iter_mut().filter(|v| v.common.active()) {
                let level = voice.oscillator.next(self.output_rate) * PSG_SCALE;
                mixed[0] += level * voice.gain[0];
                mixed[1] += level * voice.gain[1];
            }
            *sample = mixed;
            self.frame_position += step;
        }
    }
}

impl PsgVoice {
    fn step_envelope(&mut self) {
        let [attack, decay, _, release] = self.envelope;
        if self.common.stage == Stage::Start {
            self.common.stage = Stage::Attack;
            self.common.level = 0;
            self.counter = attack;
            if attack == 0 {
                self.start_decay(decay);
            }
            return;
        }
        if self.common.stage == Stage::Echo {
            self.common.echo_length -= 1;
            if self.common.echo_length <= 0 {
                self.common.stage = Stage::Off;
            }
            return;
        }
        if self.common.stage == Stage::Release && !self.fading {
            // Release takes effect at once rather than after the current step.
            self.fading = true;
            self.counter = release;
            if release == 0 {
                self.fade_out();
            }
            return;
        }
        self.counter -= 1;
        if self.counter > 0 {
            return;
        }
        match self.common.stage {
            Stage::Attack => {
                self.common.level += 1;
                self.counter = attack;
                if self.common.level >= self.goal {
                    self.start_decay(decay);
                }
            }
            Stage::Decay => {
                self.common.level -= 1;
                self.counter = decay;
                if self.common.level <= self.sustain_goal {
                    self.start_sustain();
                }
            }
            Stage::Release => {
                self.common.level -= 1;
                self.counter = release;
                if self.common.level <= 0 {
                    self.fade_out();
                }
            }
            _ => {
                self.common.level = self.sustain_goal;
                self.counter = 7;
            }
        }
    }

    fn start_decay(&mut self, decay: i32) {
        self.common.level = self.goal;
        self.common.stage = Stage::Decay;
        self.counter = decay;
        if decay == 0 {
            self.start_sustain();
        }
    }

    fn start_sustain(&mut self) {
        if self.envelope[2] == 0 {
            self.fade_out();
        } else {
            self.common.level = self.sustain_goal;
            self.common.stage = Stage::Sustain;
            self.counter = 7;
        }
    }

    fn fade_out(&mut self) {
        self.common.start_echo((self.goal * self.common.echo_volume + 255) >> 8);
    }
}

fn read_linear(data: &[i16], loop_start: Option<u32>, voice: &SampleVoice) -> Option<f32> {
    if voice.position >= data.len() as f64 {
        return None;
    }
    let index = voice.position as i64;
    let a = read_at(data, loop_start, voice.reverse, index);
    if voice.fixed_rate {
        return Some(a);
    }
    let b = read_at(data, loop_start, voice.reverse, index + 1);
    Some(a + (b - a) * (voice.position - index as f64) as f32)
}
