//! Instruments: a sample or noise, with the chip's envelope settings and a tuning.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use cartwright_core::{
    Bank, BankId, Envelope, Instrument, InstrumentId, InstrumentOrigin, Sample, SampleId, Source, Zone,
};

use super::driver::Driver;
use super::sequence::{DRUM_KITS, FIRST_DRUM_KEY};
use crate::snes::brr;
use crate::snes::upload::Memory;

/// Samples a second when played at pitch 0x1000.
const CHIP_RATE: f64 = 32_000.0;
/// The chip's pitch at middle C for a tuning of 1, which is 0x100.
const MIDDLE_C_PITCH: f64 = 535.0;
const MIDDLE_C: u8 = 60;
const MAX_INSTRUMENTS: u16 = 0x80;
/// Drums an early driver has.
const EARLY_DRUMS: u16 = 10;
/// Early drums are numbered from here as instruments.
const EARLY_DRUM_PROGRAMS: u16 = 0x80;
const STANDARD_DRUMS: u8 = 0xE0 - 0xCA;

#[derive(Default)]
pub(super) struct BankLoader {
    /// By position in the ROM of the sample and of its loop.
    known_samples: HashMap<(u32, u32), Option<SampleId>>,
    known_instruments: HashMap<String, InstrumentId>,
    pub instruments: BTreeMap<InstrumentId, Instrument>,
    pub banks: BTreeMap<BankId, Bank>,
    pub samples: BTreeMap<SampleId, Sample>,
}

impl BankLoader {
    /// Reads the instruments that are in memory, with the drum kits and any others that
    /// songs use.
    pub fn load(&mut self, index: u32, memory: &Memory, driver: &Driver, used: &BTreeSet<u16>) -> BankId {
        let mut programs: BTreeMap<u16, InstrumentId> = BTreeMap::new();
        let size = if driver.early { 5 } else { 6 };
        let mut gap = false;
        for number in 0..MAX_INSTRUMENTS {
            let at = driver.instruments.wrapping_add(number * size);
            if driver.drums == Some(at) {
                break;
            }
            // Songs may load a part further on, after a gap. What else is there may not be
            // instruments.
            gap |= memory.origin(at).is_none();
            let kits = used.iter().filter_map(|program| number.checked_sub(program.checked_sub(DRUM_KITS)?));
            if gap && !used.contains(&number) && !kits.into_iter().any(|n| n < STANDARD_DRUMS.into()) {
                continue;
            }
            if let Some(zone) = self.zone(memory, driver, at) {
                programs.insert(number, self.instrument(memory, at, size, "Sampled", vec![zone]));
            }
        }
        let mut early_keys = Vec::new();
        for (table, number) in driver.drums.into_iter().flat_map(|t| (0..EARLY_DRUMS).map(move |n| (t, n))) {
            let at = table.wrapping_add(number * 6);
            let Some(zone) = self.zone(memory, driver, at) else { continue };
            early_keys.push((number, (memory.u8(at + 5) & 0x7F).saturating_add(super::sequence::LOWEST_KEY)));
            programs.insert(EARLY_DRUM_PROGRAMS + number, self.instrument(memory, at, 6, "Drum", vec![zone]));
        }
        for kit in used.iter().filter(|program| **program >= DRUM_KITS) {
            let first = kit - DRUM_KITS;
            let drums: Vec<(u8, u16, u8)> = if driver.early {
                early_keys.iter().map(|(n, key)| (*n as u8, EARLY_DRUM_PROGRAMS + n, *key)).collect()
            } else {
                (0..STANDARD_DRUMS).map(|n| (n, first + u16::from(n), MIDDLE_C)).collect()
            };
            let zones: Vec<Zone> = drums
                .into_iter()
                .filter_map(|(number, program, key)| {
                    let zone = self.instruments[programs.get(&program)?].zones.first()?;
                    let place = FIRST_DRUM_KEY + number;
                    Some(Zone { key_low: place, key_high: place, fixed_key: Some(key), ..zone.clone() })
                })
                .collect();
            if !zones.is_empty() {
                programs.insert(*kit, self.instrument(memory, 0, 0, "Drum kit", zones));
            }
        }
        let id = BankId(index);
        let address = memory.origin(driver.instruments);
        self.banks.insert(id, Bank { name: format!("Set {index}"), programs, address });
        id
    }

    fn instrument(
        &mut self,
        memory: &Memory,
        at: u16,
        size: u16,
        what: &str,
        zones: Vec<Zone>,
    ) -> InstrumentId {
        let key = format!("{zones:?}");
        let next = InstrumentId(self.instruments.len() as u32);
        let id = *self.known_instruments.entry(key).or_insert(next);
        if id == next {
            let what = if matches!(zones[0].source, Source::Hiss { .. }) { "Noise" } else { what };
            let bytes = (0..size).map(|i| memory.u8(at.wrapping_add(i))).collect();
            let origin = memory.origin(at).filter(|_| size > 0);
            let origin = origin.map(|address| InstrumentOrigin { address, bytes });
            self.instruments.insert(id, Instrument { name: format!("{what} {:03}", id.0), zones, origin });
        }
        id
    }

    fn zone(&mut self, memory: &Memory, driver: &Driver, at: u16) -> Option<Zone> {
        let [number, adsr1, adsr2, gain, coarse] = memory.array(at)?;
        let tuning = if driver.early {
            u16::from(coarse) << 8
        } else {
            memory.origin(at + 5)?;
            u16::from_be_bytes([coarse, memory.u8(at + 5)])
        };
        let rate = MIDDLE_C_PITCH * f64::from(tuning) / 256.0 / 4096.0 * CHIP_RATE;
        let noise = number & 0x80 != 0;
        let source = if noise {
            Source::Hiss { speed: number & 0x1F }
        } else {
            if tuning == 0 {
                return None;
            }
            let sample = self.sample(memory, driver, number, rate)?;
            Source::Sample { sample, fixed_rate: false, reverse: false }
        };
        Some(Zone {
            key_low: 0,
            key_high: 127,
            velocity_low: 0,
            velocity_high: 127,
            fixed_key: None,
            root_key: None,
            rate: (!noise).then_some(rate),
            pan: None,
            source,
            envelope: Envelope::Snes { adsr1, adsr2, gain },
            hardware_length: 0,
        })
    }

    fn sample(&mut self, memory: &Memory, driver: &Driver, number: u8, rate: f64) -> Option<SampleId> {
        let entry = (u16::from(driver.samples) << 8).wrapping_add(u16::from(number) * 4);
        let [a, b, c, d] = memory.array(entry)?;
        let (start, loops) = (u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d]));
        let key = (memory.origin(start)?, memory.origin(loops).unwrap_or(0));
        if let Some(known) = self.known_samples.get(&key) {
            return *known;
        }
        let id = brr::decode(memory, start, loops).map(|decoded| {
            // Games often keep copies, one for each set that needs it.
            let same = |s: &&Sample| s.pcm == decoded.pcm && s.loop_start == decoded.loop_start;
            if let Some((id, _)) = self.samples.iter().find(|(_, s)| same(s)) {
                return *id;
            }
            let id = SampleId(self.samples.len() as u32);
            let sample = Sample {
                name: format!("Sample {:03}", id.0),
                rate,
                root_key: MIDDLE_C,
                loop_start: decoded.loop_start,
                address: Some(key.0),
                pcm: decoded.pcm,
            };
            self.samples.insert(id, sample);
            id
        });
        self.known_samples.insert(key, id);
        id
    }
}
