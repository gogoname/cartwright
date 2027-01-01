//! Instruments: single sounds, key splits and drum kits.

use std::collections::{BTreeMap, HashMap};

use cartwright_core::{
    Bank, BankId, Envelope, Instrument, InstrumentId, InstrumentOrigin, Sample, SampleId, Source, Zone,
};

use super::archive::{Archive, Kind};
use super::wave;
use crate::rom::Reader;

const DRUM_KIT: u8 = 16;
const KEY_SPLIT: u8 = 17;
const ZONE_SIZE: u32 = 10;
/// No game's banks are larger. Keeps damaged files from taking forever.
const MAX_PROGRAMS: u32 = 0x8000;

pub(super) struct BankLoader<'a> {
    archive: Archive<'a>,
    /// Games repeat samples and instruments across files, so equal ones are shared.
    known_samples: HashMap<&'a [u8], Option<SampleId>>,
    known_instruments: HashMap<String, InstrumentId>,
    pub instruments: BTreeMap<InstrumentId, Instrument>,
    pub banks: BTreeMap<BankId, Bank>,
    pub samples: BTreeMap<SampleId, Sample>,
    pub warnings: Vec<String>,
}

/// The four sample archives of one bank.
type Waves<'a> = [Option<Reader<'a>>; 4];

impl<'a> BankLoader<'a> {
    pub fn new(archive: Archive<'a>) -> Self {
        Self {
            archive,
            known_samples: HashMap::new(),
            known_instruments: HashMap::new(),
            instruments: BTreeMap::new(),
            banks: BTreeMap::new(),
            samples: BTreeMap::new(),
            warnings: Vec::new(),
        }
    }

    pub fn load(&mut self, index: u32) {
        let Some(info) = self.archive.info(Kind::Bank, index) else { return };
        let given = self.archive.name(Kind::Bank, index);
        let name = given.clone().unwrap_or_else(|| format!("Bank {index:03}"));
        let known = self.instruments.len() as u32;
        let file = self.archive.file(info, b"SBNK");
        let (Some(file), Some(archives)) = (file, self.archive.wave_archives(info)) else {
            self.warnings.push(format!("{name} could not be read"));
            return;
        };
        let waves: Waves = archives.map(|id| {
            let info = self.archive.info(Kind::WaveArchive, id.into())?;
            self.archive.file(info, b"SWAR")
        });
        let mut programs = BTreeMap::new();
        for program in 0..file.u32(0x38).unwrap_or(0).min(MAX_PROGRAMS) {
            let Some(entry) = file.u32(0x3C + program * 4) else { break };
            let (kind, at) = (entry as u8, entry >> 8);
            if let Some(id) = self.instrument(file, kind, at, &waves) {
                programs.insert(program as u16, id);
            } else if !matches!(kind, 0 | 5) {
                self.warnings.push(format!("Instrument {program} of {name} could not be read"));
            }
        }
        // A bank with a single instrument, such as a voice, tells us what it is.
        if let (Some(given), 1, Some(id)) = (given, programs.len(), programs.values().next())
            && id.0 >= known
            && let Some(instrument) = self.instruments.get_mut(id)
        {
            instrument.name = given;
        }
        self.banks.insert(BankId(index), Bank { name, programs, address: None });
    }

