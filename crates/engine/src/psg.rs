//! The four Game Boy-style sound channels.

use crate::bank::Sound;

/// Rate at which the oscillators are evaluated, as a multiple of the output rate.
/// Averaging the extra steps keeps high notes from turning into false low ones.
const OVERSAMPLE: u32 = 8;

/// One cycle of each square wave as eight steps, lowest bit first.
pub const DUTY: [u8; 4] = [0b0000_0001, 0b1000_0001, 0b1000_0111, 0b0111_1110];

/// Steps per second of the noise channel. The driver maps 60 keys onto the noise
/// clock, four per octave.
pub fn noise_rate(key: i32) -> f64 {
    let index = (key - 21).clamp(0, 59) as u32;
    let (shift, divisor) = if index < 52 { (13 - index / 4, 7 - index % 4) } else { (0, 59 - index) };
    let divisor = if divisor == 0 { 0.5 } else { f64::from(divisor) };
    524_288.0 / divisor / f64::from(2u32 << shift)
}

/// One step of the noise channel's shift register, whose lowest bit is the output.
pub fn clock_noise(register: u16, short: bool) -> u16 {
    let bit = (register ^ register >> 1) & 1;
    let next = register >> 1 | bit << 14;
    if short { next & !0x40 | bit << 6 } else { next }
}

/// Seconds until the length counter silences a channel, if it is on.
pub fn length_seconds(length: u8, wave: bool) -> Option<f64> {
    match length {
        0 => None,
        length if wave => Some(f64::from(256 - u32::from(length)) / 256.0),
        length => Some(f64::from(64 - u32::from(length & 63)) / 256.0),
    }
}

