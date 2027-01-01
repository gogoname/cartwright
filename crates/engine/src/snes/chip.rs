//! The sound chip: eight voices at 32 kHz with its own smoothing, envelopes, noise and
//! echo. Rounding is reproduced throughout, as it's part of the sound.

use std::sync::Arc;

use super::smoothing::SMOOTHING;
use crate::Mode;
use crate::bank::{Pcm, SoundBank};
use crate::pcm::cubic;
use crate::sequencer::MAX_TRACKS;

pub const CHIP_RATE: f64 = 32_000.0;
pub const CHIP_VOICES: usize = 8;
pub const MAX_VOICES: usize = 64;
/// Samples between steps of the envelopes and noise, for each speed setting.
const PERIODS: [u32; 32] = [
    0, 2048, 1536, 1280, 1024, 768, 640, 512, 384, 320, 256, 192, 160, 128, 96, 80, 64, 48, 40, 32, 24, 20,
    16, 12, 10, 8, 6, 5, 4, 3, 2, 1,
];
/// The chip's counter, which all speeds share, starts over after this many samples.
const COUNTER: u32 = 30_720;
/// Silence between a note's start and its sound.
pub const START_DELAY: u8 = 5;
pub const LONGEST_ECHO: usize = 15 * 512;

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
pub enum Stage {
    #[default]
    Off,
    Attack,
    Decay,
    Sustain,
    Release,
}

/// One voice, with what its game's driver keeps about the note.
#[derive(Clone, Copy, Debug, Default)]
pub struct Voice<Note> {
    pub note: Note,
    pub stage: Stage,
    /// The stage when the note's time ran out, if that was on this tick.
    pub ended: Option<Stage>,
    pub track: u8,
    /// Key held down, for notes played by hand.
    pub pressed: u8,
    /// Ticks until release, or `None` to sound until stopped.
    pub gate: Option<u32>,
    pub sample: Option<u32>,
    pub noise: u8,
    pub adsr1: u8,
    pub adsr2: u8,
    pub gain: u8,

    /// What the driver tells the chip.
    pub volume: [i32; 2],
    pub pitch: i32,

    pub delay: u8,
    pub level: i32,
    /// The envelope before limiting, which decides how a bent rise goes on.
    pub unlimited: i32,
    pub index: u32,
    /// In 1/4096 of a sample.
    pub fraction: i32,
}

impl<Note> Voice<Note> {
    pub fn active(&self) -> bool {
        self.stage != Stage::Off
    }

    pub fn held(&self) -> bool {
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

    fn step_position(&mut self, sample: &Pcm, pitch: i32) {
        // The chip reads four samples at a time, and can't get past the next four.
        let place = (self.index & 3) as i32 * 0x1000 + self.fraction;
        self.fraction += pitch.min(0x7FFF - place);
        self.index += (self.fraction >> 12) as u32;
        self.fraction &= 0xFFF;
        let length = sample.data.len() as u32;
        if let Some(start) = sample.loop_start.filter(|_| self.index >= length) {
            self.index = start + (self.index - length) % (length - start);
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct EchoSettings {
    pub volume: [i32; 2],
    pub feedback: i32,
    pub delay: usize,
    pub filter: usize,
}

pub struct Echo {
    pub settings: EchoSettings,
    buffer: Box<[[i32; 2]; LONGEST_ECHO]>,
    at: usize,
    /// Taken from the settings when the buffer starts over.
    length: usize,
    recent: [[i32; 2]; 8],
    recent_at: usize,
    /// Samples since anything went in, to know when it has died away.
    pub quiet: u32,
}

impl Echo {
    fn new() -> Self {
        Self {
            settings: EchoSettings::default(),
            buffer: vec![[0; 2]; LONGEST_ECHO].try_into().expect("the length is fixed"),
            at: 0,
            length: 1,
            recent: [[0; 2]; 8],
            recent_at: 0,
            quiet: u32::MAX,
        }
    }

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

pub struct Chip<Note> {
    pub bank: Arc<SoundBank>,
    pub mode: Mode,
    pub voices: [Voice<Note>; MAX_VOICES],
    /// One bit per track: silenced, sent to the echo, and with a pitch that follows
    /// the sound of the track before.
    pub muted: u32,
    pub sent: u32,
    pub bent: u32,
    pub echo: Echo,
    filters: Vec<[i8; 8]>,
    pub main_volume: u8,
    counter: u32,
    noise: i32,
}

impl<Note: Copy + Default> Chip<Note> {
    pub fn new(bank: Arc<SoundBank>, mode: Mode, mut filters: Vec<[i8; 8]>, main_volume: u8) -> Self {
        // Never trust a project file to be complete.
        if filters.is_empty() {
            filters.push([127, 0, 0, 0, 0, 0, 0, 0]);
        }
        Self {
            bank,
            mode,
            voices: [Voice::default(); MAX_VOICES],
            muted: 0,
            sent: 0,
            bent: 0,
            echo: Echo::new(),
            filters,
            main_volume,
            counter: 0,
            noise: 0x4000,
        }
    }

    /// The next sample, 32,000 times a second.
    pub fn run(&mut self) -> [f32; 2] {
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
        // Each track's latest sound, which the next one's pitch may follow.
        let mut heard = [0; MAX_TRACKS];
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
            let track = usize::from(voice.track);
            if let Some(index) = voice.sample {
                let mut pitch = voice.pitch;
                if let Some(before) = track.checked_sub(1).filter(|_| self.bent >> track & 1 != 0) {
                    pitch += ((heard[before] >> 5) * pitch) >> 10;
                }
                voice.step_position(&self.bank.samples[index as usize], pitch);
            }
            heard[track] = value;
            if self.muted >> track & 1 != 0 {
                continue;
            }
            let echo = self.sent >> track & 1 != 0;
            for side in 0..2 {
                let out = (value * voice.volume[side]) >> 7;
                main[side] = (main[side] + out).clamp(-0x8000, 0x7FFF);
                if echo {
                    sent[side] = (sent[side] + out).clamp(-0x8000, 0x7FFF);
                }
            }
        }
        let filters = &self.filters;
        let filter = filters[self.echo.settings.filter.min(filters.len() - 1)];
        let echo = self.echo.run(sent, &filter);
        let volume = i32::from(self.main_volume);
        std::array::from_fn(|side| {
            let main = i32::from(((main[side] * volume) >> 7) as i16);
            (main + echo[side]).clamp(-0x8000, 0x7FFF) as f32 / 32_768.0
        })
    }
}