    fn instrument(&mut self, file: Reader, kind: u8, at: u32, waves: &Waves<'a>) -> Option<InstrumentId> {
        let mut zones = Vec::new();
        let size = match kind {
            1..=4 => {
                zones.extend(self.zone(file, kind, at, 0, 127, waves));
                ZONE_SIZE
            }
            DRUM_KIT => {
                let [low, high] = file.array(at)?;
                if low > high || high > 127 {
                    return None;
                }
                for key in low..=high {
                    let entry = at + 2 + u32::from(key - low) * (2 + ZONE_SIZE);
                    let kind = file.u8(entry)?;
                    zones.extend(self.zone(file, kind, entry + 2, key, key, waves));
                }
                2 + (u32::from(high - low) + 1) * (2 + ZONE_SIZE)
            }
            KEY_SPLIT => {
                let ends: [u8; 8] = file.array(at)?;
                let mut low = 0;
                let mut count = 0;
                for end in ends.into_iter().take_while(|end| *end != 0) {
                    let high = end.min(127);
                    let entry = at + 8 + count * (2 + ZONE_SIZE);
                    count += 1;
                    if low > high {
                        continue;
                    }
                    zones.extend(self.zone(file, file.u8(entry)?, entry + 2, low, high, waves));
                    low = high + 1;
                }
                8 + count * (2 + ZONE_SIZE)
            }
            _ => return None,
        };
        if zones.is_empty() {
            return None;
        }
        let key = format!("{kind} {zones:?}");
        if let Some(id) = self.known_instruments.get(&key) {
            return Some(*id);
        }
        let id = InstrumentId(self.instruments.len() as u32);
        let what = match (kind, &zones[0].source) {
            (DRUM_KIT, _) => "Drum kit",
            (KEY_SPLIT, _) => "Multi-sample",
            (_, Source::Pulse { .. }) => "Pulse",
            (_, Source::Noise { .. }) => "Noise",
            _ => "Sampled",
        };
        let origin =
            file.bytes(at, size as usize).map(|b| InstrumentOrigin { address: at, bytes: b.to_vec() });
        self.instruments.insert(id, Instrument { name: format!("{what} {:03}", id.0), zones, origin });
        self.known_instruments.insert(key, id);
        Some(id)
    }

    fn zone(
        &mut self,
        file: Reader,
        kind: u8,
        at: u32,
        key_low: u8,
        key_high: u8,
        waves: &Waves<'a>,
    ) -> Option<Zone> {
        let (number, slot) = (file.u16(at)?, file.u16(at + 2)?);
        let [root, attack, decay, sustain, release, pan] = file.array(at + 4)?;
        let source = match kind {
            1 => {
                let archive = (*waves.get(usize::from(slot))?)?;
                Source::Sample {
                    sample: self.sample(archive, number.into())?,
                    fixed_rate: false,
                    reverse: false,
                }
            }
            // The last setting is silent, as the pulse never rises.
            2 => Source::Pulse { eighths: ((number & 7) as u8 + 1) & 7 },
            3 => Source::Noise { short: false },
            _ => return None,
        };
        Some(Zone {
            key_low,
            key_high,
            velocity_low: 0,
            velocity_high: 127,
            fixed_key: None,
            root_key: Some(root.min(127)),
            rate: None,
            pan: (pan != 64).then(|| (i32::from(pan) - 64).clamp(-64, 63) as i8),
            source,
            envelope: Envelope::Nitro { attack, decay, sustain, release },
            hardware_length: 0,
        })
    }

    fn sample(&mut self, archive: Reader<'a>, index: u32) -> Option<SampleId> {
        let bytes = wave::bytes(archive, index)?;
        if let Some(known) = self.known_samples.get(bytes) {
            return *known;
        }
        let id = wave::decode(bytes).map(|mut sample| {
            let id = SampleId(self.samples.len() as u32);
            sample.name = format!("Sample {:03}", id.0);
            self.samples.insert(id, sample);
            id
        });
        self.known_samples.insert(bytes, id);
        id
    }

    /// Seconds a program's sound lasts if nothing stops it, or `None` for ever.
    pub fn ring(&self, bank: u16, program: u16, key: u8) -> Option<f64> {
        let id = self.banks.get(&BankId(bank.into()))?.programs.get(&program)?;
        let zone = self.instruments[id].zone(key, 127)?;
        let Source::Sample { sample, .. } = zone.source else { return None };
        let sample = &self.samples[&sample];
        if sample.loop_start.is_some() {
            return None;
        }
        let octaves = f64::from(i32::from(key) - i32::from(zone.root_key.unwrap_or(60))) / 12.0;
        Some(sample.pcm.len() as f64 / (sample.rate * octaves.exp2()))
    }
}
