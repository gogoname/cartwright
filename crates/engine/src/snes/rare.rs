//! Rare's sound driver, as in Donkey Kong Country. It updates 80 times a second. Each
//! note takes all its settings when it begins, and keeps them until the next one.

use cartwright_core::{DriverProfile, Envelope, Param, Point, Project, Song, Source, Track as SongTrack};

use super::chip::{CHIP_RATE, Voice};
use super::{Driver, Start, TrackState};

/// The chip's pitch for each semitone. The driver counts them from 1.
const PITCHES: [i32; 61] = [
    0x0200, 0x021E, 0x023F, 0x0261, 0x0285, 0x02AB, 0x02D4, 0x02FF, 0x032D, 0x035D, 0x0390, 0x03C7, 0x0400,
    0x043D, 0x047D, 0x04C2, 0x050A, 0x0557, 0x05A8, 0x05FE, 0x065A, 0x06BA, 0x0721, 0x078D, 0x0800, 0x087A,
    0x08FB, 0x0984, 0x0A14, 0x0AAE, 0x0B50, 0x0BFD, 0x0CB3, 0x0D74, 0x0E41, 0x0F1A, 0x1000, 0x10F4, 0x11F6,
    0x1307, 0x1429, 0x155C, 0x16A1, 0x17F9, 0x1966, 0x1AE9, 0x1C82, 0x1E34, 0x2000, 0x21E7, 0x23EB, 0x260E,
    0x2851, 0x2AB7, 0x2D41, 0x2FF2, 0x32CC, 0x35D1, 0x3904, 0x3C68, 0x3FFF,
];
/// The one that plays samples at the chip's own rate.
const ROOT: i32 = 36;
const MOST: i32 = 0x3FFF;
const MAX_PAN: i32 = 127;

fn pitch(key: i32, ratio: f64) -> i32 {
    // The driver stops at the ends of its list. Go on by octaves for songs made here.
    let over = ((key - 60).max(0) + 11) / 12;
    let under = ((-key).max(0) + 11) / 12;
    let base = (PITCHES[(key - over * 12 + under * 12) as usize] << over.min(8)) >> under.min(16);
    let tune = ((ratio.clamp(0.0, 64.0) - 1.0) * 1024.0).round() as i32;
    let part = (((base & 0xFF) * tune.abs()) >> 8) + (base >> 8) * tune.abs();
    (base + tune.signum() * (part >> 2)).clamp(0, MOST)
}

/// A change of pitch in steps.
#[derive(Clone, Copy, Debug, Default)]
struct Slide {
    delay: u8,
    pause: u8,
    left: u8,
    step: i32,
    /// Steps left that go the other way.
    back: u8,
    wait: u8,
}

impl Slide {
    /// In place of a delay, once there are no more steps.
    const DONE: u8 = 0xFF;

    fn start(self) -> Self {
        Self { wait: self.pause, ..self }
    }

    /// The change in this update.
    fn advance(&mut self) -> i32 {
        if self.delay == Self::DONE {
            return 0;
        }
        if self.delay > 0 {
            self.delay -= 1;
            if self.delay > 0 {
                return 0;
            }
            self.wait = 1;
        }
        self.wait = self.wait.wrapping_sub(1);
        if self.wait != 0 {
            return 0;
        }
        self.wait = self.pause;
        self.left = self.left.wrapping_sub(1);
        if self.left == 0 {
            self.delay = Self::DONE;
        }
        if self.back > 0 {
            self.back -= 1;
            return -self.step;
        }
        self.step
    }
}

/// Vibrato or tremolo, which goes back and forth in steps.
#[derive(Clone, Copy, Debug, Default)]
struct Wave {
    length: u8,
    pause: u8,
    step: i32,
    delay: u8,
    left: u8,
    wait: u8,
}

impl Wave {
    /// Starts in the middle, and upwards.
    fn start(self) -> Self {
        Self { left: self.length >> 1, wait: self.pause, ..self }
    }

    /// The change in this update, if there is one.
    fn advance(&mut self) -> Option<i32> {
        if self.step == 0 {
            return None;
        }
        if self.delay > 0 {
            self.delay -= 1;
            return None;
        }
        self.wait = self.wait.wrapping_sub(1);
        if self.wait != 0 {
            return None;
        }
        self.wait = self.pause;
        let step = self.step;
        self.left = self.left.wrapping_sub(1);
        if self.left == 0 {
            self.left = self.length;
            self.step = -step;
        }
        Some(step)
    }
}

