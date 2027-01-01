//! Plays songs the way the original console would.

mod bank;
#[allow(dead_code)] // The synth will use the rest of these.
mod sequence;
#[allow(dead_code)]
mod sequencer;

pub use bank::SoundBank;
pub use sequence::Sequence;
