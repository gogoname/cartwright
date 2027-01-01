//! Instruments. The game only has samples: songs set the tuning, transposing and
//! envelope for each, so an instrument is a sample with a tuning that songs give it.

use std::collections::BTreeMap;

use cartwright_core::{
    Bank, BankId, Envelope, Instrument, InstrumentId, InstrumentOrigin, Sample, SampleId, Source, Zone,
};

use super::Game;
use super::sequence::Note;
use crate::rom::Reader;
use crate::snes::brr;
use crate::snes::upload::Memory;

const CHIP_RATE: f64 = 32_000.0;
/// The pitch at which samples play at the chip's own rate, and its key. Songs write
/// their lowest note, before transposing, for a C.
const ROOT_PITCH: i32 = 37;
const LOWEST_KEY: i32 = 47;
/// Anywhere will do for decoding a sample.
const SCRATCH: u16 = 0x1000;
/// Instruments with a sample's less common tunings are numbered from here.
const RETUNED: u16 = 0x100;
/// An envelope that starts at once and stays there.
const PLAIN: [u8; 2] = [0xFF, 0xE0];

/// The chip's envelope for what a song sets.
pub(super) fn envelope(adsr: [u8; 2]) -> [u8; 2] {
    if adsr[0] & 0x80 == 0 { PLAIN } else { adsr }
}

/// Semitones that the driver's fine tuning raises a pitch by.
fn semitones(tune: i8) -> f64 {
    (1.0 + f64::from(tune) / 1024.0).log2() * 12.0
}

pub(super) struct Program {
    pub number: u16,
    /// What to add to the driver's pitch to get the key.
    key: i32,
    pub envelope: [u8; 2],
}

impl Program {
    pub fn key(&self, pitch: u8) -> u8 {
        (i32::from(pitch) + self.key).clamp(0, 127) as u8
    }
}

/// How songs use the samples.
#[derive(Default)]
pub(super) struct Usage {
    /// Notes for each sample, tuning and transposing within an octave.
    tunings: BTreeMap<u8, BTreeMap<(i8, i32), usize>>,
    envelopes: BTreeMap<(u8, i8), BTreeMap<[u8; 2], usize>>,
}

/// The most common one.
fn usual<K: Copy + Ord>(counts: &BTreeMap<K, usize>) -> Option<K> {
    counts.iter().max_by_key(|(key, count)| (**count, std::cmp::Reverse(**key))).map(|(key, _)| *key)
}

impl Usage {
    pub fn add(&mut self, note: &Note) {
        let settings = &note.settings;
        let octave = i32::from(note.transpose as i8).rem_euclid(12);
        let tunings = self.tunings.entry(settings.sample).or_default();
        *tunings.entry((settings.tune, octave)).or_default() += 1;
        let envelopes = self.envelopes.entry((settings.sample, settings.tune)).or_default();
        *envelopes.entry(envelope(settings.adsr)).or_default() += 1;
    }

    /// Numbers an instrument for every tuning of every sample.
    pub fn programs(&self) -> BTreeMap<(u8, i8), Program> {
        let mut programs = BTreeMap::new();
        let mut retuned = RETUNED;
        for (sample, tunings) in &self.tunings {
            let Some((usual_tune, transpose)) = usual(tunings) else { continue };
            // How far from its key the sample sounds without any transposing.
            let off = (f64::from(transpose) + semitones(usual_tune) + 6.0).rem_euclid(12.0) - 6.0;
            let envelopes = self.envelopes.range((*sample, i8::MIN)..=(*sample, i8::MAX));
            for ((_, tune), envelopes) in envelopes {
                let number = if *tune == usual_tune {
                    (*sample).into()
                } else {
                    retuned += 1;
                    retuned - 1
                };
                let key = LOWEST_KEY - (off - semitones(*tune)).round() as i32;
                let envelope = usual(envelopes).unwrap_or(PLAIN);
                programs.insert((*sample, *tune), Program { number, key, envelope });
            }
        }
        programs
    }
}

#[derive(Default)]
pub(super) struct Loaded {
    pub instruments: BTreeMap<InstrumentId, Instrument>,
    pub banks: BTreeMap<BankId, Bank>,
    pub samples: BTreeMap<SampleId, Sample>,
    pub warnings: Vec<String>,
}

/// Reads every sample that songs load, and makes the instruments.
pub(super) fn load(rom: Reader, game: &Game, used: &BTreeMap<(u8, i8), Program>) -> Loaded {
    let mut loaded = Loaded::default();
    let mut programs = BTreeMap::new();
    for number in game.loaded(rom) {
        let id = SampleId(number.into());
        let Some(sample) = game.sample(rom, number) else { continue };
        let mut memory = Memory::new();
        memory.place(rom, SCRATCH, sample.data, sample.length);
        let Some(decoded) = brr::decode(&memory, SCRATCH, SCRATCH.saturating_add(sample.turn)) else {
            loaded.warnings.push(format!("Sample {number:03} is damaged"));
            continue;
        };
        let plain = Program { number: number.into(), key: LOWEST_KEY, envelope: PLAIN };
        let mut tunings: Vec<(i8, &Program)> = used
            .range((number, i8::MIN)..=(number, i8::MAX))
            .map(|((_, tune), program)| (*tune, program))
            .collect();
        if tunings.is_empty() {
            tunings.push((0, &plain));
        }
        tunings.sort_by_key(|(_, program)| program.number);
        let rate = |tune: i8| CHIP_RATE * (1.0 + f64::from(tune) / 1024.0);
        let root = |program: &Program| (ROOT_PITCH + program.key) as u8;
        let (usual_tune, usual) = tunings[0];
        loaded.samples.insert(
            id,
            Sample {
                name: format!("Sample {number:03}"),
                rate: rate(usual_tune),
                root_key: root(usual),
                loop_start: decoded.loop_start,
                address: Some(sample.data),
                pcm: decoded.pcm,
            },
        );
        for (i, (tune, program)) in tunings.iter().enumerate() {
            let [adsr1, adsr2] = program.envelope;
            let zone = Zone {
                key_low: 0,
                key_high: 127,
                velocity_low: 0,
                velocity_high: 127,
                fixed_key: None,
                root_key: (i > 0).then(|| root(program)),
                rate: (i > 0).then(|| rate(*tune)),
                pan: None,
                source: Source::Sample { sample: id, fixed_rate: false, reverse: false },
                envelope: Envelope::Snes { adsr1, adsr2, gain: 0 },
                hardware_length: 0,
            };
            let name = match i {
                0 => format!("Sampled {number:03}"),
                _ => format!("Sampled {number:03} retuned {i}"),
            };
            let origin = Some(InstrumentOrigin { address: sample.data, bytes: Vec::new() });
            let instrument = InstrumentId(program.number.into());
            loaded.instruments.insert(instrument, Instrument { name, zones: vec![zone], origin });
            programs.insert(program.number, instrument);
        }
    }
    let bank = Bank { name: "Instruments".into(), programs, address: Some(game.samples) };
    loaded.banks.insert(BankId(0), bank);
    loaded
}