/// Loudness of a chip channel at full volume, against 1.0 for a full-scale sample
/// at `master` (0 to 16) mixing volume.
pub fn chip_level(master: f64) -> f64 {
    // Samples lose half their level to panning; chip channels don't.
    0.25 / (0.5 * master / 16.0)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Oscillator {
    sound: Sound,
    /// Steps through the waveform; whole part is the step number.
    phase: f64,
    step_rate: f64,
    /// 11-bit pitch register.
    register: u32,
    sweep_timer: f64,
    noise: u16,
    /// Seconds until the length counter silences the channel.
    remaining: f64,
}

impl Oscillator {
    pub fn new(sound: Sound, length: u8) -> Self {
        let remaining = length_seconds(length, matches!(sound, Sound::Wave(_))).unwrap_or(f64::INFINITY);
        Self { sound, phase: 0.0, step_rate: 0.0, register: 0, sweep_timer: 0.0, noise: 0x7FFF, remaining }
    }

    /// Sets the pitch from a key and 1/256ths of a semitone.
    pub fn set_pitch(&mut self, key: i32, fine: u32) {
        if let Sound::Noise { .. } = self.sound {
            self.step_rate = noise_rate(key);
        } else {
            let (key, fine) = if key < 36 { (36, 0) } else { (key.min(166), fine) };
            let semitones = f64::from(key - 69) + f64::from(fine) / 256.0;
            let hertz = 440.0 * (semitones / 12.0).exp2();
            self.register = (2048.0 - 131_072.0 / hertz).round().clamp(0.0, 2047.0) as u32;
            self.update_rate();
        }
    }

    fn update_rate(&mut self) {
        // Eight steps per cycle for squares. The 32-step wave runs at twice the step
        // rate, so it sounds an octave lower from the same register.
        let clock = if matches!(self.sound, Sound::Wave(_)) { 2_097_152.0 } else { 1_048_576.0 };
        self.step_rate = clock / f64::from(2048 - self.register);
    }

    pub fn sweeps(&self) -> bool {
        // Bit 7 set, or no sweep time, means the driver leaves sweep off.
        matches!(self.sound, Sound::Square { sweep: Some(s), .. } if s & 0x80 == 0 && s & 0x70 != 0 && s & 7 != 0)
    }

    fn sweep(&mut self, seconds: f64) {
        let Sound::Square { sweep: Some(sweep), .. } = self.sound else { return };
        if !self.sweeps() {
            return;
        }
        let (time, shift) = (sweep >> 4 & 7, u32::from(sweep & 7));
        self.sweep_timer += seconds;
        let period = f64::from(time) / 128.0;
        while self.sweep_timer >= period {
            self.sweep_timer -= period;
            let change = self.register >> shift;
            if sweep & 8 != 0 {
                self.register -= change;
            } else if self.register + change > 2047 {
                self.remaining = 0.0;
            } else {
                self.register += change;
            }
        }
        self.update_rate();
    }

    /// Next output sample, -1.0 to 1.0.
    pub fn next(&mut self, output_rate: f64) -> f32 {
        if self.remaining <= 0.0 {
            return 0.0;
        }
        self.remaining -= 1.0 / output_rate;
        self.sweep(1.0 / output_rate);
        let advance = self.step_rate / (output_rate * f64::from(OVERSAMPLE));
        let mut sum = 0.0;
        for _ in 0..OVERSAMPLE {
            sum += self.level();
            self.phase += advance;
            match self.sound {
                Sound::Square { .. } => self.phase %= 8.0,
                Sound::Wave(_) => self.phase %= 32.0,
                _ => {
                    while self.phase >= 1.0 {
                        self.phase -= 1.0;
                        self.clock_noise();
                    }
                }
            }
        }
        sum / OVERSAMPLE as f32
    }

    fn clock_noise(&mut self) {
        self.noise = clock_noise(self.noise, matches!(self.sound, Sound::Noise { short: true }));
    }

    fn level(&self) -> f32 {
        let high = |on: bool| if on { 1.0 } else { -1.0 };
        match &self.sound {
            Sound::Square { duty, .. } => high(DUTY[usize::from(*duty)] >> (self.phase as u32 & 7) & 1 != 0),
            Sound::Wave(steps) => {
                let step = self.phase as usize & 31;
                let pair = steps[step / 2];
                let level = if step.is_multiple_of(2) { pair >> 4 } else { pair & 15 };
                f32::from(level) / 7.5 - 1.0
            }
            Sound::Noise { .. } | Sound::Hiss { .. } => high(self.noise & 1 == 0),
            Sound::Sample { .. } | Sound::Pulse { .. } => 0.0,
        }
    }
}

/// The wave channel has only five volume levels.
pub(crate) fn wave_volume(volume: i32) -> f32 {
    match volume {
        ..=1 => 0.0,
        2..=5 => 0.25,
        6..=9 => 0.5,
        10..=13 => 0.75,
        _ => 1.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cycles per second, counted from rising edges.
    fn measure(sound: Sound, key: i32) -> f64 {
        let mut oscillator = Oscillator::new(sound, 0);
        oscillator.set_pitch(key, 0);
        let samples: Vec<f32> = (0..48_000).map(|_| oscillator.next(48_000.0)).collect();
        samples.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f64
    }

    #[test]
    fn pitches() {
        let square = Sound::Square { duty: 2, sweep: None };
        assert!((measure(square, 69) - 440.0).abs() < 2.0);
        assert!((measure(square, 57) - 220.0).abs() < 2.0);
        let mut steps = [0xFF; 16];
        steps[8..].fill(0);
        assert!((measure(Sound::Wave(steps), 69) - 220.0).abs() < 2.0);
    }

    #[test]
    fn noise_sequence_lengths() {
        for (short, expected) in [(false, 32767), (true, 127)] {
            let mut oscillator = Oscillator::new(Sound::Noise { short }, 0);
            // Let the short register settle into its cycle first.
            (0..64).for_each(|_| oscillator.clock_noise());
            let mask = if short { 0x7F } else { 0x7FFF };
            let start = oscillator.noise & mask;
            let mut length = 0;
            loop {
                oscillator.clock_noise();
                length += 1;
                if oscillator.noise & mask == start {
                    break;
                }
            }
            assert_eq!(length, expected);
        }
    }
}
