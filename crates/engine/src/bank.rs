use std::collections::HashMap;
use std::sync::Arc;

use cartwright_core::{Envelope, InstrumentId, Project, SampleId, Source, Zone};

/// All of a project's instruments, prepared for the audio thread. Editing notes
/// never changes this, so it is shared between versions of a song.
pub struct SoundBank {
    pub(crate) samples: Vec<Pcm>,
    pub(crate) instruments: Vec<Vec<Voicing>>,
    indices: HashMap<InstrumentId, u32>,
}

pub(crate) struct Pcm {
    pub data: Arc<[i16]>,
    pub rate: f64,
    pub loop_start: Option<u32>,
}

pub(crate) struct Voicing {
    pub zone: Zone,
    pub sound: Sound,
    pub root_key: u8,
    pub envelope: Envelope,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Sound {
    Sample { index: u32, fixed_rate: bool, reverse: bool },
    Square { duty: u8, sweep: Option<u8> },
    Pulse { eighths: u8 },
    Wave([u8; 16]),
    Noise { short: bool },
    Hiss { speed: u8 },
}

impl SoundBank {
    pub fn new(project: &Project) -> Self {
        let mut sample_indices: HashMap<SampleId, u32> = HashMap::new();
        let samples = project
            .samples
            .iter()
            .filter(|(_, sample)| !sample.pcm.is_empty())
            .enumerate()
            .map(|(i, (id, sample))| {
                sample_indices.insert(*id, i as u32);
                Pcm {
                    data: sample.pcm.clone(),
                    rate: sample.rate,
                    loop_start: sample.loop_start.filter(|s| (*s as usize) < sample.pcm.len()),
                }
            })
            .collect();
        let mut indices = HashMap::new();
        let instruments = project
            .instruments
            .iter()
            .enumerate()
            .map(|(i, (id, instrument))| {
                indices.insert(*id, i as u32);
                let voicing = |zone: &Zone| {
                    let sound = match &zone.source {
                        Source::Sample { sample, fixed_rate, reverse } => Sound::Sample {
                            index: *sample_indices.get(sample)?,
                            fixed_rate: *fixed_rate,
                            reverse: *reverse,
                        },
                        Source::Square { duty, sweep } => Sound::Square { duty: duty & 3, sweep: *sweep },
                        Source::Pulse { eighths } => Sound::Pulse { eighths: *eighths },
                        Source::Wave { steps } => Sound::Wave(*steps),
                        Source::Noise { short } => Sound::Noise { short: *short },
                        Source::Hiss { speed } => Sound::Hiss { speed: *speed },
                    };
                    let root_key = zone.root_key.unwrap_or(match &zone.source {
                        Source::Sample { sample, .. } => project.samples[sample].root_key,
                        _ => 60,
                    });
                    Some(Voicing { zone: zone.clone(), sound, root_key, envelope: zone.envelope })
                };
                instrument.zones.iter().filter_map(voicing).collect()
            })
            .collect();
        Self { samples, instruments, indices }
    }

    pub(crate) fn index(&self, id: InstrumentId) -> Option<u32> {
        self.indices.get(&id).copied()
    }

    pub(crate) fn voicing(&self, instrument: u32, key: u8, velocity: u8) -> Option<&Voicing> {
        self.instruments.get(instrument as usize)?.iter().find(|v| {
            (v.zone.key_low..=v.zone.key_high).contains(&key)
                && (v.zone.velocity_low..=v.zone.velocity_high).contains(&velocity)
        })
    }
}
