//! Plays songs the way the original console would.

mod bank;
mod behaviour;
mod live;
mod mp2k;
/// Facts about the DS sound driver.
pub mod nitro;
mod pcm;
/// Facts about the Game Boy-style sound chip.
pub mod psg;
mod render;
mod sequence;
mod sequencer;
/// Facts about the SNES sound driver and chip.
pub mod snes;
mod synth;

pub use bank::SoundBank;
pub use behaviour::Behaviour;
pub use live::{METERS, Player};
pub use render::{RenderOptions, render};
pub use sequence::Sequence;
pub use synth::Synth;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// The console's mixing rate, resolution, voice limit and interpolation.
    #[default]
    Faithful,
    /// The same performance, mixed at full quality without a voice limit.
    Clean,
}
