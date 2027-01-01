//! Moves music between projects and other software.

mod batch;
pub mod midi;
pub mod sf2;

pub use batch::{Export, Instruments, Outcome, Progress, WavOptions};
use cartwright_core::{DriverProfile, InstrumentId};
use cartwright_engine::Behaviour;

/// How songs are written to MIDI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    /// To sound right in other software. Volumes are converted, as games scale them
    /// evenly where MIDI players follow a curve. Short loops within a song are
    /// written out, since MIDI can only loop a whole song.
    #[default]
    Standard,
    /// The game's own numbers and loops, to bring back here unchanged.
    Exact,
}

/// Converts volumes and velocities, 0 to 127, between a game and MIDI.
#[derive(Clone, Copy)]
struct Volumes {
    /// The game's scale evenly, where MIDI players follow a curve.
    convert: bool,
}

impl Volumes {
    fn new(style: Style, driver: &DriverProfile) -> Self {
        Self { convert: style == Style::Standard && !Behaviour::of(driver).curved_volume }
    }

    fn to_midi(self, value: i32) -> u8 {
        let value = value.clamp(0, 127);
        if self.convert { (f64::from(value) * 127.0).sqrt().round() as u8 } else { value as u8 }
    }

    /// Undoes `to_midi`.
    fn to_game(self, value: f64) -> i32 {
        (if self.convert { value * value / 127.0 } else { value }).round() as i32
    }
}

/// Bank and program under which an instrument is exported. MIDI and SF2 files share
/// this, so one SF2 of a whole game fits every song exported from it.
pub fn preset(id: InstrumentId) -> Option<(u8, u8)> {
    let bank = u8::try_from(id.0 / 128).ok().filter(|bank| *bank < 128)?;
    Some((bank, (id.0 % 128) as u8))
}