/// Whether it changed the volume.
fn swing(tremolo: &mut Wave, volume: &mut [i32; 2]) -> bool {
    let Some(step) = tremolo.advance() else { return false };
    // Sides that are upside down get quieter as the others get louder.
    *volume = volume.map(|v| i32::from((v + step) as i8));
    true
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Track {
    volume: i32,
    /// How much quieter the far side is, from -127 at the left.
    pan: i32,
    /// Which sides are upside down.
    turned: i32,
    bend: i32,
    bend_range: i32,
    /// In 1/128 semitones.
    tune: i32,
    slide: Slide,
    vibrato: Wave,
    tremolo: Wave,
    /// Attack, decay, sustain level and sustain rate, or -1 for the instrument's.
    envelope: [i32; 4],
    /// The last note's tremolo and volume. They go on after it ends, and the next note
    /// begins with that volume.
    swing: (Wave, [i32; 2]),
}

impl Track {
    fn volumes(&self, velocity: i32) -> [i32; 2] {
        let louder = self.volume * velocity / 127;
        let quieter = (louder * (MAX_PAN - self.pan.abs()) * 2 + MAX_PAN) / (MAX_PAN * 2);
        let sides = if self.pan < 0 { [louder, quieter] } else { [quieter, louder] };
        [0, 1].map(|i| if self.turned >> i & 1 != 0 { -sides[i] } else { sides[i] })
    }

    fn envelope(&self, [first, second]: [u8; 2]) -> [u8; 2] {
        let [attack, decay, sustain, release] = self.envelope;
        let part = |set: i32, own: u8, most: i32| if set < 0 { own } else { set.min(most) as u8 };
        [
            first & 0x80 | part(decay, first >> 4 & 7, 7) << 4 | part(attack, first & 15, 15),
            part(sustain, second >> 5, 7) << 5 | part(release, second & 31, 31),
        ]
    }

    /// The driver can't bend notes by itself. This is for songs made here.
    fn bent(&self, pitch: i32) -> i32 {
        let semitones = f64::from(self.bend * self.bend_range) / 8192.0 + f64::from(self.tune) / 128.0;
        if semitones == 0.0 { pitch } else { (f64::from(pitch) * (semitones / 12.0).exp2()).round() as i32 }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Note {
    pitch: i32,
    adsr: [u8; 2],
    slide: Slide,
    vibrato: Wave,
    tremolo: Wave,
    /// Without the tremolo.
    volume: [i32; 2],
    begun: bool,
}

pub struct Rare;

impl Driver for Rare {
    type Track = Track;
    type Note = Note;

    /// 100 ticks of the chip's 8 kHz timer.
    const FRAME: u32 = 400;
    const MASTER_IN_CHIP: bool = true;

    fn new(_: &DriverProfile) -> Self {
        Self
    }

    fn set(track: &mut Track, param: Param, value: i32) {
        let byte = value.clamp(0, 255) as u8;
        match param {
            Param::Volume => track.volume = value.clamp(0, 127),
            Param::Pan => track.pan = value.clamp(-MAX_PAN, MAX_PAN),
            Param::Surround => track.turned = value,
            Param::PitchBend => track.bend = value,
            Param::BendRange => track.bend_range = value,
            Param::Tune => track.tune = value,
            Param::ModDepth => track.vibrato.step = value,
            Param::LfoSpeed => track.vibrato.length = byte,
            Param::LfoPause => track.vibrato.pause = byte,
            Param::LfoDelay => track.vibrato.delay = byte,
            Param::TremoloDepth => track.tremolo.step = value,
            Param::TremoloSpeed => track.tremolo.length = byte,
            Param::TremoloPause => track.tremolo.pause = byte,
            Param::TremoloDelay => track.tremolo.delay = byte,
            Param::SlideStep => track.slide.step = value,
            Param::SlideLength => track.slide.left = byte,
            Param::SlidePause => track.slide.pause = byte,
            Param::SlideDelay => track.slide.delay = byte,
            Param::SlideBack => track.slide.back = byte,
            Param::Attack => track.envelope[0] = value,
            Param::Decay => track.envelope[1] = value,
            Param::Sustain => track.envelope[2] = value,
            Param::Release => track.envelope[3] = value,
            // The rest are for the whole song, or not this driver's.
            _ => {}
        }
    }

    fn set_master(&mut self, _: i32) {}

    fn resume(track: &mut Track, before: &Track) {
        track.swing = before.swing;
    }

    fn start(&self, track: &Track, start: &Start) -> Note {
        let &Start { key, root_key, rate, velocity, envelope } = start;
        let adsr = match envelope {
            Envelope::Snes { adsr1, adsr2, .. } => [adsr1, adsr2],
            _ => [0xFF, 0xE0],
        };
        Note {
            pitch: pitch(key - root_key + ROOT, rate / CHIP_RATE),
            adsr: track.envelope(adsr),
            slide: track.slide.start(),
            vibrato: track.vibrato.start(),
            tremolo: track.tremolo.start(),
            volume: track.volumes(velocity.into()),
            begun: true,
        }
    }

    fn end_tick(_: &mut [TrackState<Track>], voices: &mut [Voice<Note>]) {
        for voice in voices.iter_mut().filter(|v| v.active() && v.note.begun) {
            [voice.adsr1, voice.adsr2] = voice.note.adsr;
        }
    }

    fn update(&mut self, tracks: &mut [TrackState<Track>], voices: &mut [Voice<Note>], _: Option<i32>) {
        for voice in voices.iter_mut().filter(|v| v.active()) {
            let track = &mut tracks[usize::from(voice.track)].own;
            let note = &mut voice.note;
            if std::mem::take(&mut note.begun) {
                let swings = track.swing.0.step != 0 && note.tremolo.step != 0;
                voice.volume = if swings { track.swing.1 } else { note.volume };
                track.swing = (note.tremolo, note.volume);
            }
            note.pitch += note.slide.advance() + note.vibrato.advance().unwrap_or(0);
            voice.pitch = track.bent(note.pitch & 0xFFFF) & MOST;
            if swing(&mut note.tremolo, &mut note.volume) {
                voice.volume = note.volume;
            }
        }
        for track in tracks {
            let (tremolo, volume) = &mut track.own.swing;
            swing(tremolo, volume);
        }
    }
}

/// How far notes slide by the end of each tick, in cents, for formats that have no
/// such slides of their own. Gives nothing if no note does.
pub fn slide_bends(project: &Project, song: &Song, track: &SongTrack) -> Vec<Point> {
    let mut points: Vec<Point> = Vec::new();
    for note in &track.notes {
        let end = note.start + note.length;
        // The slide of a note before this one ends here.
        points.retain(|p| p.tick < note.start);
        let setting = |param| track.value_at(param, note.start);
        let byte = |param| {
            let default = || project.driver.param(param).map_or(0, |s| s.default);
            setting(param).unwrap_or_else(default).clamp(0, 255) as u8
        };
        let step = setting(Param::SlideStep).unwrap_or(0);
        let instrument = track.instrument_of(note).and_then(|id| project.instruments.get(&id));
        let zone = instrument.and_then(|i| i.zone(note.key, note.velocity));
        let sample = zone.and_then(|zone| match zone.source {
            Source::Sample { sample, .. } => project.samples.get(&sample).map(|sample| (zone, sample)),
            _ => None,
        });
        points.push(Point { tick: note.start, value: 0 });
        let Some((zone, sample)) = sample.filter(|_| step != 0) else { continue };
        let root = i32::from(zone.root_key.unwrap_or(sample.root_key));
        let written = pitch(i32::from(note.key) - root + ROOT, zone.rate.unwrap_or(sample.rate) / CHIP_RATE);
        let mut slide = Slide {
            delay: byte(Param::SlideDelay),
            pause: byte(Param::SlidePause),
            left: byte(Param::SlideLength),
            step,
            back: byte(Param::SlideBack),
            wait: 0,
        }
        .start();
        let (mut now, mut updates) = (written, 0);
        let begun = song.seconds_at(note.start);
        for tick in note.start..end {
            let due = ((song.seconds_at(tick + 1) - begun) * project.driver.frame_rate) as u32;
            for _ in updates..due {
                now += slide.advance();
            }
            updates = due;
            let ratio = f64::from((now & MOST).max(1)) / f64::from(written.max(1));
            points.push(Point { tick, value: (ratio.log2() * 1200.0).round() as i32 });
            if slide.delay == Slide::DONE {
                break;
            }
        }
    }
    // Only the last on a tick counts, and only if it changes something.
    points.reverse();
    points.dedup_by_key(|p| p.tick);
    points.reverse();
    points.dedup_by_key(|p| p.value);
    if points.len() > 1 { points } else { Vec::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pitches_follow_the_driver() {
        for tune in -128..=127i32 {
            for (key, base) in PITCHES.into_iter().enumerate() {
                // The driver's sum, one byte at a time.
                let size = tune.abs();
                let part = ((((base & 0xFF) * size) >> 8) + (base >> 8) * size) >> 2;
                let expected = if tune < 0 { base - part } else { base + part };
                let ratio = 1.0 + f64::from(tune) / 1024.0;
                assert_eq!(pitch(key as i32, ratio), expected.min(MOST), "{key} {tune}");
            }
        }
        assert_eq!((pitch(-12, 1.0), pitch(72, 1.0)), (0x100, MOST));
    }

    #[test]
    fn slides_can_start_the_other_way() {
        let mut slide = Slide { delay: 2, pause: 3, left: 4, step: 10, back: 1, wait: 0 }.start();
        let changes: Vec<i32> = (0..14).map(|_| slide.advance()).collect();
        assert_eq!(changes, [0, -10, 0, 0, 10, 0, 0, 10, 0, 0, 10, 0, 0, 0]);
    }

    #[test]
    fn waves_start_in_the_middle() {
        let mut wave = Wave { length: 4, pause: 1, step: 5, delay: 1, left: 0, wait: 0 }.start();
        let changes: Vec<i32> = (0..8).map(|_| wave.advance().unwrap_or(0)).collect();
        assert_eq!(changes, [0, 5, 5, -5, -5, -5, -5, 5]);
    }
}
