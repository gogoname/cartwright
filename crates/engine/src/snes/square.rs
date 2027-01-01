//! Square's sound driver, as in Final Fantasy III. It updates about 205 times a second
//! and works on the chip's own pitches rather than on semitones.

use cartwright_core::{DriverProfile, Envelope, Param};

use super::chip::{CHIP_RATE, Stage, Voice};
use super::{Driver, Start, TrackState};

/// The chip's pitch for each semitone of octave 4.
const PITCHES: [i32; 12] =
    [0x0879, 0x08FA, 0x0983, 0x0A14, 0x0AAD, 0x0B50, 0x0BFC, 0x0CB2, 0x0D74, 0x0E41, 0x0F1A, 0x1000];
/// The driver's key 0, as a MIDI key, and the one that plays samples at the chip's rate.
const LOWEST_KEY: i32 = 10;
const ROOT_KEY: i32 = 69;
/// The volume the game gives its music.
const GAME_VOLUME: i32 = 255;

fn times(a: i32, b: i32) -> i32 {
    (a * b) >> 8
}

/// Settings of a vibrato or tremolo.
#[derive(Clone, Copy, Debug, Default)]
struct Shape {
    /// In ticks.
    delay: i32,
    /// Updates until the wave turns.
    cycle: i32,
    /// 0 to 64.
    depth: i32,
    /// 0 goes up from the note, 1 down and 2 both ways.
    kind: i32,
    /// Set on this tick, so the wave starts again.
    changed: bool,
}

impl Shape {
    /// How far the wave moves in each update, in 1/256.
    fn rate(self) -> i32 {
        let rate = if self.cycle == 0 { self.depth } else { self.depth * 256 / self.cycle };
        (rate & !3).max(4)
    }

    fn turns_after(self) -> i32 {
        if self.cycle == 0 { 256 } else { self.cycle }
    }
}

/// A vibrato's or tremolo's progress through its wave.
#[derive(Clone, Copy, Debug, Default)]
struct Wave {
    wait: i32,
    step: i32,
    place: i32,
    left: i32,
}

impl Wave {
    /// Also gives how many more times the wave should grow.
    fn start(shape: Shape) -> (Self, i32) {
        let rate = if shape.delay > 0 { shape.rate() >> 2 } else { shape.rate() };
        let step = if shape.kind == 1 { -rate } else { rate };
        let wave = Self { wait: shape.delay, step, place: 0, left: shape.turns_after() };
        (wave, if shape.delay > 0 { 7 } else { 0 })
    }

    /// Moves on, and says whether its whole number changed.
    fn advance(&mut self) -> bool {
        let before = self.place >> 8;
        self.place = i32::from((self.place + self.step) as i16);
        self.place >> 8 != before
    }

