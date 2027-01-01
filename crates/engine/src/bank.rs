use std::collections::HashMap;

use cartwright_core::{InstrumentId, Project};

/// All of a project's instruments, numbered for the audio thread. Editing notes
/// never changes this, so it is shared between versions of a song.
pub struct SoundBank {
    indices: HashMap<InstrumentId, u32>,
}

// The synth will play these.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Sound {
    Sample { index: u32, fixed_rate: bool, reverse: bool },
    Square { duty: u8, sweep: Option<u8> },
    Wave([u8; 16]),
    Noise { short: bool },
}

impl SoundBank {
    pub fn new(project: &Project) -> Self {
        Self { indices: project.instruments.keys().enumerate().map(|(i, id)| (*id, i as u32)).collect() }
    }

    pub(crate) fn index(&self, id: InstrumentId) -> Option<u32> {
        self.indices.get(&id).copied()
    }
}
