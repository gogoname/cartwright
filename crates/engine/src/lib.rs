//! Plays songs the way the original console would.

mod bank;
/// Facts about the Game Boy-style sound chip.
#[allow(dead_code)] // The synth will use the rest of these.
pub mod psg;
#[allow(dead_code)]
mod sequence;
#[allow(dead_code)]
mod sequencer;

pub use bank::SoundBank;
pub use sequence::Sequence;