    fn turn(&mut self, shape: Shape, growing: &mut i32) {
        self.left -= 1;
        if self.left > 0 {
            return;
        }
        self.left = shape.turns_after();
        if *growing == 0 {
            self.step = -self.step;
            return;
        }
        *growing -= 1;
        let more = shape.rate() >> 2;
        let back = -self.step;
        self.step = match shape.kind {
            0 if back >= 0 => back + more,
            1 if back < 0 => back - more,
            0 | 1 => back,
            _ if self.step < 0 => back + more,
            _ => back - more,
        };
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Track {
    volume: i32,
    /// 0 at the left to 254 at the right.
    pan: i32,
    /// Whether either has changed since the chip was told.
    moved: bool,
    bend: i32,
    bend_range: i32,
    /// In 1/128 semitones.
    tune: i32,
    vibrato: Shape,
    tremolo: Shape,
    /// Attack, decay, sustain level and sustain rate, or -1 for the instrument's.
    envelope: [i32; 4],
    legato: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Note {
    velocity: i32,
    /// The chip's pitch without bends.
    written: i32,
    pitch: i32,
    /// What vibrato adds.
    swing: i32,
    vibrato: Wave,
    tremolo: Wave,
    growing: i32,
    adsr: [u8; 2],
    begun: bool,
}

/// The driver's pitch for a key, in sixteen bits. `ratio` is how much faster the
/// instrument plays its sample than the chip's own rate.
fn pitch(key: i32, ratio: f64) -> i32 {
    // The driver can raise by half or lower by half. Go by octaves beyond that.
    let mut octave = 0;
    let mut ratio = ratio.clamp(1.0 / 4096.0, 4096.0);
    while ratio >= 1.5 {
        (ratio, octave) = (ratio / 2.0, octave + 1);
    }
    while ratio < 0.5 {
        (ratio, octave) = (ratio * 2.0, octave - 1);
    }
    // Undo `Tuning::ratio` in the extractor to get the driver's two bytes.
    let part = if ratio >= 1.0 { ratio - 1.0 } else { ratio };
    let coarse = (part * 256.0 + 1e-6).floor();
    let fine = if coarse > 0.0 { ((part * 256.0 / coarse - 1.0) * 65_536.0).round() } else { 0.0 };
    let (coarse, fine) = (coarse as i32, fine.clamp(0.0, 255.0) as i32);

    let base = PITCHES[key.rem_euclid(12) as usize];
    let part = times(base, coarse);
    let part = part + times(part >> 8, fine);
    let sum = if ratio >= 1.0 { base + part } else { part };
    match key.div_euclid(12) + octave - 4 {
        up @ 0.. => sum << up.min(8),
        down => sum >> (-down).min(16),
    }
}

impl Track {
    fn envelope(&self, [mut first, mut second]: [u8; 2]) -> [u8; 2] {
        let [attack, decay, sustain, release] = self.envelope;
        if attack >= 0 {
            first = first & 0x70 | attack as u8 & 15 | 0x80;
        }
        if decay >= 0 {
            first = first & 0x0F | (decay as u8 & 7) << 4 | 0x80;
        }
        if sustain >= 0 {
            second = second & 0x1F | (sustain as u8 & 7) << 5;
        }
        if release >= 0 {
            second = second & 0xE0 | release as u8 & 31;
        }
        [first, second]
    }

    fn bent(&self, pitch: i32) -> i32 {
        let semitones = f64::from(self.bend * self.bend_range) / (32.0 * 256.0);
        if semitones == 0.0 { pitch } else { (f64::from(pitch) * (semitones / 12.0).exp2()).round() as i32 }
    }
}

impl Note {
    fn restart_vibrato(&mut self, shape: Shape) {
        self.swing = 0;
        if shape.depth > 0 {
            (self.vibrato, self.growing) = Wave::start(shape);
        }
    }

    fn restart_tremolo(&mut self, shape: Shape) {
        self.tremolo.place = 0;
        if shape.depth > 0 {
            // A slip in the driver: this counts for the vibrato.
            (self.tremolo, self.growing) = Wave::start(shape);
        }
    }

    fn step_vibrato(&mut self, shape: Shape) {
        if shape.depth == 0 || self.vibrato.wait > 0 {
            return;
        }
        if self.vibrato.advance() {
            // 15/256 of the pitch, times the wave.
            let most = (self.pitch >> 8) * 15 + times(self.pitch & 0xFF, 15);
            let wave = (self.vibrato.place * 2) & 0xFFFF;
            let (high, low) = (wave >> 8, wave & 0xFF);
            let swing = high * (most >> 8) + times(high, most & 0xFF) + times(low, most >> 8);
            self.swing = if wave & 0x8000 != 0 { swing - most } else { swing };
        }
        self.vibrato.turn(shape, &mut self.growing);
    }

    /// Whether it changed the volume.
    fn step_tremolo(&mut self, shape: Shape) -> bool {
        if shape.depth == 0 || self.tremolo.wait > 0 {
            return false;
        }
        let changed = self.tremolo.advance();
        self.tremolo.turn(shape, &mut 0);
        changed
    }
}

pub struct Square {
    master: i32,
}

impl Square {
    fn volumes(&self, note: &Note, track: &Track) -> [i32; 2] {
        let volume = track.volume * note.velocity / 127;
        let wave = note.tremolo.place >> 8;
        let volume = match wave {
            0 => volume,
            1.. => (volume + times(volume, wave * 2)).min(127),
            _ => times(volume, (wave * 2) & 0xFF),
        };
        let volume = times(times(volume, GAME_VOLUME), self.master);
        [255 - track.pan, track.pan].map(|share| times(share, volume))
    }
}

impl Driver for Square {
    type Track = Track;
    type Note = Note;

    /// 39 ticks of the chip's 8 kHz timer.
    const FRAME: u32 = 156;
    const NOISE_FOLLOWS: bool = true;

    fn new(_: &DriverProfile) -> Self {
        Self { master: 255 }
    }

    fn set(track: &mut Track, param: Param, value: i32) {
        match param {
            Param::Volume => (track.volume, track.moved) = (value.clamp(0, 127), true),
            Param::Pan => (track.pan, track.moved) = ((value.clamp(-64, 63) + 64) * 2, true),
            Param::PitchBend => track.bend = value,
            Param::BendRange => track.bend_range = value,
            Param::Tune => track.tune = value,
            Param::ModDepth => (track.vibrato.depth, track.vibrato.changed) = (value.clamp(0, 64), true),
            Param::ModType => track.vibrato.kind = value,
            Param::LfoDelay => track.vibrato.delay = value.clamp(0, 255),
            Param::LfoSpeed => track.vibrato.cycle = value.clamp(0, 255),
            Param::TremoloDepth => (track.tremolo.depth, track.tremolo.changed) = (value.clamp(0, 64), true),
            Param::TremoloType => track.tremolo.kind = value,
            Param::TremoloDelay => track.tremolo.delay = value.clamp(0, 255),
            Param::TremoloSpeed => track.tremolo.cycle = value.clamp(0, 255),
            Param::Attack => track.envelope[0] = value,
            Param::Decay => track.envelope[1] = value,
            Param::Sustain => track.envelope[2] = value,
            Param::Release => track.envelope[3] = value,
            Param::Legato => track.legato = value != 0,
            // The rest are for the whole song, or not this driver's.
            _ => {}
        }
    }

    fn set_master(&mut self, value: i32) {
        self.master = value.clamp(0, 255);
    }

    fn resume(track: &mut Track, before: &Track) {
        // An edit elsewhere in the song shouldn't disturb waves that are under way.
        let same =
            |a: Shape, b: Shape| (a.depth, a.kind, a.delay, a.cycle) == (b.depth, b.kind, b.delay, b.cycle);
        track.vibrato.changed = !same(track.vibrato, before.vibrato);
        track.tremolo.changed = !same(track.tremolo, before.tremolo);
    }

    fn start(&self, track: &Track, start: &Start) -> Note {
        let &Start { key, root_key, rate, velocity, envelope } = start;
        let tuned = (f64::from(track.tune) / 128.0 / 12.0).exp2();
        let written = f64::from(pitch(key - LOWEST_KEY + ROOT_KEY - root_key, rate / CHIP_RATE)) * tuned;
        let written = written.round() as i32;
        let adsr = match envelope {
            Envelope::Snes { adsr1, adsr2, .. } => [adsr1, adsr2],
            _ => [0xFF, 0xE0],
        };
        Note { velocity: velocity.into(), written, adsr, begun: true, ..Note::default() }
    }

    fn joins(track: &Track) -> bool {
        track.legato
    }

    fn end_tick(tracks: &mut [TrackState<Track>], voices: &mut [Voice<Note>]) {
        for voice in voices.iter_mut().filter(|v| v.active()) {
            let track = &tracks[usize::from(voice.track)].own;
            let note = &mut voice.note;
            if note.begun || track.vibrato.changed {
                note.restart_vibrato(track.vibrato);
            }
            if note.begun || track.tremolo.changed {
                note.restart_tremolo(track.tremolo);
            }
            note.vibrato.wait = (note.vibrato.wait - 1).max(0);
            note.tremolo.wait = (note.tremolo.wait - 1).max(0);
            if voice.stage != Stage::Release {
                note.pitch = track.bent(note.written);
                [voice.adsr1, voice.adsr2] = track.envelope(note.adsr);
            }
        }
        for track in tracks {
            (track.own.vibrato.changed, track.own.tremolo.changed) = (false, false);
        }
    }

    fn update(&mut self, tracks: &mut [TrackState<Track>], voices: &mut [Voice<Note>], _: Option<i32>) {
        // A note that was let go stays as it was while it fades.
        for voice in voices.iter_mut().filter(|v| v.held()) {
            let track = &tracks[usize::from(voice.track)].own;
            voice.note.step_vibrato(track.vibrato);
            let trembled = voice.note.step_tremolo(track.tremolo);
            // The song's volume only counts once something else changes too.
            if voice.note.begun || trembled || track.moved {
                voice.volume = self.volumes(&voice.note, track);
            }
            voice.note.begun = false;
            voice.pitch = (voice.note.pitch + voice.note.swing) & 0x3FFF;
        }
        for track in tracks {
            track.own.moved = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pitches_follow_the_driver() {
        // The driver's sum, done its own way from the two bytes of an instrument's tuning.
        let ours = |coarse: i32, fine: i32, key| {
            let part = f64::from(coarse) / 256.0 * (1.0 + f64::from(fine) / 65_536.0);
            pitch(key, if coarse < 0x80 { 1.0 + part } else { part })
        };
        let driver = |coarse: i32, fine: i32, key: i32| {
            let base = PITCHES[(key % 12) as usize];
            let part = (base * coarse) >> 8;
            let part = part + (((part >> 8) * fine) >> 8);
            let sum = if coarse < 0x80 { base + part } else { part };
            if key / 12 > 4 { sum << (key / 12 - 4) } else { sum >> (4 - key / 12) }
        };
        for coarse in 0..256 {
            for fine in [0, 1, 0x40, 0xA8, 0xFF] {
                for key in [0, 11, 30, 48, 59, 71] {
                    let fine = if coarse == 0 { 0 } else { fine };
                    assert_eq!(ours(coarse, fine, key), driver(coarse, fine, key), "{coarse} {fine} {key}");
                }
            }
        }
    }
}
