//! ROM loading and sound driver support.
//!
//! A *system* (GBA, DS, SNES) says how to read a file; a *driver* says how its music is
//! stored. They are separate because one console's games use many drivers. To add
//! a driver, implement [`SoundDriver`] and list it in [`drivers`].

pub mod gba;
pub mod nds;
mod parsed;
pub mod rom;
mod sha1;
pub mod snes;
#[doc(hidden)]
pub mod testrom;

use anyhow::Result;
use cartwright_core::Project;

pub use rom::{RomImage, System};

/// A place in the ROM where a driver believes it found music.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub offset: u32,
    pub songs: usize,
    /// 0.0 to 1.0.
    pub confidence: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
}

pub trait SoundDriver: Sync {
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;
    fn system(&self) -> System;
    /// Best candidate first; empty if the driver isn't in this ROM.
    fn detect(&self, rom: &RomImage) -> Vec<Candidate>;
    /// For unusual games where the user knows the location.
    fn candidate_at(&self, rom: &RomImage, offset: u32) -> Result<Candidate>;
    fn extract(
        &self,
        rom: &RomImage,
        candidate: &Candidate,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Project>;
}

pub fn drivers() -> &'static [&'static dyn SoundDriver] {
    &[&gba::mp2k::Mp2k, &nds::sdat::Sdat, &snes::nspc::Nspc, &snes::square::Square, &snes::rare::Rare]
}

/// Finds the driver most likely to be in use.
pub fn detect(rom: &RomImage) -> Option<(&'static dyn SoundDriver, Candidate)> {
    drivers()
        .iter()
        .filter(|d| d.system() == rom.system)
        .filter_map(|d| d.detect(rom).into_iter().next().map(|c| (*d, c)))
        .max_by(|a, b| a.1.confidence.total_cmp(&b.1.confidence))
}
